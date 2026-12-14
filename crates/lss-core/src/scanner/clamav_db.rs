//! Native Rust ClamAV signature database loader & matching engine.
//!
//! Supports:
//! - `.cvd` (512-byte ClamAV ASCII header + gzipped tar archive) and `.cld` (uncompressed tar)
//! - `.hdb` (MD5:size:name) whole-file hash signatures
//! - `.hsb` (SHA-256 or SHA-1:size:name) whole-file hash signatures
//! - `.mdb` (pe_section_size:MD5:name) PE section hash signatures
//! - `.fp` / `.sfp` false-positive allowlists (MD5/SHA-256)
//! - `.ndb` extended body signatures with full ClamAV wildcard syntax (`??`, `*`, `{n}`, `{n-m}`,
//!   `{-m}`, `{n-}`, `(aa|bb|cc)`) and longest-literal-anchor SIMD Aho-Corasick prefiltering
//! - `.ldb` logical signatures (`name;target;logical_expr;subsig0;subsig1;...`) with boolean and
//!   count expressions (`&`, `|`, `(...)`, `=N`, `>N`, `<N`, `=N,M`)

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use flate2::read::GzDecoder;
use md5::{Digest as Md5Digest, Md5};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::Path;

use crate::error::{LssError, Result};
use crate::scanner::{ThreatCategory, ThreatFinding, ThreatSeverity};

/// Parsed 512-byte ClamAV CVD/CLD archive header.
#[derive(Debug, Clone)]
pub struct CvdHeader {
    pub build_time: String,
    pub version: u32,
    pub sigs: u64,
    pub fl: u32,
    pub md5: String,
    pub builder: String,
}

/// ClamAV target file type codes used in `.ndb` and `.ldb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClamTargetType {
    Any,
    Pe,
    Ole2,
    Html,
    Mail,
    Graphics,
    Elf,
    Ascii,
    MachO,
    Pdf,
    Other(u8),
}

impl ClamTargetType {
    pub fn from_code(code: &str) -> Self {
        match code.trim().parse::<u8>().ok() {
            Some(0) | None => Self::Any,
            Some(1) => Self::Pe,
            Some(2) => Self::Ole2,
            Some(3) => Self::Html,
            Some(4) => Self::Mail,
            Some(5) => Self::Graphics,
            Some(6) => Self::Elf,
            Some(7) => Self::Ascii,
            Some(9) => Self::MachO,
            Some(10) => Self::Pdf,
            Some(n) => Self::Other(n),
        }
    }

    pub fn matches_magic(self, magic: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Pe => magic == "pe_windows_exe",
            Self::Ole2 => magic == "ole2_legacy_office",
            Self::Html => magic == "text_or_script" || magic == "html",
            Self::Mail => magic == "text_or_script",
            Self::Graphics => magic == "png_image" || magic == "jpeg_image",
            Self::Elf => magic == "elf_executable",
            Self::Ascii => magic == "text_or_script" || magic == "unix_script",
            Self::MachO => magic == "macho_executable",
            Self::Pdf => magic == "pdf",
            Self::Other(_) => true,
        }
    }
}

/// Offset constraint from `.ndb` field 2 (`*`, `N`, `N,M`, `EOF-N`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetConstraint {
    Any,
    Exact(usize),
    Range(usize, usize),
    EofMinus(usize),
}

impl OffsetConstraint {
    pub fn parse(s: &str) -> Self {
        let t = s.trim();
        if t.is_empty() || t == "*" {
            return Self::Any;
        }
        if let Some(rest) = t.strip_prefix("EOF-")
            && let Ok(n) = rest.parse::<usize>()
        {
            return Self::EofMinus(n);
        }
        if let Some((a, b)) = t.split_once(',')
            && let (Ok(start), Ok(max_shift)) = (a.parse::<usize>(), b.parse::<usize>())
        {
            return Self::Range(start, start.saturating_add(max_shift));
        }
        if let Ok(n) = t.parse::<usize>() {
            return Self::Exact(n);
        }
        Self::Any
    }

    pub fn satisfied(self, offset: usize, data_len: usize) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(n) => offset == n,
            Self::Range(lo, hi) => offset >= lo && offset <= hi,
            Self::EofMinus(n) => data_len >= n && offset == data_len - n,
        }
    }
}

/// One atom in a parsed ClamAV hex signature pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HexToken {
    Literal(Vec<u8>),
    /// Single byte with bitmask (mask == 0x00 for `??`, 0xF0 for `A?`, 0x0F for `?B`).
    MaskedByte(u8, u8),
    /// Bounded or unbounded skip `(min, max)` in bytes.
    Gap(usize, Option<usize>),
    /// Alternation `(aa|bb|cc)` where each branch is a byte sequence.
    Alt(Vec<Vec<u8>>),
}

/// Compiled ClamAV wildcard hex pattern with precomputed literal anchor.
#[derive(Debug, Clone)]
pub struct HexPattern {
    pub tokens: Vec<HexToken>,
    /// Longest contiguous literal bytes used for SIMD Aho-Corasick prefiltering.
    pub anchor: Vec<u8>,
    /// Index of the anchor token inside `tokens`.
    pub anchor_token_idx: usize,
    /// Minimum bytes required before the anchor token.
    pub min_prefix_bytes: usize,
    /// Exact byte length before anchor when prefix has fixed length (enables fast exact start check).
    pub fixed_prefix_bytes: Option<usize>,
}

impl HexPattern {
    /// Parse a ClamAV hex signature string (`??`, `*`, `{n}`, `{n-m}`, `{-m}`, `{n-}`, `(aa|bb)`).
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let bytes = s.as_bytes();
        let mut i = 0usize;
        let mut tokens: Vec<HexToken> = Vec::new();
        let mut cur_lit: Vec<u8> = Vec::new();

        let flush_lit = |lit: &mut Vec<u8>, out: &mut Vec<HexToken>| {
            if !lit.is_empty() {
                out.push(HexToken::Literal(std::mem::take(lit)));
            }
        };

        while i < bytes.len() {
            match bytes[i] {
                b'*' => {
                    flush_lit(&mut cur_lit, &mut tokens);
                    tokens.push(HexToken::Gap(0, None));
                    i += 1;
                }
                b'{' => {
                    flush_lit(&mut cur_lit, &mut tokens);
                    let end = s[i + 1..].find('}')? + i + 1;
                    let inner = &s[i + 1..end];
                    let gap = if let Some((lo_s, hi_s)) = inner.split_once('-') {
                        let lo = if lo_s.is_empty() {
                            0
                        } else {
                            lo_s.parse::<usize>().ok()?
                        };
                        let hi = if hi_s.is_empty() {
                            None
                        } else {
                            Some(hi_s.parse::<usize>().ok()?)
                        };
                        HexToken::Gap(lo, hi)
                    } else {
                        let n = inner.parse::<usize>().ok()?;
                        HexToken::Gap(n, Some(n))
                    };
                    tokens.push(gap);
                    i = end + 1;
                }
                b'[' => {
                    // ClamAV `[n-m]` is equivalent to `{n-m}` in sub-signatures.
                    flush_lit(&mut cur_lit, &mut tokens);
                    let end = s[i + 1..].find(']')? + i + 1;
                    let inner = &s[i + 1..end];
                    let (lo_s, hi_s) = inner.split_once('-')?;
                    let lo = lo_s.parse::<usize>().ok()?;
                    let hi = hi_s.parse::<usize>().ok()?;
                    tokens.push(HexToken::Gap(lo, Some(hi)));
                    i = end + 1;
                }
                b'(' => {
                    flush_lit(&mut cur_lit, &mut tokens);
                    let end = s[i + 1..].find(')')? + i + 1;
                    let inner = &s[i + 1..end];
                    let mut alts = Vec::new();
                    for part in inner.split('|') {
                        if part.is_empty() {
                            alts.push(Vec::new());
                        } else {
                            alts.push(decode_exact_hex(part)?);
                        }
                    }
                    if alts.is_empty() {
                        return None;
                    }
                    tokens.push(HexToken::Alt(alts));
                    i = end + 1;
                }
                b'?' | b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' => {
                    if i + 1 >= bytes.len() {
                        return None;
                    }
                    let hi = bytes[i];
                    let lo = bytes[i + 1];
                    match (hex_nibble(hi), hex_nibble(lo)) {
                        (Some(h), Some(l)) => cur_lit.push((h << 4) | l),
                        (Some(h), None) if lo == b'?' => {
                            flush_lit(&mut cur_lit, &mut tokens);
                            tokens.push(HexToken::MaskedByte(h << 4, 0xF0));
                        }
                        (None, Some(l)) if hi == b'?' => {
                            flush_lit(&mut cur_lit, &mut tokens);
                            tokens.push(HexToken::MaskedByte(l, 0x0F));
                        }
                        (None, None) if hi == b'?' && lo == b'?' => {
                            flush_lit(&mut cur_lit, &mut tokens);
                            tokens.push(HexToken::MaskedByte(0x00, 0x00));
                        }
                        _ => return None,
                    }
                    i += 2;
                }
                _ => return None,
            }
        }
        flush_lit(&mut cur_lit, &mut tokens);
        if tokens.is_empty() {
            return None;
        }

        // Choose the longest literal token (>= 3 bytes) as the SIMD Aho-Corasick prefilter anchor.
        let mut best_idx = None;
        let mut best_len = 0usize;
        for (idx, tok) in tokens.iter().enumerate() {
            if let HexToken::Literal(lit) = tok
                && lit.len() > best_len
            {
                best_len = lit.len();
                best_idx = Some(idx);
            }
        }
        let anchor_token_idx = best_idx?;
        if best_len < 3 {
            return None;
        }
        let anchor = match &tokens[anchor_token_idx] {
            HexToken::Literal(v) => v.clone(),
            _ => unreachable!(),
        };

        let mut min_prefix = 0usize;
        let mut fixed_prefix = Some(0usize);
        for tok in &tokens[..anchor_token_idx] {
            match tok {
                HexToken::Literal(v) => {
                    min_prefix += v.len();
                    fixed_prefix = fixed_prefix.map(|x| x + v.len());
                }
                HexToken::MaskedByte(_, _) => {
                    min_prefix += 1;
                    fixed_prefix = fixed_prefix.map(|x| x + 1);
                }
                HexToken::Gap(lo, Some(hi)) if lo == hi => {
                    min_prefix += *lo;
                    fixed_prefix = fixed_prefix.map(|x| x + *lo);
                }
                HexToken::Gap(lo, _) => {
                    min_prefix += *lo;
                    fixed_prefix = None;
                }
                HexToken::Alt(alts) => {
                    let min_a = alts.iter().map(|a| a.len()).min().unwrap_or(0);
                    let max_a = alts.iter().map(|a| a.len()).max().unwrap_or(0);
                    min_prefix += min_a;
                    if min_a == max_a {
                        fixed_prefix = fixed_prefix.map(|x| x + min_a);
                    } else {
                        fixed_prefix = None;
                    }
                }
            }
        }

        Some(Self {
            tokens,
            anchor,
            anchor_token_idx,
            min_prefix_bytes: min_prefix,
            fixed_prefix_bytes: fixed_prefix,
        })
    }

    /// Check if this pattern matches `data` given that `self.anchor` matched at `anchor_pos`.
    /// Returns the starting byte offset of the full match if satisfied.
    pub fn matches_at_anchor(&self, data: &[u8], anchor_pos: usize) -> Option<usize> {
        if anchor_pos < self.min_prefix_bytes {
            return None;
        }
        let after_anchor = anchor_pos + self.anchor.len();
        if after_anchor > data.len() {
            return None;
        }

        // Fast path: single literal token (no wildcards).
        if self.tokens.len() == 1 {
            return Some(anchor_pos);
        }

        // Verify suffix first (cheap forward match).
        if !match_forward(
            data,
            after_anchor,
            &self.tokens[self.anchor_token_idx + 1..],
            0,
        ) {
            return None;
        }

        // Verify prefix.
        if self.anchor_token_idx == 0 {
            return Some(anchor_pos);
        }
        if let Some(fixed) = self.fixed_prefix_bytes {
            let start = anchor_pos.checked_sub(fixed)?;
            if match_exact_prefix(
                data,
                start,
                anchor_pos,
                &self.tokens[..self.anchor_token_idx],
            ) {
                return Some(start);
            }
            return None;
        }

        // Variable-length prefix: match backward from anchor_pos within a bounded lookback window.
        match_backward(data, anchor_pos, &self.tokens[..self.anchor_token_idx], 0)
    }
}

const MAX_UNBOUNDED_GAP: usize = 64 * 1024;
const MAX_BACKTRACK_STEPS: usize = 256;

fn match_exact_prefix(data: &[u8], start: usize, end: usize, tokens: &[HexToken]) -> bool {
    let mut pos = start;
    for tok in tokens {
        match tok {
            HexToken::Literal(lit) => {
                if pos + lit.len() > end || &data[pos..pos + lit.len()] != lit.as_slice() {
                    return false;
                }
                pos += lit.len();
            }
            HexToken::MaskedByte(val, mask) => {
                if pos >= end || (data[pos] & mask) != (*val & mask) {
                    return false;
                }
                pos += 1;
            }
            HexToken::Gap(lo, Some(hi)) if lo == hi => {
                pos += *lo;
                if pos > end {
                    return false;
                }
            }
            HexToken::Alt(alts) => {
                let mut matched = false;
                for alt in alts {
                    if pos + alt.len() <= end && &data[pos..pos + alt.len()] == alt.as_slice() {
                        pos += alt.len();
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    return false;
                }
            }
            _ => return false,
        }
    }
    pos == end
}

fn match_forward(data: &[u8], pos: usize, tokens: &[HexToken], depth: usize) -> bool {
    if depth > 64 {
        return false;
    }
    let Some((first, rest)) = tokens.split_first() else {
        return true;
    };
    match first {
        HexToken::Literal(lit) => {
            pos + lit.len() <= data.len()
                && &data[pos..pos + lit.len()] == lit.as_slice()
                && match_forward(data, pos + lit.len(), rest, depth + 1)
        }
        HexToken::MaskedByte(val, mask) => {
            pos < data.len()
                && (data[pos] & mask) == (*val & mask)
                && match_forward(data, pos + 1, rest, depth + 1)
        }
        HexToken::Alt(alts) => {
            for alt in alts {
                if pos + alt.len() <= data.len()
                    && &data[pos..pos + alt.len()] == alt.as_slice()
                    && match_forward(data, pos + alt.len(), rest, depth + 1)
                {
                    return true;
                }
            }
            false
        }
        HexToken::Gap(lo, hi) => {
            let min_pos = pos.saturating_add(*lo);
            if min_pos > data.len() {
                return false;
            }
            let max_gap = hi.unwrap_or(MAX_UNBOUNDED_GAP).min(MAX_UNBOUNDED_GAP);
            let max_pos = pos.saturating_add(max_gap).min(data.len());
            if rest.is_empty() {
                return min_pos <= max_pos;
            }
            // Fast skip when the next token is a literal!
            if let Some(HexToken::Literal(next_lit)) = rest.first() {
                let mut search_from = min_pos;
                let mut tries = 0usize;
                while search_from + next_lit.len() <= data.len()
                    && search_from <= max_pos
                    && tries < MAX_BACKTRACK_STEPS
                {
                    if let Some(rel) = find_subslice(
                        &data[search_from..(max_pos + next_lit.len()).min(data.len())],
                        next_lit,
                    ) {
                        let hit = search_from + rel;
                        if match_forward(data, hit + next_lit.len(), &rest[1..], depth + 1) {
                            return true;
                        }
                        search_from = hit + 1;
                        tries += 1;
                    } else {
                        break;
                    }
                }
                return false;
            }
            let mut p = min_pos;
            let mut tries = 0usize;
            while p <= max_pos && tries < MAX_BACKTRACK_STEPS {
                if match_forward(data, p, rest, depth + 1) {
                    return true;
                }
                p += 1;
                tries += 1;
            }
            false
        }
    }
}

fn match_backward(data: &[u8], end_pos: usize, tokens: &[HexToken], depth: usize) -> Option<usize> {
    if depth > 64 {
        return None;
    }
    let Some((last, init)) = tokens.split_last() else {
        return Some(end_pos);
    };
    match last {
        HexToken::Literal(lit) => {
            let start = end_pos.checked_sub(lit.len())?;
            if &data[start..end_pos] == lit.as_slice() {
                match_backward(data, start, init, depth + 1)
            } else {
                None
            }
        }
        HexToken::MaskedByte(val, mask) => {
            let start = end_pos.checked_sub(1)?;
            if (data[start] & mask) == (*val & mask) {
                match_backward(data, start, init, depth + 1)
            } else {
                None
            }
        }
        HexToken::Alt(alts) => {
            for alt in alts {
                if let Some(start) = end_pos.checked_sub(alt.len())
                    && &data[start..end_pos] == alt.as_slice()
                    && let Some(origin) = match_backward(data, start, init, depth + 1)
                {
                    return Some(origin);
                }
            }
            None
        }
        HexToken::Gap(lo, hi) => {
            let max_end = end_pos.checked_sub(*lo)?;
            let max_gap = hi.unwrap_or(MAX_UNBOUNDED_GAP).min(MAX_UNBOUNDED_GAP);
            let min_end = end_pos.saturating_sub(max_gap);
            if init.is_empty() {
                return Some(max_end);
            }
            let mut p = max_end;
            let mut tries = 0usize;
            loop {
                if let Some(origin) = match_backward(data, p, init, depth + 1) {
                    return Some(origin);
                }
                if p <= min_end || tries >= MAX_BACKTRACK_STEPS {
                    break;
                }
                p -= 1;
                tries += 1;
            }
            None
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// One compiled `.ndb` signature entry.
#[derive(Debug, Clone)]
pub struct NdbSignature {
    pub name: String,
    pub target: ClamTargetType,
    pub offset: OffsetConstraint,
    pub pattern: HexPattern,
}

/// AST node for a ClamAV `.ldb` logical expression (`(0&1)|(2>1&3)`).
#[derive(Debug, Clone)]
pub enum LogicalExpr {
    And(Vec<LogicalExpr>),
    Or(Vec<LogicalExpr>),
    /// Subsig index + predicate on match count.
    Subsig {
        index: usize,
        op: CountOp,
        threshold: usize,
        upper: Option<usize>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountOp {
    AtLeastOne,
    Equal,
    GreaterThan,
    LessThan,
    Range,
}

impl LogicalExpr {
    pub fn parse(expr: &str) -> Option<Self> {
        let chars: Vec<char> = expr.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let mut pos = 0usize;
        let node = parse_or(&chars, &mut pos)?;
        if pos == chars.len() { Some(node) } else { None }
    }

    pub fn eval(&self, counts: &[usize]) -> bool {
        match self {
            Self::And(items) => items.iter().all(|e| e.eval(counts)),
            Self::Or(items) => items.iter().any(|e| e.eval(counts)),
            Self::Subsig {
                index,
                op,
                threshold,
                upper,
            } => {
                let c = *counts.get(*index).unwrap_or(&0);
                match op {
                    CountOp::AtLeastOne => c >= 1,
                    CountOp::Equal => c == *threshold,
                    CountOp::GreaterThan => c > *threshold,
                    CountOp::LessThan => c < *threshold,
                    CountOp::Range => c >= *threshold && upper.map(|u| c <= u).unwrap_or(true),
                }
            }
        }
    }
}

fn parse_or(chars: &[char], pos: &mut usize) -> Option<LogicalExpr> {
    let mut items = vec![parse_and(chars, pos)?];
    while *pos < chars.len() && chars[*pos] == '|' {
        *pos += 1;
        items.push(parse_and(chars, pos)?);
    }
    if items.len() == 1 {
        Some(items.remove(0))
    } else {
        Some(LogicalExpr::Or(items))
    }
}

fn parse_and(chars: &[char], pos: &mut usize) -> Option<LogicalExpr> {
    let mut items = vec![parse_atom(chars, pos)?];
    while *pos < chars.len() && chars[*pos] == '&' {
        *pos += 1;
        items.push(parse_atom(chars, pos)?);
    }
    if items.len() == 1 {
        Some(items.remove(0))
    } else {
        Some(LogicalExpr::And(items))
    }
}

fn parse_atom(chars: &[char], pos: &mut usize) -> Option<LogicalExpr> {
    if *pos >= chars.len() {
        return None;
    }
    if chars[*pos] == '(' {
        *pos += 1;
        let inner = parse_or(chars, pos)?;
        if *pos >= chars.len() || chars[*pos] != ')' {
            return None;
        }
        *pos += 1;
        return Some(inner);
    }
    let idx = parse_uint(chars, pos)?;
    if *pos < chars.len() {
        match chars[*pos] {
            '=' => {
                *pos += 1;
                let n = parse_uint(chars, pos)?;
                if *pos < chars.len() && chars[*pos] == ',' {
                    *pos += 1;
                    let m = parse_uint(chars, pos)?;
                    return Some(LogicalExpr::Subsig {
                        index: idx,
                        op: CountOp::Range,
                        threshold: n,
                        upper: Some(m),
                    });
                }
                return Some(LogicalExpr::Subsig {
                    index: idx,
                    op: CountOp::Equal,
                    threshold: n,
                    upper: None,
                });
            }
            '>' => {
                *pos += 1;
                let n = parse_uint(chars, pos)?;
                return Some(LogicalExpr::Subsig {
                    index: idx,
                    op: CountOp::GreaterThan,
                    threshold: n,
                    upper: None,
                });
            }
            '<' => {
                *pos += 1;
                let n = parse_uint(chars, pos)?;
                return Some(LogicalExpr::Subsig {
                    index: idx,
                    op: CountOp::LessThan,
                    threshold: n,
                    upper: None,
                });
            }
            _ => {}
        }
    }
    Some(LogicalExpr::Subsig {
        index: idx,
        op: CountOp::AtLeastOne,
        threshold: 1,
        upper: None,
    })
}

fn parse_uint(chars: &[char], pos: &mut usize) -> Option<usize> {
    let start = *pos;
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos == start {
        return None;
    }
    let s: String = chars[start..*pos].iter().collect();
    s.parse::<usize>().ok()
}

/// One compiled `.ldb` logical signature.
#[derive(Debug, Clone)]
pub struct LdbSignature {
    pub name: String,
    pub target: ClamTargetType,
    pub expr: LogicalExpr,
    pub subsigs: Vec<(OffsetConstraint, HexPattern)>,
}

/// Target dispatch entry for the unified SIMD Aho-Corasick anchor prefilter.
#[derive(Debug, Clone, Copy)]
enum AnchorOwner {
    Ndb(usize),
    Ldb { ldb_idx: usize, subsig_idx: usize },
}

/// Summary statistics for a loaded ClamAV signature database.
#[derive(Debug, Clone, Default)]
pub struct ClamDbStats {
    pub cvd_headers: Vec<CvdHeader>,
    pub hdb_md5_count: usize,
    pub hsb_sha256_count: usize,
    pub mdb_pe_section_count: usize,
    pub ndb_count: usize,
    pub ldb_count: usize,
    pub fp_allowlist_count: usize,
}

/// Custom ClamAV-compatible signature database supporting `.cvd`, `.cld`, `.hdb`, `.hsb`,
/// `.mdb`, `.ndb` (with wildcards), `.ldb` (logical expressions), and `.fp`/`.sfp` allowlists.
#[derive(Default, Clone)]
pub struct CustomSigDb {
    pub sha256_hashes: HashMap<String, String>,
    pub md5_hashes: HashMap<String, (Option<u64>, String)>,
    pub pe_section_md5: HashMap<String, (Option<u64>, String)>,
    pub false_positives: HashSet<String>,
    /// Legacy plain body patterns kept for API compatibility.
    pub body_patterns: Vec<(String, Vec<u8>)>,
    pub ndb_sigs: Vec<NdbSignature>,
    pub ldb_sigs: Vec<LdbSignature>,
    pub cvd_headers: Vec<CvdHeader>,
    anchor_owners: Vec<AnchorOwner>,
    compiled_ac: Option<AhoCorasick>,
}

impl CustomSigDb {
    /// Load a ClamAV file (`.cvd`, `.cld`, `.hdb`, `.hsb`, `.mdb`, `.ndb`, `.ldb`, `.fp`)
    /// OR an entire directory containing ClamAV database files.
    pub fn load_clamav_file(path: &Path) -> Result<Self> {
        let mut db = Self::default();
        db.merge_path(path)?;
        db.finalize();
        Ok(db)
    }

    /// Auto-discover and load the host's installed ClamAV database directory if present.
    pub fn load_system_clamav() -> Option<Result<Self>> {
        let candidates = [
            Path::new("/opt/homebrew/var/lib/clamav"),
            Path::new("/usr/local/var/lib/clamav"),
            Path::new("/var/lib/clamav"),
        ];
        for dir in candidates {
            if dir.is_dir() {
                return Some(Self::load_clamav_file(dir));
            }
        }
        None
    }

    pub fn stats(&self) -> ClamDbStats {
        ClamDbStats {
            cvd_headers: self.cvd_headers.clone(),
            hdb_md5_count: self.md5_hashes.len(),
            hsb_sha256_count: self.sha256_hashes.len(),
            mdb_pe_section_count: self.pe_section_md5.len(),
            ndb_count: self.ndb_sigs.len(),
            ldb_count: self.ldb_sigs.len(),
            fp_allowlist_count: self.false_positives.len(),
        }
    }

    pub fn total_signatures(&self) -> usize {
        self.md5_hashes.len()
            + self.sha256_hashes.len()
            + self.pe_section_md5.len()
            + self.ndb_sigs.len()
            + self.ldb_sigs.len()
    }

    /// Parse ClamAV text lines (`.hdb`, `.hsb`, `.mdb`, `.ndb`, `.ldb`, `.fp`).
    pub fn parse_clamav_text(content: &str) -> Self {
        let mut db = Self::default();
        db.parse_text_into(content, None);
        db.finalize();
        db
    }

    /// Load an in-memory `.cvd` or `.cld` byte buffer.
    pub fn parse_cvd_bytes(data: &[u8]) -> Result<Self> {
        let mut db = Self::default();
        db.load_cvd_buffer(data, "<memory.cvd>", true)?;
        db.finalize();
        Ok(db)
    }

    fn merge_path(&mut self, path: &Path) -> Result<()> {
        if path.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(path)
                .map_err(|e| LssError::Io {
                    path: path.display().to_string(),
                    message: e.to_string(),
                })?
                .filter_map(|e| e.ok().map(|x| x.path()))
                .collect();
            entries.sort();
            for p in entries {
                if !p.is_file() {
                    continue;
                }
                let ext = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    ext.as_str(),
                    "cvd" | "cld" | "hdb" | "hsb" | "mdb" | "ndb" | "ldb" | "fp" | "sfp"
                ) {
                    self.merge_file(&p)?;
                }
            }
            return Ok(());
        }
        self.merge_file(path)
    }

    fn merge_file(&mut self, path: &Path) -> Result<()> {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let data = std::fs::read(path).map_err(|e| LssError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        match ext.as_str() {
            "cvd" => self.load_cvd_buffer(&data, &path.display().to_string(), true),
            "cld" => self.load_cvd_buffer(&data, &path.display().to_string(), false),
            _ => {
                let text = String::from_utf8_lossy(&data);
                self.parse_text_into(&text, Some(ext.as_str()));
                Ok(())
            }
        }
    }

    fn load_cvd_buffer(&mut self, data: &[u8], label: &str, compressed: bool) -> Result<()> {
        if data.len() < 512 || !data.starts_with(b"ClamAV-VDB:") {
            return Err(LssError::Parse {
                source_name: label.to_string(),
                message: "invalid ClamAV CVD/CLD header (expected 512-byte ClamAV-VDB header)"
                    .to_string(),
            });
        }
        let header_str = std::str::from_utf8(&data[..512])
            .unwrap_or("")
            .trim_end_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
        let fields: Vec<&str> = header_str.split(':').collect();
        if fields.len() >= 8 {
            self.cvd_headers.push(CvdHeader {
                build_time: fields[1].to_string(),
                version: fields[2].parse().unwrap_or(0),
                sigs: fields[3].parse().unwrap_or(0),
                fl: fields[4].parse().unwrap_or(0),
                md5: fields[5].to_string(),
                builder: fields[7].to_string(),
            });
        }

        let payload = &data[512..];
        if compressed {
            let gz = GzDecoder::new(Cursor::new(payload));
            self.load_tar_reader(gz, label)
        } else {
            self.load_tar_reader(Cursor::new(payload), label)
        }
    }

    fn load_tar_reader<R: Read>(&mut self, reader: R, label: &str) -> Result<()> {
        let mut archive = tar::Archive::new(reader);
        let entries = archive.entries().map_err(|e| LssError::Parse {
            source_name: label.to_string(),
            message: format!("failed to read tar entries: {e}"),
        })?;

        for entry_res in entries {
            let mut entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            let entry_path = match entry.path() {
                Ok(p) => p.to_string_lossy().into_owned(),
                Err(_) => continue,
            };
            let ext = Path::new(&entry_path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(
                ext.as_str(),
                "hdb" | "hsb" | "mdb" | "ndb" | "ldb" | "fp" | "sfp"
            ) {
                continue;
            }
            let mut text = String::new();
            if entry.read_to_string(&mut text).is_ok() {
                self.parse_text_into(&text, Some(ext.as_str()));
            }
        }
        Ok(())
    }

    fn parse_text_into(&mut self, content: &str, ext_hint: Option<&str>) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            // `.ldb` uses `;` as its primary delimiter: Name;TargetBlock;LogicalExpr;Sub0;Sub1...
            if (ext_hint == Some("ldb") || (ext_hint.is_none() && line.contains(';')))
                && self.try_parse_ldb_line(line)
            {
                continue;
            }

            let parts: Vec<&str> = line.split(':').collect();
            match ext_hint {
                Some("fp") | Some("sfp") => {
                    if let Some(h) = parts.first()
                        && (h.len() == 32 || h.len() == 64)
                        && h.chars().all(|c| c.is_ascii_hexdigit())
                    {
                        self.false_positives.insert(h.to_ascii_lowercase());
                    }
                }
                Some("mdb") => {
                    // size:md5:name
                    if parts.len() >= 3
                        && parts[1].len() == 32
                        && parts[1].chars().all(|c| c.is_ascii_hexdigit())
                    {
                        let sz = parts[0].parse::<u64>().ok();
                        self.pe_section_md5
                            .insert(parts[1].to_ascii_lowercase(), (sz, parts[2].to_string()));
                    }
                }
                Some("hdb") => {
                    // md5:size:name
                    if parts.len() >= 3
                        && parts[0].len() == 32
                        && parts[0].chars().all(|c| c.is_ascii_hexdigit())
                    {
                        let sz = parts[1].parse::<u64>().ok();
                        self.md5_hashes
                            .insert(parts[0].to_ascii_lowercase(), (sz, parts[2].to_string()));
                    }
                }
                Some("hsb") => {
                    // sha256:size:name
                    if parts.len() >= 3
                        && parts[0].len() == 64
                        && parts[0].chars().all(|c| c.is_ascii_hexdigit())
                    {
                        self.sha256_hashes
                            .insert(parts[0].to_ascii_lowercase(), parts[2].to_string());
                    }
                }
                Some("ndb") => {
                    self.try_parse_ndb_parts(&parts);
                }
                _ => {
                    // Auto-detect format by field shape.
                    if parts.len() >= 3
                        && parts[0].len() == 64
                        && parts[0].chars().all(|c| c.is_ascii_hexdigit())
                    {
                        self.sha256_hashes
                            .insert(parts[0].to_ascii_lowercase(), parts[2].to_string());
                    } else if parts.len() >= 3
                        && parts[0].len() == 32
                        && parts[0].chars().all(|c| c.is_ascii_hexdigit())
                    {
                        let sz = parts[1].parse::<u64>().ok();
                        self.md5_hashes
                            .insert(parts[0].to_ascii_lowercase(), (sz, parts[2].to_string()));
                    } else if parts.len() >= 3
                        && parts[1].len() == 32
                        && parts[1].chars().all(|c| c.is_ascii_hexdigit())
                        && parts[0].chars().all(|c| c.is_ascii_digit())
                    {
                        let sz = parts[0].parse::<u64>().ok();
                        self.pe_section_md5
                            .insert(parts[1].to_ascii_lowercase(), (sz, parts[2].to_string()));
                    } else if parts.len() >= 4 {
                        self.try_parse_ndb_parts(&parts);
                    }
                }
            }
        }
    }

    fn try_parse_ndb_parts(&mut self, parts: &[&str]) -> bool {
        if parts.len() < 4 {
            return false;
        }
        let name = parts[0].trim();
        let target = ClamTargetType::from_code(parts[1]);
        let offset = OffsetConstraint::parse(parts[2]);
        let hex_sig = parts[3].trim();
        let Some(pattern) = HexPattern::parse(hex_sig) else {
            return false;
        };
        if pattern.tokens.len() == 1
            && let HexToken::Literal(lit) = &pattern.tokens[0]
        {
            self.body_patterns.push((name.to_string(), lit.clone()));
        }
        self.ndb_sigs.push(NdbSignature {
            name: name.to_string(),
            target,
            offset,
            pattern,
        });
        true
    }

    fn try_parse_ldb_line(&mut self, line: &str) -> bool {
        let parts: Vec<&str> = line.split(';').collect();
        if parts.len() < 4 {
            return false;
        }
        let name = parts[0].trim();
        if name.is_empty() {
            return false;
        }
        // Parse Target:N from TargetDescriptionBlock (e.g. `Engine:81-255,Target:1`).
        let mut target = ClamTargetType::Any;
        for kv in parts[1].split(',') {
            if let Some(val) = kv.trim().strip_prefix("Target:") {
                target = ClamTargetType::from_code(val);
            }
        }
        let Some(expr) = LogicalExpr::parse(parts[2]) else {
            return false;
        };
        let mut subsigs = Vec::with_capacity(parts.len() - 3);
        for raw_sub in &parts[3..] {
            let sub = raw_sub.trim();
            if sub.is_empty() {
                continue;
            }
            // Strip optional `offset:` prefix and `::flags` suffix on LDB subsignatures.
            let sub_no_flags = sub.split("::").next().unwrap_or(sub);
            let (offset, hex_part) = if let Some((lhs, rhs)) = sub_no_flags.split_once(':') {
                (OffsetConstraint::parse(lhs), rhs)
            } else {
                (OffsetConstraint::Any, sub_no_flags)
            };
            let Some(pat) = HexPattern::parse(hex_part) else {
                return false;
            };
            subsigs.push((offset, pat));
        }
        if subsigs.is_empty() {
            return false;
        }
        self.ldb_sigs.push(LdbSignature {
            name: name.to_string(),
            target,
            expr,
            subsigs,
        });
        true
    }

    fn finalize(&mut self) {
        self.anchor_owners.clear();
        let mut anchors: Vec<&[u8]> = Vec::new();
        for (i, ndb) in self.ndb_sigs.iter().enumerate() {
            anchors.push(ndb.pattern.anchor.as_slice());
            self.anchor_owners.push(AnchorOwner::Ndb(i));
        }
        for (li, ldb) in self.ldb_sigs.iter().enumerate() {
            for (si, (_, pat)) in ldb.subsigs.iter().enumerate() {
                anchors.push(pat.anchor.as_slice());
                self.anchor_owners.push(AnchorOwner::Ldb {
                    ldb_idx: li,
                    subsig_idx: si,
                });
            }
        }
        if !anchors.is_empty() {
            // Use Standard match kind with overlapping iterator so shared anchors hit all owners.
            self.compiled_ac = AhoCorasickBuilder::new()
                .match_kind(MatchKind::Standard)
                .build(&anchors)
                .ok();
        } else {
            self.compiled_ac = None;
        }
    }

    /// Scan raw bytes against hash DBs (`.hdb` MD5, `.hsb` SHA-256), `.ndb` wildcards, and `.ldb` logical rules.
    #[allow(clippy::too_many_arguments)]
    pub fn scan_buffer(
        &self,
        data: &[u8],
        sha256_hex: &str,
        md5_hex: Option<&str>,
        magic: &str,
        container_path: Option<&str>,
        findings: &mut Vec<ThreatFinding>,
        seen: &mut HashSet<String>,
    ) {
        // Check false-positive allowlist first.
        if !sha256_hex.is_empty() && self.false_positives.contains(sha256_hex) {
            return;
        }
        let computed_md5 = if !self.md5_hashes.is_empty() || !self.false_positives.is_empty() {
            match md5_hex {
                Some(m) => Some(m.to_string()),
                None => Some(md5_hex_of(data)),
            }
        } else {
            None
        };
        if let Some(ref m) = computed_md5
            && self.false_positives.contains(m)
        {
            return;
        }

        // 1. Whole-file SHA-256 `.hsb` match.
        if !sha256_hex.is_empty()
            && let Some(sig_name) = self.sha256_hashes.get(sha256_hex)
            && seen.insert(format!("hsb:{sig_name}:{}", container_path.unwrap_or("")))
        {
            findings.push(ThreatFinding {
                rule: sig_name.clone(),
                category: ThreatCategory::ClamavHash,
                severity: ThreatSeverity::Critical,
                detail: format!("Matched ClamAV .hsb SHA-256 hash ({sha256_hex})"),
                offset: Some(0),
                container_path: container_path.map(ToOwned::to_owned),
            });
        }

        // 2. Whole-file MD5 `.hdb` match (enforcing declared file size when present).
        if let Some(ref m) = computed_md5
            && let Some((expected_size, sig_name)) = self.md5_hashes.get(m)
            && expected_size
                .map(|s| s == data.len() as u64)
                .unwrap_or(true)
            && seen.insert(format!("hdb:{sig_name}:{}", container_path.unwrap_or("")))
        {
            findings.push(ThreatFinding {
                rule: sig_name.clone(),
                category: ThreatCategory::ClamavHash,
                severity: ThreatSeverity::Critical,
                detail: format!("Matched ClamAV .hdb MD5 hash ({m}, {} bytes)", data.len()),
                offset: Some(0),
                container_path: container_path.map(ToOwned::to_owned),
            });
        }

        // 3. Unified SIMD Aho-Corasick prefilter for `.ndb` + `.ldb` signatures.
        let Some(ref ac) = self.compiled_ac else {
            return;
        };

        // Track per-LDB subsignature match counts lazily (only allocated for LDBs with >= 1 anchor hit).
        let mut ldb_counts: HashMap<usize, (Vec<usize>, Option<usize>)> = HashMap::new();

        for m in ac.find_overlapping_iter(data) {
            let owner = self.anchor_owners[m.pattern().as_usize()];
            match owner {
                AnchorOwner::Ndb(idx) => {
                    let sig = &self.ndb_sigs[idx];
                    if !sig.target.matches_magic(magic) {
                        continue;
                    }
                    let dedup_key = format!("ndb:{}:{}", sig.name, container_path.unwrap_or(""));
                    if seen.contains(&dedup_key) {
                        continue;
                    }
                    if let Some(start) = sig.pattern.matches_at_anchor(data, m.start())
                        && sig.offset.satisfied(start, data.len())
                    {
                        seen.insert(dedup_key);
                        findings.push(ThreatFinding {
                            rule: sig.name.clone(),
                            category: ThreatCategory::MalwareSignature,
                            severity: ThreatSeverity::Critical,
                            detail: format!("Matched ClamAV .ndb signature '{}'", sig.name),
                            offset: Some(start),
                            container_path: container_path.map(ToOwned::to_owned),
                        });
                    }
                }
                AnchorOwner::Ldb {
                    ldb_idx,
                    subsig_idx,
                } => {
                    let ldb = &self.ldb_sigs[ldb_idx];
                    if !ldb.target.matches_magic(magic) {
                        continue;
                    }
                    let (ref offset_rule, ref pat) = ldb.subsigs[subsig_idx];
                    if let Some(start) = pat.matches_at_anchor(data, m.start())
                        && offset_rule.satisfied(start, data.len())
                    {
                        let entry = ldb_counts
                            .entry(ldb_idx)
                            .or_insert_with(|| (vec![0usize; ldb.subsigs.len()], None));
                        entry.0[subsig_idx] += 1;
                        if entry.1.is_none() {
                            entry.1 = Some(start);
                        }
                    }
                }
            }
        }

        // 4. Evaluate logical boolean expressions for all triggered `.ldb` rules.
        for (ldb_idx, (counts, first_offset)) in ldb_counts {
            let ldb = &self.ldb_sigs[ldb_idx];
            if ldb.expr.eval(&counts)
                && seen.insert(format!("ldb:{}:{}", ldb.name, container_path.unwrap_or("")))
            {
                findings.push(ThreatFinding {
                    rule: ldb.name.clone(),
                    category: ThreatCategory::ClamavLogical,
                    severity: ThreatSeverity::Critical,
                    detail: format!(
                        "Matched ClamAV .ldb logical signature '{}' (subsig counts: {:?})",
                        ldb.name, counts
                    ),
                    offset: first_offset,
                    container_path: container_path.map(ToOwned::to_owned),
                });
            }
        }
    }

    /// Match parsed PE sections `(section_name, size, md5_hex)` against ClamAV `.mdb` rules.
    pub fn check_pe_sections(
        &self,
        sections: &[(String, u64, String)],
        container_path: Option<&str>,
        findings: &mut Vec<ThreatFinding>,
        seen: &mut HashSet<String>,
    ) {
        if self.pe_section_md5.is_empty() {
            return;
        }
        for (sec_name, size, md5_hex) in sections {
            if self.false_positives.contains(md5_hex) {
                continue;
            }
            if let Some((expected_size, sig_name)) = self.pe_section_md5.get(md5_hex)
                && expected_size.map(|s| s == *size).unwrap_or(true)
                && seen.insert(format!("mdb:{sig_name}:{}", container_path.unwrap_or("")))
            {
                findings.push(ThreatFinding {
                    rule: sig_name.clone(),
                    category: ThreatCategory::ClamavHash,
                    severity: ThreatSeverity::Critical,
                    detail: format!(
                        "Matched ClamAV .mdb PE section '{}' hash ({md5_hex}, {size} bytes)",
                        sec_name
                    ),
                    offset: None,
                    container_path: container_path.map(ToOwned::to_owned),
                });
            }
        }
    }
}

pub fn md5_hex_of(data: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    let digest = hasher.finalize();
    crate::scanner::hex_encode(&digest)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_exact_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

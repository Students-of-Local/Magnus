//! Search past the first screen without letting one long page dominate the corpus.
use super::{
    inline_links, short_query_terms, split_evidence_passages, tokenize_terms, visible_prose,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

pub(super) const PAGE_CHARS: usize = 1 << 20;
const KEEP: usize = 60;

// Preserve whole BM25 tokens. Also allow boundaries within scripts that
// use substring matching. Keep signs and decimal points inside numbers.
pub(super) fn gap(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            ',' | ';' | ':' | '/' | '|' | '(' | ')' | '[' | ']' | '，' | '。' | '、'
        )
        || (!c.is_ascii() && super::unspaced(c.encode_utf8(&mut [0; 4])))
}

pub(super) fn bounded(text: &str, cap: usize, gap: fn(char) -> bool) -> (&str, bool) {
    if text.len() > cap
        && let Some((end, next)) = text.char_indices().nth(cap)
    {
        // The sentinel distinguishes a complete final token from a cut
        // through a longer word. Do not score a truncated prefix as a word.
        let head = &text[..end];
        let complete = if !gap(next) && !head.ends_with(gap) {
            &head[..head.rfind(gap).unwrap_or(0)]
        } else {
            head
        };
        (complete, true)
    } else {
        (text, false)
    }
}

// A sentence can span an entire OCR page. Keep enough overlap for a measurement
// or a phrase crossing a boundary. Strip link targets before cutting through one.
pub(super) fn windows(text: &str, width: usize, gap: fn(char) -> bool, mut emit: impl FnMut(&str)) {
    if text.len() <= width || text.chars().nth(width).is_none() {
        emit(text);
        return;
    }
    let plain = inline_links(text, 0);
    let mut rest = plain.trim();
    let mut prefix = "";
    while let Some((end, _)) = rest.char_indices().nth(width - 2) {
        let head = &rest[..end];
        let overlap = head.char_indices().rev().nth(127).unwrap().0;
        // Do not turn a token suffix into a whole word, or end with a
        // measurement just before its unit. Ellipses suppress comparisons.
        // Dotted identifiers have word boundaries, decimal measurements do not.
        let boundary = |i: usize, c: char| {
            gap(c) && (c != '.' || !rest[i + 1..].starts_with(char::is_numeric))
        };
        let mut cuts = head
            .char_indices()
            .rev()
            .filter_map(|(i, c)| (i > 0 && boundary(i, c)).then_some(i));
        let cut = cuts
            .clone()
            .find(|&i| !head[..i].ends_with(char::is_numeric))
            .or_else(|| cuts.next());
        let start = if let Some(cut) = cut {
            emit(&format!("{prefix}{}…", head[..cut].trim_end()));
            head[..cut]
                .char_indices()
                .rev()
                .find_map(|(i, c)| {
                    (i <= overlap && i >= overlap / 2 && boundary(i, c)).then_some(i)
                })
                .unwrap_or(cut)
        } else {
            // An opaque token too large for a citation cannot safely be split.
            let Some(next) = rest[end..]
                .char_indices()
                .find_map(|(i, c)| boundary(end + i, c).then_some(i))
            else {
                return;
            };
            end + next
        };
        rest = rest[start..].trim_start();
        prefix = "…";
    }
    if !rest.is_empty() {
        emit(&format!("{prefix}{rest}"));
    }
}

pub(super) fn select(query: &str, markdown: &str) -> Vec<String> {
    let terms = tokenize_terms(query);
    let short = terms.is_empty();
    let wanted: HashSet<_> = if short {
        short_query_terms(query)
    } else {
        terms
    }
    .into_iter()
    .collect();
    let unspaced: Vec<_> = wanted.iter().filter(|q| super::unspaced(q)).collect();
    let mut best = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut position = 0;
    let mut readings_only = true;
    for block in markdown.split("\n\n") {
        for passage in split_evidence_passages(block) {
            // The splitter admits sub-45-byte readings only as a page fallback.
            if passage.len() < 45 {
                if !readings_only {
                    continue;
                }
            } else if readings_only {
                best.clear();
                seen.clear();
                readings_only = false;
            }
            windows(&passage, 700, gap, |piece| {
                let visible = visible_prose(piece);
                if visible.is_empty() || seen.contains(&visible) {
                    return;
                }
                let tokens = if short {
                    short_query_terms(&visible)
                } else {
                    tokenize_terms(&visible)
                };
                let mut hits: HashSet<&str> = tokens
                    .iter()
                    .filter_map(|t| wanted.get(t).map(String::as_str))
                    .collect();
                for term in &unspaced {
                    if visible.contains(term.as_str()) {
                        hits.insert(term.as_str());
                    }
                }
                let key = (Reverse(hits.len()), position);
                position += 1;
                if best.len() == KEEP {
                    if best.last_key_value().unwrap().0 < &key {
                        return;
                    }
                    let (_, (removed, _)) = best.pop_last().unwrap();
                    seen.remove(&removed);
                }
                seen.insert(visible.clone());
                best.insert(key, (visible, piece.to_owned()));
            });
        }
    }
    let mut ordered = best.into_iter().collect::<Vec<_>>();
    ordered.sort_unstable_by_key(|((_, index), _)| *index);
    ordered.into_iter().map(|(_, (_, s))| s).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_evidence_survives_duplicates_and_single_term_distractors() {
        let mut text = String::new();
        for i in 0..250 {
            let row = format!("The actuator has a brass sleeve. See the drawing on sheet {i}.\n\n");
            text.push_str(&row);
            text.push_str(&row);
        }
        text.push_str("The actuator shaft clearance should measure 42 microns on this assembly.");
        let keep = select("actuator shaft clearance", &text);
        assert_eq!(keep.len(), KEEP);
        assert_eq!(keep.iter().collect::<HashSet<_>>().len(), KEEP);
        assert!(keep[0].contains("sheet 0."));
        assert!(keep[58].contains("sheet 58."));
        assert!(keep[59].contains("42 microns"));
    }

    #[test]
    fn clipped_tokens_do_not_create_matches() {
        let input = format!(
            "{}silver {}{}",
            "x".repeat(572),
            "y".repeat(115),
            "silverfish".repeat(30)
        );
        let pieces = select("silver", &input);
        assert!(
            pieces
                .iter()
                .all(|s| !tokenize_terms(s).contains(&"silver".into()))
        );
    }

    #[test]
    fn clipping_marks_incomplete_claims_and_keeps_the_unit() {
        let input = format!(
            "silver fir actuator clearance {}42 microns with the locking pin fully seated",
            "x ".repeat(333)
        );
        let pieces = select("silver fir actuator clearance", &input);
        assert!(pieces[0].ends_with('…'));
        assert!(
            pieces
                .iter()
                .all(|s| !s.contains("42") || s.contains("42 microns"))
        );
        assert!(pieces.iter().any(|s| s.contains("42 microns")));
    }

    #[test]
    fn oversized_unicode_paragraph_keeps_late_text_and_ignores_link_destinations() {
        let text = format!(
            "{}海面気圧は1013 hPaです [reading](https://example.org/{}/silvertip)",
            "海岸".repeat(21000),
            "w".repeat(810)
        );
        let passages = select("気圧", &text);
        assert!(passages.iter().any(|p| p.contains("気圧は1013")));
        assert!(
            passages
                .iter()
                .all(|p| p.chars().count() <= 700 && !p.contains("silvertip"))
        );
    }

    #[test]
    fn keep_trimmed_sentence_tails() {
        for n in [44, 45] {
            let tail = format!(
                "Silver fir clearance is 42 microns measured.{}",
                "!".repeat(n - 44)
            );
            assert_eq!(tail.trim().len(), n);
            let input = format!("{}. {tail}", "x".repeat(560));
            let pieces = select("silver fir clearance", &input);
            assert!(pieces.iter().any(|p| p.contains("42 microns")));
        }
    }

    #[test]
    fn windows_keep_numbered_parts() {
        let numbered = format!(
            "sensor42 {}clearance is 42 microns",
            "sensor84 ".repeat(100)
        );
        assert!(
            select("sensor42", &numbered)
                .iter()
                .any(|s| s.contains("sensor42"))
        );
    }

    #[test]
    fn punctuation_can_separate_complete_words() {
        let line = format!("{}silver,fir,clearance,42,microns", "brass,".repeat(150));
        assert!(
            select("silver fir clearance", &line)
                .iter()
                .any(|s| s.contains("silver,fir,clearance,42,microns"))
        );
    }
}

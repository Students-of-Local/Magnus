use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::{Position, Url};

use crate::types::SearchHit;

/// Parsed search operators extracted from a user query plus explicit CLI/API filters.
/// Supports SearXNG/Google-style `site:domain.com/path/`, `-site:domain.com`, `filetype:pdf`, `ext:epub`, `intitle:word`, `intitle:"exact phrase"`.
#[derive(Debug, Clone, Default)]
pub struct ParsedQuery {
    /// Query stripped of operator directives for APIs that do not parse Google syntax (OpenAlex, Wikipedia, HN, etc.).
    pub clean_query: String,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub filetype: Option<String>,
    pub intitle_terms: Vec<String>,
}

impl ParsedQuery {
    pub fn parse(
        raw: &str,
        extra_include: &[String],
        extra_exclude: &[String],
        extra_filetype: Option<&str>,
    ) -> Self {
        let mut clean_parts = Vec::new();
        let mut include_domains: Vec<String> =
            extra_include.iter().map(|d| normalize_site(d)).collect();
        let mut exclude_domains: Vec<String> =
            extra_exclude.iter().map(|d| normalize_site(d)).collect();
        let mut filetype = extra_filetype
            .map(|f| f.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|f| !f.is_empty());
        let mut titles = Vec::new();
        let mut words = raw.split_whitespace();

        while let Some(token) = words.next() {
            let lower = token.to_ascii_lowercase();
            if lower.starts_with("site:") || lower.starts_with("-site:") {
                let (name, value) = token.split_once(':').unwrap();
                let sites = if name.starts_with('-') {
                    &mut exclude_domains
                } else {
                    &mut include_domains
                };
                let site = normalize_site(value);
                if !sites.contains(&site) {
                    sites.push(site);
                }
            } else if let Some(ft) = lower
                .strip_prefix("filetype:")
                .or_else(|| lower.strip_prefix("ext:"))
            {
                let f = ft.trim_matches(['.', '"', '\'']).to_string();
                if !f.is_empty() {
                    filetype = Some(f);
                }
            } else if lower.starts_with("intitle:") {
                let value = title_value(&token["intitle:".len()..], &mut words);
                if !value.is_empty() {
                    titles.push(value);
                }
            } else {
                clean_parts.push(token);
            }
        }

        // Preserve the existing query for mixed single-word filters. Supply whole
        // phrases to structured APIs instead of leaking everything after word one.
        let mut clean_query = clean_parts.join(" ");
        for title in &titles {
            if clean_parts.is_empty() || title.contains(' ') {
                if !clean_query.is_empty() {
                    clean_query.push(' ');
                }
                clean_query.push_str(title);
            }
        }
        if clean_query.is_empty() {
            clean_query = raw.trim().to_string();
        }
        let intitle_terms = titles.into_iter().map(|t| t.to_lowercase()).collect();

        Self {
            clean_query,
            include_domains,
            exclude_domains,
            filetype,
            intitle_terms,
        }
    }

    pub fn has_filters(&self) -> bool {
        !self.include_domains.is_empty()
            || !self.exclude_domains.is_empty()
            || self.filetype.is_some()
            || !self.intitle_terms.is_empty()
    }

    pub(super) fn valid_sites(&self) -> bool {
        !self
            .include_domains
            .iter()
            .chain(&self.exclude_domains)
            .any(String::is_empty)
    }

    pub(super) fn filter_cache_key(&self) -> String {
        // A comma can itself be part of a path. Keep list boundaries unambiguous.
        serde_json::to_string(&(&self.include_domains, &self.exclude_domains, &self.filetype))
            .unwrap()
    }

    /// Enforce the same filters for fallback selection, ranking and direct sources.
    pub fn matches_hit(&self, hit: &SearchHit) -> bool {
        if self.filetype.is_some()
            || !self.include_domains.is_empty()
            || !self.exclude_domains.is_empty()
        {
            let Some(url) = web_url(&hit.url) else {
                return false;
            };
            if !self.valid_sites() {
                return false;
            }
            let path = path_key(url.path());
            let matches = |site: &String| site_matches(&url, &path, site);
            if (!self.include_domains.is_empty() && !self.include_domains.iter().any(matches))
                || self.exclude_domains.iter().any(matches)
                || self
                    .filetype
                    .as_deref()
                    .is_some_and(|ext| !matches_format(hit, &url, &path, ext))
            {
                return false;
            }
        }

        if !self.intitle_terms.is_empty() {
            let mut title_lower = hit.title.to_lowercase();
            if self.intitle_terms.iter().any(|t| t.contains(' ')) {
                // Match the whitespace folding performed by split_whitespace in parse.
                title_lower = title_lower.split_whitespace().collect::<Vec<_>>().join(" ");
            }
            if !self
                .intitle_terms
                .iter()
                .all(|t| title_lower.contains(t.as_str()))
            {
                return false;
            }
        }

        true
    }
}

fn web_url(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https") && u.username().is_empty() && u.password().is_none()
    })
}

fn file_path(url: &Url, path: &str, ext: &str) -> bool {
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let name = path.rsplit('/').next().unwrap_or_default();
    if matches!(host, "archive.org" | "www.archive.org")
        && (path.starts_with("/details/") || path.strip_prefix("/download/") == Some(name))
    {
        return false;
    }
    // Some publishers serve files without a conventional extension.
    match (ext, host) {
        ("pdf", "arxiv.org")
            if path.strip_prefix("/pdf/").is_some_and(|id| {
                super::archives::papers::lookup(id).is_some_and(|(found, _)| found == id)
            }) =>
        {
            return true;
        }
        ("pdf", "europepmc.org") if path == "/backend/ptpmcrender.fcgi" => {
            return url
                .query_pairs()
                .any(|(k, v)| k == "blobtype" && v == "pdf");
        }
        ("epub", "www.gutenberg.org" | "gutenberg.org")
            if path.starts_with("/ebooks/")
                && [".epub3.images", ".epub.images", ".epub.noimages"]
                    .iter()
                    .any(|s| name.ends_with(s)) =>
        {
            return true;
        }
        _ => {}
    }
    // A compound suffix such as tar.gz can begin at any noninitial dot.
    name.match_indices('.')
        .any(|(i, _)| i > 0 && name[i + 1..].eq_ignore_ascii_case(ext))
}

fn matches_format(hit: &SearchHit, url: &Url, path: &str, ext: &str) -> bool {
    let field = |key: &str| hit.meta.get(key).and_then(|v| v.as_str());
    let attachment =
        |raw: &str| web_url(raw).is_some_and(|url| file_path(&url, &path_key(url.path()), ext));
    let replay = url.host_str() == Some("web.archive.org") && path.starts_with("/web/");
    let direct = if replay {
        // Site filters use the replay URL. Ordinary web hits lack CDX metadata.
        // Read the embedded URL before decoding escapes or testing its filename.
        field("original_url")
            .or_else(|| {
                let (stamp, original) = url[Position::BeforePath..]
                    .strip_prefix("/web/")?
                    .split_once('/')?;
                let digits = stamp.trim_end_matches(|c: char| c.is_ascii_lowercase() || c == '_');
                ((1..=14).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()))
                    .then_some(original)
            })
            .is_some_and(attachment)
    } else {
        file_path(url, path, ext)
    };
    // Only explicit rendition fields count. Generic links can lead to landing pages.
    let link = match ext {
        "pdf" => field("pdf_url"),
        "epub" => field("epub_url"),
        "txt" => field("text_url"),
        "html" => field("html_url"),
        "zip" => field("mp3_zip_url"),
        _ => None,
    };
    let strings = |key: &str| {
        hit.meta
            .get(key)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
    };
    if direct
        || link.is_some_and(attachment)
        || field("asset_url").is_some_and(attachment)
        || strings("media_urls").any(attachment)
        || strings("file_formats").any(|s| s == ext)
        // A CDX title embeds the source URL, including its untrusted query.
        || (!replay && hit.title.to_ascii_lowercase().contains(&format!("[{ext}]")))
        || (ext == "pdf"
            && path
                .strip_prefix("/pdf/")
                .is_some_and(|id| super::archives::papers::exact(hit, id)))
    {
        return true;
    }
    let Some(mime) = field("mime") else {
        return false;
    };
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        (ext, mime.as_str()),
        ("pdf", "application/pdf")
            | ("epub", "application/epub+zip")
            | ("jpg" | "jpeg", "image/jpeg")
            | ("png", "image/png")
            | ("svg", "image/svg+xml")
            | ("mp3", "audio/mpeg")
            | ("m4a", "audio/mp4")
            | ("vtt", "text/vtt")
            | ("srt", "application/x-subrip")
            | ("mp4", "video/mp4")
            | ("webm", "video/webm")
            | ("ogg", "audio/ogg")
            | ("flac", "audio/flac")
            | ("wav", "audio/wav")
            | ("txt", "text/plain")
            | ("csv", "text/csv")
            | ("html", "text/html")
    )
}

/// Commit lookahead only at a closing quote, so a malformed phrase cannot
/// consume later site exclusions or other filters.
fn title_value(term: &str, words: &mut std::str::SplitWhitespace<'_>) -> String {
    let Some(quote @ ('"' | '\'')) = term.chars().next() else {
        return term.trim_matches(['"', '\'']).to_owned();
    };
    let first = &term[1..];
    if let Some(single) = first.strip_suffix(quote) {
        return single.to_owned();
    }
    let mut phrase = first.to_owned();
    let mut rest = words.clone();
    for word in rest.by_ref() {
        // A new quoted value marks a malformed phrase. A closing quote
        // after punctuation or literal operator text still belongs to us.
        let opens_quote = |s: &str| s.len() > 1 && s.starts_with(quote);
        if opens_quote(word)
            || word.split_once(':').is_some_and(|(name, value)| {
                opens_quote(value)
                    && matches!(
                        name.to_ascii_lowercase().as_str(),
                        "site" | "-site" | "filetype" | "ext" | "intitle"
                    )
            })
        {
            break;
        }
        if !phrase.is_empty() {
            phrase.push(' ');
        }
        if let Some(last) = word.strip_suffix(quote) {
            phrase.push_str(last);
            *words = rest;
            return phrase.trim_end().to_owned();
        }
        phrase.push_str(word);
    }
    first.to_owned()
}

/// Keep malformed scopes as empty entries for validation. Dropping one could
/// silently turn a scoped search into an unrestricted one.
fn normalize_site(raw: &str) -> String {
    let raw = raw.trim();
    let raw = match raw.chars().next() {
        Some(quote @ ('"' | '\'')) => raw[1..].strip_suffix(quote).unwrap_or_default(),
        _ => raw,
    };
    let explicit = raw.split_once("://").filter(|(s, _)| !s.contains('/'));
    let rest = explicit.map_or(raw, |(_, rest)| rest);
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty()
        || authority.contains(['@', '*', '\''])
        || raw.contains(['?', '#', '\\', '"'])
        || raw.ends_with('\'')
        || raw.split('%').skip(1).any(|part| escape(part).is_none())
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || path_key(path).split('/').any(|part| part == "..")
    {
        return String::new();
    }
    let url = if explicit.is_some() {
        Url::parse(raw)
    } else {
        Url::parse(&format!("https://{raw}"))
    };
    let Ok(url) = url else { return String::new() };
    if !matches!(url.scheme(), "http" | "https") {
        return String::new();
    }
    let Some(host) = url.host_str() else {
        return String::new();
    };
    if explicit.is_some() {
        return format!("{}{}", &url[..Position::BeforePath], path_key(url.path()));
    }
    // Bare sites cover subdomains across both schemes. Ports require an origin.
    if authority.contains(':') && !authority.ends_with(']') {
        return String::new();
    }
    let mut site = host
        .trim_start_matches("www.")
        .trim_end_matches('.')
        .to_owned();
    if !site.is_empty() && rest.contains('/') {
        site.push_str(&path_key(url.path()));
    }
    site
}

fn escape(part: &str) -> Option<u8> {
    let hex = part.get(..2)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u8::from_str_radix(hex, 16).ok()
}

// Fold hex case and unreserved escapes only. Encoded separators must not
// introduce a new directory boundary. URL parsing handles Unicode and dot segments.
fn path_key(path: &str) -> Cow<'_, str> {
    if !path.contains('%') {
        return Cow::Borrowed(path);
    }
    let mut parts = path.split('%');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let Some(byte) = escape(part) else {
            out.push('%');
            out.push_str(part);
            continue;
        };
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push_str(&part[..2].to_ascii_uppercase());
        }
        out.push_str(&part[2..]);
    }
    Cow::Owned(out)
}

fn site_matches(url: &Url, path: &str, site: &str) -> bool {
    if site.starts_with("https://") || site.starts_with("http://") {
        return site
            .strip_prefix(&url[..Position::BeforePath])
            .is_some_and(|prefix| prefix.starts_with('/') && path.starts_with(prefix));
    }
    let (domain, prefix) = site.split_once('/').unwrap_or((site, ""));
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    (host == domain || host.strip_suffix(domain).is_some_and(|s| s.ends_with('.')))
        && path
            .strip_prefix('/')
            .is_some_and(|p| p.starts_with(prefix))
}

/// Adaptive per-engine circuit breaker (inspired by SearXNG engine suspension, zero external infra).
/// If an upstream source fails 3 consecutive times, temporarily suspends it for 60 seconds so
/// throttled/down engines never add tail latency to fan-out searches.
#[derive(Debug, Clone)]
struct CircuitEntry {
    consecutive_failures: u32,
    suspended_until: Option<Instant>,
}

fn circuit_table() -> &'static Mutex<HashMap<String, CircuitEntry>> {
    static TABLE: OnceLock<Mutex<HashMap<String, CircuitEntry>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_engine_suspended(engine: &str) -> bool {
    if let Ok(mut guard) = circuit_table().lock()
        && let Some(entry) = guard.get_mut(engine)
        && let Some(until) = entry.suspended_until
    {
        if Instant::now() < until {
            return true;
        }
        // Cooldown expired: allow a half-open probe.
        entry.suspended_until = None;
        entry.consecutive_failures = 1;
    }
    false
}

pub fn record_engine_outcome(engine: &str, ok: bool) {
    if let Ok(mut guard) = circuit_table().lock() {
        let entry = guard
            .entry(engine.to_string())
            .or_insert_with(|| CircuitEntry {
                consecutive_failures: 0,
                suspended_until: None,
            });
        if ok {
            entry.consecutive_failures = 0;
            entry.suspended_until = None;
        } else {
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            if entry.consecutive_failures >= 3 {
                entry.suspended_until = Some(Instant::now() + Duration::from_secs(60));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_hit(url: &str, title: &str) -> SearchHit {
        SearchHit {
            title: title.to_string(),
            url: url.to_string(),
            snippet: String::new(),
            source: "test".to_string(),
            category: "web".to_string(),
            published_at: None,
            author: None,
            score: 1.0,
            decisions: BTreeMap::new(),
            meta: BTreeMap::new(),
        }
    }

    #[test]
    fn file_formats_reject_decoys_and_accept_direct_or_catalog_evidence() {
        let pdf = ParsedQuery::parse("map filetype:pdf", &[], &[], None);
        for url in [
            "https://host.pdf.example/doc",
            "https://example.org/article?ref=a.pdf",
            "https://example.org/page#a.pdf",
            "https://example.org/guide.pdf.html",
            "https://example.org/guide.pdf/intro",
            "https://example.org/pdf/help",
            "https://arxiv.org/pdf/help",
            "https://user@example.org/guide.pdf",
            "https://archive.org/details/title.pdf",
            "https://archive.org/download/title.pdf",
            "https://example.org/file.pdfx",
            "https://host.test/.pdf",
        ] {
            assert!(!pdf.matches_hit(&sample_hit(url, "Map")), "{url}");
        }
        for url in [
            "https://archive.org/download/item/map.pdf",
            "https://arxiv.org/pdf/1706.03762v1",
            "https://example.org/a%2EPd%46?view=1#page=8",
        ] {
            assert!(pdf.matches_hit(&sample_hit(url, "Map")), "{url}");
        }
        let mut h = sample_hit("https://example.org/a", "Map");
        h.meta.insert(
            "epub_url".into(),
            "https://www.gutenberg.org/ebooks/11.epub3.images".into(),
        );
        assert!(ParsedQuery::parse("map ext:epub", &[], &[], None).matches_hit(&h));
        h.meta.insert(
            "license_url".into(),
            "https://example.org/license.pdf".into(),
        );
        h.meta.insert("author".into(), "A.PDF".into());
        h.meta.insert("mime".into(), "application/pdfx".into());
        assert!(!pdf.matches_hit(&h));
        h.meta
            .insert("mime".into(), "Application/PDF; version=1.7".into());
        assert!(pdf.matches_hit(&h));
        h.meta.clear();
        h.meta.insert(
            "pdf_url".into(),
            "https://europepmc.org/backend/ptpmcrender.fcgi?accid=PMC1&blobtype=pdf".into(),
        );
        assert!(pdf.matches_hit(&h));
        h.meta.clear();
        h.meta.insert(
            "asset_url".into(),
            "https://cdn.example.org/audio.MP3?x=2".into(),
        );
        assert!(ParsedQuery::parse("map", &[], &[], Some(".MP3")).matches_hit(&h));
        assert!(pdf.matches_hit(&sample_hit("https://example.org/doc", "[PDF] Map")));
        assert!(
            ParsedQuery::parse("map ext:tar.gz", &[], &[], None)
                .matches_hit(&sample_hit("https://example.org/map.tar.gz", "Map"))
        );
    }

    #[test]
    fn file_formats_check_replays_without_provider_metadata() {
        let pdf = ParsedQuery::parse("map site:web.archive.org filetype:pdf", &[], &[], None);
        for (original, expected) in [
            ("https://example.org/map.pdf", true),
            ("https://archive.org/details/map.pdf", false),
            ("https://archive.org/download/map/map.pdf?part=1", true),
            ("https://example.org/guide.pdf.html", false),
            ("https://user@example.org/map.pdf", false),
            ("file:///tmp/map.pdf", false),
        ] {
            let replay = format!("https://web.archive.org/web/20261201000000/{original}");
            assert_eq!(
                pdf.matches_hit(&sample_hit(&replay, "Map")),
                expected,
                "{original}"
            );
        }
        let orig = "https://example.org/article?ref=[PDF]";
        let mut h = sample_hit(
            &format!("https://web.archive.org/web/20261201000000/{orig}"),
            &format!("Wayback snapshot (20261201000000): {orig}"),
        );
        h.source = "wayback".into();
        h.meta.insert("original_url".into(), orig.into());
        h.meta.insert("mime".into(), "text/html".into());
        assert!(!pdf.matches_hit(&h));
    }

    #[test]
    fn file_formats_check_rendition_links_and_replay_originals() {
        let accepts = |h: &SearchHit, q| ParsedQuery::parse(q, &[], &[], None).matches_hit(h);
        let mut h = sample_hit("https://example.org/item", "Map");
        for (url, ok) in [
            ("https://example.org/map.pdf.html", false),
            ("https://example.org/info?q=map.pdf", false),
            ("https://example.org/maps.PDF", true),
        ] {
            h.meta.insert("pdf_url".into(), url.into());
            assert_eq!(accepts(&h, "ext:pdf"), ok, "{url}");
        }
        h.meta.clear();
        for (mime, query, ok) in [
            ("text/vtt; charset=utf-8", "ext:vtt", true),
            ("text/vtt2", "ext:vtt", false),
            ("audio/mp4", "ext:m4a", true),
            ("audio/mp4x", "ext:m4a", false),
        ] {
            h.meta.insert("mime".into(), mime.into());
            assert_eq!(accepts(&h, query), ok);
        }
        for (path, ok) in [
            ("details/manual.pdf", false),
            ("download/book/manual.pdf", true),
        ] {
            let orig = format!("https://archive.org/{path}");
            h.url = format!("https://web.archive.org/web/20261201000000/{orig}");
            h.meta.insert("original_url".into(), orig.into());
            assert_eq!(accepts(&h, "site:web.archive.org ext:pdf"), ok);
            assert!(!accepts(&h, "site:archive.org/details/ ext:pdf"));
        }
    }

    #[test]
    fn file_formats_preserve_media_and_reject_misleading_catalog_labels() {
        let response = serde_json::json!({"response":{"docs":[
            {"identifier":"news", "format":["VBR MP3","Unknown","mp3",null,"JPEG Thumb","SubRip","MPEG4"]},
            {"identifier":"music","format":"MPEG-4 Audio"},
            {"identifier":"paper.pdf","format":["ACS Encrypted PDF","LCP Encrypted PDF", "EPUB",{"name":"Text PDF"}]}
        ]}});
        let hits = super::super::assets::parse_archive_media_json(&response, "movies", 3);
        let accepts = |i: usize, q| ParsedQuery::parse(q, &[], &[], None).matches_hit(&hits[i]);
        assert!(
            accepts(0, "news ext:mp3") && accepts(0, "news ext:srt") && accepts(0, "news ext:mp4")
        );
        assert_eq!(hits[0].meta["file_formats"].as_array().unwrap().len(), 3);
        assert!(accepts(1, "music filetype:m4a"));
        assert!(!accepts(0, "news filetype:jpg"));
        assert!(accepts(2, "book site:archive.org/details/ ext:epub"));
        assert!(!accepts(2, "book site:archive.org/download/ ext:epub"));
        assert!(!accepts(2, "book ext:pdf"));
        assert_eq!(hits[2].meta["file_formats"], serde_json::json!(["epub"]));
    }

    #[test]
    fn site_paths_keep_cache_lists_distinct() {
        let parsed = |sites: &[&str]| {
            ParsedQuery::parse(
                "map",
                &sites.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                &[],
                None,
            )
        };
        let first = parsed(&["example.org/Atlas/"]);
        for other in [
            parsed(&["example.org/atlas/"]),
            parsed(&["example.org/"]),
            ParsedQuery::parse("map -site:example.org/Atlas/", &[], &[], None),
        ] {
            assert_ne!(first.filter_cache_key(), other.filter_cache_key());
        }
        assert_ne!(
            parsed(&["example.org/a,b.test"]).filter_cache_key(),
            parsed(&["example.org/a", "b.test"]).filter_cache_key()
        );
    }

    #[test]
    fn site_paths_preserve_encoded_boundaries() {
        let p = ParsedQuery::parse("map site:example.org/a%2Fb/", &[], &[], None);
        for (url, expected) in [
            ("https://example.org/a%2fb/1", true),
            ("https://example.org/a/b/1", false),
            ("https://example.org/a%252Fb/1", false),
            ("https://example.org/other#a%2Fb/1", false),
            ("https://example.org@other.test/a%2fb/1", false),
        ] {
            assert_eq!(p.matches_hit(&sample_hit(url, "Map")), expected, "{url}");
        }
    }

    #[test]
    fn site_paths_restrict_sections_and_preserve_other_filters() {
        let parsed = ParsedQuery::parse(
            r#"brakes SITE:"Example.org/Manual/" -site:example.org/Manual/Drafts/ intitle:guide filetype:pdf"#,
            &[],
            &[],
            None,
        );
        assert_eq!(parsed.clean_query, "brakes");
        for (url, expected) in [
            (
                "https://docs.example.org/Manual/Guide.pdf?revision=1#page=4",
                true,
            ),
            ("https://example.org/Manual/Drafts/Guide.pdf", false),
            ("https://example.org/Manual/%44rafts/Guide.pdf", false),
            ("https://example.org/Manual/Draftsman/Guide.pdf", true),
            ("https://example.org/Manuals/Guide.pdf", false),
            ("https://example.org/manual/Guide.pdf", false),
            ("https://example.org/News/?next=/Manual/Guide.pdf", false),
            ("https://example.org/Manual%2fGuide.pdf", false),
            ("https://example.org/Manual/%2e%2e/Guide.pdf", false),
            ("https://otherexample.org/Manual/Guide.pdf", false),
            ("https://example.org.evil.test/Manual/Guide.pdf", false),
            ("https://example.org/Manual/Guide.txt", false),
        ] {
            assert_eq!(
                parsed.matches_hit(&sample_hit(url, "Guide")),
                expected,
                "{url}"
            );
        }
        let scoped = ParsedQuery::parse("site:example.org/Manual", &[], &[], None);
        assert!(scoped.matches_hit(&sample_hit("https://example.org/Manuals/v1", "Title")));
    }

    #[test]
    fn site_paths_distinguish_origins_and_match_international_urls() {
        let parsed = ParsedQuery::parse(
            "atlas site:HTTPS://BÜCHER.example:443/cartes/Été/",
            &["museum.test/Books/".into()],
            &["museum.test/Books/Old/".into()],
            None,
        );
        for (url, expected) in [
            ("https://xn--bcher-kva.example/cartes/%c3%89t%c3%a9/1", true),
            ("http://bücher.example/cartes/Été/1", false),
            ("https://bücher.example:444/cartes/Été/1", false),
            ("https://other.bücher.example/cartes/Été/1", false),
            ("https://museum.test/Books/Atlas", true),
            ("https://museum.test/Books/Old/Atlas", false),
            ("https://museum.test/Other/Atlas", false),
        ] {
            assert_eq!(
                parsed.matches_hit(&sample_hit(url, "Atlas")),
                expected,
                "{url}"
            );
        }
    }

    #[test]
    fn parses_operators_and_enforces_domain_filetype_intitle_filters() {
        let pq = ParsedQuery::parse(
            "transformer attention site:arxiv.org -site:medium.com filetype:pdf intitle:attention",
            &[],
            &[],
            None,
        );
        assert_eq!(pq.clean_query, "transformer attention");
        assert_eq!(pq.include_domains, vec!["arxiv.org"]);
        assert_eq!(pq.exclude_domains, vec!["medium.com"]);
        assert_eq!(pq.filetype.as_deref(), Some("pdf"));
        assert_eq!(pq.intitle_terms, vec!["attention"]);

        assert!(pq.matches_hit(&sample_hit(
            "https://arxiv.org/pdf/1706.03762.pdf",
            "Attention Is All You Need"
        )));
        assert!(!pq.matches_hit(&sample_hit(
            "https://medium.com/post.pdf",
            "Attention Is All You Need"
        )));
        assert!(!pq.matches_hit(&sample_hit(
            "https://arxiv.org/abs/1706.03762",
            "Attention Is All You Need"
        )));
    }

    #[test]
    fn quoted_titles_require_the_whole_phrase_and_preserve_neighboring_filters() {
        let pq = ParsedQuery::parse(
            r#"survey INTITLE:"Machine Learning" site:example.org intitle:'case study' filetype:pdf"#,
            &[],
            &[],
            None,
        );
        assert_eq!(pq.intitle_terms, ["machine learning", "case study"]);
        assert_eq!(pq.clean_query, "survey Machine Learning case study");
        for (title, expected) in [
            ("A Machine Learning case study", true),
            ("Case study of MACHINE LEARNING", true),
            ("Machine translation case study", false),
            ("Learning machine case study", false),
            ("Machine learning case law", false),
            ("Machine assisted learning case study", false),
        ] {
            assert_eq!(
                pq.matches_hit(&sample_hit("https://example.org/paper.pdf", title)),
                expected,
                "{title}"
            );
        }
        for wrong_url in [
            "https://example.org/paper.html",
            "https://other.org/paper.pdf",
        ] {
            assert!(!pq.matches_hit(&sample_hit(wrong_url, "Machine Learning case study")));
        }
    }

    #[test]
    fn title_only_queries_send_searchable_text_to_structured_sources() {
        for (input, expected) in [
            (r#"intitle:"New York" -site:example.org"#, "New York"),
            ("intitle:Rust site:example.org", "Rust"),
            ("intitle:Rust intitle:Guide", "Rust Guide"),
            ("hello intitle:Rust", "hello"),
            ("site:example.org", "site:example.org"),
            (
                r#"ordinary "quoted text" here"#,
                r#"ordinary "quoted text" here"#,
            ),
        ] {
            assert_eq!(
                ParsedQuery::parse(input, &[], &[], None).clean_query,
                expected
            );
        }
    }

    #[test]
    fn quoted_titles_support_apostrophes_and_unicode() {
        let q = ParsedQuery::parse(
            r#"intitle:'École  d’art' intitle:"Children's Books""#,
            &[],
            &[],
            None,
        );
        assert_eq!(q.clean_query, "École d’art Children's Books");
        assert!(q.matches_hit(&sample_hit(
            "https://example.org",
            "Children's books and ÉCOLE d’art"
        )));
        assert!(!q.matches_hit(&sample_hit(
            "https://example.org",
            "Children's music at École d’art"
        )));
    }

    #[test]
    fn quoted_titles_normalize_whitespace_on_both_sides() {
        let q = ParsedQuery::parse(r#"intitle:"New  York""#, &[], &[], None);
        for title in [
            "New  York",
            "New\tYork",
            "New\u{a0}York",
            "A New York guide",
        ] {
            assert!(q.matches_hit(&sample_hit("https://example.org", title)));
        }
        assert!(!q.matches_hit(&sample_hit("https://example.org", "New in York")));
    }

    #[test]
    fn quoted_titles_can_contain_literal_operator_text() {
        let q = ParsedQuery::parse(
            r#"intitle:"Using intitle:Rust effectively""#,
            &[],
            &[],
            None,
        );
        assert_eq!(q.clean_query, "Using intitle:Rust effectively");
        assert_eq!(q.intitle_terms, ["using intitle:rust effectively"]);
        assert!(!q.matches_hit(&sample_hit("https://example.org", "Using Rust")));
    }

    #[test]
    fn domain_filters_still_apply_alone_and_before_title_matching() {
        for (query, expected) in [
            ("intitle:paper", true),
            ("intitle:paper -site:example.org", false),
            ("intitle:paper site:example.org", true),
            ("site:other.org", false),
            ("-site:other.org", true),
        ] {
            let q = ParsedQuery::parse(query, &[], &[], None);
            assert_eq!(
                q.matches_hit(&sample_hit("https://Sub.Example.org/file", "Paper")),
                expected
            );
        }
    }

    #[test]
    fn punctuation_before_a_closing_quote_is_literal() {
        let q = ParsedQuery::parse(r#"intitle:"Chapter One:""#, &[], &[], None);
        assert_eq!(q.intitle_terms, ["chapter one:"]);
        assert_eq!(q.clean_query, "Chapter One:");
        assert!(!q.matches_hit(&sample_hit("https://example.org", "Chapter Two")));
    }

    #[test]
    fn unclosed_title_quotes_do_not_swallow_other_filters() {
        let q = ParsedQuery::parse(
            r#"intitle:"open words -site:example.org "exact phrase""#,
            &[],
            &[],
            None,
        );
        assert_eq!(q.intitle_terms, ["open"]);
        assert_eq!(q.clean_query, r#"words "exact phrase""#);
        assert_eq!(q.exclude_domains, ["example.org"]);
        let q = ParsedQuery::parse(r#"intitle:"open words -site:example.org"#, &[], &[], None);
        assert_eq!(q.intitle_terms, ["open"]);
        assert_eq!(q.clean_query, "words");
        assert_eq!(q.exclude_domains, ["example.org"]);
        let q = ParsedQuery::parse(r#"intitle:"open words -site:"example.org""#, &[], &[], None);
        assert_eq!(q.intitle_terms, ["open"]);
        assert_eq!(q.clean_query, "words");
        assert_eq!(q.exclude_domains, ["example.org"]);
    }

    #[test]
    fn circuit_breaker_suspends_after_three_failures_and_resets_on_success() {
        let eng = "unit_test_flaky_engine";
        assert!(!is_engine_suspended(eng));
        record_engine_outcome(eng, false);
        record_engine_outcome(eng, false);
        assert!(!is_engine_suspended(eng));
        record_engine_outcome(eng, false);
        assert!(is_engine_suspended(eng));
        record_engine_outcome(eng, true);
        assert!(!is_engine_suspended(eng));
    }
}

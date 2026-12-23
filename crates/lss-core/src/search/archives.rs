use reqwest::Client;
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

/// Search WikiLeaks directly (search.wikileaks.org), with automatic Internet Archive WikiLeaks mirror fallback.
pub async fn search_wikileaks(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let direct_url = format!(
        "https://search.wikileaks.org/?query={}&exact_phrase=&any_of=&exclude_words=&document_date_start=&document_date_end=&released_date_start=&released_date_end=&new_search=True&order_by=most_relevant",
        urlencoding_component(query)
    );

    if let Ok(resp) = client.get(&direct_url).send().await
        && resp.status().is_success()
        && let Ok(html) = resp.text().await
    {
        let parsed = parse_wikileaks_html(&html, limit);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    // Automatic fallback to Internet Archive's WikiLeaks collections & mirrored releases.
    let ia_query = format!("({query}) AND (wikileaks OR cablegate)");
    let mut fallback = search_internet_archive(client, &ia_query, limit).await?;
    for hit in &mut fallback {
        hit.source = "wikileaks_archive".to_string();
        hit.category = "leaks_archive".to_string();
    }
    Ok(fallback)
}

pub fn parse_wikileaks_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let result_sel = Selector::parse("div.result, li.result").unwrap();
    let link_sel = Selector::parse("h4 a[href], h3 a[href], a[href]").unwrap();
    let excerpt_sel = Selector::parse("div.excerpt, p.excerpt, p").unwrap();

    let mut hits = Vec::new();
    for card in doc.select(&result_sel) {
        if hits.len() >= limit {
            break;
        }
        let Some(a) = card.select(&link_sel).next() else {
            continue;
        };
        let href = a.value().attr("href").unwrap_or("");
        let full_url = if href.starts_with("http://") || href.starts_with("https://") {
            href.to_string()
        } else if href.starts_with('/') {
            format!("https://wikileaks.org{href}")
        } else {
            continue;
        };
        let title = a.text().collect::<Vec<_>>().join(" ");
        let title = sanitize_external_text(title.trim(), 240);
        if title.is_empty() {
            continue;
        }
        let snippet = card
            .select(&excerpt_sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url: full_url,
            snippet: sanitize_external_text(snippet.trim(), 500),
            source: "wikileaks".to_string(),
            category: "leaks_archive".to_string(),
            published_at: None,
            author: None,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta: BTreeMap::new(),
        });
    }
    hits
}

// Only expose known renditions. Catalogs also list thumbnails, processing logs
// and restricted derivatives. Never infer a plain PDF from an encrypted label.
pub(super) fn add_formats(doc: &Value, meta: &mut BTreeMap<String, Value>) {
    let Some(raw) = doc.get("format") else {
        return;
    };
    let labels = raw
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(raw));
    let mut formats = Vec::new();
    for label in labels.iter().filter_map(Value::as_str) {
        if label.len() > 48 {
            continue;
        }
        let ext = match label.trim().to_ascii_lowercase().as_str() {
            "pdf" | "text pdf" | "image pdf" | "additional text pdf" => "pdf",
            "epub" => "epub",
            "mobi" => "mobi",
            "text" | "djvutxt" => "txt",
            "mp3" | "vbr mp3" | "64kbps mp3" | "128kbps mp3" => "mp3",
            "mpeg-4 audio" => "m4a",
            "ogg vorbis" => "ogg",
            "flac" => "flac",
            "wave" | "wav" => "wav",
            "mpeg4" | "512kb mpeg4" | "mp4" => "mp4",
            "webm" => "webm",
            "quicktime" => "mov",
            "subrip" => "srt",
            "web video text tracks" => "vtt",
            _ => continue,
        };
        if !formats.contains(&ext) {
            formats.push(ext);
        }
    }
    if !formats.is_empty() {
        meta.insert("file_formats".into(), serde_json::json!(formats));
    }
}

pub(super) fn catalog_url(query: &str, limit: usize, media: bool) -> String {
    let (license, max) = if media {
        ("&fl[]=licenseurl", 25)
    } else {
        ("", 30)
    };
    format!(
        "https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=description&fl[]=mediatype&fl[]=date&fl[]=creator{license}&fl[]=format&rows={}&page=1&output=json",
        urlencoding_component(query),
        limit.clamp(1, max)
    )
}

#[test]
fn file_formats_requested_by_both_catalog_searches() {
    for (media, rows) in [(false, "30"), (true, "25")] {
        let url = url::Url::parse(&catalog_url("map&rows=90", 100, media)).unwrap();
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == "q" && v == "map&rows=90")
        );
        assert!(url.query_pairs().any(|(k, v)| k == "rows" && v == rows));
        let fields = url
            .query_pairs()
            .filter(|(k, _)| k == "fl[]")
            .map(|(_, v)| v)
            .collect::<Vec<_>>()
            .join(" ");
        let license = if media { " licenseurl" } else { "" };
        assert_eq!(
            fields,
            format!("identifier title description mediatype date creator{license} format")
        );
    }
}

/// Internet Archive full-text & media catalog search (books, PDFs, audio, video, datasets, leaks).
pub async fn search_internet_archive(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = catalog_url(query, limit, false);
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "archive.org".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "archive.org".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "archive.org".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_catalog(&val, limit))
}

fn parse_catalog(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(docs) = val
        .get("response")
        .and_then(|r| r.get("docs"))
        .and_then(|d| d.as_array())
    {
        for doc in docs.iter().take(limit) {
            let Some(id) = doc.get("identifier").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = value_to_string(doc.get("title")).unwrap_or_else(|| id.to_string());
            let desc = value_to_string(doc.get("description")).unwrap_or_default();
            let mediatype = doc
                .get("mediatype")
                .and_then(|v| v.as_str())
                .unwrap_or("texts");
            let mut meta = BTreeMap::new();
            add_formats(doc, &mut meta);
            meta.insert("mediatype".to_string(), Value::from(mediatype));
            meta.insert(
                "download_index".to_string(),
                Value::from(format!("https://archive.org/download/{id}")),
            );
            hits.push(SearchHit {
                title: sanitize_external_text(&title, 240),
                url: format!("https://archive.org/details/{id}"),
                snippet: sanitize_external_text(&desc, 500),
                source: "archive".to_string(),
                category: format!("archive_{mediatype}"),
                published_at: value_to_string(doc.get("date")),
                author: value_to_string(doc.get("creator")),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    hits
}

#[test]
fn file_formats_match_books_by_catalog_evidence() {
    for count in [127, 128] {
        let mut formats = vec!["Metadata"; count];
        formats.push("EPUB");
        let mut meta = BTreeMap::new();
        add_formats(&serde_json::json!({"format":formats}), &mut meta);
        assert_eq!(meta["file_formats"], serde_json::json!(["epub"]));
    }
    let page = serde_json::json!({"response":{"docs":[
        {"identifier":"atlas", "format":["Text PDF", "EPUB", "Image PDF", "OCR Page Index"]},
        {"identifier":"manual.pdf", "format":["ACS Encrypted PDF","Item Tile"]},
    ]}});
    let hits = parse_catalog(&page, 2);
    let q = super::operators::ParsedQuery::parse("atlas filetype:pdf", &[], &[], None);
    assert_eq!(
        hits[0].meta["file_formats"],
        serde_json::json!(["pdf", "epub"])
    );
    assert_eq!(hits[0].url, "https://archive.org/details/atlas");
    assert!(q.matches_hit(&hits[0]));
    assert!(!q.matches_hit(&hits[1]));
}

/// Wayback Machine CDX lookup for historical or deleted snapshots of a URL or domain.
pub async fn search_wayback_cdx(
    client: &Client,
    target_url: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://web.archive.org/cdx/search/cdx?url={}&output=json&limit={}&filter=statuscode:200&collapse=timestamp:8",
        urlencoding_component(target_url),
        limit.clamp(1, 50)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "wayback".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "wayback".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let rows: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "wayback".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = rows.as_array() {
        for row in arr.iter().skip(1).take(limit) {
            let ts = row.get(1).and_then(|v| v.as_str()).unwrap_or("");
            let orig = row.get(2).and_then(|v| v.as_str()).unwrap_or("");
            let mime = row.get(3).and_then(|v| v.as_str()).unwrap_or("");
            if ts.is_empty() || orig.is_empty() {
                continue;
            }
            let snap_url = format!("https://web.archive.org/web/{ts}/{orig}");
            let mut meta = BTreeMap::new();
            meta.insert("timestamp".to_string(), Value::from(ts));
            meta.insert("mime".to_string(), Value::from(mime));
            meta.insert("original_url".to_string(), Value::from(orig));
            hits.push(SearchHit {
                title: format!("Wayback snapshot ({ts}): {orig}"),
                url: snap_url,
                snippet: format!("Archived HTTP 200 capture ({mime}) of {orig} on {ts}"),
                source: "wayback".to_string(),
                category: "archive_web".to_string(),
                published_at: Some(ts.to_string()),
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    Ok(hits)
}

pub(super) mod papers;

/// arXiv Atom XML API for primary research papers and publisher-linked PDFs.
pub async fn search_arxiv(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    papers::search(client, query, limit).await
}

pub fn parse_arxiv_atom(xml: &str, limit: usize) -> Vec<SearchHit> {
    papers::parse(xml, limit, None).unwrap_or_default()
}

/// DocumentCloud public API — investigative journalism, FOIA releases, primary government PDFs.
pub async fn search_documentcloud(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://api.www.documentcloud.org/api/documents/search/?q={}&per_page={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "documentcloud".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "documentcloud".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "documentcloud".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(results) = val.get("results").and_then(|r| r.as_array()) {
        for doc in results.iter().take(limit) {
            let Some(canonical) = doc.get("canonical_url").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = doc
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or(canonical);
            let desc = doc
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let mut meta = BTreeMap::new();
            if let Some(pages) = doc.get("pages").and_then(|v| v.as_u64()) {
                meta.insert("pages".to_string(), Value::from(pages));
            }
            if let Some(org) = doc.get("organization").and_then(|v| v.as_str()) {
                meta.insert("organization".to_string(), Value::from(org));
            }
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: canonical.to_string(),
                snippet: sanitize_external_text(desc, 500),
                source: "documentcloud".to_string(),
                category: "primary_document".to_string(),
                published_at: doc
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    Ok(hits)
}

/// CourtListener public search API — primary US court filings & opinions.
pub async fn search_courtlistener(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://www.courtlistener.com/api/rest/v3/search/?q={}&type=o",
        urlencoding_component(query)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "courtlistener".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "courtlistener".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "courtlistener".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(results) = val.get("results").and_then(|r| r.as_array()) {
        for item in results.iter().take(limit) {
            let abs_url = item
                .get("absolute_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if abs_url.is_empty() {
                continue;
            }
            let title = item
                .get("caseName")
                .and_then(|v| v.as_str())
                .unwrap_or(abs_url);
            let snippet = item.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: format!("https://www.courtlistener.com{abs_url}"),
                snippet: sanitize_external_text(
                    &crate::search::web::strip_simple_html_tags(snippet),
                    500,
                ),
                source: "courtlistener".to_string(),
                category: "legal_primary".to_string(),
                published_at: item
                    .get("dateFiled")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: item.get("court").and_then(|v| v.as_str()).map(String::from),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

fn value_to_string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .next()
            .map(String::from),
        _ => None,
    }
}

pub(crate) fn dated(sources: &[String]) -> bool {
    sources
        .iter()
        .any(|s| s.trim().eq_ignore_ascii_case("builtin:wayback"))
}

pub(super) struct Capture {
    original: String,
    date: chrono::NaiveDate,
}

impl Capture {
    pub(super) fn plan(sources: &[String], query: &str) -> Result<Option<Self>> {
        if !dated(sources) {
            return Ok(None);
        }
        let bad = || LssError::InvalidArgument {
            field: "wayback".into(),
            message: "Use builtin:wayback alone with YYYY-MM-DD and a public HTTP(S) page URL."
                .into(),
        };
        if query.contains(char::is_control) {
            return Err(bad());
        }
        let (day, raw) = query.trim().split_once(' ').ok_or_else(bad)?;
        let date: chrono::NaiveDate = day.parse().map_err(|_| bad())?;
        if sources.len() != 1
            || date.to_string() != day
            || day.len() != 10
            || raw.len() > 2048
            || !raw.is_ascii()
            || raw.contains(['*', '\\', '{', '}'])
            || raw.contains(char::is_whitespace)
            || raw.contains(char::is_control)
        {
            return Err(bad());
        }
        let page = crate::security::validate_url_syntax(raw, false).map_err(|_| bad())?;
        let domain = page.domain().ok_or_else(bad)?;
        let (_, rest) = raw.split_once("://").ok_or_else(bad)?;
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let default_port = if page.scheme() == "https" { 443 } else { 80 };
        if !(authority.eq_ignore_ascii_case(domain)
            || authority.eq_ignore_ascii_case(&format!("{domain}:{default_port}")))
            || page.path().strip_prefix('/') != Some(path)
        {
            return Err(bad());
        }
        // Permit escaped spaces and UTF-8, never escaped separators, wildcards or controls.
        let mut bytes = path.bytes();
        let mut decoded = Vec::with_capacity(path.len());
        while let Some(b) = bytes.next() {
            if b == b'%' {
                let mut hex = || char::from(bytes.next()?).to_digit(16);
                let escaped = (hex().ok_or_else(bad)? * 16 + hex().ok_or_else(bad)?) as u8;
                if escaped.is_ascii()
                    && escaped != b' '
                    && !escaped.is_ascii_alphanumeric()
                    && !b"-._~!$&'()+,;=:@".contains(&escaped)
                {
                    return Err(bad());
                }
                decoded.push(escaped);
            } else {
                decoded.push(b);
            }
        }
        let decoded = std::str::from_utf8(&decoded).map_err(|_| bad())?;
        if decoded.contains(char::is_control)
            || crate::security::sanitize_external_text(decoded, 2048) != decoded
        {
            return Err(bad());
        }
        let suffix = domain.rsplit('.').next().unwrap_or("");
        if !domain.contains('.')
            || suffix.len() < 2
            || matches!(
                suffix,
                "example"
                    | "test"
                    | "invalid"
                    | "alt"
                    | "corp"
                    | "mail"
                    | "private"
                    | "onion"
                    | "home"
                    | "arpa"
                    | "lan"
                    | "localhost"
                    | "local"
                    | "internal"
            )
            || domain.split('.').any(|s| {
                s.is_empty()
                    || s.len() > 63
                    || s.starts_with('-')
                    || s.ends_with('-')
                    || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || page.query().is_some()
            || page.fragment().is_some()
            || page.port().is_some()
        {
            return Err(bad());
        }
        Ok(Some(Self {
            original: page.to_string(),
            date,
        }))
    }

    fn stamp(&self) -> String {
        self.date.format("%Y%m%d").to_string()
    }
    fn endpoint(&self) -> String {
        let mut url = url::Url::parse("https://archive.org/wayback/available").unwrap();
        url.query_pairs_mut()
            .append_pair("url", &self.original)
            .append_pair("timestamp", &self.stamp());
        url.into()
    }

    pub(super) async fn lookup(
        &self,
        fetch: impl AsyncFnOnce(String) -> Result<crate::http::FetchedBody>,
    ) -> Result<Vec<SearchHit>> {
        let failed = || LssError::Upstream {
            provider: "wayback".into(),
            message: "Unavailable or inconsistent archive response.".into(),
        };
        let url = self.endpoint();
        let body = fetch(url.clone()).await.map_err(|_| failed())?;
        if body.status != 200 || body.final_url != url {
            return Err(failed());
        }
        let root: Value = serde_json::from_slice(&body.bytes).map_err(|_| failed())?;
        self.parse(&root).ok_or_else(failed)
    }

    fn parse(&self, root: &Value) -> Option<Vec<SearchHit>> {
        if root["url"] != self.original
            || root["timestamp"] != self.stamp()
            || root.get("error").is_some()
        {
            return None;
        }
        let snapshots = root["archived_snapshots"].as_object()?;
        if snapshots.is_empty() {
            return Some(vec![]);
        }
        let row = snapshots.get("closest")?;
        let ts = row["timestamp"].as_str()?;
        if ts.len() != 14
            || !ts.bytes().all(|b| b.is_ascii_digit())
            || ts.ends_with("60")
            || row["available"] != true
            || row["status"] != "200"
        {
            return None;
        }
        let capture = chrono::NaiveDateTime::parse_from_str(ts, "%Y%m%d%H%M%S").ok()?;
        let path = format!("web.archive.org/web/{ts}/{}", self.original);
        let replay = row["url"].as_str()?;
        if !["http://", "https://"]
            .iter()
            .any(|s| replay.strip_prefix(s) == Some(path.as_str()))
        {
            return None;
        }
        let when = capture.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        Some(vec![SearchHit {
            title: format!("Wayback capture at {when}"),
            url: format!("https://{path}"),
            snippet: format!(
                "Requested {}. Archived {} at {when}.",
                self.date, self.original
            ),
            source: "builtin:wayback".into(),
            category: "archive_web".into(),
            published_at: None,
            author: None,
            score: 0.,
            decisions: Default::default(),
            meta: BTreeMap::from([
                ("original_url".into(), self.original.clone().into()),
                ("requested_date".into(), self.date.to_string().into()),
                ("captured_at".into(), when.into()),
            ]),
        }])
    }
}

#[cfg(test)]
mod dated_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn encoded_path_data_keeps_its_spelling() {
        let sources = vec!["builtin:wayback".to_string()];
        let plan = |s: &str| Capture::plan(&sources, s);
        let query = plan("2019-07-20 HTTPS://en.wikipedia.org:443/wiki/C%2B%2B")
            .unwrap()
            .unwrap();
        assert_eq!(query.original, "https://en.wikipedia.org/wiki/C%2B%2B");
        assert!(query.endpoint().contains("C%252B%252B"));
        for bad in ["%2A", "%2F", "%0A", "%3F", "%23", "%252A"] {
            assert!(plan(&format!("2019-07-20 https://en.wikipedia.org/wiki/{bad}")).is_err());
        }
    }
    #[tokio::test]
    async fn dated_lookup_checks_target_and_actual_capture() {
        let sources = vec!["builtin:wayback".to_string()];
        let plan = |s: &str| Capture::plan(&sources, s);
        for bad in [
            "2019-02-29 https://www.nasa.gov/",
            "2019-07-20 http://127.0.0.1",
            "2019-07-20 https://www.nasa.gov/?q=test",
            "2019-07-20 https://user@www.nasa.gov/",
            "2019-07-20 https://www.nasa.gov/*",
            "2019-07-20 https://www.nasa.gov/#part",
            "2019-07-20 https://a.local/",
            "2019-07-20 https://service.alt/private",
            "2019-07-20 https://@www.nasa.gov/",
            "2019-07-20 https://www.nasa.gov/%2A",
            "2019-07-20 https://www.nasa.gov/%00",
            "2019-07-20 https://www.nasa.gov/%E2%80%AE",
            "2019-07-20 https://www.nasa.gov/%XX",
            "2019-07-20 https://www.nasa.gov/\n",
            "2019-07-20 https://www.nasa.gov:8080/",
            "2019-07-20 https://www.nasa.gov/path%2Ffile",
        ] {
            assert!(plan(bad).is_err());
        }
        for valid in [
            "2019-07-20 https://www.nasa.gov:443/",
            "2019-07-20 https://www.youtube.com/@NASA",
            "2019-07-20 https://www.nasa.gov/moon%20landing",
            "2019-07-20 https://www.nasa.gov/%E6%9C%88",
        ] {
            assert!(plan(valid).is_ok(), "{valid}");
        }
        let q = plan("2019-07-20 https://www.nasa.gov/").unwrap().unwrap();
        let mut v =
            json!({"url":"https://www.nasa.gov/", "timestamp":"20190720","archived_snapshots":{}});
        assert!(q.parse(&v).unwrap().is_empty());
        v["archived_snapshots"]["closest"] = json!({"timestamp":"20190721000642","available":true,"status":"200","url":"http://web.archive.org/web/20190721000642/https://www.nasa.gov/"});
        let h = &q.parse(&v).unwrap()[0];
        assert_eq!(h.meta["captured_at"], "2019-07-21T00:06:42Z");
        assert_eq!(h.meta["requested_date"], "2019-07-20");
        assert!(h.url.starts_with("https://web.archive.org/"));
        for (key, bad) in [
            ("timestamp", json!("20191321000642")),
            ("status", json!("404")),
            ("available", json!(false)),
            (
                "url",
                json!("https://web.archive.org/web/20190721000642/https://other.com/"),
            ),
        ] {
            let mut changed = v.clone();
            changed["archived_snapshots"]["closest"][key] = bad;
            assert!(q.parse(&changed).is_none());
        }
        for (old, new) in [
            ("20190721000642", "20190721123460"),
            ("web.archive.org", "other.org"),
            ("20190720", "20190719"),
        ] {
            let changed = v.to_string().replace(old, new);
            assert!(q.parse(&serde_json::from_str(&changed).unwrap()).is_none());
        }
        let mut wrong = v.clone();
        wrong["url"] = json!("https://other.org/");
        assert!(q.parse(&wrong).is_none());
        let invalid = v.to_string().replace("20190721000642", "20190230000642");
        assert!(q.parse(&serde_json::from_str(&invalid).unwrap()).is_none());
        let result=q.lookup(async |url| {
            assert_eq!(url,"https://archive.org/wayback/available?url=https%3A%2F%2Fwww.nasa.gov%2F&timestamp=20190720");
            Ok(crate::http::FetchedBody{status:302,final_url:url,bytes:v.to_string().into_bytes(),content_type:"application/json".into()})
        }).await;
        assert!(result.is_err());
    }
}

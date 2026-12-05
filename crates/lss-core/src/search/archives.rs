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

/// Internet Archive full-text & media catalog search (books, PDFs, audio, video, datasets, leaks).
pub async fn search_internet_archive(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=description&fl[]=mediatype&fl[]=date&fl[]=creator&rows={}&page=1&output=json",
        urlencoding_component(query),
        limit.clamp(1, 30)
    );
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
    Ok(hits)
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

/// arXiv Atom XML API for primary research papers & PDFs.
pub async fn search_arxiv(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://export.arxiv.org/api/query?search_query=all:{}&start=0&max_results={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "arxiv".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "arxiv".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let xml = resp.text().await.map_err(|e| LssError::Upstream {
        provider: "arxiv".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_arxiv_atom(&xml, limit))
}

pub fn parse_arxiv_atom(xml: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<entry>") {
        if hits.len() >= limit {
            break;
        }
        let after = &rest[start + 7..];
        let Some(end) = after.find("</entry>") else {
            break;
        };
        let entry = &after[..end];
        rest = &after[end + 8..];

        let id = extract_xml_tag(entry, "id").unwrap_or_default();
        let title = extract_xml_tag(entry, "title")
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let summary = extract_xml_tag(entry, "summary")
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let published = extract_xml_tag(entry, "published");
        let author = extract_xml_tag(entry, "name");
        if id.is_empty() || title.is_empty() {
            continue;
        }
        let mut meta = BTreeMap::new();
        if let Some(pdf_url) = id.replace("/abs/", "/pdf/").into() {
            meta.insert("pdf_url".to_string(), Value::from(pdf_url));
        }
        hits.push(SearchHit {
            title: sanitize_external_text(&title, 240),
            url: id,
            snippet: sanitize_external_text(&summary, 500),
            source: "arxiv".to_string(),
            category: "paper".to_string(),
            published_at: published,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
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

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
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

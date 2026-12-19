use reqwest::Client;
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::search::archives::search_internet_archive;
use crate::search::web::strip_simple_html_tags;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

/// Library of Congress official JSON search API (`loc.gov`).
/// Covers historical books, maps, manuscripts, photos, newspapers, audio, and legal records.
pub async fn search_loc(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://www.loc.gov/search/?q={}&fo=json&c={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    // loc.gov accepts clean API client User-Agents fast and may tar-pit spoofed browser UAs.
    if let Ok(resp) = client
        .get(&url)
        .header("User-Agent", "local-studio-search/0.1 (research cli)")
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_millis(2500))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(val) = resp.json::<Value>().await
    {
        let parsed = parse_loc_json(&val, limit);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    // Fallback to Internet Archive's Library of Congress digitized collection.
    let ia_q = format!(
        "({query}) AND (collection:library_of_congress OR contributor:\"Library of Congress\")"
    );
    let mut fallback = search_internet_archive(client, &ia_q, limit).await?;
    for h in &mut fallback {
        h.source = "loc_ia".to_string();
        h.category = "primary_archive".to_string();
    }
    Ok(fallback)
}

pub fn parse_loc_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let Some(results) = val.get("results").and_then(|v| v.as_array()) else {
        return hits;
    };
    for item in results.iter().take(limit) {
        let Some(url) = ["url", "id"]
            .into_iter()
            .filter_map(|k| item[k].as_str())
            .find(|s| {
                s.len() <= 2048
                    && crate::security::validate_url_syntax(s, false).is_ok_and(|url| {
                        url.host_str()
                            .is_some_and(|host| host == "loc.gov" || host.ends_with(".loc.gov"))
                    })
            })
        else {
            continue;
        };
        let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(url);
        let desc = first_string(item.get("description")).unwrap_or_default();
        let field =
            |path| first_string(item.pointer(path)).map(|s| sanitize_external_text(&s, 180));
        let date = field("/date").or_else(|| field("/item/created_published"));
        let author = field("/contributor");

        let mut meta = BTreeMap::new();
        // shelf_id sorts records internally. Only call_number identifies a shelf mark.
        for (key, value) in [
            ("item_id", field("/id")),
            ("shelf_id", field("/shelf_id")),
            (
                "call_number",
                field("/item/call_number").or_else(|| field("/call_number")),
            ),
            (
                "lccn",
                field("/number_lccn").or_else(|| field("/item/library_of_congress_control_number")),
            ),
            (
                "collection",
                field("/partof_collection")
                    .or_else(|| field("/partof_title"))
                    .or_else(|| field("/partof")),
            ),
        ] {
            if let Some(value) = value {
                meta.insert(key.into(), value.into());
            }
        }
        if let Some(formats) = item.get("original_format") {
            meta.insert("format".to_string(), formats.clone());
        }
        if let Some(imgs) = item.get("image_url").and_then(|v| v.as_array())
            && let Some(first_img) = imgs.first().and_then(|v| v.as_str())
        {
            meta.insert("thumbnail".to_string(), Value::from(first_img));
        }

        hits.push(SearchHit {
            title: sanitize_external_text(title, 240),
            url: url.to_string(),
            snippet: sanitize_external_text(&desc, 500),
            source: "loc".to_string(),
            category: "primary_archive".to_string(),
            published_at: date,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// OpenAlex scholarly paper & open-access textbook search (250M+ works, zero API key required).
pub async fn search_openalex(
    client: &Client,
    query: &str,
    limit: usize,
    books_only: bool,
) -> Result<Vec<SearchHit>> {
    let mut url = format!(
        "https://api.openalex.org/works?search={}&per-page={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    if books_only {
        url.push_str("&filter=type:book,is_oa:true");
    }
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .header(
            "User-Agent",
            "local-studio-search/0.1 (mailto:research@localstudio.ai)",
        )
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "openalex".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "openalex".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "openalex".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_openalex_json(&val, limit, books_only))
}

pub fn parse_openalex_json(val: &Value, limit: usize, books_only: bool) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let Some(results) = val.get("results").and_then(|v| v.as_array()) else {
        return hits;
    };
    for item in results.iter().take(limit) {
        let title = item
            .get("display_name")
            .or_else(|| item.get("title"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if title.is_empty() {
            continue;
        }
        let oa_pdf = item
            .pointer("/best_oa_location/pdf_url")
            .or_else(|| item.pointer("/open_access/oa_url"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let url = oa_pdf
            .clone()
            .or_else(|| item.get("doi").and_then(|v| v.as_str()).map(String::from))
            .or_else(|| item.get("id").and_then(|v| v.as_str()).map(String::from))
            .unwrap_or_default();
        if url.is_empty() {
            continue;
        }

        let abstract_text = item
            .get("abstract_inverted_index")
            .and_then(decode_openalex_abstract)
            .unwrap_or_default();
        let year = item
            .get("publication_year")
            .and_then(|v| v.as_u64())
            .map(|y| y.to_string());
        let citations = item
            .get("cited_by_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let author = item
            .get("authorships")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|au| au.pointer("/author/display_name"))
            .and_then(|v| v.as_str())
            .map(String::from);

        let mut meta = BTreeMap::new();
        meta.insert("cited_by_count".to_string(), Value::from(citations));
        if let Some(pdf) = oa_pdf {
            meta.insert("oa_pdf_url".to_string(), Value::from(pdf));
        }
        if let Some(doi) = item.get("doi").and_then(|v| v.as_str()) {
            meta.insert("doi".to_string(), Value::from(doi));
        }
        let snippet = if abstract_text.is_empty() {
            format!("OpenAlex scholarly work (citations: {citations})")
        } else {
            abstract_text
        };

        hits.push(SearchHit {
            title: sanitize_external_text(title, 240),
            url,
            snippet: sanitize_external_text(&snippet, 500),
            source: if books_only {
                "openalex_oa_books"
            } else {
                "openalex"
            }
            .to_string(),
            category: if books_only { "open_textbook" } else { "paper" }.to_string(),
            published_at: year,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// Reconstruct OpenAlex abstract from its `{ word: [pos, ...] }` inverted index.
pub fn decode_openalex_abstract(idx: &Value) -> Option<String> {
    let map = idx.as_object()?;
    let mut positioned: Vec<(usize, &str)> = Vec::new();
    for (word, positions) in map {
        if let Some(arr) = positions.as_array() {
            for pos in arr {
                if let Some(p) = pos.as_u64() {
                    positioned.push((p as usize, word.as_str()));
                }
            }
        }
    }
    if positioned.is_empty() {
        return None;
    }
    positioned.sort_by_key(|(p, _)| *p);
    Some(
        positioned
            .into_iter()
            .take(100)
            .map(|(_, w)| w)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Europe PMC biomedical & life-science research papers (full-text open access & PubMed).
pub async fn search_europepmc(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query={}&format=json&resultType=core&pageSize={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "europepmc".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "europepmc".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "europepmc".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = val.pointer("/resultList/result").and_then(|v| v.as_array()) {
        for item in arr.iter().take(limit) {
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
            if title.is_empty() {
                continue;
            }
            let pmcid = item.get("pmcid").and_then(|v| v.as_str());
            let pmid = item.get("pmid").and_then(|v| v.as_str());
            let doi = item.get("doi").and_then(|v| v.as_str());
            let url = if let Some(id) = pmcid {
                format!("https://europepmc.org/article/PMC/{id}")
            } else if let Some(id) = pmid {
                format!("https://europepmc.org/article/MED/{id}")
            } else if let Some(d) = doi {
                format!("https://doi.org/{d}")
            } else {
                continue;
            };
            let abs = item
                .get("abstractText")
                .and_then(|v| v.as_str())
                .map(strip_simple_html_tags)
                .unwrap_or_default();
            let mut meta = BTreeMap::new();
            if let Some(d) = doi {
                meta.insert("doi".to_string(), Value::from(d));
            }
            if let Some(id) = pmcid {
                meta.insert(
                    "pdf_url".to_string(),
                    Value::from(format!(
                        "https://europepmc.org/backend/ptpmcrender.fcgi?accid={id}&blobtype=pdf"
                    )),
                );
            }
            hits.push(SearchHit {
                title: sanitize_external_text(&strip_simple_html_tags(title), 240),
                url,
                snippet: sanitize_external_text(&abs, 500),
                source: "europepmc".to_string(),
                category: "paper".to_string(),
                published_at: item
                    .get("pubYear")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: item
                    .get("authorString")
                    .and_then(|v| v.as_str())
                    .map(|s| sanitize_external_text(s, 140)),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    Ok(hits)
}

/// Project Gutenberg (Gutendex JSON API with fast direct gutenberg.org HTML fallback).
/// Returns public-domain works with direct EPUB/TXT/HTML download URLs.
pub async fn search_gutenberg(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    // Trailing slash on `/books/` avoids Django 301 redirect. Tight 2.5s budget prevents stalls.
    let url = format!(
        "https://gutendex.com/books/?search={}",
        urlencoding_component(query)
    );
    if let Ok(resp) = client
        .get(&url)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_millis(2500))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(val) = resp.json::<Value>().await
    {
        let parsed = parse_gutenberg_json(&val, limit);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    // Fast direct fallback to gutenberg.org/ebooks/search (~200ms).
    let html_url = format!(
        "https://www.gutenberg.org/ebooks/search/?query={}",
        urlencoding_component(query)
    );
    let resp = client
        .get(&html_url)
        .timeout(std::time::Duration::from_millis(3000))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "gutenberg".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "gutenberg".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let html = resp.text().await.map_err(|e| LssError::Upstream {
        provider: "gutenberg".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_gutenberg_html(&html, limit))
}

pub fn parse_gutenberg_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let item_sel = Selector::parse("li.booklink").unwrap();
    let link_sel = Selector::parse("a.link[href^='/ebooks/']").unwrap();
    let title_sel = Selector::parse("span.title").unwrap();
    let author_sel = Selector::parse("span.subtitle").unwrap();

    let mut hits = Vec::new();
    for li in doc.select(&item_sel) {
        if hits.len() >= limit {
            break;
        }
        let Some(a) = li.select(&link_sel).next() else {
            continue;
        };
        let href = a.value().attr("href").unwrap_or("");
        let id = href.trim_start_matches("/ebooks/").trim_matches('/');
        if !id.chars().all(|c| c.is_ascii_digit()) || id.is_empty() {
            continue;
        }
        let title = li
            .select(&title_sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let title = sanitize_external_text(title.trim(), 240);
        if title.is_empty() {
            continue;
        }
        let author = li
            .select(&author_sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(" ").trim().to_string())
            .filter(|s| !s.is_empty());
        let epub_url = format!("https://www.gutenberg.org/ebooks/{id}.epub3.images");
        let mut meta = BTreeMap::new();
        meta.insert("gutenberg_id".to_string(), Value::from(id));
        meta.insert("epub_url".to_string(), Value::from(epub_url));
        hits.push(SearchHit {
            title,
            url: format!("https://www.gutenberg.org/ebooks/{id}"),
            snippet: "Public-domain ebook from Project Gutenberg (direct EPUB available)"
                .to_string(),
            source: "gutenberg".to_string(),
            category: "ebook_public_domain".to_string(),
            published_at: None,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

pub fn parse_gutenberg_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let Some(results) = val.get("results").and_then(|v| v.as_array()) else {
        return hits;
    };
    for book in results.iter().take(limit) {
        let Some(id) = book.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let title = book
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Untitled");
        let author = book
            .get("authors")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|au| au.get("name"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let formats = book.get("formats").and_then(|v| v.as_object());
        let epub = formats
            .and_then(|f| f.get("application/epub+zip"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let txt = formats
            .and_then(|f| {
                f.get("text/plain; charset=us-ascii")
                    .or_else(|| f.get("text/plain; charset=utf-8"))
                    .or_else(|| f.get("text/plain"))
            })
            .and_then(|v| v.as_str())
            .map(String::from);
        let html = formats
            .and_then(|f| f.get("text/html"))
            .and_then(|v| v.as_str())
            .map(String::from);

        let mut meta = BTreeMap::new();
        meta.insert("gutenberg_id".to_string(), Value::from(id));
        if let Some(e) = &epub {
            meta.insert("epub_url".to_string(), Value::from(e.clone()));
        }
        if let Some(t) = &txt {
            meta.insert("text_url".to_string(), Value::from(t.clone()));
        }
        if let Some(h) = &html {
            meta.insert("html_url".to_string(), Value::from(h.clone()));
        }
        if let Some(dl) = book.get("download_count").and_then(|v| v.as_u64()) {
            meta.insert("download_count".to_string(), Value::from(dl));
        }

        let subjects = book
            .get("subjects")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        let snippet = format!(
            "Public-domain ebook (EPUB: {}). {}",
            if epub.is_some() {
                "available"
            } else {
                "see page"
            },
            subjects
        );

        hits.push(SearchHit {
            title: sanitize_external_text(title, 240),
            url: format!("https://www.gutenberg.org/ebooks/{id}"),
            snippet: sanitize_external_text(&snippet, 500),
            source: "gutenberg".to_string(),
            category: "ebook_public_domain".to_string(),
            published_at: None,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// LibriVox public-domain audiobooks JSON API (MP3 ZIP + RSS feeds + total duration).
pub async fn search_librivox(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://librivox.org/api/feed/audiobooks?title={}&format=json&limit={}",
        urlencoding_component(&format!("^{query}")),
        limit.clamp(1, 25)
    );
    let mut hits = fetch_librivox_endpoint(client, &url, limit)
        .await
        .unwrap_or_default();

    // If prefix title match returned empty, fall back to Internet Archive's full LibriVox collection.
    if hits.is_empty() {
        let ia_q = format!("({query}) AND collection:librivoxaudio");
        let mut fallback = search_internet_archive(client, &ia_q, limit).await?;
        for h in &mut fallback {
            h.source = "librivox_ia".to_string();
            h.category = "audiobook_public_domain".to_string();
        }
        hits = fallback;
    }
    Ok(hits)
}

async fn fetch_librivox_endpoint(
    client: &Client,
    url: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "librivox".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "librivox".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "librivox".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(books) = val.get("books").and_then(|v| v.as_array()) {
        for book in books.iter().take(limit) {
            let title = book.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let page_url = book
                .get("url_librivox")
                .or_else(|| book.get("url_iarchive"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if title.is_empty() || page_url.is_empty() {
                continue;
            }
            let desc = book
                .get("description")
                .and_then(|v| v.as_str())
                .map(strip_simple_html_tags)
                .unwrap_or_default();
            let mut meta = BTreeMap::new();
            if let Some(zip) = book.get("url_zip_file").and_then(|v| v.as_str()) {
                meta.insert("mp3_zip_url".to_string(), Value::from(zip));
            }
            if let Some(rss) = book.get("url_rss").and_then(|v| v.as_str()) {
                meta.insert("rss_url".to_string(), Value::from(rss));
            }
            if let Some(dur) = book.get("totaltime").and_then(|v| v.as_str()) {
                meta.insert("duration".to_string(), Value::from(dur));
            }
            let author = book
                .get("authors")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .map(|au| {
                    let first = au.get("first_name").and_then(|v| v.as_str()).unwrap_or("");
                    let last = au.get("last_name").and_then(|v| v.as_str()).unwrap_or("");
                    format!("{first} {last}").trim().to_string()
                })
                .filter(|s| !s.is_empty());

            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: page_url.to_string(),
                snippet: sanitize_external_text(&desc, 500),
                source: "librivox".to_string(),
                category: "audiobook_public_domain".to_string(),
                published_at: book
                    .get("copyright_year")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    Ok(hits)
}

/// Open Library catalog search (books, textbooks, ISBNs, Internet Archive readable editions).
pub async fn search_openlibrary(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://openlibrary.org/search.json?q={}&limit={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "openlibrary".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "openlibrary".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "openlibrary".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(docs) = val.get("docs").and_then(|v| v.as_array()) {
        for doc in docs.iter().take(limit) {
            let Some(key) = doc.get("key").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = doc.get("title").and_then(|v| v.as_str()).unwrap_or(key);
            let author = first_string(doc.get("author_name"));
            let year = doc
                .get("first_publish_year")
                .and_then(|v| v.as_u64())
                .map(|y| y.to_string());
            let mut meta = BTreeMap::new();
            if let Some(ia_id) = first_string(doc.get("ia")) {
                meta.insert(
                    "archive_url".to_string(),
                    Value::from(format!("https://archive.org/details/{ia_id}")),
                );
            }
            if let Some(isbn) = first_string(doc.get("isbn")) {
                meta.insert("isbn".to_string(), Value::from(isbn));
            }
            if let Some(access) = doc.get("ebook_access").and_then(|v| v.as_str()) {
                meta.insert("ebook_access".to_string(), Value::from(access));
            }
            let snippet = format!(
                "Open Library record{}{}",
                year.as_deref()
                    .map(|y| format!(" ({y})"))
                    .unwrap_or_default(),
                meta.get("ebook_access")
                    .and_then(|v| v.as_str())
                    .map(|a| format!(" | access: {a}"))
                    .unwrap_or_default()
            );
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: format!("https://openlibrary.org{key}"),
                snippet,
                source: "openlibrary".to_string(),
                category: "book_catalog".to_string(),
                published_at: year,
                author,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    Ok(hits)
}

/// Directory of Open Access Books (DOAB) — peer-reviewed open textbooks and academic ebooks,
/// with automatic fallback to OpenAlex open-access books (`type:book,is_oa:true`).
pub async fn search_doab(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://directory.doabooks.org/rest/search?query={}&expand=metadata",
        urlencoding_component(query)
    );
    if let Ok(resp) = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(val) = resp.json::<Value>().await
        && let Some(arr) = val.as_array()
    {
        let mut hits = Vec::new();
        for item in arr.iter().take(limit) {
            let handle = item.get("handle").and_then(|v| v.as_str()).unwrap_or("");
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let mut abstract_txt = String::new();
            let mut author = None;
            let mut direct_uri = None;
            if let Some(mds) = item.get("metadata").and_then(|v| v.as_array()) {
                for m in mds {
                    let k = m.get("key").and_then(|v| v.as_str()).unwrap_or("");
                    let v = m.get("value").and_then(|v| v.as_str()).unwrap_or("");
                    match k {
                        "dc.description.abstract" if abstract_txt.is_empty() => {
                            abstract_txt = v.to_string();
                        }
                        "dc.contributor.author" if author.is_none() => {
                            author = Some(v.to_string());
                        }
                        "dc.identifier.uri" if direct_uri.is_none() && v.starts_with("http") => {
                            direct_uri = Some(v.to_string());
                        }
                        _ => {}
                    }
                }
            }
            let page_url = direct_uri.unwrap_or_else(|| {
                if handle.is_empty() {
                    "https://directory.doabooks.org/".to_string()
                } else {
                    format!("https://directory.doabooks.org/handle/{handle}")
                }
            });
            hits.push(SearchHit {
                title: sanitize_external_text(name, 240),
                url: page_url,
                snippet: sanitize_external_text(
                    if abstract_txt.is_empty() {
                        "Peer-reviewed open-access book via DOAB"
                    } else {
                        &abstract_txt
                    },
                    500,
                ),
                source: "doab".to_string(),
                category: "open_textbook".to_string(),
                published_at: None,
                author,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
        if !hits.is_empty() {
            return Ok(hits);
        }
    }

    // Fallback to OpenAlex peer-reviewed open-access books.
    search_openalex(client, query, limit, true).await
}

/// Generic user-configured catalog connector (OPDS/Atom XML, OpenSearch JSON, or HTML record catalogs).
/// Ships with zero hardcoded third-party catalog domains; users supply their own endpoints via
/// `LSS_CATALOG_URLS` or `[search].custom_catalog_urls`. Never bypasses anti-bot challenges.
/// Falls back cleanly to Open Library when no custom catalog URL is configured or reachable.
pub async fn search_custom_catalogs(
    client: &Client,
    catalog_urls: &[String],
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    for raw_base in catalog_urls {
        let base = raw_base.trim().trim_end_matches('/');
        if base.is_empty() {
            continue;
        }
        let encoded = urlencoding_component(query);
        let url = if base.contains("{query}") {
            base.replace("{query}", &encoded)
        } else if base.contains('?') {
            format!("{base}&q={encoded}")
        } else {
            format!("{base}/search?q={encoded}")
        };
        let Ok(resp) = client
            .get(&url)
            .timeout(std::time::Duration::from_millis(2800))
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let Ok(body) = resp.text().await else {
            continue;
        };
        let lower = body.to_ascii_lowercase();
        if lower.contains("cf-turnstile")
            || lower.contains("just a moment")
            || lower.contains("ddos-guard")
        {
            continue;
        }
        let parsed = parse_custom_catalog_response(&body, &ct, base, limit);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    // Clean open-catalog fallback if no custom catalog URL is configured or reachable.
    let mut fallback = search_openlibrary(client, query, limit)
        .await
        .unwrap_or_default();
    for h in &mut fallback {
        h.meta.insert(
            "fallback_reason".to_string(),
            Value::from("no custom catalog configured or reachable; returned Open Library catalog"),
        );
    }
    Ok(fallback)
}

/// Parse OPDS/Atom XML, OpenSearch/catalog JSON, or generic HTML search-result record cards.
pub fn parse_custom_catalog_response(
    body: &str,
    content_type: &str,
    base: &str,
    limit: usize,
) -> Vec<SearchHit> {
    let trimmed = body.trim_start();
    // 1. JSON catalog endpoints
    if (content_type.contains("json") || trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        let arr = val
            .as_array()
            .or_else(|| val.get("results").and_then(|v| v.as_array()))
            .or_else(|| val.get("items").and_then(|v| v.as_array()))
            .or_else(|| val.get("docs").and_then(|v| v.as_array()));
        if let Some(items) = arr {
            let mut hits = Vec::new();
            for item in items.iter().take(limit) {
                let Some(title) = item.get("title").and_then(|v| v.as_str()) else {
                    continue;
                };
                let raw_url = item
                    .get("url")
                    .or_else(|| item.get("link"))
                    .or_else(|| item.get("href"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(base);
                let full_url = resolve_catalog_url(base, raw_url);
                let desc = item
                    .get("description")
                    .or_else(|| item.get("summary"))
                    .or_else(|| item.get("snippet"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                hits.push(SearchHit {
                    title: sanitize_external_text(title, 240),
                    url: full_url,
                    snippet: sanitize_external_text(desc, 400),
                    source: "catalog".to_string(),
                    category: "catalog".to_string(),
                    published_at: None,
                    author: item
                        .get("author")
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    score: 0.0,
                    decisions: BTreeMap::new(),
                    meta: BTreeMap::new(),
                });
            }
            if !hits.is_empty() {
                return hits;
            }
        }
    }

    // 2. OPDS / Atom XML feeds (`<entry>...</entry>`)
    if content_type.contains("xml") || content_type.contains("atom") || trimmed.contains("<entry") {
        let mut hits = Vec::new();
        for chunk in trimmed.split("<entry").skip(1) {
            if hits.len() >= limit {
                break;
            }
            let title = extract_xml_tag(chunk, "title").unwrap_or_default();
            let href = extract_attr_value(chunk, "href")
                .or_else(|| extract_xml_tag(chunk, "id"))
                .unwrap_or_default();
            if title.is_empty() || href.is_empty() {
                continue;
            }
            let summary = extract_xml_tag(chunk, "summary")
                .or_else(|| extract_xml_tag(chunk, "content"))
                .unwrap_or_default();
            hits.push(SearchHit {
                title: sanitize_external_text(&title, 240),
                url: resolve_catalog_url(base, &href),
                snippet: sanitize_external_text(&summary, 400),
                source: "catalog".to_string(),
                category: "catalog".to_string(),
                published_at: extract_xml_tag(chunk, "updated"),
                author: extract_xml_tag(chunk, "name"),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
        if !hits.is_empty() {
            return hits;
        }
    }

    // 3. Generic HTML catalog cards (supports common record-link structures across OPAC/library/archive sites).
    let doc = Html::parse_document(body);
    let link_sel = Selector::parse("a[href]").unwrap();
    let heading_sel = Selector::parse("h1, h2, h3, h4").unwrap();
    let mut hits = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();

    for a in doc.select(&link_sel) {
        if hits.len() >= limit {
            break;
        }
        let href = a.value().attr("href").unwrap_or("").trim();
        if href.is_empty()
            || href.starts_with('#')
            || href.starts_with("javascript:")
            || href.starts_with("mailto:")
        {
            continue;
        }
        let is_record_path = href.contains("/item/")
            || href.contains("/book/")
            || href.contains("/ebooks/")
            || href.contains("/record/")
            || href.contains("/works/")
            || href.contains("/details/")
            || href.contains("/md5/")
            || a.select(&heading_sel).next().is_some();
        if !is_record_path {
            continue;
        }
        let full_url = resolve_catalog_url(base, href);
        if !seen_urls.insert(full_url.clone()) {
            continue;
        }
        let title_raw = a
            .select(&heading_sel)
            .next()
            .map(|h| h.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_else(|| a.text().collect::<Vec<_>>().join(" "));
        let title = sanitize_external_text(
            title_raw
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim(),
            240,
        );
        if title.len() < 3 {
            continue;
        }
        let raw_text = a.text().collect::<Vec<_>>().join(" ");
        let snippet = sanitize_external_text(
            raw_text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim(),
            400,
        );
        let mut meta = BTreeMap::new();
        if let Some(record_id) = href
            .split('/')
            .rev()
            .find(|seg| !seg.is_empty())
            .map(|s| s.split(['?', '#']).next().unwrap_or(s))
        {
            meta.insert("record_id".to_string(), Value::from(record_id));
        }
        hits.push(SearchHit {
            title,
            url: full_url,
            snippet,
            source: "catalog".to_string(),
            category: "catalog".to_string(),
            published_at: None,
            author: None,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

fn resolve_catalog_url(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    if let Ok(b) = url::Url::parse(base)
        && let Ok(joined) = b.join(href)
    {
        return joined.to_string();
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        href.trim_start_matches('/')
    )
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after = &xml[start + open.len()..];
    let gt = after.find('>')?;
    let inner = &after[gt + 1..];
    let end = inner.find(&close)?;
    let clean = inner[..end]
        .trim()
        .trim_start_matches("<![CDATA[")
        .trim_end_matches("]]>")
        .trim();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_string())
    }
}

fn extract_attr_value(xml: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = xml.find(&needle)?;
    let rest = &xml[start + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

pub(super) fn first_string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .find(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decodes_openalex_inverted_index_abstract() {
        let idx = json!({
            "Liquid": [0],
            "decision": [1],
            "models": [2],
            "are": [3],
            "fast.": [4]
        });
        assert_eq!(
            decode_openalex_abstract(&idx).as_deref(),
            Some("Liquid decision models are fast.")
        );
    }

    #[test]
    fn parses_gutenberg_and_custom_catalog_records() {
        let gut = json!({
            "results": [{
                "id": 1342,
                "title": "Pride and Prejudice",
                "authors": [{"name": "Austen, Jane"}],
                "download_count": 50000,
                "subjects": ["England -- Fiction"],
                "formats": {
                    "application/epub+zip": "https://www.gutenberg.org/ebooks/1342.epub3.images"
                }
            }]
        });
        let g_hits = parse_gutenberg_json(&gut, 5);
        assert_eq!(g_hits.len(), 1);
        assert_eq!(
            g_hits[0].meta.get("epub_url").and_then(|v| v.as_str()),
            Some("https://www.gutenberg.org/ebooks/1342.epub3.images")
        );

        let html = r#"
        <html><body>
          <a href="/record/0123456789abcdef0123456789abcdef">
            <h3>Linear Algebra Done Right</h3>
            <div>English [en], pdf, 4.2MB</div>
          </a>
        </body></html>
        "#;
        let hits =
            parse_custom_catalog_response(html, "text/html", "https://catalog.example.org", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Linear Algebra Done Right");
        assert_eq!(
            hits[0].meta.get("record_id").and_then(|v| v.as_str()),
            Some("0123456789abcdef0123456789abcdef")
        );

        let opds = r#"<feed><entry><title>Open Textbook</title><link href="/ebooks/42.epub"/><summary>Public domain math</summary></entry></feed>"#;
        let opds_hits = parse_custom_catalog_response(
            opds,
            "application/atom+xml",
            "https://opds.example.org",
            5,
        );
        assert_eq!(opds_hits.len(), 1);
        assert_eq!(opds_hits[0].url, "https://opds.example.org/ebooks/42.epub");
    }
}

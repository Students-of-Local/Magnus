//! Direct record searches. Empty results and errors never start a web search.
use super::knowledge::first_string;
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) async fn search(
    source: &str,
    query: &str,
    limit: usize,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    let query = urlencoding_component(query);
    let rows = limit.clamp(1, 25);
    let (url, path) = match source {
        "crossref" => (
            format!(
                "https://api.crossref.org/works?query.bibliographic={query}&filter=type:journal-article&select=title,DOI,container-title,published,author,type&rows={rows}"
            ),
            "/message/items",
        ),
        "federal_register" => (
            format!(
                "https://www.federalregister.gov/api/v1/documents.json?conditions%5Bterm%5D={query}&per_page={rows}"
            ),
            "/results",
        ),
        _ => {
            return Err(LssError::InvalidArgument {
                field: "source".into(),
                message: "unknown record source".into(),
            });
        }
    };
    let upstream = |message| LssError::Upstream {
        provider: source.into(),
        message,
    };
    let response = fetch(url)
        .await
        .map_err(|_| upstream("record request failed".into()))?;
    if !(200..300).contains(&response.status) {
        return Err(upstream(format!("HTTP {}", response.status)));
    }
    let malformed = || LssError::Parse {
        source_name: source.into(),
        message: "invalid record response".into(),
    };
    let val: Value = serde_json::from_slice(&response.bytes).map_err(|_| malformed())?;
    let items = val
        .pointer(path)
        .and_then(Value::as_array)
        .ok_or_else(malformed)?;
    Ok(items
        .iter()
        .take(rows)
        .filter_map(|item| record(source, item))
        .take(limit)
        .collect())
}

fn record(source: &str, item: &Value) -> Option<SearchHit> {
    let field = |path| {
        first_string(item.pointer(path))
            .map(|s| sanitize_external_text(&s, 240))
            .filter(|s| !s.trim().is_empty())
    };
    let title = field("/title")?;
    let mut meta = BTreeMap::new();
    let (url, category, snippet, published_at, author) = if source == "crossref" {
        if item["type"] != "journal-article" {
            return None;
        }
        let doi = item["DOI"].as_str()?;
        let (prefix, suffix) = doi.strip_prefix("10.")?.split_once('/')?;
        if !(4..=9).contains(&prefix.len())
            || !prefix.bytes().all(|b| b.is_ascii_digit())
            || matches!(suffix, "" | "." | "..")
            || doi.len() > 512
            || doi.chars().any(char::is_whitespace)
            || sanitize_external_text(doi, 512) != doi
        {
            return None;
        }
        let url = format!(
            "https://doi.org/10.{prefix}/{}",
            urlencoding_component(suffix)
        );
        let journal = field("/container-title");
        if let Some(j) = &journal {
            meta.insert("journal".into(), Value::from(j.as_str()));
        }
        meta.insert("doi".into(), doi.into());
        let year = item
            .pointer("/published/date-parts/0/0")
            .and_then(Value::as_u64)
            .filter(|year| (1000..=9999).contains(year))
            .map(|y| y.to_string());
        let author = field("/author/0/family").or_else(|| field("/author/0/name"));
        (
            url,
            "paper",
            format!("{} DOI {doi}", journal.unwrap_or_default()),
            year,
            author,
        )
    } else {
        let id = item["document_number"].as_str()?;
        if id.is_empty()
            || id.len() > 48
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        let url = item["html_url"].as_str()?;
        let parsed = url::Url::parse(url).ok()?;
        if !url.starts_with("https://www.federalregister.gov/documents/")
            || url.len() > 2048
            || parsed.path_segments()?.nth(4) != Some(id)
            || parsed.as_str() != url
        {
            return None;
        }
        let day = parsed
            .path_segments()?
            .skip(1)
            .take(3)
            .collect::<Vec<_>>()
            .join("/");
        let parsed_day = chrono::NaiveDate::parse_from_str(&day, "%Y/%m/%d").ok()?;
        if parsed_day.format("%Y/%m/%d").to_string() != day {
            return None;
        }
        meta.insert("document_number".into(), id.into());
        if let Some(kind) = field("/type") {
            meta.insert("document_type".into(), kind.into());
        }
        let date = field("/publication_date")
            .filter(|day| chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").is_ok());
        if let Some(day) = &date {
            let pdf = format!("https://www.govinfo.gov/content/pkg/FR-{day}/pdf/{id}.pdf");
            if item["pdf_url"] == pdf {
                meta.insert("pdf_url".into(), pdf.into());
            }
        }
        let snippet = field("/abstract").unwrap_or_else(|| format!("Federal Register {id}"));
        (
            url.to_string(),
            "primary_document",
            snippet,
            date,
            field("/agencies/0/name"),
        )
    };
    Some(SearchHit {
        title,
        url,
        snippet: sanitize_external_text(&snippet, 500),
        source: format!("builtin:{source}"),
        category: category.into(),
        published_at,
        author,
        score: 0.0,
        decisions: BTreeMap::new(),
        meta,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{SearchOptions, expand_sources, knowledge::parse_loc_json};
    use serde_json::json;

    fn body(data: Value) -> Result<FetchedBody> {
        Ok(FetchedBody {
            final_url: String::new(),
            status: 200,
            content_type: "application/json".into(),
            bytes: data.to_string().into_bytes(),
        })
    }

    #[tokio::test]
    async fn presets_make_one_direct_request_and_never_retry_elsewhere() {
        let expand = |names: &[String]| expand_sources(names, &Default::default());
        for names in [
            SearchOptions::default().sources.as_slice(),
            &["all".into(), "papers".into(), "archives".into()],
        ] {
            assert!(
                expand(names).iter().all(|s| !matches!(
                    s.as_str(),
                    "builtin:crossref" | "builtin:federal_register"
                ))
            );
        }
        for (preset, src, host, empty) in [
            (
                "builtin:crossref",
                "crossref",
                "api.crossref.org",
                json!({"message":{"items":[]}}),
            ),
            (
                "builtin:federal_register",
                "federal_register",
                "www.federalregister.gov",
                json!({"results":[]}),
            ),
        ] {
            assert_eq!(expand(&[preset.into()]), [preset]);
            assert_ne!(
                super::super::custom_sources::normalize_source_name(preset).unwrap(),
                preset
            );
            for old in ["journals", "records", "crossref", "federal_register"] {
                assert!(
                    !expand(&[old.into()])
                        .iter()
                        .any(|s| s.starts_with("builtin:"))
                );
            }
            let mut calls = Vec::new();
            let hits = search(src, "snow & rain", 100, async |url| {
                calls.push(url);
                body(empty)
            })
            .await
            .unwrap();
            assert!(hits.is_empty());
            assert_eq!(calls.len(), 1);
            let url = url::Url::parse(&calls[0]).unwrap();
            assert_eq!(url.host_str(), Some(host));
            let param = if src == "crossref" {
                "query.bibliographic"
            } else {
                "conditions[term]"
            };
            assert!(
                url.query_pairs()
                    .any(|(k, v)| k == param && v == "snow & rain")
            );
            assert!(
                search(src, "q", 1, async |_| {
                    let mut r = body(json!({"results":[],"message":{"items":[]}}))?;
                    r.status = 429;
                    Ok(r)
                })
                .await
                .is_err()
            );
            assert!(calls[0].ends_with("=25"));
            let err = search(src, "private query", 1, async |url| {
                Err(LssError::Config(url))
            })
            .await
            .unwrap_err();
            assert!(!err.to_string().contains("private"));
            assert!(
                search(src, "test", 1, async |_| body(json!({"results":false})))
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn records_use_real_identifiers_and_whitelisted_links() {
        let hits = search("crossref","balloon",3,async |url| {
            assert!(url.contains("filter=type:journal-article"));
            body(json!({"message":{"items":[null,{"title":["junk"],"type":"journal-article","DOI":"bad"},
                {"title":["Balloon\u{200b} flights"],"type":"journal-article","DOI":"10.1234/t#1",
                 "published":{"date-parts":[[2025,3]]},"container-title":["Journal"],"author":[{"family":"Jones"}]}]}}))
        }).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Balloon flights");
        assert_eq!(hits[0].url, "https://doi.org/10.1234/t%231");
        assert_eq!(hits[0].meta["journal"], "Journal");
        assert_eq!(hits[0].published_at.as_deref(), Some("2025"));
        let mut mirror = hits[0].clone();
        mirror.source = "web".into();
        mirror.meta.clear();
        mirror.url.push_str("?utm_source=mirror");
        let merged = super::super::fuse_rrf_for_query("balloon", vec![vec![mirror], hits], false);
        assert_eq!(merged[0].url, "https://doi.org/10.1234/t%231");
        assert!(merged[0].source.contains("builtin:crossref"));
        assert_eq!(merged[0].meta["doi"], "10.1234/t#1");
        let doc = json!({"title":"Airworthiness Directives","type":"Rule","document_number":"2025-19532",
            "publication_date":"2025-10-10","html_url":"https://www.federalregister.gov/documents/2025/10/10/2025-19532/airworthiness-directives",
            "pdf_url":"https://www.govinfo.gov/content/pkg/FR-2025-10-10/pdf/2025-19532.pdf"});
        let hits = search("federal_register", "balloon", 1, async |_| {
            body(json!({"results":[doc,doc]}))
        })
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].meta["pdf_url"], doc["pdf_url"]);
        assert_eq!(hits[0].meta["document_number"], "2025-19532");
        let mut mirror = hits[0].clone();
        mirror.source = "web".into();
        mirror.meta.clear();
        mirror.url.push_str("?utm_source=x");
        for lists in [
            vec![vec![mirror.clone()], hits.clone()],
            vec![hits, vec![mirror]],
        ] {
            let fused = super::super::fuse_rrf_for_query("airworthiness", lists, false);
            assert_eq!(fused.len(), 1);
            assert_eq!(fused[0].meta["document_number"], "2025-19532");
            assert_eq!(fused[0].url, doc["html_url"]);
        }
        let mut bad = doc;
        bad["html_url"] =
            "https://www.federalregister.gov/documents/foo/bar/baz/2025-19532/example".into();
        assert!(record("federal_register", &bad).is_none());
        bad["html_url"] =
            "https://www.federalregister.gov.example.org/documents/2025/10/10/2025-19532/".into();
        assert!(record("federal_register", &bad).is_none());
    }

    #[test]
    fn loc_distinguishes_catalog_fields_from_the_call_number() {
        let hits = parse_loc_json(
            &json!({"results":[{"url":"file:///tmp/bad"},
            {"id":"https://www.loc.gov/item/abc/","shelf_id":"sortkey","partof_collection":["Prints"],
             "number_lccn":["abc"],"item":{"call_number":["LC 123"],"created_published":["ca. 1900"]}},
            {"url":"https://www.loc.gov/item/def/","shelf_id":"sortkey"}]}),
            3,
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].meta["item_id"], hits[0].url);
        assert_eq!(hits[0].meta["call_number"], "LC 123");
        assert_eq!(hits[0].meta["collection"], "Prints");
        assert_eq!(hits[0].published_at.as_deref(), Some("ca. 1900"));
        assert!(!hits[1].meta.contains_key("call_number"));
    }
}

#[cfg(test)]
#[path = "records_test.rs"]
mod canonical_tests;

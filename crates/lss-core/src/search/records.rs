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
#[path = "records_test.rs"]
mod tests;

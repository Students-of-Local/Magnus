use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

/// Query one or more SearXNG instances (JSON API) with automatic failover.
pub async fn search_searxng(
    client: &Client,
    instances: &[String],
    query: &str,
    limit: usize,
    categories: Option<&str>,
    time_range: Option<&str>,
) -> Result<Vec<SearchHit>> {
    if instances.is_empty() {
        return Err(LssError::Config(
            "no SearXNG instances configured; set LSS_SEARXNG_URLS or [search].searxng_urls"
                .to_string(),
        ));
    }

    let mut last_err = String::new();
    for base in instances {
        let mut url = format!(
            "{}/search?q={}&format=json",
            base.trim_end_matches('/'),
            urlencoding_component(query)
        );
        if let Some(cat) = categories.filter(|s| !s.is_empty()) {
            url.push_str(&format!("&categories={}", urlencoding_component(cat)));
        }
        if let Some(tr) = time_range.filter(|s| !s.is_empty()) {
            url.push_str(&format!("&time_range={}", urlencoding_component(tr)));
        }

        match client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                let val: Value = resp.json().await.map_err(|e| LssError::Parse {
                    source_name: "searxng".to_string(),
                    message: e.to_string(),
                })?;
                return Ok(parse_searxng_json(&val, limit));
            }
            Ok(resp) => {
                last_err = format!("{base} returned HTTP {}", resp.status());
            }
            Err(e) => {
                last_err = format!("{base}: {e}");
            }
        }
    }

    Err(LssError::Upstream {
        provider: "searxng".to_string(),
        message: last_err,
    })
}

pub fn parse_searxng_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let Some(results) = val.get("results").and_then(|r| r.as_array()) else {
        return hits;
    };
    for item in results.iter().take(limit) {
        let Some(u) = item.get("url").and_then(|v| v.as_str()) else {
            continue;
        };
        let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(u);
        let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let mut meta = BTreeMap::new();
        if let Some(engines) = item.get("engines") {
            meta.insert("engines".to_string(), engines.clone());
        }
        hits.push(SearchHit {
            title: sanitize_external_text(title, 240),
            url: u.to_string(),
            snippet: sanitize_external_text(content, 500),
            source: "searxng".to_string(),
            category: item
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("web")
                .to_string(),
            published_at: item
                .get("publishedDate")
                .and_then(|v| v.as_str())
                .map(String::from),
            author: None,
            score: item.get("score").and_then(|v| v.as_f64()).unwrap_or(0.0),
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

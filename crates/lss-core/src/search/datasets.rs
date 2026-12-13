use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

fn extract_tag_value(tags: &[String], prefix: &str) -> Option<String> {
    tags.iter()
        .find_map(|t| t.strip_prefix(prefix).map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_tags(item: &Value) -> Vec<String> {
    item.get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| sanitize_external_text(s, 80))
                .collect()
        })
        .unwrap_or_default()
}

/// Search Hugging Face Datasets Hub public API with license, downloads, likes, gated flag, and size tags.
pub async fn search_huggingface_datasets(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://huggingface.co/api/datasets?search={}&sort=downloads&direction=-1&limit={}&full=true",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "huggingface".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "huggingface".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "huggingface".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_hf_datasets_json(&val, limit))
}

pub fn parse_hf_datasets_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let Some(items) = val.as_array() else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in items {
        if hits.len() >= limit {
            break;
        }
        let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let repo_id = sanitize_external_text(raw_id.trim(), 180);
        if repo_id.is_empty() {
            continue;
        }
        let author = item
            .get("author")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 80))
            .or_else(|| repo_id.split('/').next().map(str::to_string));
        let downloads = item.get("downloads").and_then(Value::as_u64).unwrap_or(0);
        let likes = item.get("likes").and_then(Value::as_u64).unwrap_or(0);
        let gated = match item.get("gated") {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
            _ => false,
        };
        let tags = extract_tags(item);
        let license = extract_tag_value(&tags, "license:");
        let size_cat = extract_tag_value(&tags, "size_categories:");
        let task_cat = extract_tag_value(&tags, "task_categories:");
        let raw_desc = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let desc = sanitize_external_text(
            &raw_desc.split_whitespace().collect::<Vec<_>>().join(" "),
            260,
        );
        let published_at = item
            .get("lastModified")
            .or_else(|| item.get("createdAt"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 40));

        let mut parts = Vec::new();
        if let Some(ref lic) = license {
            parts.push(format!("license={lic}"));
        }
        if let Some(ref sz) = size_cat {
            parts.push(format!("size={sz}"));
        }
        if let Some(ref tc) = task_cat {
            parts.push(format!("task={tc}"));
        }
        parts.push(format!("downloads={downloads}"));
        parts.push(format!("likes={likes}"));
        if gated {
            parts.push("gated=true".to_string());
        }
        let snippet = if desc.is_empty() {
            parts.join(" | ")
        } else {
            format!("{} | {}", parts.join(" | "), desc)
        };

        let mut meta = BTreeMap::new();
        meta.insert("repo_id".to_string(), Value::from(repo_id.clone()));
        meta.insert("downloads".to_string(), Value::from(downloads));
        meta.insert("likes".to_string(), Value::from(likes));
        meta.insert("gated".to_string(), Value::from(gated));
        if let Some(lic) = license {
            meta.insert("license".to_string(), Value::from(lic));
        }
        if let Some(sz) = size_cat {
            meta.insert("size_category".to_string(), Value::from(sz));
        }
        if let Some(tc) = task_cat {
            meta.insert("task_category".to_string(), Value::from(tc));
        }

        hits.push(SearchHit {
            title: repo_id.clone(),
            url: format!("https://huggingface.co/datasets/{repo_id}"),
            snippet,
            source: "huggingface".to_string(),
            category: "dataset".to_string(),
            published_at,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// Search Hugging Face Models Hub public API with pipeline tag, license, downloads, likes, and gated status.
pub async fn search_huggingface_models(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://huggingface.co/api/models?search={}&sort=downloads&direction=-1&limit={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "hf_models".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "hf_models".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "hf_models".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_hf_models_json(&val, limit))
}

pub fn parse_hf_models_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let Some(items) = val.as_array() else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in items {
        if hits.len() >= limit {
            break;
        }
        let Some(raw_id) = item
            .get("id")
            .or_else(|| item.get("modelId"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let repo_id = sanitize_external_text(raw_id.trim(), 180);
        if repo_id.is_empty() {
            continue;
        }
        let author = repo_id.split('/').next().map(str::to_string);
        let downloads = item.get("downloads").and_then(Value::as_u64).unwrap_or(0);
        let likes = item.get("likes").and_then(Value::as_u64).unwrap_or(0);
        let pipeline = item
            .get("pipeline_tag")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 60));
        let library = item
            .get("library_name")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 60));
        let tags = extract_tags(item);
        let license = extract_tag_value(&tags, "license:");
        let gated = match item.get("gated") {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => !s.is_empty() && !s.eq_ignore_ascii_case("false"),
            _ => false,
        };
        let published_at = item
            .get("createdAt")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 40));

        let mut parts = Vec::new();
        if let Some(ref p) = pipeline {
            parts.push(format!("pipeline={p}"));
        }
        if let Some(ref lib) = library {
            parts.push(format!("library={lib}"));
        }
        if let Some(ref lic) = license {
            parts.push(format!("license={lic}"));
        }
        parts.push(format!("downloads={downloads}"));
        parts.push(format!("likes={likes}"));
        if gated {
            parts.push("gated=true".to_string());
        }

        let mut meta = BTreeMap::new();
        meta.insert("repo_id".to_string(), Value::from(repo_id.clone()));
        meta.insert("downloads".to_string(), Value::from(downloads));
        meta.insert("likes".to_string(), Value::from(likes));
        meta.insert("gated".to_string(), Value::from(gated));
        if let Some(lic) = license {
            meta.insert("license".to_string(), Value::from(lic));
        }
        if let Some(p) = pipeline {
            meta.insert("pipeline_tag".to_string(), Value::from(p));
        }
        if let Some(lib) = library {
            meta.insert("library_name".to_string(), Value::from(lib));
        }

        hits.push(SearchHit {
            title: repo_id.clone(),
            url: format!("https://huggingface.co/{repo_id}"),
            snippet: parts.join(" | "),
            source: "hf_models".to_string(),
            category: "model".to_string(),
            published_at,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

fn strip_html_compact(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Search Zenodo open-science datasets (DOI, SPDX license, creators, download counts).
pub async fn search_zenodo_datasets(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://zenodo.org/api/records?q={}&type=dataset&sort=bestmatch&size={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "zenodo".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "zenodo".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "zenodo".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_zenodo_json(&val, limit))
}

pub fn parse_zenodo_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let Some(records) = val
        .get("hits")
        .and_then(|h| h.get("hits"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for rec in records {
        if hits.len() >= limit {
            break;
        }
        let md = rec.get("metadata");
        let title = md
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 220))
            .unwrap_or_default();
        let url = rec
            .get("links")
            .and_then(|l| l.get("self_html").or_else(|| l.get("html")))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if title.is_empty() || url.is_empty() {
            continue;
        }
        let doi = rec
            .get("doi")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 80));
        let license = md
            .and_then(|m| m.get("license"))
            .and_then(|l| l.get("id"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 60));
        let access_right = md
            .and_then(|m| m.get("access_right"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 30));
        let published_at = md
            .and_then(|m| m.get("publication_date"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 30));
        let author = md
            .and_then(|m| m.get("creators"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 100));
        let downloads = rec
            .get("stats")
            .and_then(|s| s.get("downloads"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let desc = md
            .and_then(|m| m.get("description"))
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(&strip_html_compact(s), 260))
            .unwrap_or_default();

        let mut parts = Vec::new();
        if let Some(ref lic) = license {
            parts.push(format!("license={lic}"));
        }
        if let Some(ref ar) = access_right {
            parts.push(format!("access={ar}"));
        }
        if let Some(ref d) = doi {
            parts.push(format!("doi={d}"));
        }
        if downloads > 0 {
            parts.push(format!("downloads={downloads}"));
        }
        let snippet = if desc.is_empty() {
            parts.join(" | ")
        } else {
            format!("{} | {}", parts.join(" | "), desc)
        };

        let mut meta = BTreeMap::new();
        if let Some(d) = doi {
            meta.insert("doi".to_string(), Value::from(d));
        }
        if let Some(lic) = license {
            meta.insert("license".to_string(), Value::from(lic));
        }
        if let Some(ar) = access_right {
            meta.insert("access_right".to_string(), Value::from(ar));
        }
        meta.insert("downloads".to_string(), Value::from(downloads));

        hits.push(SearchHit {
            title,
            url,
            snippet,
            source: "zenodo".to_string(),
            category: "dataset".to_string(),
            published_at,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// Search Harvard Dataverse open academic dataset repository (DOI, subjects, dataverse host).
pub async fn search_harvard_dataverse(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://dataverse.harvard.edu/api/search?q={}&type=dataset&per_page={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "dataverse".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "dataverse".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "dataverse".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_dataverse_json(&val, limit))
}

pub fn parse_dataverse_json(val: &Value, limit: usize) -> Vec<SearchHit> {
    let Some(items) = val
        .get("data")
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for item in items {
        if hits.len() >= limit {
            break;
        }
        let title = item
            .get("name")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 220))
            .unwrap_or_default();
        let url = item
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if title.is_empty() || url.is_empty() {
            continue;
        }
        let doi = item
            .get("global_id")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 80));
        let published_at = item
            .get("published_at")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 40));
        let author = item
            .get("authors")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 100))
            .or_else(|| {
                item.get("name_of_dataverse")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_external_text(s, 100))
            });
        let desc = item
            .get("description")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(&strip_html_compact(s), 260))
            .unwrap_or_default();
        let subjects: Vec<String> = item
            .get("subjects")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| sanitize_external_text(s, 40))
                    .collect()
            })
            .unwrap_or_default();

        let mut parts = Vec::new();
        if let Some(ref d) = doi {
            parts.push(format!("doi={d}"));
        }
        if !subjects.is_empty() {
            parts.push(format!("subjects={}", subjects.join(", ")));
        }
        let snippet = if desc.is_empty() {
            parts.join(" | ")
        } else if parts.is_empty() {
            desc
        } else {
            format!("{} | {}", parts.join(" | "), desc)
        };

        let mut meta = BTreeMap::new();
        if let Some(d) = doi {
            meta.insert("doi".to_string(), Value::from(d));
        }
        if !subjects.is_empty() {
            meta.insert("subjects".to_string(), Value::from(subjects));
        }

        hits.push(SearchHit {
            title,
            url,
            snippet,
            source: "dataverse".to_string(),
            category: "dataset".to_string(),
            published_at,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_hf_datasets_extracts_license_size_and_gated() {
        let payload = json!([
            {
                "id": "open-thoughts/OpenThoughts3-1.2M",
                "author": "open-thoughts",
                "downloads": 182400,
                "likes": 910,
                "gated": false,
                "lastModified": "2026-10-12T00:00:00Z",
                "description": "Filtered reasoning traces with Apache-2.0 license.",
                "tags": ["license:apache-2.0", "size_categories:1M<n<10M", "task_categories:text-generation"]
            },
            {
                "id": "bigcode/the-stack-v2-dedup",
                "author": "bigcode",
                "downloads": 95000,
                "likes": 512,
                "gated": "manual",
                "tags": ["license:other"]
            }
        ]);
        let hits = parse_hf_datasets_json(&payload, 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "open-thoughts/OpenThoughts3-1.2M");
        assert_eq!(
            hits[0].url,
            "https://huggingface.co/datasets/open-thoughts/OpenThoughts3-1.2M"
        );
        assert_eq!(hits[0].meta["license"], "apache-2.0");
        assert_eq!(hits[0].meta["size_category"], "1M<n<10M");
        assert_eq!(hits[0].meta["gated"], false);
        assert_eq!(hits[1].meta["gated"], true);
        assert!(hits[1].snippet.contains("gated=true"));
    }

    #[test]
    fn parse_hf_models_extracts_pipeline_and_license() {
        let payload = json!([
            {
                "id": "mistralai/Ministral-3-3B-Reasoning-2512",
                "downloads": 420000,
                "likes": 1200,
                "pipeline_tag": "text-generation",
                "library_name": "transformers",
                "gated": false,
                "tags": ["license:apache-2.0", "reasoning"]
            }
        ]);
        let hits = parse_hf_models_json(&payload, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].url,
            "https://huggingface.co/mistralai/Ministral-3-3B-Reasoning-2512"
        );
        assert_eq!(hits[0].meta["pipeline_tag"], "text-generation");
        assert_eq!(hits[0].meta["license"], "apache-2.0");
        assert_eq!(hits[0].category, "model");
    }

    #[test]
    fn parse_zenodo_datasets_extracts_doi_and_license() {
        let payload = json!({
            "hits": {
                "hits": [
                    {
                        "doi": "10.5281/zenodo.1234567",
                        "links": {"self_html": "https://zenodo.org/records/1234567"},
                        "stats": {"downloads": 4321},
                        "metadata": {
                            "title": "Human Hand Kinematics Mesh Dataset",
                            "description": "<p>High-resolution <b>3D</b> articulated hand meshes.</p>",
                            "publication_date": "2026-06-01",
                            "access_right": "open",
                            "license": {"id": "cc-by-4.0"},
                            "creators": [{"name": "Curie, M."}]
                        }
                    }
                ]
            }
        });
        let hits = parse_zenodo_json(&payload, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].meta["doi"], "10.5281/zenodo.1234567");
        assert_eq!(hits[0].meta["license"], "cc-by-4.0");
        assert_eq!(hits[0].author.as_deref(), Some("Curie, M."));
        assert!(
            hits[0]
                .snippet
                .contains("High-resolution 3D articulated hand meshes.")
        );
    }

    #[test]
    fn parse_dataverse_extracts_doi_and_subjects() {
        let payload = json!({
            "data": {
                "items": [
                    {
                        "name": "Open Economics Replication Data",
                        "url": "https://doi.org/10.7910/DVN/ABCDEF",
                        "global_id": "doi:10.7910/DVN/ABCDEF",
                        "published_at": "2026-04-10T12:00:00Z",
                        "authors": ["Smith, A."],
                        "subjects": ["Social Sciences", "Economics"],
                        "description": "Panel microdata for empirical replication."
                    }
                ]
            }
        });
        let hits = parse_dataverse_json(&payload, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].meta["doi"], "doi:10.7910/DVN/ABCDEF");
        assert!(hits[0].snippet.contains("Economics"));
    }
}

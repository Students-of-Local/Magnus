//! Retrieve a public community sample, then search it locally.
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

pub(crate) fn explicit(raw: &[String]) -> bool {
    raw.iter()
        .any(|s| s.trim().to_ascii_lowercase().starts_with("reddit:"))
}

fn valid(s: &str) -> bool {
    (2..=21).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn bad() -> LssError {
    LssError::InvalidArgument {
        field: "reddit".into(),
        message: "Use reddit:NAME alone with search words or * to browse.".into(),
    }
}
fn failed() -> LssError {
    LssError::Upstream {
        provider: "reddit_archive".into(),
        message: "Community archive unavailable or inconsistent. Coverage is incomplete.".into(),
    }
}

pub(super) fn check(raw: &[String], q: &str) -> Result<()> {
    if explicit(raw)
        && (raw.len() != 1
            || !valid(&raw[0].trim()["reddit:".len()..])
            || (q.trim() != "*" && !q.chars().any(char::is_alphanumeric)))
    {
        return Err(bad());
    }
    Ok(())
}

pub(super) fn inferred(raw: &[String], query: &str, private: bool) -> Option<String> {
    if private
        || raw.len() != 1
        || !raw[0].trim().eq_ignore_ascii_case("reddit")
        || query.len() > 48
    {
        return None;
    }
    let name = query
        .split_whitespace()
        .collect::<String>()
        .to_ascii_lowercase();
    valid(&name).then_some(name)
}

fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

// Center the excerpt on visible matches, including a word late in a long line.
fn excerpt(body: &str, terms: &HashSet<String>) -> String {
    let tokens = body.split_whitespace().collect::<Vec<_>>();
    let start = tokens
        .iter()
        .position(|w| !terms.is_disjoint(&words(w)))
        .unwrap_or(0);
    let prefix = tokens[..start]
        .iter()
        .rev()
        .take(8)
        .take_while(|s| s.len() <= 16)
        .count();
    tokens[start - prefix..].join(" ")
}

pub(super) async fn sample(
    name: &str,
    query: &str,
    limit: usize,
    inferred: bool,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    if !valid(name) {
        return Err(bad());
    }
    let url = format!(
        "https://arctic-shift.photon-reddit.com/api/posts/search?subreddit={name}&limit=100&fields=id,subreddit,title,selftext,score,num_comments,created_utc"
    );
    let response = fetch(url.clone()).await.map_err(|_| failed())?;
    if response.status != 200 || response.final_url != url {
        return Err(failed());
    }
    let json: Value = serde_json::from_slice(&response.bytes).map_err(|_| failed())?;
    let rows = json["data"].as_array().ok_or_else(failed)?;
    if rows.len() > 100 || !json["error"].is_null() {
        return Err(failed());
    }
    let terms = words(query);
    let mut valid_row = false;
    let mut ranked = Vec::new();
    for row in rows {
        let Some(sub) = row["subreddit"]
            .as_str()
            .filter(|s| s.eq_ignore_ascii_case(name))
        else {
            continue;
        };
        let Some(id) = row["id"].as_str().filter(|s| {
            (2..=12).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric())
        }) else {
            continue;
        };
        let Some(raw_title) = row["title"].as_str() else {
            continue;
        };
        let title = sanitize_external_text(raw_title.trim(), 300);
        if title.is_empty() || matches!(title.as_str(), "[deleted]" | "[removed]") {
            continue;
        }
        valid_row = true;
        let body = match row["selftext"].as_str().unwrap_or("").trim() {
            "[deleted]" | "[removed]" => String::new(),
            raw => sanitize_external_text(raw, 40_000),
        };
        let heading = words(&title);
        let text = words(&body);
        let in_title = terms.intersection(&heading).count();
        let matches = terms
            .iter()
            .filter(|t| heading.contains(*t) || text.contains(*t))
            .count();
        if matches == 0 && !inferred && query.trim() != "*" {
            continue;
        }
        let mut meta = BTreeMap::from([
            ("subreddit".into(), Value::from(format!("r/{sub}"))),
            (
                "reddit_mode".into(),
                Value::from(if inferred {
                    "inferred_community"
                } else {
                    "community_sample"
                }),
            ),
            ("archive".into(), Value::from("Arctic Shift")),
            ("sample_size".into(), Value::from(rows.len())),
        ]);
        if let Some(n) = row["num_comments"].as_u64() {
            meta.insert("comments".into(), n.into());
        }
        if let Some(n) = row["score"].as_i64() {
            meta.insert("score".into(), n.into());
        }
        let context = excerpt(&body, &terms);
        let label = if inferred {
            "Related community"
        } else {
            "Archive"
        };
        let snippet = format!(
            "{label} r/{sub}. {}",
            sanitize_external_text(context.trim(), 340)
        );
        let hit = SearchHit {
            title,
            url: format!("https://www.reddit.com/r/{sub}/comments/{id}/"),
            snippet,
            source: format!("reddit:{name}"),
            category: "community".into(),
            published_at: row["created_utc"]
                .as_i64()
                .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
                .map(|d| d.to_rfc3339()),
            author: None,
            meta,
            score: 0.,
            decisions: BTreeMap::new(),
        };
        ranked.push((matches, in_title, hit));
    }
    if !rows.is_empty() && !valid_row {
        return Err(failed());
    }
    ranked.sort_by_key(|(matched, title, _)| std::cmp::Reverse((*matched, *title)));
    let mut seen = HashSet::new();
    Ok(ranked
        .into_iter()
        .filter(|(_, _, h)| seen.insert(h.url.to_ascii_lowercase()))
        .take(limit)
        .map(|(_, _, hit)| hit)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn page(url: String, rows: Value) -> Result<FetchedBody> {
        Ok(FetchedBody {
            status: 200,
            final_url: url,
            content_type: "application/json".into(),
            bytes: serde_json::json!({"data":rows}).to_string().into_bytes(),
        })
    }
    #[tokio::test]
    async fn search_only_sends_community_and_rebuilds_thread_links() {
        let rows = serde_json::json!([
            {"subreddit":"elsewhere","id":"a1","title":"quiet switches"},
            {"subreddit":"keys","id":"b1","title":"switches","selftext":"quiet"},
            {"subreddit":"Keys","id":"c1","title":"quiet switches","permalink":"https://wrong.example"},
            {"subreddit":"keys","id":"C1","title":"quiet switches"},
            {"subreddit":"keys","id":"../bad","title":"quiet switches"},
            {"subreddit":"keys","id":"d1","title":"unrelated"}
        ]);
        let hits = sample("keys", "quiet switches", 5, false, async |url| {
            assert!(url.contains("subreddit=keys&"));
            assert!(!url.contains("quiet"));
            page(url, rows)
        })
        .await
        .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://www.reddit.com/r/Keys/comments/c1/");
        assert!(hits[1].snippet.contains("quiet"));
    }
    #[tokio::test]
    async fn invalid_or_wrong_subreddit_cannot_silently_become_no_matches() {
        assert!(
            sample("../bad", "*", 1, false, async |_| panic!())
                .await
                .is_err()
        );
        for rows in [
            Value::Null,
            serde_json::json!([{"subreddit":"wrong","title":"example","id":"a1"}]),
        ] {
            assert!(
                sample("keys", "*", 1, false, async |url| page(url, rows))
                    .await
                    .is_err()
            );
        }
        assert!(
            sample("keys", "*", 1, false, async |url| page(
                url,
                serde_json::json!([])
            ))
            .await
            .unwrap()
            .is_empty()
        );
        let hits = sample("keys", "keyboards", 1, true, async |url| {
            page(
                url,
                serde_json::json!([{"subreddit":"Keys","id":"a1","title":"spring weights"}]),
            )
        })
        .await
        .unwrap();
        assert_eq!(hits[0].meta["reddit_mode"], "inferred_community");
    }
    #[test]
    fn only_direct_public_empty_results_can_use_name_inference() {
        let raw = vec!["reddit".to_string()];
        assert_eq!(
            inferred(&raw, "mechanical keyboards", false).as_deref(),
            Some("mechanicalkeyboards")
        );
        assert_eq!(inferred(&raw, "text", true), None);
        assert_eq!(inferred(&["social".into()], "text", false), None);
        assert_eq!(inferred(&raw, "site:example.org", false), None);
        for names in [
            vec!["reddit:bad/path".into()],
            vec!["reddit:ok".into(), "web".into()],
        ] {
            assert!(check(&names, "words").is_err());
        }
        assert!(check(&["REDDIT:keys".into()], "  ").is_err());
        assert!(check(&["REDDIT:keys".into()], "*").is_ok());
    }

    #[tokio::test]
    async fn full_body_rank_survives_fusion_and_late_duplicates() {
        let rows = serde_json::json!([
            {"subreddit":"keys","id":"a1","title":"quiet"},
            {"subreddit":"keys","id":"b1","title":"test report"},
            {"subreddit":"keys","id":"b1","title":"test report","selftext":format!("{}quiet switches","padding ".repeat(1300))}
        ]);
        let mut hits = sample("keys", "quiet switches", 100, false, async |url| {
            page(url, rows)
        })
        .await
        .unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].snippet.contains("quiet switches"));
        hits[0].snippet.clear();
        let opts = super::super::SearchOptions {
            sources: vec!["reddit:keys".into()],
            ..Default::default()
        };
        let parsed = super::super::operators::ParsedQuery::parse("quiet switches", &[], &[], None);
        let pending = std::iter::once(async move {
            (
                hits,
                crate::types::SourceDiagnostic {
                    source: "reddit:keys".into(),
                    ok: true,
                    hit_count: 2,
                    elapsed_ms: 0,
                    error: None,
                },
            )
        })
        .collect();
        let (ranked, _) = super::super::collect_sources(pending, &parsed, &opts).await;
        assert!(ranked[0].url.ends_with("/b1/"));
    }

    #[tokio::test]
    async fn removed_body_is_not_evidence() {
        let rows = serde_json::json!([{"subreddit":"keys","id":"a1","title":"Report","selftext":"[removed]"}]);
        assert!(
            sample("keys", "removed", 1, false, async |url| page(url, rows))
                .await
                .unwrap()
                .is_empty()
        );
    }
}

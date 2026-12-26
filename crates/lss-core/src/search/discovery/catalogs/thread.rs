//! Anonymous public PR lookups. Match the topic locally, never follow provider links.
use super::super::{clean, pinpoint::github_id};
use super::{LssError, Result, SearchHit, Value, hit, json, repository::PRS};
use regex::Regex;
use std::collections::HashSet;

pub(super) fn query<'a>(source: &str, q: &'a str) -> Option<(&'a str, u32, &'a str)> {
    let (selector, terms) = q
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((q.trim(), ""));
    let (repo, number) = selector.split_once('#')?;
    let n = number.parse::<u32>().ok()?;
    (source == PRS
        && n > 0
        && n.to_string() == number
        && github_id(repo)
        && terms.trim().len() <= 200
        && terms.split_whitespace().count() <= 16
        && !terms.chars().any(char::is_control))
    .then_some((repo, n, terms.trim()))
}

fn invalid() -> LssError {
    LssError::Upstream {
        provider: PRS.into(),
        message: "PR discussion unavailable, inconsistent or beyond the page limit.".into(),
    }
}

fn positive(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0 && *n < 1 << 53)
}

struct Thread<'a> {
    root: String,
    api: String,
    number: u32,
    terms: &'a [Regex],
}

impl Thread<'_> {
    fn record(&self, row: &Value, prefix: &str, parent: &str) -> Option<Option<SearchHit>> {
        let id = positive(&row["id"])?;
        let url = format!("{}#{prefix}{id}", self.root);
        let inline = prefix == "discussion_r";
        let review = prefix == "pullrequestreview-";
        let key = if prefix == "issuecomment-" {
            "issue_url"
        } else {
            "pull_request_url"
        };
        let original = row["html_url"].as_str()?;
        let url = if inline
            && original.eq_ignore_ascii_case(&format!("{}#discussion-diff-{id}", self.root))
        {
            format!("{}#discussion-diff-{id}", self.root)
        } else {
            url
        };
        if !original.eq_ignore_ascii_case(&url) || !row[key].as_str()?.eq_ignore_ascii_case(parent)
        {
            return None;
        }
        let date = row[if review { "submitted_at" } else { "created_at" }].as_str()?;
        chrono::DateTime::parse_from_rfc3339(date).ok()?;
        let author = match row.get("user")? {
            Value::Null => None,
            u => Some(clean(u["login"].as_str()?, 100)),
        };
        let mut title = format!("#{} ", self.number);
        let mut reply = None;
        if inline {
            let path = row["path"].as_str()?;
            if path.is_empty()
                || path.chars().any(char::is_control)
                || path.len() > 340
                || clean(path, 340) != path
            {
                return None;
            }
            title.push_str(path);
            if !row["line"].is_null() {
                title.push_str(&format!(" line {}", positive(&row["line"])?));
            } else if !row["original_line"].is_null() {
                title.push_str(&format!(" original {}", positive(&row["original_line"])?));
            }
            if !row["in_reply_to_id"].is_null() {
                reply = Some(positive(&row["in_reply_to_id"])?);
            }
        } else if review {
            title.push_str("review ");
            title.push_str(&clean(row["state"].as_str()?, 40));
        } else {
            title.push_str("comment");
        }
        let body = match row.get("body")? {
            Value::Null if review => "",
            v => v.as_str()?,
        };
        let text = clean(body, body.len());
        let label = format!(
            "{title} {} {date} {id} {}",
            author.as_deref().unwrap_or(""),
            reply.map(|id| id.to_string()).unwrap_or_default()
        );
        let mut anchor = None;
        for term in self.terms {
            if let Some(m) = term.find(&text) {
                anchor.get_or_insert(m.start());
            } else if !term.is_match(&label) {
                return Some(None);
            }
        }
        let pos = anchor.unwrap_or(0);
        let start = text[..pos]
            .char_indices()
            .nth_back(35)
            .map_or(0, |(i, _)| i);
        let mut h = hit(PRS, "pr_comment", &title, url, &text[start..])?;
        h.author = author;
        h.published_at = Some(date.into());
        h.meta.insert("number".into(), json!(self.number));
        if let Some(parent) = reply {
            h.meta.insert("reply_to".into(), json!(parent));
        }
        Some(Some(h))
    }

    async fn pages<F: Future<Output = Result<Value>>>(
        &self,
        route: &str,
        prefix: &str,
        data: &impl Fn(String) -> F,
    ) -> Result<Vec<SearchHit>> {
        let mut hits = vec![];
        let mut seen = HashSet::new();
        let parent = if prefix == "issuecomment-" {
            "issues"
        } else {
            "pulls"
        };
        let base = format!("{}/{parent}/{}", self.api, self.number);
        for page in 1..=3 {
            let response = data(format!("{base}/{route}?per_page=100&page={page}")).await?;
            let rows = response.as_array().ok_or_else(invalid)?;
            for row in rows {
                if !seen.insert(positive(&row["id"]).ok_or_else(invalid)?) {
                    return Err(invalid());
                }
                if let Some(h) = self.record(row, prefix, &base).ok_or_else(invalid)? {
                    hits.push(h);
                }
            }
            match rows.len() {
                0..100 => return Ok(hits),
                100 => (),
                _ => return Err(invalid()),
            }
        }
        Err(invalid())
    }
}

pub(super) async fn search<F: Future<Output = Result<Value>>>(
    (repo, number, topic): (&str, u32, &str),
    limit: usize,
    data: impl Fn(String) -> F,
) -> Result<Vec<SearchHit>> {
    let terms = topic
        .split_whitespace()
        .map(|s| Regex::new(&format!("(?i){}", regex::escape(s))).map_err(|_| invalid()))
        .collect::<Result<Vec<_>>>()?;
    let t = Thread {
        root: format!("https://github.com/{repo}/pull/{number}"),
        api: format!("https://api.github.com/repos/{repo}"),
        number,
        terms: &terms,
    };
    let (mut hits, reviews, inline) = tokio::try_join!(
        t.pages("comments", "issuecomment-", &data),
        t.pages("reviews", "pullrequestreview-", &data),
        t.pages("comments", "discussion_r", &data)
    )?;
    hits.extend(reviews);
    hits.extend(inline);
    hits.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    hits.truncate(limit);
    Ok(hits)
}
#[cfg(test)]
mod tests {
    use super::super::{repository::PRS, search, tests::body, valid};
    use crate::search::fuse_rrf;
    use serde_json::json;
    use std::time::Duration;

    fn page(id: u64, kind: &str) -> serde_json::Value {
        let (prefix, parent) = match kind {
            "pullrequestreview-" => ("pull_request_url", "pulls"),
            "discussion_r" => ("pull_request_url", "pulls"),
            _ => ("issue_url", "issues"),
        };
        json!({"id":id,"html_url":format!("https://github.com/a/b/pull/7#{kind}{id}"),
            prefix:format!("https://api.github.com/repos/a/b/{parent}/7"),
            "user":{"login":"reader"},"created_at":"2026-01-02T12:00:00Z",
            "submitted_at":"2026-01-02T12:00:00Z","state":"COMMENTED",
            "body":format!("{}Late detail", "字".repeat(900)),
            "path":"src/lib.rs","line":null,"original_line":41,"in_reply_to_id":12})
    }

    #[tokio::test]
    async fn late_reply_keeps_its_own_citation_and_local_context() {
        for q in [
            "a/b#0", "a/b#007", "a/b#1#2", "a/b#-1", "a/b#1?", "a/..#2", "a/b#",
        ] {
            assert!(!valid(PRS, q));
        }
        for generation in [5, 6] {
            let find = |query| {
                search(PRS, query, 5, |url| async move {
                    let route = url
                        .strip_prefix("https://api.github.com/repos/a/b/")
                        .unwrap()
                        .strip_suffix("?per_page=100&page=1")
                        .unwrap();
                    let row = match route {
                        "issues/7/comments" => page(1, "issuecomment-"),
                        "pulls/7/comments" => page(generation, "discussion_r"),
                        "pulls/7/reviews" => page(3, "pullrequestreview-"),
                        _ => panic!("unexpected route"),
                    };
                    body(url, json!([row]).to_string())
                })
            };
            let hits = fuse_rrf(vec![find("a/b#7 late").await.unwrap()], false);
            assert_eq!(hits.len(), 3);
            assert!(hits.iter().all(|h| h.snippet.contains("Late detail")));
            let reply = find("a/b#7 src/lib.rs 41 reader").await.unwrap();
            assert_eq!(reply.len(), 1);
            assert_eq!(
                reply[0].url,
                format!("https://github.com/a/b/pull/7#discussion_r{generation}")
            );
            assert_eq!(reply[0].meta["reply_to"], 12);
            assert!(reply[0].title.contains("original 41"));
        }
    }

    #[tokio::test]
    async fn no_false_empty_or_partial_thread() {
        for case in [
            "ok", "drift", "invalid", "redirect", "missing", "wrong", "limit", "timeout",
        ] {
            let result = tokio::time::timeout(
                if case == "timeout" {
                    Duration::from_millis(200)
                } else {
                    Duration::from_secs(30)
                },
                search(PRS, "a/b#7", 5, |url| async move {
                    assert!(url.starts_with("https://api.github.com/repos/a/b/"));
                    if !url.contains("/issues/") {
                        return body(url, "[]".into());
                    }
                    let first = url.ends_with("page=1");
                    if first || case == "limit" {
                        let start = if first {
                            0
                        } else if url.ends_with("page=2") {
                            100
                        } else {
                            200
                        };
                        let rows: Vec<_> = (1..=100)
                            .map(|id| page(start + id, "issuecomment-"))
                            .collect();
                        return body(url, json!(rows).to_string());
                    }
                    assert!(url.ends_with("page=2"));
                    let mut row = page(101, "issuecomment-");
                    match case {
                        "drift" => row = page(100, "issuecomment-"),
                        "wrong" => {
                            row["html_url"] =
                                json!("https://github.com/a/b/pull/8#issuecomment-101")
                        }
                        "redirect" | "missing" => {
                            let mut b = body(url, "[]".into())?;
                            b.status = if case == "redirect" { 302 } else { 404 };
                            return Ok(b);
                        }
                        "invalid" => return body(url, r#"{"next":"https://example.org"}"#.into()),
                        "timeout" => return std::future::pending().await,
                        _ => (),
                    }
                    body(url, json!([row]).to_string())
                }),
            )
            .await;
            if case == "timeout" {
                assert!(result.is_err());
            } else if case == "ok" {
                assert_eq!(result.unwrap().unwrap().len(), 5);
            } else {
                assert!(result.unwrap().is_err(), "{case}");
            }
        }
        assert!(
            search(PRS, "a/b#7", 1, |u| async { body(u, "[]".into()) })
                .await
                .unwrap()
                .is_empty()
        );
    }
}

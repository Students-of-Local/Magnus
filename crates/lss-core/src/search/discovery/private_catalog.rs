//! Only the isolated CLI sends these requests. No config, cache or automatic follow-ups.
mod live;
use super::{DateTime, PLACES, SearchHit, Url, Utc, Value, hit, hub, pinpoint};
use regex::Regex;
use std::sync::LazyLock;

const DIRECTORY: &str =
    "https://raw.githubusercontent.com/alecmuffett/real-world-onion-sites/master/README.md";

pub fn request(source: &str, q: &str, limit: usize) -> Option<String> {
    if !q.chars().any(char::is_alphanumeric) || !(1..=10).contains(&limit) {
        return None;
    }
    if let Some(kind) = source.strip_prefix("hf_") {
        return hub::valid(kind, q).then(|| hub::request(kind, q));
    }
    let (api, key, count) = match source {
        "github" => (
            "https://api.github.com/search/repositories",
            "q",
            "per_page",
        ),
        "github_issues" => ("https://api.github.com/search/issues", "q", "per_page"),
        "forum" => (
            "https://hn.algolia.com/api/v1/search",
            "query",
            "hitsPerPage",
        ),
        "onion" => return Some(DIRECTORY.into()),
        "news" => return Some(super::FEED.into()),
        "places" => return Some(super::request(PLACES, q, limit, Utc::now().date_naive())),
        _ => return live::request(source, q),
    };
    Some(
        Url::parse_with_params(api, [(key, q), (count, &limit.to_string())])
            .ok()?
            .into(),
    )
}

pub struct Results {
    pub hits: Vec<SearchHit>,
    pub updated_at: Option<String>,
}

pub fn parse(source: &str, q: &str, body: &[u8], now: DateTime<Utc>) -> Option<Results> {
    let mut updated_at = None;
    let hits = match source {
        "onion" => directory(std::str::from_utf8(body).ok()?, q)?,
        "news" => super::news_feed(std::str::from_utf8(body).ok()?, q, now, true)?,
        "places" => super::parse(PLACES, q, now, body)?,
        _ => {
            let data: Value = serde_json::from_slice(body).ok()?;
            let rows = json_hits(source, q, &data, now)?;
            if source == "alerts" {
                updated_at = Some(data["updated"].as_str()?.into());
            }
            rows
        }
    };
    Some(Results { hits, updated_at })
}

fn json_hits(source: &str, q: &str, data: &Value, now: DateTime<Utc>) -> Option<Vec<SearchHit>> {
    if !data["error"].is_null()
        || !data["errors"].is_null()
        || data.get("message").is_some()
        || data["success"] == false
    {
        return None;
    }
    if let Some(kind) = source.strip_prefix("hf_") {
        return hub::parse(source, kind, q, data);
    }
    let (rows, total) = match source {
        "github" | "github_issues" if data["incomplete_results"] == false => {
            (&data["items"], &data["total_count"])
        }
        "forum" => (&data["hits"], &data["nbHits"]),
        _ => return live::parse(source, q, data, now),
    };
    let rows = rows.as_array()?;
    let total = total.as_u64()?;
    if total < rows.len() as u64 || (total == 0) != rows.is_empty() || rows.len() > 10 {
        return None;
    }
    rows.iter().map(|r| discussion(source, r)).collect()
}

fn discussion(source: &str, r: &Value) -> Option<SearchHit> {
    let s = |key: &str| r.get(key)?.as_str();
    if source == "forum" {
        let id = s("objectID")?.parse::<u64>().ok()?;
        let title = s("title")
            .or_else(|| s("story_title"))
            .or_else(|| s("comment_text").map(|_| "Hacker News discussion"))?;
        return hit(
            source,
            "forum",
            title,
            format!("https://news.ycombinator.com/item?id={id}"),
            s("comment_text").or_else(|| s("story_text")).unwrap_or(""),
        );
    }
    let (repo, path, title, text) = if source == "github" {
        let repo = s("full_name")?;
        if r["private"] != false {
            return None;
        }
        (repo, String::new(), repo, s("description").unwrap_or(""))
    } else {
        let repo = s("repository_url")?.strip_prefix("https://api.github.com/repos/")?;
        let kind = if r["pull_request"].is_object() {
            "pull"
        } else {
            "issues"
        };
        (
            repo,
            format!("/{kind}/{}", r["number"].as_u64()?),
            s("title")?,
            s("body").unwrap_or(""),
        )
    };
    let url = format!("https://github.com/{repo}{path}");
    if !pinpoint::github_id(repo) || s("html_url")? != url {
        return None;
    }
    hit(source, "code", title, url, text)
}

fn directory(text: &str, q: &str) -> Option<Vec<SearchHit>> {
    // Accept only a v3-shaped service name, optionally with DNS labels in front.
    // The directory is a lead. Only Tor can authenticate a connection to a service.
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^### \[([^\]]{1,300})\]\((https?://",
            r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)*",
            r"[a-z2-7]{54}[aiqy]d\.onion(?:/[A-Za-z0-9_./~-]*)?)\)$",
        ))
        .unwrap()
    });
    if !text.starts_with("# [Real-World Onion Sites]")
        || !text
            .trim_end()
            .ends_with("\n[Back to Top](#real-world-onion-sites)")
    {
        return None;
    }
    let q = q.to_lowercase();
    let terms: Vec<_> = q.split_whitespace().collect();
    let mut category = "";
    let mut found = false;
    let mut hits = vec![];
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            if heading.len() > 160 {
                return None;
            }
            category = heading;
        }
        let Some([name, url]) = ENTRY.captures(line).map(|c| c.extract().1) else {
            continue;
        };
        if url.len() > 2048
            || url.split('/').nth(2)?.len() > 253
            || url.split('/').any(|s| matches!(s, "." | ".."))
        {
            continue;
        }
        found = true;
        let label = format!("{name} {category}").to_lowercase();
        if terms.iter().all(|t| label.contains(t)) {
            let snippet = format!(
                "{category}. Alec Muffett, Real-World Onion Sites (CC BY-SA). Verify with the publisher before opening in Tor Browser."
            );
            if hits.len() >= 2048 {
                return None;
            }
            hits.push(hit("onion", "directory", name, url.into(), &snippet)?);
        }
    }
    hits.sort_by_key(|h| (!h.title.eq_ignore_ascii_case(&q), h.title.len()));
    found.then_some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fixed_indexes_and_adversarial_links() {
        for (source, expected) in [("onion", DIRECTORY), ("news", super::super::FEED)] {
            for q in ["private-one", "private-two?a=2"] {
                assert_eq!(request(source, q, 3).unwrap(), expected);
            }
            assert!(parse(source, "missing", b"<html>blocked</html>", Utc::now()).is_none());
        }
        let host = format!("{}d.onion", "a".repeat(55));
        let entry = |path: &str| format!("### [Example](https://{path})\n");
        let mut text = "# [Real-World Onion Sites](#index)\n## News\n".to_string();
        for bad in [
            "user@HOST",
            "HOST.example",
            "HOST:443",
            "HOST/a/../b",
            "HOST/?x",
            "short.onion",
            &format!("{}bd.onion", "a".repeat(54)),
        ] {
            text.push_str(&entry(&bad.replace("HOST", &host)));
        }
        text.push_str(&entry(&format!("www.{host}/en")));
        text.push_str("[Back to Top](#real-world-onion-sites)\n");
        let hits = directory(&text, "news example").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, format!("https://www.{host}/en"));
        assert!(directory(&text, "absent").unwrap().is_empty());
    }

    #[test]
    fn a_current_feed_can_have_no_matches_but_a_stale_one_cannot() {
        let now = "2026-12-21T12:00:00Z".parse().unwrap();
        let feed = |date: &str| {
            format!(
                "<rss><channel><item><title>Report</title><guid>https://news.un.org/en/story/2026/12/1</guid><pubDate>{date} Dec 2026 12:00:00 +0000</pubDate></item></channel></rss>"
            )
        };
        assert!(parse("news", "report", feed("13").as_bytes(), now).is_none());
        assert!(
            parse("news", "other", feed("14").as_bytes(), now)
                .unwrap()
                .hits
                .is_empty()
        );
    }

    #[test]
    fn scope_is_data_and_destinations_are_reconstructed() {
        let q = "repo:org/tool is:pr&per_page=100";
        let url = Url::parse(&request("github_issues", q, 3).unwrap()).unwrap();
        assert_eq!(url.query_pairs().count(), 2);
        assert_eq!(url.query_pairs().next().unwrap().1, q);
        let mut r = json!({"repository_url":"https://api.github.com/repos/org/tool","number":4,"title":"Fix","pull_request":{},"html_url":"https://github.com/org/tool/pull/4"});
        assert!(discussion("github_issues", &r).is_some());
        r["html_url"] = json!("https://elsewhere.test/");
        assert!(discussion("github_issues", &r).is_none());
        let empty = br#"{"items":[],"total_count":0,"incomplete_results":false}"#;
        assert!(
            parse("github", "x", empty, Utc::now())
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(parse("github", "x", br#"{"message":"rate limited"}"#, Utc::now()).is_none());
        let blocked = br#"{"error":"blocked","hits":[],"nbHits":0}"#;
        assert!(parse("forum", "x", blocked, Utc::now()).is_none());
        assert!(request("hf_other", "bert", 1).is_none());
    }
}

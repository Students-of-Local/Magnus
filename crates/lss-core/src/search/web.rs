use reqwest::Client;
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

/// Zero-key web search: races DuckDuckGo HTML and Bing RSS concurrently so a DDG HTTP 202
/// interstitial never adds serial latency. Prefers DDG results when both succeed.
pub async fn search_ddg(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    search_web(client, query, limit, &Default::default()).await
}

pub(super) async fn search_web(
    client: &Client,
    query: &str,
    limit: usize,
    filters: &super::operators::ParsedQuery,
) -> Result<Vec<SearchHit>> {
    let ddg_fut = async {
        let url = format!(
            "https://html.duckduckgo.com/html/?q={}",
            urlencoding_component(query)
        );
        let resp = client
            .get(&url)
            .header("referer", "https://html.duckduckgo.com/")
            .timeout(std::time::Duration::from_millis(2200))
            .send()
            .await
            .ok()?;
        if resp.status().as_u16() != 200 {
            return None;
        }
        let html = resp.text().await.ok()?;
        preferred_hits(&html, limit, filters)
    };

    prefer_web(ddg_fut, search_bing_rss(client, query, limit)).await
}

fn preferred_hits(
    html: &str,
    limit: usize,
    filters: &super::operators::ParsedQuery,
) -> Option<Vec<SearchHit>> {
    let sample = if filters.has_filters() {
        limit.saturating_mul(2).clamp(6, 60)
    } else {
        limit
    };
    let hits = parse_ddg_html(html, sample);
    hits.iter().any(|h| filters.matches_hit(h)).then_some(hits)
}

// Drive both requests without spawning. Dropping a pending backup releases
// its response as soon as the preferred provider has a usable answer.
async fn prefer_web<T>(
    preferred: impl Future<Output = Option<T>>,
    backup: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::pin!(preferred, backup);
    tokio::select! {
        value = &mut preferred => match value {
            Some(value) => Ok(value),
            None => backup.await,
        },
        saved = &mut backup => preferred.await.map_or(saved, Ok),
    }
}

/// Zero-key Bing RSS web search — fast, lightweight, structured XML.
pub async fn search_bing_rss(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://www.bing.com/search?q={}&format=rss&count={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/rss+xml, application/xml, text/xml")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "bing_rss".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "bing_rss".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let xml = resp.text().await.map_err(|e| LssError::Upstream {
        provider: "bing_rss".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_bing_rss(&xml, limit))
}

pub fn parse_bing_rss(xml: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<item>") {
        if hits.len() >= limit {
            break;
        }
        let after = &rest[start + 6..];
        let Some(end) = after.find("</item>") else {
            break;
        };
        let block = &after[..end];
        rest = &after[end + 7..];

        let title = extract_rss_tag(block, "title").unwrap_or_default();
        let link = extract_rss_tag(block, "link").unwrap_or_default();
        let desc = extract_rss_tag(block, "description").unwrap_or_default();
        let pub_date = extract_rss_tag(block, "pubDate");
        if link.is_empty() || title.is_empty() {
            continue;
        }
        hits.push(SearchHit {
            title: sanitize_external_text(&strip_simple_html_tags(&title), 240),
            url: link.trim().to_string(),
            snippet: sanitize_external_text(&strip_simple_html_tags(&desc), 500),
            source: "bing_rss".to_string(),
            category: "web".to_string(),
            published_at: pub_date,
            author: None,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta: BTreeMap::new(),
        });
    }
    hits
}

fn extract_rss_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(
        xml[start..end]
            .replace("<![CDATA[", "")
            .replace("]]>", "")
            .trim()
            .to_string(),
    )
}

pub fn parse_ddg_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let result_sel = Selector::parse("div.result, div.results_links").unwrap();
    let title_sel = Selector::parse("a.result__a").unwrap();
    let snip_sel = Selector::parse("a.result__snippet, div.result__snippet").unwrap();

    let mut hits = Vec::new();
    for card in doc.select(&result_sel) {
        if hits.len() >= limit {
            break;
        }
        let Some(a) = card.select(&title_sel).next() else {
            continue;
        };
        let raw_href = a.value().attr("href").unwrap_or("");
        let Some(final_url) = unwrap_ddg_redirect(raw_href) else {
            continue;
        };
        let title: String = a.text().collect::<Vec<_>>().join(" ");
        let title = sanitize_external_text(title.trim(), 240);
        if title.is_empty() {
            continue;
        }
        let snippet = card
            .select(&snip_sel)
            .next()
            .map(|el| el.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url: final_url,
            snippet: sanitize_external_text(snippet.trim(), 500),
            source: "ddg".to_string(),
            category: "web".to_string(),
            published_at: None,
            author: None,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta: BTreeMap::new(),
        });
    }
    hits
}

pub fn unwrap_ddg_redirect(raw_href: &str) -> Option<String> {
    let normalized = if raw_href.starts_with("//") {
        format!("https:{raw_href}")
    } else if raw_href.starts_with('/') {
        format!("https://duckduckgo.com{raw_href}")
    } else {
        raw_href.to_string()
    };
    let parsed = Url::parse(&normalized).ok()?;
    if parsed
        .host_str()
        .is_some_and(|h| h.contains("duckduckgo.com"))
    {
        for (k, v) in parsed.query_pairs() {
            if k == "uddg" && (v.starts_with("http://") || v.starts_with("https://")) {
                return Some(v.into_owned());
            }
        }
        return None;
    }
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.to_string())
}

/// The web and all presets send terms here when `brave_api_key` or `LSS_BRAVE_API_KEY` is set.
pub async fn search_brave(
    client: &Client,
    api_key: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={}",
        urlencoding_component(query),
        limit.clamp(1, 20)
    );
    let resp = client
        .get(&url)
        .header("X-Subscription-Token", api_key)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "brave".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "brave".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "brave".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(results) = val
        .get("web")
        .and_then(|w| w.get("results"))
        .and_then(|r| r.as_array())
    {
        for item in results.iter().take(limit) {
            let Some(u) = item.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(u);
            let desc = item
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: u.to_string(),
                snippet: sanitize_external_text(desc, 500),
                source: "brave".to_string(),
                category: "web".to_string(),
                published_at: item.get("age").and_then(|v| v.as_str()).map(String::from),
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

/// Direct Wikipedia JSON search (zero API key, instant, clean).
pub async fn search_wikipedia(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch={}&srlimit={}&utf8=&format=json",
        urlencoding_component(query),
        limit.clamp(1, 20)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "wikipedia".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "wikipedia".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "wikipedia".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = val
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(|s| s.as_array())
    {
        for item in arr.iter().take(limit) {
            let Some(title) = item.get("title").and_then(|v| v.as_str()) else {
                continue;
            };
            let slug = title.replace(' ', "_");
            let raw_snip = item.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
            let clean_snip = strip_simple_html_tags(raw_snip);
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: format!(
                    "https://en.wikipedia.org/wiki/{}",
                    urlencoding_component(&slug)
                ),
                snippet: sanitize_external_text(&clean_snip, 500),
                source: "wikipedia".to_string(),
                category: "encyclopedia".to_string(),
                published_at: item
                    .get("timestamp")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

/// Hacker News Algolia API — extraordinary source for niche technical hidden gems.
pub async fn search_hn(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    hn_results(client, query, limit, false).await
}

fn hn_url(query: &str, limit: usize, stories: bool) -> String {
    format!(
        "https://hn.algolia.com/api/v1/search?query={}&hitsPerPage={}{}",
        urlencoding_component(query),
        limit.clamp(1, 25),
        if stories { "&tags=story" } else { "" }
    )
}

pub(super) async fn hn_results(
    client: &Client,
    query: &str,
    limit: usize,
    stories: bool,
) -> Result<Vec<SearchHit>> {
    let url = hn_url(query, limit, stories);
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "hn".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "hn".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "hn".to_string(),
        message: e.to_string(),
    })?;
    Ok(hn_hits(&val, limit))
}

fn hn_hits(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(arr) = val.get("hits").and_then(|h| h.as_array()) {
        for item in arr.iter().take(limit) {
            let object_id = item.get("objectID").and_then(|v| v.as_str()).unwrap_or("");
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .or_else(|| item.get("story_title").and_then(Value::as_str))
                .unwrap_or("");
            if title.is_empty() {
                continue;
            }
            let target_url = item
                .get("url")
                .and_then(|v| v.as_str())
                .filter(|s| {
                    Url::parse(s)
                        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
                })
                .map(String::from)
                .unwrap_or_else(|| format!("https://news.ycombinator.com/item?id={object_id}"));
            let mut meta = BTreeMap::new();
            if let Some(pts) = item.get("points").and_then(|v| v.as_u64()) {
                meta.insert("points".to_string(), Value::from(pts));
            }
            if let Some(cmts) = item.get("num_comments").and_then(|v| v.as_u64()) {
                meta.insert("comments".to_string(), Value::from(cmts));
            }
            if !object_id.is_empty() {
                meta.insert(
                    "discussion_url".to_string(),
                    Value::from(format!("https://news.ycombinator.com/item?id={object_id}")),
                );
            }
            let snippet = item
                .get("story_text")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .or_else(|| item.get("comment_text").and_then(Value::as_str))
                .map(strip_simple_html_tags)
                .unwrap_or_else(|| {
                    format!(
                        "HN discussion ({} points)",
                        meta.get("points").and_then(|v| v.as_u64()).unwrap_or(0)
                    )
                });
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: target_url,
                snippet: sanitize_external_text(&snippet, 500),
                source: "hn".to_string(),
                category: "community".to_string(),
                published_at: item
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: item
                    .get("author")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    hits
}

/// Official open zero-auth Bluesky AppView search (`api.bsky.app` / `public.api.bsky.app`, zero ban risk).
/// Races both official AppView hosts concurrently so regional CDN blocks never stall or fail search.
pub async fn search_bluesky(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let encoded = urlencoding_component(query);
    let capped = limit.clamp(1, 25);
    let primary_url =
        format!("https://api.bsky.app/xrpc/app.bsky.feed.searchPosts?q={encoded}&limit={capped}");
    let public_url = format!(
        "https://public.api.bsky.app/xrpc/app.bsky.feed.searchPosts?q={encoded}&limit={capped}"
    );

    let (primary_res, public_res) = tokio::join!(
        fetch_bluesky_endpoint(client, "api.bsky.app", &primary_url, capped),
        fetch_bluesky_endpoint(client, "public.api.bsky.app", &public_url, capped),
    );
    match primary_res {
        Ok(hits) if !hits.is_empty() => Ok(hits),
        Ok(_) => match public_res {
            Ok(hits) => Ok(hits),
            Err(_) => Ok(Vec::new()),
        },
        Err(primary_err) => match public_res {
            Ok(hits) => Ok(hits),
            Err(_) => Err(primary_err),
        },
    }
}

async fn fetch_bluesky_endpoint(
    client: &Client,
    host: &str,
    url: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    crate::http::pace_host(
        host,
        std::time::Duration::from_millis(250),
        std::time::Duration::from_secs(3),
    )
    .await?;
    let resp = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "bluesky".to_string(),
            message: e.to_string(),
        })?;
    if resp.status().as_u16() == 429 {
        let delay = crate::http::note_retry_after_headers(host, resp.headers())
            .unwrap_or(std::time::Duration::from_secs(5));
        crate::http::note_retry_after(host, delay);
        return Err(LssError::RateLimited {
            provider: "bluesky".to_string(),
            reason: format!("HTTP 429 from {host}"),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "bluesky".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "bluesky".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_bluesky_posts(&val, limit))
}

pub fn parse_bluesky_posts(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let Some(posts) = val.get("posts").and_then(|v| v.as_array()) else {
        return hits;
    };
    for post in posts.iter().take(limit) {
        let handle = post
            .pointer("/author/handle")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let display_name = post
            .pointer("/author/displayName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        let text = post
            .pointer("/record/text")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if handle.is_empty() || text.trim().is_empty() {
            continue;
        }
        let uri = post.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        let rkey = uri.rsplit('/').next().unwrap_or("");
        let web_url = if !rkey.is_empty() {
            format!("https://bsky.app/profile/{handle}/post/{rkey}")
        } else {
            format!("https://bsky.app/profile/{handle}")
        };
        let mut meta = BTreeMap::new();
        if let Some(likes) = post.get("likeCount").and_then(|v| v.as_u64()) {
            meta.insert("likes".to_string(), Value::from(likes));
        }
        if let Some(reposts) = post.get("repostCount").and_then(|v| v.as_u64()) {
            meta.insert("reposts".to_string(), Value::from(reposts));
        }
        if let Some(replies) = post.get("replyCount").and_then(|v| v.as_u64()) {
            meta.insert("replies".to_string(), Value::from(replies));
        }
        if !uri.is_empty() {
            meta.insert("at_uri".to_string(), Value::from(uri));
        }
        let title = match display_name {
            Some(dn) => format!("{dn} (@{handle}) on Bluesky"),
            None => format!("@{handle} on Bluesky"),
        };
        hits.push(SearchHit {
            title: sanitize_external_text(&title, 200),
            url: web_url,
            snippet: sanitize_external_text(text.trim(), 500),
            source: "bluesky".to_string(),
            category: "social".to_string(),
            published_at: post
                .pointer("/record/createdAt")
                .or_else(|| post.get("indexedAt"))
                .and_then(|v| v.as_str())
                .map(String::from),
            author: Some(handle.to_string()),
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

enum GithubQuery<'a> {
    Exact(&'a str),
    Pair(&'a str, &'a str),
    Other(&'a str),
}

impl<'a> GithubQuery<'a> {
    fn parse(query: &'a str) -> Self {
        // Leave quoted phrases, qualifiers, exclusions and longer queries to GitHub.
        static REPO: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^([A-Za-z0-9][A-Za-z0-9-]{0,38})([/ ])([A-Za-z0-9._-]{1,100})$")
                .expect("valid GitHub repository syntax")
        });
        let Some(captures) = REPO.captures(query) else {
            return Self::Other(query);
        };
        let (_, [owner, separator, name]) = captures.extract();
        let exact = separator == "/";
        if owner.ends_with('-')
            || (!exact && name.starts_with('-'))
            || matches!(name, "." | "..")
            || (!exact
                && [owner, name]
                    .iter()
                    .any(|s| matches!(*s, "AND" | "OR" | "NOT")))
        {
            Self::Other(query)
        } else if exact {
            Self::Exact(query)
        } else {
            Self::Pair(owner, name)
        }
    }

    fn upstream(&self) -> String {
        match self {
            Self::Exact(full) => format!("repo:{full}"),
            // GitHub's default search can miss the owner. Ask for both readings in one request.
            Self::Pair(owner, name) => format!(r#"{owner} {name} OR "{owner}/{name}""#),
            Self::Other(query) => query.to_string(),
        }
    }

    fn page_size(&self, limit: usize) -> usize {
        // Filtering can discard the top hit. Keep one bounded request.
        match self {
            Self::Pair(..) => 20,
            _ => limit.clamp(1, 20),
        }
    }

    fn accepts(&self, item: &Value) -> bool {
        let full = item["full_name"].as_str().unwrap_or_default();
        match self {
            Self::Exact(expected) => full.eq_ignore_ascii_case(expected),
            Self::Pair(first, second) => {
                // OR can admit every project from the same owner. Keep ordinary topic searches too.
                let (owner, name) = full.split_once('/').unwrap_or(("", full));
                let matches_owner = owner.eq_ignore_ascii_case(first);
                let fields = [
                    Some(if matches_owner { name } else { full }),
                    item["description"].as_str(),
                    item["language"].as_str(),
                ]
                .into_iter()
                .flatten()
                .chain(
                    item["topics"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                );
                let terms = [first, second];
                terms[usize::from(matches_owner)..].iter().all(|term| {
                    fields.clone().any(|field| {
                        let bytes = field.as_bytes();
                        bytes.windows(term.len()).enumerate().any(|(i, part)| {
                            part.eq_ignore_ascii_case(term.as_bytes())
                                && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
                                && !bytes
                                    .get(i + part.len())
                                    .is_some_and(u8::is_ascii_alphanumeric)
                        })
                    })
                })
            }
            Self::Other(_) => true,
        }
    }
}

/// GitHub public repository search (zero token required for moderate rates).
pub async fn search_github(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let query = GithubQuery::parse(query);
    let url = format!(
        "https://api.github.com/search/repositories?q={}&per_page={}",
        urlencoding_component(&query.upstream()),
        query.page_size(limit)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "local-studio-search/0.1")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "github".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "github".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "github".to_string(),
        message: e.to_string(),
    })?;
    Ok(github_hits(&query, &val, limit))
}

fn github_hits(query: &GithubQuery<'_>, val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(items) = val.get("items").and_then(|i| i.as_array()) {
        for item in items.iter().filter(|item| query.accepts(item)).take(limit) {
            let Some(html_url) = item.get("html_url").and_then(|v| v.as_str()) else {
                continue;
            };
            let full_name = item
                .get("full_name")
                .and_then(|v| v.as_str())
                .unwrap_or(html_url);
            let desc = item
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let mut meta = BTreeMap::new();
            if let Some(stars) = item.get("stargazers_count").and_then(|v| v.as_u64()) {
                meta.insert("stars".to_string(), Value::from(stars));
            }
            if let Some(lang) = item.get("language").and_then(|v| v.as_str()) {
                meta.insert("language".to_string(), Value::from(lang));
            }
            hits.push(SearchHit {
                title: sanitize_external_text(full_name, 200),
                url: html_url.to_string(),
                snippet: sanitize_external_text(desc, 500),
                source: "github".to_string(),
                category: "code".to_string(),
                published_at: item
                    .get("updated_at")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: item
                    .get("owner")
                    .and_then(|o| o.get("login"))
                    .and_then(|v| v.as_str())
                    .map(String::from),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    hits
}

/// Marginalia Search public API — independent non-commercial web index built for hidden gems.
pub async fn search_marginalia(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://api.marginalia-search.com/public/search/{}?count={}",
        urlencoding_component(query),
        limit.clamp(1, 20)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "local-studio-search/0.1 (research cli)")
        .timeout(std::time::Duration::from_millis(2500))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "marginalia".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "marginalia".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "marginalia".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = val.get("results").and_then(|r| r.as_array()) {
        for item in arr.iter().take(limit) {
            let Some(u) = item.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(u);
            let desc = item
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: u.to_string(),
                snippet: sanitize_external_text(desc, 500),
                source: "marginalia".to_string(),
                category: "indie_gem".to_string(),
                published_at: None,
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

/// The web and all presets send terms here when `exa_api_key` or `LSS_EXA_API_KEY` is set.
pub async fn search_exa(
    client: &Client,
    api_key: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let resp = client
        .post("https://api.exa.ai/search")
        .header("x-api-key", api_key)
        .json(&serde_json::json!({
            "query": query,
            "numResults": limit.clamp(1, 20),
            "contents": { "highlights": true }
        }))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "exa".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "exa".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "exa".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
        for item in arr.iter().take(limit) {
            let Some(u) = item.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(u);
            let snippet = item
                .get("highlights")
                .and_then(|h| h.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .or_else(|| item.get("text").and_then(|v| v.as_str()))
                .unwrap_or("");
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: u.to_string(),
                snippet: sanitize_external_text(snippet, 500),
                source: "exa".to_string(),
                category: "web".to_string(),
                published_at: item
                    .get("publishedDate")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: item
                    .get("author")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

/// Optional BYOK Tavily Search API connector (`LSS_TAVILY_API_KEY`).
pub async fn search_tavily(
    client: &Client,
    api_key: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let resp = client
        .post("https://api.tavily.com/search")
        .json(&serde_json::json!({
            "api_key": api_key,
            "query": query,
            "max_results": limit.clamp(1, 20),
            "search_depth": "basic"
        }))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "tavily".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "tavily".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "tavily".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
        for item in arr.iter().take(limit) {
            let Some(u) = item.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let title = item.get("title").and_then(|v| v.as_str()).unwrap_or(u);
            let content = item.get("content").and_then(|v| v.as_str()).unwrap_or("");
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: u.to_string(),
                snippet: sanitize_external_text(content, 500),
                source: "tavily".to_string(),
                category: "web".to_string(),
                published_at: None,
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

pub fn strip_simple_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut inside = false;
    for ch in input.chars() {
        match ch {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(ch),
            _ => {}
        }
    }
    out.replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#39;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn usable_web_results_never_wait_for_a_stuck_backup() {
        let reply = prefer_web(async { Some(7) }, std::future::pending());
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(1), reply)
                .await
                .unwrap()
                .unwrap(),
            7
        );
        let slow = async {
            tokio::task::yield_now().await;
            Some(8)
        };
        assert_eq!(prefer_web(slow, async { Ok(9) }).await.unwrap(), 8);
        assert_eq!(
            prefer_web(async { None }, async { Ok(9) }).await.unwrap(),
            9
        );
        assert!(
            prefer_web::<usize>(async { None }, async {
                Err(LssError::Upstream {
                    provider: "bing".into(),
                    message: "down".into(),
                })
            })
            .await
            .is_err()
        );
    }

    #[test]
    fn file_formats_keep_web_fallback_for_false_extensions() {
        let filters = crate::search::operators::ParsedQuery::parse("map ext:pdf", &[], &[], None);
        let html = r#"<div class="result"><a class="result__a" href="https://example.org/map.pdf.html">Map</a></div>"#;
        assert!(preferred_hits(html, 1, &filters).is_none());
        assert!(preferred_hits(&html.replace(".html", ""), 1, &filters).is_some());
    }

    #[test]
    fn site_paths_keep_web_fallback_for_the_wrong_section() {
        let filters = crate::search::operators::ParsedQuery::parse(
            "manual site:example.org/docs/",
            &[],
            &[],
            None,
        );
        let html = r#"<div class="result"><a class="result__a" href="https://example.org/news/">Manual</a></div>"#;
        assert!(preferred_hits(html, 1, &filters).is_none());
        assert!(preferred_hits(&html.replace("/news/", "/docs/"), 1, &filters).is_some());
    }

    #[tokio::test]
    async fn excluded_preferred_hit_keeps_fallback_available() {
        let filters =
            crate::search::operators::ParsedQuery::parse("manual site:example.org", &[], &[], None);
        let html = r#"<div class="result"><a class="result__a" href="https://example.com/">Manual</a></div>"#;
        assert_eq!(parse_ddg_html(html, 1).len(), 1);
        let both = format!("{html}{}", html.replace("example.com", "example.org"));
        assert_eq!(
            preferred_hits(&both, 1, &filters).unwrap()[1].url,
            "https://example.org/"
        );
        let backup = parse_ddg_html(&html.replace("example.com", "example.org"), 1);
        let hits = prefer_web(async { preferred_hits(html, 1, &filters) }, async {
            Ok(backup)
        })
        .await
        .unwrap();
        assert_eq!(hits[0].url, "https://example.org/");
    }

    #[test]
    fn frontier_requests_stories_but_explicit_hn_keeps_comments() {
        assert!(hn_url("sqlite", 5, true).ends_with("&tags=story"));
        assert!(!hn_url("sqlite", 5, false).contains("tags="));
        let hits = hn_hits(
            &json!({"hits":[
                {"objectID":"1","title":"Reference","url":"https://example.org/doc"},
                {"objectID":"2","title":"Ask HN","url":null},
                {"objectID":"3","title":null,"story_title":"Comment","story_text":null,"comment_text":"words"}
            ]}),
            5,
        );
        assert_eq!(hits[0].url, "https://example.org/doc");
        assert!(hits[1].url.ends_with("item?id=2"));
        assert_eq!(hits[2].snippet, "words");
    }

    #[test]
    fn parses_bluesky_appview_posts() {
        let sample = json!({
            "posts": [{
                "uri": "at://did:plc:abc123/app.bsky.feed.post/3lbxyz99",
                "author": {
                    "handle": "localstudio.bsky.social",
                    "displayName": "Local Studio"
                },
                "record": {
                    "text": "Zero-auth Bluesky search over public AppView API!",
                    "createdAt": "2026-12-01T14:00:00.000Z"
                },
                "likeCount": 84,
                "repostCount": 19,
                "replyCount": 6
            }]
        });
        let hits = parse_bluesky_posts(&sample, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].url,
            "https://bsky.app/profile/localstudio.bsky.social/post/3lbxyz99"
        );
        assert_eq!(hits[0].source, "bluesky");
        assert_eq!(hits[0].category, "social");
        assert_eq!(hits[0].author.as_deref(), Some("localstudio.bsky.social"));
        assert_eq!(hits[0].meta.get("likes").and_then(|v| v.as_u64()), Some(84));
        assert!(hits[0].snippet.contains("public AppView API"));
    }

    #[test]
    fn github_repository_queries_respect_owner_and_name() {
        assert_eq!(
            GithubQuery::parse("org/-project").upstream(),
            "repo:org/-project"
        );
        let exact = GithubQuery::parse("example-org/hill.climb");
        assert_eq!(exact.upstream(), "repo:example-org/hill.climb");
        assert!(exact.accepts(&json!({"full_name": "Example-Org/Hill.Climb"})));
        assert!(!exact.accepts(&json!({"full_name": "example-org/hill.climb-docs"})));
        assert!(!exact.accepts(&json!({"full_name": "other/hill.climb"})));

        let pair = GithubQuery::parse("example-org hill.climb");
        assert_eq!(
            pair.upstream(),
            r#"example-org hill.climb OR "example-org/hill.climb""#
        );
        assert!(pair.accepts(&json!({"full_name": "Example-Org/Hill.Climb"})));
        assert!(!pair.accepts(&json!({"full_name": "example-org/unrelated"})));
        assert!(!pair.accepts(&json!({"full_name": "other/hill.climb"})));
    }

    #[test]
    fn github_requires_whole_terms_before_taking_the_limit() {
        let page = json!({"items": [
            {"full_name": "golang/tools", "html_url": "https://github.com/golang/tools"},
            {"full_name": "golang/go", "html_url": "https://github.com/golang/go"}
        ]});
        let query = GithubQuery::parse("golang go");
        assert!(query.page_size(1) >= page["items"].as_array().unwrap().len());
        assert_eq!(GithubQuery::parse("lang:go").page_size(1), 1);
        let hits = super::github_hits(&query, &page, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "golang/go");
    }

    #[test]
    fn github_owner_alone_cannot_satisfy_both_terms() {
        for (query, correct, unrelated) in [
            ("rust-lang rust", "rust-lang/rust", "rust-lang/cargo"),
            ("django django", "django/django", "django/asgiref"),
        ] {
            let pair = GithubQuery::parse(query);
            assert!(!pair.accepts(&json!({"full_name": unrelated})));
            assert!(pair.accepts(&json!({"full_name": correct})));
        }
    }

    #[test]
    fn github_preserves_topic_searches_and_operators() {
        let broad = GithubQuery::parse("rust parser");
        assert!(
            broad.accepts(&json!({"full_name": "tools/rust-url", "description": "URL parser"}))
        );
        assert!(
            broad.accepts(
                &json!({"full_name": "tools/nom", "language": "Rust", "topics": ["parser"]})
            )
        );
        for query in [
            "parser",
            "language:Rust parser",
            "user:org project",
            "repo:org/project",
            "rust -parser",
            "rust parser library",
            r#""rust parser""#,
            "project/repo docs",
            "Rust C++",
            "NOT parser",
            "rust OR",
        ] {
            let parsed = GithubQuery::parse(query);
            assert_eq!(parsed.upstream(), query);
            assert!(parsed.accepts(&json!({})));
        }
    }
}

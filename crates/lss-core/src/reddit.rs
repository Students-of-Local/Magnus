use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::{build_client, note_retry_after, note_retry_after_headers, pace_host, pace_url};
use crate::search::web::{search_ddg, strip_simple_html_tags};
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};
use crate::types::{
    RedditComment, RedditPost, RedditSearchResponse, RedditThreadResponse, SearchHit,
};

const REDDIT_PACING: Duration = Duration::from_millis(600);
const REDDIT_MAX_WAIT: Duration = Duration::from_secs(4);

/// Multi-tier ban-free Reddit search:
/// 1. Official Reddit OAuth (`oauth.reddit.com`) when `REDDIT_ACCESS_TOKEN` is configured.
/// 2. Official public Atom/RSS feeds (`old.reddit.com/search.rss`) with compliant User-Agent.
/// 3. Public Arctic Shift archival JSON API (`arctic-shift.photon-reddit.com/api/posts/search`).
/// 4. Strict host-filtered `site:reddit.com` web search fallback.
pub async fn search_reddit(
    query: &str,
    subreddit: Option<&str>,
    sort: &str,
    limit: usize,
    cfg: &Config,
) -> Result<RedditSearchResponse> {
    let client = build_client(&cfg.network, None)?;
    search_reddit_with_client(&client, query, subreddit, sort, limit, cfg).await
}

pub async fn search_reddit_with_client(
    client: &reqwest::Client,
    query: &str,
    subreddit: Option<&str>,
    sort: &str,
    limit: usize,
    cfg: &Config,
) -> Result<RedditSearchResponse> {
    let mut direct = false;
    search_with_coverage(client, query, subreddit, sort, limit, cfg, &mut direct).await
}

// Track whether a direct source answered, independently of fallback hits or note wording.
pub(crate) async fn search_with_coverage(
    client: &reqwest::Client,
    query: &str,
    subreddit: Option<&str>,
    sort: &str,
    limit: usize,
    cfg: &Config,
    answered: &mut bool,
) -> Result<RedditSearchResponse> {
    let started = Instant::now();
    let mut notes = Vec::new();
    *answered = false;
    let limit = limit.clamp(1, 50);
    let clean_sub = subreddit.map(clean_subreddit).filter(|s| !s.is_empty());
    let norm_sort = normalize_search_sort(sort);
    let response = |mode: &str, posts, notes| RedditSearchResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        subreddit: clean_sub.clone(),
        mode: mode.to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        posts,
        notes,
    };

    // Tier 1: Official Reddit OAuth BYOK
    if let Some(token) = cfg
        .reddit
        .access_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        match search_reddit_oauth(
            client,
            query,
            clean_sub.as_deref(),
            norm_sort,
            limit,
            token,
            &cfg.reddit.user_agent,
        )
        .await
        {
            Ok(posts) if !posts.is_empty() => {
                *answered = true;
                return Ok(response("reddit_oauth", posts, notes));
            }
            Ok(_) => {
                *answered = true;
                notes.push("Reddit OAuth returned 0 posts".to_string());
            }
            Err(e) => notes.push(format!("Reddit OAuth unavailable: {e}")),
        }
    }

    // Tier 2: Official public Atom/RSS feed (`old.reddit.com/*.rss`, zero auth, zero JSON ban risk)
    match tokio::time::timeout(
        Duration::from_millis(3_500),
        search_reddit_rss(
            client,
            query,
            clean_sub.as_deref(),
            norm_sort,
            limit,
            &cfg.reddit.user_agent,
        ),
    )
    .await
    {
        Ok(Ok(posts)) if !posts.is_empty() => {
            *answered = true;
            return Ok(response("reddit_rss", posts, notes));
        }
        Ok(Ok(_)) => {
            *answered = true;
            notes.push("Reddit RSS returned 0 posts".to_string());
        }
        Ok(Err(e)) => notes.push(format!("Reddit RSS unavailable: {e}")),
        Err(_) => notes.push("Reddit RSS timed out (3500ms)".to_string()),
    }

    // Tier 3: Public Arctic Shift archival JSON API (requires subreddit for title queries)
    if clean_sub.is_some() {
        match tokio::time::timeout(
            Duration::from_millis(4_000),
            search_arctic_shift(
                client,
                &cfg.reddit.arctic_shift_base,
                Some(query),
                clean_sub.as_deref(),
                limit,
            ),
        )
        .await
        {
            Ok(Ok(posts)) if !posts.is_empty() => {
                return Ok(response("arctic_shift", posts, notes));
            }
            Ok(Ok(_)) => notes.push("Arctic Shift returned 0 posts".to_string()),
            Ok(Err(e)) => notes.push(format!("Arctic Shift unavailable: {e}")),
            Err(_) => notes.push("Arctic Shift timed out (4000ms)".to_string()),
        }
    }

    // Tier 4: Strict host-filtered web search fallback
    let web_query = match clean_sub.as_deref() {
        Some(sub) => format!("site:reddit.com/r/{sub} {query}"),
        None => format!("site:reddit.com {query}"),
    };
    let hits = search_ddg(client, &web_query, limit.min(25)).await?;
    let posts = filter_web_index_reddit_hits(hits, limit);

    Ok(response("web_index", posts, notes))
}

/// Browse posts in a subreddit without hitting ban-prone JSON scraping endpoints.
pub async fn fetch_subreddit(
    subreddit: &str,
    sort: &str,
    limit: usize,
    cfg: &Config,
) -> Result<RedditSearchResponse> {
    let client = build_client(&cfg.network, None)?;
    fetch_subreddit_with_client(&client, subreddit, sort, limit, cfg).await
}

pub async fn fetch_subreddit_with_client(
    client: &reqwest::Client,
    subreddit: &str,
    sort: &str,
    limit: usize,
    cfg: &Config,
) -> Result<RedditSearchResponse> {
    let started = Instant::now();
    let mut notes = Vec::new();
    let sub = clean_subreddit(subreddit);
    if sub.is_empty() {
        return Err(LssError::InvalidArgument {
            field: "subreddit".to_string(),
            message: "subreddit name cannot be empty".to_string(),
        });
    }
    let limit = limit.clamp(1, 50);
    let norm_sort = normalize_listing_sort(sort);

    // Tier 1: Official Reddit OAuth
    if let Some(token) = cfg
        .reddit
        .access_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        match fetch_subreddit_oauth(
            client,
            &sub,
            norm_sort,
            limit,
            token,
            &cfg.reddit.user_agent,
        )
        .await
        {
            Ok(posts) if !posts.is_empty() => {
                return Ok(RedditSearchResponse {
                    safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                    query: format!("r/{sub}"),
                    subreddit: Some(sub),
                    mode: "reddit_oauth".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    posts,
                    notes,
                });
            }
            Ok(_) => notes.push("Reddit OAuth returned 0 subreddit posts".to_string()),
            Err(e) => notes.push(format!("Reddit OAuth unavailable: {e}")),
        }
    }

    // Tier 2: Official public RSS feed (`old.reddit.com/r/{sub}/{sort}/.rss`)
    match tokio::time::timeout(
        Duration::from_millis(3_500),
        fetch_subreddit_rss(client, &sub, norm_sort, limit, &cfg.reddit.user_agent),
    )
    .await
    {
        Ok(Ok(posts)) if !posts.is_empty() => {
            return Ok(RedditSearchResponse {
                safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                query: format!("r/{sub}"),
                subreddit: Some(sub),
                mode: "reddit_rss".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                posts,
                notes,
            });
        }
        Ok(Ok(_)) => notes.push("Reddit subreddit RSS returned 0 posts".to_string()),
        Ok(Err(e)) => notes.push(format!("Reddit subreddit RSS unavailable: {e}")),
        Err(_) => notes.push("Reddit subreddit RSS timed out (3500ms)".to_string()),
    }

    // Tier 3: Arctic Shift archival JSON API
    match tokio::time::timeout(
        Duration::from_millis(4_000),
        search_arctic_shift(
            client,
            &cfg.reddit.arctic_shift_base,
            None,
            Some(&sub),
            limit,
        ),
    )
    .await
    {
        Ok(Ok(posts)) if !posts.is_empty() => {
            return Ok(RedditSearchResponse {
                safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                query: format!("r/{sub}"),
                subreddit: Some(sub),
                mode: "arctic_shift".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                posts,
                notes,
            });
        }
        Ok(Ok(_)) => notes.push("Arctic Shift returned 0 subreddit posts".to_string()),
        Ok(Err(e)) => notes.push(format!("Arctic Shift unavailable: {e}")),
        Err(_) => notes.push("Arctic Shift timed out (4000ms)".to_string()),
    }

    // Tier 4: Host-filtered web search
    let hits = search_ddg(client, &format!("site:reddit.com/r/{sub}"), limit.min(25)).await?;
    let posts = filter_web_index_reddit_hits(hits, limit);
    Ok(RedditSearchResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: format!("r/{sub}"),
        subreddit: Some(sub),
        mode: "web_index".to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        posts,
        notes,
    })
}

/// Read a Reddit thread (post + comments) via OAuth -> official `.rss` -> Arctic Shift.
pub async fn fetch_thread(
    url_or_id: &str,
    limit: usize,
    cfg: &Config,
) -> Result<RedditThreadResponse> {
    let client = build_client(&cfg.network, None)?;
    fetch_thread_with_client(&client, url_or_id, limit, cfg).await
}

pub async fn fetch_thread_with_client(
    client: &reqwest::Client,
    url_or_id: &str,
    limit: usize,
    cfg: &Config,
) -> Result<RedditThreadResponse> {
    let started = Instant::now();
    let mut notes = Vec::new();
    let limit = limit.clamp(1, 100);
    let (sub_hint, post_id) =
        parse_reddit_thread_target(url_or_id).ok_or_else(|| LssError::InvalidArgument {
            field: "thread".to_string(),
            message: format!("could not extract Reddit post ID from '{url_or_id}'"),
        })?;

    // Tier 1: Official Reddit OAuth
    if let Some(token) = cfg
        .reddit
        .access_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        match fetch_thread_oauth(
            client,
            sub_hint.as_deref(),
            &post_id,
            limit,
            token,
            &cfg.reddit.user_agent,
        )
        .await
        {
            Ok((post, comments)) => {
                return Ok(RedditThreadResponse {
                    safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                    url: post.url.clone(),
                    mode: "reddit_oauth".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    post,
                    comments,
                    notes,
                });
            }
            Err(e) => notes.push(format!("Reddit OAuth thread failed: {e}")),
        }
    }

    // Tier 2: Official public Atom/RSS thread feed (`old.reddit.com/r/{sub}/comments/{id}/.rss`)
    match tokio::time::timeout(
        Duration::from_millis(3_500),
        fetch_thread_rss(
            client,
            sub_hint.as_deref(),
            &post_id,
            limit,
            &cfg.reddit.user_agent,
        ),
    )
    .await
    {
        Ok(Ok((post, comments))) => {
            return Ok(RedditThreadResponse {
                safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                url: post.url.clone(),
                mode: "reddit_rss".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                post,
                comments,
                notes,
            });
        }
        Ok(Err(e)) => notes.push(format!("Reddit thread RSS unavailable: {e}")),
        Err(_) => notes.push("Reddit thread RSS timed out (3500ms)".to_string()),
    }

    // Tier 3: Arctic Shift archival JSON API (post + comments concurrently)
    match tokio::time::timeout(
        Duration::from_millis(4_500),
        fetch_thread_arctic_shift(client, &cfg.reddit.arctic_shift_base, &post_id, limit),
    )
    .await
    {
        Ok(Ok((post, comments))) => {
            return Ok(RedditThreadResponse {
                safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                url: post.url.clone(),
                mode: "arctic_shift".to_string(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                post,
                comments,
                notes,
            });
        }
        Ok(Err(e)) => notes.push(format!("Arctic Shift thread unavailable: {e}")),
        Err(_) => notes.push("Arctic Shift thread timed out (4500ms)".to_string()),
    }

    Err(LssError::Upstream {
        provider: "reddit".to_string(),
        message: format!(
            "unable to fetch Reddit thread '{post_id}' ({})",
            notes.join("; ")
        ),
    })
}

/// Convert `RedditSearchResponse` into unified `SearchHit` entries for `lss search --sources reddit`.
pub fn to_search_hits(resp: RedditSearchResponse) -> Vec<SearchHit> {
    resp.posts
        .into_iter()
        .map(|p| {
            let mut meta = BTreeMap::new();
            if !p.subreddit.is_empty() {
                meta.insert(
                    "subreddit".to_string(),
                    Value::from(format!("r/{}", p.subreddit)),
                );
            }
            if p.score != 0 {
                meta.insert("upvotes".to_string(), Value::from(p.score));
            }
            if p.num_comments > 0 {
                meta.insert("comments".to_string(), Value::from(p.num_comments));
            }
            meta.insert("reddit_mode".to_string(), Value::from(p.mode.clone()));
            let snippet = if p.selftext.trim().is_empty() {
                if !p.subreddit.is_empty() {
                    format!("r/{} discussion", p.subreddit)
                } else {
                    "Reddit thread".to_string()
                }
            } else {
                p.selftext
            };
            SearchHit {
                title: p.title,
                url: p.url,
                snippet: sanitize_external_text(&snippet, 500),
                source: "reddit".to_string(),
                category: "community".to_string(),
                published_at: p.created_at,
                author: p.author,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tier 1: Official Reddit OAuth (`oauth.reddit.com`)
// ---------------------------------------------------------------------------

fn reddit_headers(user_agent: &str, bearer_token: Option<&str>, accept: &str) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(user_agent)
            .map_err(|e| LssError::Config(format!("invalid Reddit User-Agent header: {e}")))?,
    );
    headers.insert(
        ACCEPT,
        HeaderValue::from_str(accept)
            .map_err(|e| LssError::Config(format!("invalid Accept header: {e}")))?,
    );
    if let Some(tok) = bearer_token {
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {tok}"))
                .map_err(|e| LssError::Config(format!("invalid Reddit OAuth token header: {e}")))?,
        );
    }
    Ok(headers)
}

async fn search_reddit_oauth(
    client: &reqwest::Client,
    query: &str,
    subreddit: Option<&str>,
    sort: &str,
    limit: usize,
    token: &str,
    user_agent: &str,
) -> Result<Vec<RedditPost>> {
    pace_host("oauth.reddit.com", REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let url = match subreddit {
        Some(sub) => format!(
            "https://oauth.reddit.com/r/{sub}/search.json?q={}&restrict_sr=1&sort={sort}&limit={limit}&raw_json=1",
            urlencoding_component(query),
        ),
        None => format!(
            "https://oauth.reddit.com/search.json?q={}&sort={sort}&limit={limit}&raw_json=1",
            urlencoding_component(query),
        ),
    };
    let headers = reddit_headers(user_agent, Some(token), "application/json")?;
    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "reddit_oauth".to_string(),
            message: e.to_string(),
        })?;
    handle_reddit_status("oauth.reddit.com", "reddit_oauth", &resp)?;
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "reddit_oauth".to_string(),
        message: e.to_string(),
    })?;
    search_listing(&val, limit)
}

fn search_listing(val: &Value, limit: usize) -> Result<Vec<RedditPost>> {
    let posts = parse_reddit_listing_json(val, limit, "reddit_oauth");
    if val["kind"] != "Listing"
        || val.get("error").is_some()
        || val["data"].get("error").is_some()
        || !val["data"]["children"].as_array().is_some_and(|rows| {
            rows.len().min(limit) == posts.len()
                && rows.iter().take(limit).all(|row| row["kind"] == "t3")
        })
    {
        return Err(LssError::Parse {
            source_name: "reddit_oauth".into(),
            message: "Invalid search listing".into(),
        });
    }
    Ok(posts)
}

async fn fetch_subreddit_oauth(
    client: &reqwest::Client,
    sub: &str,
    sort: &str,
    limit: usize,
    token: &str,
    user_agent: &str,
) -> Result<Vec<RedditPost>> {
    pace_host("oauth.reddit.com", REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let url = format!("https://oauth.reddit.com/r/{sub}/{sort}.json?limit={limit}&raw_json=1");
    let headers = reddit_headers(user_agent, Some(token), "application/json")?;
    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "reddit_oauth".to_string(),
            message: e.to_string(),
        })?;
    handle_reddit_status("oauth.reddit.com", "reddit_oauth", &resp)?;
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "reddit_oauth".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_reddit_listing_json(&val, limit, "reddit_oauth"))
}

async fn fetch_thread_oauth(
    client: &reqwest::Client,
    subreddit: Option<&str>,
    post_id: &str,
    limit: usize,
    token: &str,
    user_agent: &str,
) -> Result<(RedditPost, Vec<RedditComment>)> {
    pace_host("oauth.reddit.com", REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let url = match subreddit {
        Some(sub) => format!(
            "https://oauth.reddit.com/r/{sub}/comments/{post_id}.json?limit={limit}&raw_json=1"
        ),
        None => {
            format!("https://oauth.reddit.com/comments/{post_id}.json?limit={limit}&raw_json=1")
        }
    };
    let headers = reddit_headers(user_agent, Some(token), "application/json")?;
    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "reddit_oauth".to_string(),
            message: e.to_string(),
        })?;
    handle_reddit_status("oauth.reddit.com", "reddit_oauth", &resp)?;
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "reddit_oauth".to_string(),
        message: e.to_string(),
    })?;
    parse_reddit_thread_json(&val, limit, "reddit_oauth")
}

pub fn parse_reddit_listing_json(val: &Value, limit: usize, mode: &str) -> Vec<RedditPost> {
    let mut posts = Vec::new();
    let Some(children) = val.pointer("/data/children").and_then(|v| v.as_array()) else {
        return posts;
    };
    for child in children.iter().take(limit) {
        if let Some(data) = child.get("data")
            && let Some(post) = parse_reddit_post_obj(data, mode)
        {
            posts.push(post);
        }
    }
    posts
}

pub fn parse_reddit_thread_json(
    val: &Value,
    limit: usize,
    mode: &str,
) -> Result<(RedditPost, Vec<RedditComment>)> {
    let arr = val.as_array().ok_or_else(|| LssError::Parse {
        source_name: mode.to_string(),
        message: "expected JSON array [post_listing, comment_listing]".to_string(),
    })?;
    let post = arr
        .first()
        .and_then(|listing| listing.pointer("/data/children/0/data"))
        .and_then(|d| parse_reddit_post_obj(d, mode))
        .ok_or_else(|| LssError::Parse {
            source_name: mode.to_string(),
            message: "thread JSON missing post entry".to_string(),
        })?;
    let mut comments = Vec::new();
    if let Some(children) = arr
        .get(1)
        .and_then(|listing| listing.pointer("/data/children"))
        .and_then(|v| v.as_array())
    {
        collect_reddit_comments_json(children, 0, limit, &mut comments);
    }
    Ok((post, comments))
}

fn collect_reddit_comments_json(
    children: &[Value],
    depth: usize,
    limit: usize,
    out: &mut Vec<RedditComment>,
) {
    for child in children {
        if out.len() >= limit {
            break;
        }
        if child.get("kind").and_then(|v| v.as_str()) != Some("t1") {
            continue;
        }
        let Some(data) = child.get("data") else {
            continue;
        };
        let body = data.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if body.trim().is_empty() {
            continue;
        }
        out.push(RedditComment {
            id: data
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            author: data
                .get("author")
                .and_then(|v| v.as_str())
                .map(String::from),
            body: sanitize_external_text(body.trim(), 4000),
            created_at: data
                .get("created_utc")
                .and_then(|v| v.as_f64())
                .and_then(|ts| chrono::DateTime::from_timestamp(ts as i64, 0))
                .map(|dt| dt.to_rfc3339()),
            score: data.get("score").and_then(|v| v.as_i64()).unwrap_or(0),
            parent_id: data
                .get("parent_id")
                .and_then(|v| v.as_str())
                .map(String::from),
            depth,
        });
        if let Some(replies) = data
            .pointer("/replies/data/children")
            .and_then(|v| v.as_array())
        {
            collect_reddit_comments_json(replies, depth + 1, limit, out);
        }
    }
}

fn parse_reddit_post_obj(data: &Value, mode: &str) -> Option<RedditPost> {
    let title = data.get("title").and_then(|v| v.as_str())?;
    let id = data
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let subreddit = data
        .get("subreddit")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let permalink = data.get("permalink").and_then(|v| v.as_str()).unwrap_or("");
    let url = if permalink.starts_with("http://") || permalink.starts_with("https://") {
        permalink.to_string()
    } else if !permalink.is_empty() {
        format!("https://www.reddit.com{permalink}")
    } else if !subreddit.is_empty() && !id.is_empty() {
        format!("https://www.reddit.com/r/{subreddit}/comments/{id}/")
    } else {
        data.get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let external_url = data
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|u| !u.is_empty() && *u != url && !u.contains("reddit.com/r/"))
        .map(String::from);
    let created_at = data
        .get("created_utc")
        .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
        .and_then(|ts| chrono::DateTime::from_timestamp(ts as i64, 0))
        .map(|dt| dt.to_rfc3339());
    let selftext = data.get("selftext").and_then(|v| v.as_str()).unwrap_or("");

    Some(RedditPost {
        id,
        url,
        subreddit,
        title: sanitize_external_text(title, 300),
        author: data.get("author").and_then(|v| v.as_str()).map(|s| {
            s.trim_start_matches("/u/")
                .trim_start_matches("u/")
                .to_string()
        }),
        selftext: sanitize_external_text(selftext.trim(), 8000),
        external_url,
        created_at,
        score: data.get("score").and_then(|v| v.as_i64()).unwrap_or(0),
        num_comments: data
            .get("num_comments")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        mode: mode.to_string(),
    })
}

// ---------------------------------------------------------------------------
// Tier 2: Official Public Atom/RSS Feeds (`old.reddit.com/*.rss`)
// ---------------------------------------------------------------------------

async fn search_reddit_rss(
    client: &reqwest::Client,
    query: &str,
    subreddit: Option<&str>,
    sort: &str,
    limit: usize,
    user_agent: &str,
) -> Result<Vec<RedditPost>> {
    pace_host("old.reddit.com", REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let url = match subreddit {
        Some(sub) => format!(
            "https://old.reddit.com/r/{sub}/search.rss?q={}&restrict_sr=on&sort={sort}&limit={limit}",
            urlencoding_component(query),
        ),
        None => format!(
            "https://old.reddit.com/search.rss?q={}&sort={sort}&limit={limit}",
            urlencoding_component(query),
        ),
    };
    let xml = fetch_reddit_rss_xml(client, &url, user_agent).await?;
    parse_search_feed(&xml, subreddit, limit)
}

fn parse_search_feed(xml: &str, subreddit: Option<&str>, limit: usize) -> Result<Vec<RedditPost>> {
    let invalid = || LssError::Parse {
        source_name: "reddit_rss".into(),
        message: "Invalid search feed".into(),
    };
    let doc = roxmltree::Document::parse(xml).map_err(|_| invalid())?;
    let feed = doc.root_element();
    let atom = "http://www.w3.org/2005/Atom";
    let has = |key| {
        feed.children()
            .any(|n| n.has_tag_name((atom, key)) && n.text().is_some_and(|v| !v.trim().is_empty()))
    };
    if !feed.has_tag_name((atom, "feed"))
        || !has("id")
        || !has("title")
        || !has("updated")
        || feed
            .descendants()
            .any(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("error"))
    {
        return Err(invalid());
    }
    let posts = parse_reddit_atom_posts(xml, subreddit, limit);
    let entries = feed
        .children()
        .filter(|node| node.has_tag_name((atom, "entry")))
        .count();
    if posts.len() != entries.min(limit)
        || feed
            .descendants()
            .filter(|node| node.has_tag_name("entry"))
            .count()
            != entries
    {
        return Err(invalid());
    }
    Ok(posts)
}

async fn fetch_subreddit_rss(
    client: &reqwest::Client,
    sub: &str,
    sort: &str,
    limit: usize,
    user_agent: &str,
) -> Result<Vec<RedditPost>> {
    pace_host("old.reddit.com", REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let url = if sort == "hot" {
        format!("https://old.reddit.com/r/{sub}/.rss?limit={limit}")
    } else {
        format!("https://old.reddit.com/r/{sub}/{sort}/.rss?limit={limit}")
    };
    let xml = fetch_reddit_rss_xml(client, &url, user_agent).await?;
    Ok(parse_reddit_atom_posts(&xml, Some(sub), limit))
}

async fn fetch_thread_rss(
    client: &reqwest::Client,
    subreddit: Option<&str>,
    post_id: &str,
    limit: usize,
    user_agent: &str,
) -> Result<(RedditPost, Vec<RedditComment>)> {
    pace_host("old.reddit.com", REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let url = match subreddit {
        Some(sub) => {
            format!("https://old.reddit.com/r/{sub}/comments/{post_id}/.rss?limit={limit}")
        }
        None => format!("https://old.reddit.com/comments/{post_id}/.rss?limit={limit}"),
    };
    let xml = fetch_reddit_rss_xml(client, &url, user_agent).await?;
    parse_reddit_atom_thread(&xml, subreddit, post_id, limit)
}

async fn fetch_reddit_rss_xml(
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
) -> Result<String> {
    let headers = reddit_headers(
        user_agent,
        None,
        "application/atom+xml, application/rss+xml, application/xml, text/xml",
    )?;
    let resp = client
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "reddit_rss".to_string(),
            message: e.to_string(),
        })?;
    handle_reddit_status("old.reddit.com", "reddit_rss", &resp)?;
    if resp.url().path().starts_with("/login") {
        return Err(LssError::Upstream {
            provider: "reddit_rss".to_string(),
            message: "redirected to Reddit login page (falling back to archival/index tiers)"
                .to_string(),
        });
    }
    resp.text().await.map_err(|e| LssError::Upstream {
        provider: "reddit_rss".to_string(),
        message: e.to_string(),
    })
}

pub fn parse_reddit_atom_posts(
    xml: &str,
    fallback_sub: Option<&str>,
    limit: usize,
) -> Vec<RedditPost> {
    let mut posts = Vec::new();
    for entry in iter_atom_entries(xml).take(limit) {
        let title = decode_xml_entities(&extract_xml_tag(entry, "title").unwrap_or_default());
        let link = extract_atom_link_href(entry).unwrap_or_default();
        if title.trim().is_empty() || link.is_empty() {
            continue;
        }
        let raw_id = extract_xml_tag(entry, "id").unwrap_or_default();
        let (sub_from_url, id_from_url) =
            parse_reddit_thread_target(&link).unwrap_or((None, String::new()));
        let id = raw_id
            .strip_prefix("t3_")
            .map(String::from)
            .filter(|s| !s.is_empty())
            .or_else(|| (!id_from_url.is_empty()).then_some(id_from_url))
            .unwrap_or(raw_id);
        let subreddit = extract_atom_category_term(entry)
            .or(sub_from_url)
            .or_else(|| fallback_sub.map(String::from))
            .unwrap_or_default();
        let author = extract_atom_author_name(entry);
        let updated =
            extract_xml_tag(entry, "updated").or_else(|| extract_xml_tag(entry, "published"));
        let raw_content = extract_xml_tag_any_attrs(entry, "content").unwrap_or_default();
        let clean_body = clean_reddit_rss_html(&raw_content);

        posts.push(RedditPost {
            id,
            url: link,
            subreddit,
            title: sanitize_external_text(title.trim(), 300),
            author,
            selftext: sanitize_external_text(&clean_body, 4000),
            external_url: None,
            created_at: updated,
            score: 0,
            num_comments: 0,
            mode: "reddit_rss".to_string(),
        });
    }
    posts
}

pub fn parse_reddit_atom_thread(
    xml: &str,
    fallback_sub: Option<&str>,
    fallback_id: &str,
    limit: usize,
) -> Result<(RedditPost, Vec<RedditComment>)> {
    let entries: Vec<&str> = iter_atom_entries(xml).collect();
    let first = entries.first().copied().ok_or_else(|| LssError::Parse {
        source_name: "reddit_rss".to_string(),
        message: "Reddit thread RSS contained zero entries".to_string(),
    })?;

    let post_title = decode_xml_entities(&extract_xml_tag(first, "title").unwrap_or_default());
    let post_link = extract_atom_link_href(first).unwrap_or_else(|| match fallback_sub {
        Some(sub) => format!("https://www.reddit.com/r/{sub}/comments/{fallback_id}/"),
        None => format!("https://www.reddit.com/comments/{fallback_id}/"),
    });
    let (sub_from_url, id_from_url) =
        parse_reddit_thread_target(&post_link).unwrap_or((None, fallback_id.to_string()));
    let subreddit = extract_atom_category_term(first)
        .or(sub_from_url)
        .or_else(|| fallback_sub.map(String::from))
        .unwrap_or_default();
    let post_body =
        clean_reddit_rss_html(&extract_xml_tag_any_attrs(first, "content").unwrap_or_default());
    let post = RedditPost {
        id: if id_from_url.is_empty() {
            fallback_id.to_string()
        } else {
            id_from_url
        },
        url: post_link,
        subreddit,
        title: sanitize_external_text(post_title.trim(), 300),
        author: extract_atom_author_name(first),
        selftext: sanitize_external_text(&post_body, 8000),
        external_url: None,
        created_at: extract_xml_tag(first, "updated")
            .or_else(|| extract_xml_tag(first, "published")),
        score: 0,
        num_comments: entries.len().saturating_sub(1) as u64,
        mode: "reddit_rss".to_string(),
    };

    let mut comments = Vec::new();
    for entry in entries.iter().skip(1).take(limit) {
        let raw_id = extract_xml_tag(entry, "id").unwrap_or_default();
        let cid = raw_id.strip_prefix("t1_").unwrap_or(&raw_id).to_string();
        let body =
            clean_reddit_rss_html(&extract_xml_tag_any_attrs(entry, "content").unwrap_or_default());
        if body.trim().is_empty() {
            continue;
        }
        comments.push(RedditComment {
            id: cid,
            author: extract_atom_author_name(entry),
            body: sanitize_external_text(body.trim(), 4000),
            created_at: extract_xml_tag(entry, "updated")
                .or_else(|| extract_xml_tag(entry, "published")),
            score: 0,
            parent_id: None,
            depth: 0,
        });
    }

    Ok((post, comments))
}

// ---------------------------------------------------------------------------
// Tier 3: Public Arctic Shift Archival JSON API
// ---------------------------------------------------------------------------

async fn search_arctic_shift(
    client: &reqwest::Client,
    base_url: &str,
    query: Option<&str>,
    subreddit: Option<&str>,
    limit: usize,
) -> Result<Vec<RedditPost>> {
    let base = base_url.trim_end_matches('/');
    let mut params = vec![
        format!("limit={}", limit.clamp(1, 50)),
        "sort=desc".to_string(),
    ];
    if let Some(sub) = subreddit.filter(|s| !s.trim().is_empty()) {
        params.push(format!("subreddit={}", urlencoding_component(sub)));
    }
    if let Some(q) = query.filter(|s| !s.trim().is_empty()) {
        params.push(format!("title={}", urlencoding_component(q)));
    }
    let url = format!("{base}/api/posts/search?{}", params.join("&"));
    pace_url(&url, REDDIT_PACING, REDDIT_MAX_WAIT).await?;

    let resp = client
        .get(&url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "arctic_shift".to_string(),
            message: e.to_string(),
        })?;
    let host = resp
        .url()
        .host_str()
        .unwrap_or("arctic-shift.photon-reddit.com")
        .to_string();
    handle_reddit_status(&host, "arctic_shift", &resp)?;
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "arctic_shift".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_arctic_shift_posts(&val, limit))
}

async fn fetch_thread_arctic_shift(
    client: &reqwest::Client,
    base_url: &str,
    post_id: &str,
    limit: usize,
) -> Result<(RedditPost, Vec<RedditComment>)> {
    let base = base_url.trim_end_matches('/');
    let post_url = format!(
        "{base}/api/posts/ids?ids={}",
        urlencoding_component(post_id)
    );
    let comments_url = format!(
        "{base}/api/comments/search?link_id=t3_{}&limit={}&sort=asc",
        urlencoding_component(post_id),
        limit.clamp(1, 100)
    );
    let host = url::Url::parse(&post_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_else(|| "arctic-shift.photon-reddit.com".to_string());
    pace_url(&post_url, REDDIT_PACING, REDDIT_MAX_WAIT).await?;

    let post_resp = client
        .get(&post_url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "arctic_shift".to_string(),
            message: e.to_string(),
        })?;
    handle_reddit_status(&host, "arctic_shift", &post_resp)?;

    let post_val: Value = post_resp.json().await.map_err(|e| LssError::Parse {
        source_name: "arctic_shift".to_string(),
        message: e.to_string(),
    })?;
    let posts = parse_arctic_shift_posts(&post_val, 1);
    let post = posts.into_iter().next().ok_or_else(|| LssError::Parse {
        source_name: "arctic_shift".to_string(),
        message: format!("Arctic Shift has no post with id '{post_id}'"),
    })?;

    pace_url(&comments_url, REDDIT_PACING, REDDIT_MAX_WAIT).await?;
    let cmt_resp = client
        .get(&comments_url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "arctic_shift".to_string(),
            message: e.to_string(),
        })?;
    handle_reddit_status(&host, "arctic_shift", &cmt_resp)?;
    let comments = cmt_resp
        .json::<Value>()
        .await
        .map(|v| parse_arctic_shift_comments(&v, limit))
        .unwrap_or_default();
    Ok((post, comments))
}

pub fn parse_arctic_shift_posts(val: &Value, limit: usize) -> Vec<RedditPost> {
    let mut posts = Vec::new();
    let Some(arr) = val.get("data").and_then(|v| v.as_array()) else {
        return posts;
    };
    for item in arr.iter().take(limit) {
        if let Some(post) = parse_reddit_post_obj(item, "arctic_shift") {
            posts.push(post);
        }
    }
    posts
}

pub fn parse_arctic_shift_comments(val: &Value, limit: usize) -> Vec<RedditComment> {
    let mut comments = Vec::new();
    let Some(arr) = val.get("data").and_then(|v| v.as_array()) else {
        return comments;
    };
    for item in arr.iter().take(limit) {
        let body = item.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if body.trim().is_empty() {
            continue;
        }
        comments.push(RedditComment {
            id: item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            author: item
                .get("author")
                .and_then(|v| v.as_str())
                .map(String::from),
            body: sanitize_external_text(body.trim(), 4000),
            created_at: item
                .get("created_utc")
                .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
                .and_then(|ts| chrono::DateTime::from_timestamp(ts as i64, 0))
                .map(|dt| dt.to_rfc3339()),
            score: item.get("score").and_then(|v| v.as_i64()).unwrap_or(0),
            parent_id: item
                .get("parent_id")
                .and_then(|v| v.as_str())
                .map(String::from),
            depth: 0,
        });
    }
    comments
}

// ---------------------------------------------------------------------------
// Tier 4 & URL / XML / Status Helpers
// ---------------------------------------------------------------------------

pub fn is_reddit_host(url_str: &str) -> bool {
    url::Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| h == "reddit.com" || h.ends_with(".reddit.com") || h == "redd.it")
}

pub fn filter_web_index_reddit_hits(hits: Vec<SearchHit>, limit: usize) -> Vec<RedditPost> {
    hits.into_iter()
        .filter(|h| is_reddit_host(&h.url))
        .take(limit)
        .map(|h| {
            let (sub, id) = parse_reddit_thread_target(&h.url).unwrap_or((None, String::new()));
            RedditPost {
                id,
                url: h.url,
                subreddit: sub.unwrap_or_default(),
                title: h.title,
                author: h.author,
                selftext: h.snippet,
                external_url: None,
                created_at: h.published_at,
                score: 0,
                num_comments: 0,
                mode: "web_index".to_string(),
            }
        })
        .collect()
}

fn validate_reddit_post_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().strip_prefix("t3_").unwrap_or(raw.trim());
    let without_ext = trimmed
        .strip_suffix(".json")
        .or_else(|| trimmed.strip_suffix(".rss"))
        .unwrap_or(trimmed);
    if (4..=12).contains(&without_ext.len())
        && without_ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        Some(without_ext.to_string())
    } else {
        None
    }
}

pub fn parse_reddit_thread_target(input: &str) -> Option<(Option<String>, String)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(u) = url::Url::parse(trimmed) {
        if !matches!(u.scheme(), "http" | "https") {
            return None;
        }
        let host = u.host_str().unwrap_or("").to_ascii_lowercase();
        if !(host == "reddit.com" || host.ends_with(".reddit.com") || host == "redd.it") {
            return None;
        }
        let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
        if host == "redd.it" {
            let id = validate_reddit_post_id(segs.first().copied()?)?;
            return Some((None, id));
        }
        // /r/{sub}/comments/{id}/... or /comments/{id}/...
        for (i, seg) in segs.iter().enumerate() {
            if *seg == "comments"
                && let Some(raw_id) = segs.get(i + 1)
            {
                let id = validate_reddit_post_id(raw_id)?;
                let sub = if i >= 2 && segs[i - 2] == "r" {
                    let cleaned = clean_subreddit(segs[i - 1]);
                    if cleaned.is_empty() || cleaned != segs[i - 1] {
                        return None;
                    }
                    Some(cleaned)
                } else {
                    None
                };
                return Some((sub, id));
            }
        }
        return None;
    }
    validate_reddit_post_id(trimmed).map(|id| (None, id))
}

fn clean_subreddit(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('/')
        .trim_start_matches("r/")
        .trim_matches('/')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect()
}

fn normalize_search_sort(sort: &str) -> &'static str {
    match sort.trim().to_ascii_lowercase().as_str() {
        "new" | "latest" => "new",
        "top" => "top",
        "comments" => "comments",
        "hot" => "hot",
        _ => "relevance",
    }
}

fn normalize_listing_sort(sort: &str) -> &'static str {
    match sort.trim().to_ascii_lowercase().as_str() {
        "new" | "latest" => "new",
        "top" => "top",
        "rising" => "rising",
        _ => "hot",
    }
}

fn handle_reddit_status(host: &str, provider: &str, resp: &reqwest::Response) -> Result<()> {
    let status = resp.status().as_u16();
    if status == 429 {
        let delay =
            note_retry_after_headers(host, resp.headers()).unwrap_or(Duration::from_secs(5));
        note_retry_after(host, delay);
        return Err(LssError::RateLimited {
            provider: provider.to_string(),
            reason: format!("HTTP 429 from {host} (retry after {}s)", delay.as_secs()),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: provider.to_string(),
            message: format!("HTTP {status}"),
        });
    }
    Ok(())
}

fn iter_atom_entries(xml: &str) -> impl Iterator<Item = &str> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find("<entry>")?;
        let after = &rest[start + 7..];
        let end = after.find("</entry>")?;
        let block = &after[..end];
        rest = &after[end + 8..];
        Some(block)
    })
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)? + s;
    Some(xml[s..e].trim().to_string())
}

fn extract_xml_tag_any_attrs(xml: &str, tag: &str) -> Option<String> {
    let open_prefix = format!("<{tag}");
    let close = format!("</{tag}>");
    let tag_start = xml.find(&open_prefix)?;
    let gt = xml[tag_start..].find('>')? + tag_start + 1;
    let end = xml[gt..].find(&close)? + gt;
    Some(xml[gt..end].trim().to_string())
}

fn extract_atom_link_href(entry: &str) -> Option<String> {
    let mut rest = entry;
    while let Some(pos) = rest.find("<link ") {
        let after = &rest[pos..];
        let end = after.find('>')?;
        let tag = &after[..end];
        rest = &after[end + 1..];
        if let Some(href_pos) = tag.find("href=\"") {
            let val_start = href_pos + 6;
            if let Some(val_end) = tag[val_start..].find('"') {
                return Some(decode_xml_entities(&tag[val_start..val_start + val_end]));
            }
        }
    }
    None
}

fn extract_atom_category_term(entry: &str) -> Option<String> {
    let pos = entry.find("<category ")?;
    let after = &entry[pos..];
    let end = after.find('>')?;
    let tag = &after[..end];
    let term_pos = tag.find("term=\"")?;
    let val_start = term_pos + 6;
    let val_end = tag[val_start..].find('"')?;
    let raw = &tag[val_start..val_start + val_end];
    let clean = clean_subreddit(raw);
    (!clean.is_empty()).then_some(clean)
}

fn extract_atom_author_name(entry: &str) -> Option<String> {
    let author_block = extract_xml_tag(entry, "author")?;
    let name = extract_xml_tag(&author_block, "name")?;
    let clean = decode_xml_entities(&name)
        .trim()
        .trim_start_matches("/u/")
        .trim_start_matches("u/")
        .to_string();
    (!clean.is_empty()).then_some(clean)
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn clean_reddit_rss_html(encoded_html: &str) -> String {
    let decoded = decode_xml_entities(encoded_html);
    let stripped = strip_simple_html_tags(&decoded);
    // Strip standard Reddit RSS footer ("submitted by /u/... [link] [comments]")
    let trimmed = stripped
        .split("submitted by")
        .next()
        .unwrap_or(&stripped)
        .replace("[link]", "")
        .replace("[comments]", "");
    trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_real_listing_counts_as_an_empty_direct_answer() {
        let mut value = json!({"kind":"Listing","data":{"children":[]}});
        assert!(search_listing(&value, 5).unwrap().is_empty());
        value["error"] = json!(403);
        assert!(search_listing(&value, 5).is_err());
        value["kind"] = json!("Error");
        assert!(search_listing(&value, 5).is_err());
        assert!(search_listing(&json!({"data":{"children":[]}}), 5).is_err());
    }

    #[test]
    fn direct_empty_requires_a_real_feed() {
        assert!(
            super::parse_search_feed(
                r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>search</title><id>search/foo</id><updated>2026-12-24T21:30:00Z</updated></feed>"#,
                None,
                5
            )
            .unwrap()
            .is_empty()
        );
        for invalid in [
            "<html>blocked</html>",
            "<feed>",
            "<feed><entry/></feed>",
            r#"<feed xmlns="urn:error"><error>blocked</error></feed>"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><error>blocked</error></feed>"#,
            r#"<feed xmlns="http://www.w3.org/2005/Atom"/>"#,
            "",
        ] {
            assert!(super::parse_search_feed(invalid, None, 5).is_err());
        }
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn parses_reddit_atom_rss_search_and_thread() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <author><name>/u/rustacean</name></author>
    <category term="rust" label="r/rust"/>
    <content type="html">&lt;div class="md"&gt;&lt;p&gt;Zero-ban RSS feeds work great.&lt;/p&gt;&lt;/div&gt; submitted by /u/rustacean [link] [comments]</content>
    <id>t3_1abc2de</id>
    <link href="https://www.reddit.com/r/rust/comments/1abc2de/zero_ban_rss/"/>
    <updated>2026-12-01T10:00:00+00:00</updated>
    <title>Zero-ban RSS feeds in Rust</title>
  </entry>
  <entry>
    <author><name>/u/commenter</name></author>
    <category term="rust" label="r/rust"/>
    <content type="html">&lt;div class="md"&gt;&lt;p&gt;Confirmed, old.reddit.com .rss never hits JSON rate bans.&lt;/p&gt;&lt;/div&gt;</content>
    <id>t1_xyz987</id>
    <link href="https://www.reddit.com/r/rust/comments/1abc2de/zero_ban_rss/xyz987/"/>
    <updated>2026-12-01T10:15:00+00:00</updated>
    <title>/u/commenter on Zero-ban RSS feeds in Rust</title>
  </entry>
</feed>"#;

        let posts = parse_reddit_atom_posts(feed, None, 10);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].id, "1abc2de");
        assert_eq!(posts[0].subreddit, "rust");
        assert_eq!(posts[0].author.as_deref(), Some("rustacean"));
        assert_eq!(posts[0].title, "Zero-ban RSS feeds in Rust");
        assert_eq!(posts[0].selftext, "Zero-ban RSS feeds work great.");
        assert_eq!(posts[0].mode, "reddit_rss");

        let (post, comments) = parse_reddit_atom_thread(feed, Some("rust"), "1abc2de", 10).unwrap();
        assert_eq!(post.id, "1abc2de");
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].id, "xyz987");
        assert_eq!(comments[0].author.as_deref(), Some("commenter"));
        assert!(comments[0].body.contains("never hits JSON rate bans"));
    }

    #[test]
    fn parses_arctic_shift_and_oauth_thread_json() {
        let as_posts = json!({
            "data": [{
                "id": "abc123",
                "subreddit": "LocalLLaMA",
                "title": "Running 2B decision models locally",
                "author": "alice",
                "selftext": "Benchmark numbers attached.",
                "permalink": "/r/LocalLLaMA/comments/abc123/running_2b/",
                "score": 312,
                "num_comments": 45,
                "created_utc": 1764580000
            }]
        });
        let posts = parse_arctic_shift_posts(&as_posts, 5);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].subreddit, "LocalLLaMA");
        assert_eq!(posts[0].score, 312);
        assert_eq!(posts[0].mode, "arctic_shift");

        let oauth_thread = json!([
            {
                "data": {
                    "children": [{
                        "kind": "t3",
                        "data": {
                            "id": "abc123",
                            "subreddit": "LocalLLaMA",
                            "title": "Post title",
                            "author": "op",
                            "selftext": "Body",
                            "permalink": "/r/LocalLLaMA/comments/abc123/post/",
                            "score": 42,
                            "num_comments": 2
                        }
                    }]
                }
            },
            {
                "data": {
                    "children": [{
                        "kind": "t1",
                        "data": {
                            "id": "c1",
                            "author": "bob",
                            "body": "Top comment",
                            "score": 15,
                            "parent_id": "t3_abc123",
                            "replies": {
                                "data": {
                                    "children": [{
                                        "kind": "t1",
                                        "data": {
                                            "id": "c2",
                                            "author": "carol",
                                            "body": "Nested reply",
                                            "score": 7,
                                            "parent_id": "t1_c1"
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        ]);
        let (post, comments) = parse_reddit_thread_json(&oauth_thread, 10, "reddit_oauth").unwrap();
        assert_eq!(post.id, "abc123");
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].depth, 0);
        assert_eq!(comments[1].depth, 1);
        assert_eq!(comments[1].body, "Nested reply");
    }

    #[test]
    fn parses_reddit_targets_and_filters_hosts() {
        assert_eq!(
            parse_reddit_thread_target("https://www.reddit.com/r/rust/comments/1abcde/title/"),
            Some((Some("rust".to_string()), "1abcde".to_string()))
        );
        assert_eq!(
            parse_reddit_thread_target("https://redd.it/1abcde"),
            Some((None, "1abcde".to_string()))
        );
        assert_eq!(
            parse_reddit_thread_target("t3_1abcde"),
            Some((None, "1abcde".to_string()))
        );
        assert!(is_reddit_host("https://old.reddit.com/r/rust"));
        assert!(!is_reddit_host("https://example.com/reddit"));
        // Reject non-http schemes, path traversal, and non-Reddit hosts; strip .json suffix.
        assert_eq!(
            parse_reddit_thread_target("x://redd.it/..\\api\\v1\\me"),
            None
        );
        assert_eq!(
            parse_reddit_thread_target("https://example.com/blog/comments/1abcde"),
            None
        );
        assert_eq!(
            parse_reddit_thread_target("https://old.reddit.com/r/rust/comments/1abcde.json"),
            Some((Some("rust".to_string()), "1abcde".to_string()))
        );
    }
}

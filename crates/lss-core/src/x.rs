use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::{build_client, note_retry_after, note_retry_after_headers, pace_host, pace_url};
use crate::proxy::ProxyPool;
use crate::search::web::strip_simple_html_tags;
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};
use crate::types::{XArticle, XMedia, XMissingPost, XPost, XSearchResponse, XThreadResponse};

const X_API_V2_BASE: &str = "https://api.x.com/2";
const X_PACING_INTERVAL: Duration = Duration::from_millis(350);
const X_MAX_WAIT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone)]
pub struct XSearchOptions {
    pub limit: usize,
    /// When true, prefer chronological/latest ordering where supported (e.g. X API v2 `sort_order=recency`).
    pub latest: bool,
    /// Maximum pagination pages for official X API v2 search (1..=10).
    pub max_pages: usize,
}

impl Default for XSearchOptions {
    fn default() -> Self {
        Self {
            limit: 12,
            latest: false,
            max_pages: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub enum XLookupOutcome {
    Found(Box<XPost>),
    Missing { id: String, reason: String },
}

/// Keyword search requires access to the official recent search API.
/// Missing access, empty results and upstream errors never trigger another provider.
pub async fn search_x(
    query: &str,
    limit: usize,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<XSearchResponse> {
    let opts = XSearchOptions {
        limit,
        ..Default::default()
    };
    search_x_with_options(query, &opts, cfg, proxy_pool).await
}

pub async fn search_x_with_options(
    query: &str,
    opts: &XSearchOptions,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<XSearchResponse> {
    let client = build_client(&cfg.network, None)?;
    search_x_with_client(&client, query, opts, cfg, proxy_pool).await
}

/// Callers providing their own client must disable redirects.
pub async fn search_x_with_client(
    client: &reqwest::Client,
    query: &str,
    opts: &XSearchOptions,
    cfg: &Config,
    _proxy_pool: Option<&ProxyPool>,
) -> Result<XSearchResponse> {
    let started = Instant::now();
    let token = cfg
        .x
        .api_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LssError::MissingCredential {
            provider: "x_api_v2".into(),
            env_var: "X_BEARER_TOKEN".into(),
        })?;
    let posts = search_x_api_v2(client, query, opts, token).await?;
    Ok(XSearchResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        mode: "api_v2".into(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        posts,
        notes: vec![],
    })
}

/// Fetch a single X post by URL or numeric ID via separate public/BYOK tiers:
/// 1. Official X API v2 (`/2/tweets/{id}`) when `X_BEARER_TOKEN` is configured.
/// 2. Concurrent public zero-auth embed API (FxTwitter/VxTwitter) + X Syndication (`cdn.syndication.twimg.com`).
/// 3. Public oEmbed (`publish.twitter.com/oembed`).
/// 4. Wayback Machine CDX snapshot recovery when live endpoints report unavailable.
pub async fn fetch_tweet_by_id(tweet_id_or_url: &str, cfg: &Config) -> Result<XPost> {
    match lookup_tweet_outcome(tweet_id_or_url, cfg).await? {
        XLookupOutcome::Found(post) => Ok(*post),
        XLookupOutcome::Missing { id, reason } => Err(LssError::Parse {
            source_name: "x_lookup".to_string(),
            message: format!("post {id} is unavailable ({reason})"),
        }),
    }
}

/// Alias matching `lss x post <url_or_id>`.
pub async fn fetch_post(tweet_id_or_url: &str, cfg: &Config) -> Result<XPost> {
    fetch_tweet_by_id(tweet_id_or_url, cfg).await
}

pub async fn fetch_post_with_client(
    client: &reqwest::Client,
    tweet_id_or_url: &str,
    cfg: &Config,
) -> Result<XPost> {
    match lookup_tweet_outcome_with_client(client, tweet_id_or_url, cfg, false).await? {
        XLookupOutcome::Found(post) => Ok(*post),
        XLookupOutcome::Missing { id, reason } => Err(LssError::Parse {
            source_name: "x_lookup".to_string(),
            message: format!("post {id} is unavailable ({reason})"),
        }),
    }
}

pub async fn lookup_tweet_outcome(tweet_id_or_url: &str, cfg: &Config) -> Result<XLookupOutcome> {
    let client = build_client(&cfg.network, None)?;
    lookup_tweet_outcome_with_client(&client, tweet_id_or_url, cfg, false).await
}

async fn lookup_tweet_outcome_with_client(
    client: &reqwest::Client,
    tweet_id_or_url: &str,
    cfg: &Config,
    require_article: bool,
) -> Result<XLookupOutcome> {
    let tweet_id = extract_tweet_id(tweet_id_or_url).ok_or_else(|| LssError::InvalidArgument {
        field: "tweet".to_string(),
        message: format!("could not extract numeric post ID from '{tweet_id_or_url}'"),
    })?;
    let hint_handle = extract_handle_hint(tweet_id_or_url);

    // Tier 1: Official X API v2 BYOK (skipped if caller requires attached X Article body not returned by v2)
    let mut fallback_post: Option<Box<XPost>> = None;
    if let Some(token) = cfg
        .x
        .api_bearer_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        && let Ok(XLookupOutcome::Found(post)) = fetch_tweet_api_v2(client, &tweet_id, token).await
    {
        if !require_article || post.article.is_some() {
            return Ok(XLookupOutcome::Found(post));
        }
        fallback_post = Some(post);
    }

    // Tier 2: Race primary public embed API (FxTwitter) + X Syndication concurrently for lowest latency.
    // FxTwitter is preferred when both succeed because it carries full NoteTweet & X Article bodies.
    let primary_embed = cfg.x.embed_api_bases.first().cloned();
    let (embed_res, synd_res) = tokio::join!(
        async {
            match primary_embed.as_deref() {
                Some(base) => tokio::time::timeout(
                    Duration::from_millis(3_500),
                    fetch_tweet_embed_api(client, base, hint_handle.as_deref(), &tweet_id),
                )
                .await
                .ok()
                .and_then(|r| r.ok()),
                None => None,
            }
        },
        async {
            tokio::time::timeout(
                Duration::from_millis(3_500),
                fetch_tweet_syndication(client, &tweet_id),
            )
            .await
            .ok()
            .and_then(|r| r.ok())
        }
    );

    let mut embed_missing: Option<(String, String)> = None;
    match embed_res {
        Some(XLookupOutcome::Found(post)) => {
            if !require_article || post.article.is_some() {
                return Ok(XLookupOutcome::Found(post));
            }
            if fallback_post.is_none() {
                fallback_post = Some(post);
            }
        }
        Some(XLookupOutcome::Missing { id, reason }) => embed_missing = Some((id, reason)),
        None => {}
    }
    let mut synd_missing: Option<(String, String)> = None;
    match synd_res {
        Some(XLookupOutcome::Found(post)) => {
            if !require_article || post.article.is_some() {
                return Ok(XLookupOutcome::Found(post));
            }
            if fallback_post.is_none() {
                fallback_post = Some(post);
            }
        }
        Some(XLookupOutcome::Missing { id, reason }) => synd_missing = Some((id, reason)),
        None => {}
    }

    // Secondary configured embed bases (e.g. VxTwitter)
    for base in cfg.x.embed_api_bases.iter().skip(1) {
        if let Ok(Ok(XLookupOutcome::Found(post))) = tokio::time::timeout(
            Duration::from_millis(3_000),
            fetch_tweet_embed_api(client, base, hint_handle.as_deref(), &tweet_id),
        )
        .await
        {
            if !require_article || post.article.is_some() {
                return Ok(XLookupOutcome::Found(post));
            }
            if fallback_post.is_none() {
                fallback_post = Some(post);
            }
        }
    }

    if let Some(post) = fallback_post {
        return Ok(XLookupOutcome::Found(post));
    }

    // Tier 2c: Public oEmbed fallback (zero auth, returns author + HTML blockquote text)
    if let Ok(Ok(XLookupOutcome::Found(post))) = tokio::time::timeout(
        Duration::from_millis(3_000),
        fetch_tweet_oembed(client, hint_handle.as_deref(), &tweet_id),
    )
    .await
    {
        return Ok(XLookupOutcome::Found(post));
    }

    // Tier 4: Wayback Machine CDX snapshot recovery when live public endpoints miss or return tombstone
    if let Ok(Ok(Some(post))) = tokio::time::timeout(
        Duration::from_millis(4_000),
        fetch_tweet_wayback(client, hint_handle.as_deref(), &tweet_id),
    )
    .await
    {
        return Ok(XLookupOutcome::Found(Box::new(post)));
    }

    if let Some((id, reason)) = synd_missing {
        return Ok(XLookupOutcome::Missing { id, reason });
    }
    if let Some((id, reason)) = embed_missing {
        return Ok(XLookupOutcome::Missing { id, reason });
    }

    Ok(XLookupOutcome::Missing {
        id: tweet_id,
        reason: "unavailable_across_public_tiers".to_string(),
    })
}

/// Walk upward through `in_reply_to_id` to reconstruct an X thread oldest-first.
/// Cycle-safe and bounded by `max_depth` (clamped to 1..=50).
pub async fn fetch_thread(
    tweet_id_or_url: &str,
    max_depth: usize,
    cfg: &Config,
) -> Result<XThreadResponse> {
    let client = build_client(&cfg.network, None)?;
    fetch_thread_with_client(&client, tweet_id_or_url, max_depth, cfg).await
}

pub async fn fetch_thread_with_client(
    client: &reqwest::Client,
    tweet_id_or_url: &str,
    max_depth: usize,
    cfg: &Config,
) -> Result<XThreadResponse> {
    let started = Instant::now();
    let max_steps = max_depth.clamp(1, 50);
    let mut visited = HashSet::new();
    let mut chain: Vec<XPost> = Vec::new();
    let mut missing: Option<XMissingPost> = None;

    let mut current_target = tweet_id_or_url.to_string();
    let mut current_id =
        extract_tweet_id(&current_target).ok_or_else(|| LssError::InvalidArgument {
            field: "tweet".to_string(),
            message: format!("could not extract numeric post ID from '{tweet_id_or_url}'"),
        })?;

    for _ in 0..max_steps {
        if !visited.insert(current_id.clone()) {
            break;
        }
        match lookup_tweet_outcome_with_client(client, &current_target, cfg, false).await? {
            XLookupOutcome::Found(post) => {
                let next_parent = post.in_reply_to_id.clone();
                let next_handle = post.in_reply_to_handle.clone();
                chain.push(*post);
                match next_parent {
                    Some(pid) if !pid.is_empty() && !visited.contains(&pid) => {
                        current_target = match next_handle {
                            Some(h) if !h.is_empty() => format!("https://x.com/{h}/status/{pid}"),
                            _ => pid.clone(),
                        };
                        current_id = pid;
                    }
                    _ => break,
                }
            }
            XLookupOutcome::Missing { id, reason } => {
                missing = Some(XMissingPost { id, reason });
                break;
            }
        }
    }

    if chain.is_empty()
        && let Some(m) = missing
    {
        return Err(LssError::Parse {
            source_name: "x_thread".to_string(),
            message: format!("starting post {} is unavailable ({})", m.id, m.reason),
        });
    }

    chain.reverse(); // oldest-first
    let complete = missing.is_none()
        && chain
            .first()
            .and_then(|p| p.in_reply_to_id.as_ref())
            .is_none();

    Ok(XThreadResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        start: tweet_id_or_url.to_string(),
        posts: chain,
        complete,
        missing,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// Extract an X Article (title, preview, full body text, cover/inline media) from a post URL or ID.
pub async fn fetch_article(tweet_id_or_url: &str, cfg: &Config) -> Result<(XPost, XArticle)> {
    let client = build_client(&cfg.network, None)?;
    fetch_article_with_client(&client, tweet_id_or_url, cfg).await
}

pub async fn fetch_article_with_client(
    client: &reqwest::Client,
    tweet_id_or_url: &str,
    cfg: &Config,
) -> Result<(XPost, XArticle)> {
    let post = match lookup_tweet_outcome_with_client(client, tweet_id_or_url, cfg, true).await? {
        XLookupOutcome::Found(post) => *post,
        XLookupOutcome::Missing { id, reason } => {
            return Err(LssError::Parse {
                source_name: "x_article".to_string(),
                message: format!("post {id} is unavailable ({reason})"),
            });
        }
    };
    let article = post.article.clone().ok_or_else(|| LssError::Parse {
        source_name: "x_article".to_string(),
        message: format!("post {} does not contain an attached X Article", post.id),
    })?;
    Ok((post, article))
}

// ---------------------------------------------------------------------------
// Tier 1: Official X API v2 (BYOK)
// ---------------------------------------------------------------------------

fn official_headers(token: &str) -> Result<HeaderMap> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| LssError::Config("invalid X authorization".into()))?;
    value.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, value);
    Ok(headers)
}

async fn search_x_api_v2(
    client: &reqwest::Client,
    query: &str,
    opts: &XSearchOptions,
    bearer_token: &str,
) -> Result<Vec<XPost>> {
    let limit = opts.limit.clamp(1, 100);
    let max_pages = opts.max_pages.clamp(1, 10);
    let sort_order = if opts.latest { "recency" } else { "relevancy" };
    let headers = official_headers(bearer_token)?;

    let mut all_posts = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut next_token: Option<String> = None;

    for _ in 0..max_pages {
        if all_posts.len() >= limit {
            break;
        }
        pace_host("api.x.com", X_PACING_INTERVAL, X_MAX_WAIT).await?;
        let remaining = limit - all_posts.len();
        let max_results = remaining.clamp(10, 100);
        let mut url = format!(
            "{X_API_V2_BASE}/tweets/search/recent?query={}&max_results={max_results}&sort_order={sort_order}&expansions=author_id,attachments.media_keys,referenced_tweets.id,referenced_tweets.id.author_id,in_reply_to_user_id&tweet.fields=created_at,lang,public_metrics,entities,note_tweet,referenced_tweets,conversation_id&user.fields=username,name,verified&media.fields=type,url,preview_image_url,alt_text,variants",
            urlencoding_component(query),
        );
        if let Some(tok) = next_token.as_deref() {
            url.push_str(&format!("&next_token={}", urlencoding_component(tok)));
        }

        let resp = client
            .get(&url)
            .headers(headers.clone())
            .send()
            .await
            .map_err(|_| LssError::Upstream {
                provider: "x_api_v2".to_string(),
                message: "Request failed.".into(),
            })?;

        let status = resp.status().as_u16();
        if status == 429 {
            let delay = note_retry_after_headers("api.x.com", resp.headers())
                .unwrap_or(Duration::from_secs(15));
            note_retry_after("api.x.com", delay);
            return Err(LssError::RateLimited {
                provider: "x_api_v2".to_string(),
                reason: format!("HTTP 429 from api.x.com (retry after {}s)", delay.as_secs()),
            });
        }
        if !resp.status().is_success() {
            return Err(LssError::Upstream {
                provider: "x_api_v2".to_string(),
                message: format!("HTTP {status}"),
            });
        }

        let val: Value = resp.json().await.map_err(|_| LssError::Parse {
            source_name: "x_api_v2".to_string(),
            message: "Invalid JSON.".into(),
        })?;
        let (page_posts, next) = checked_page(&val, remaining)?;
        let mut added = 0usize;
        for post in page_posts {
            if seen_ids.insert(post.id.clone()) {
                all_posts.push(post);
                added += 1;
                if all_posts.len() >= limit {
                    break;
                }
            }
        }
        if added == 0 || next.is_none() || next == next_token {
            break;
        }
        next_token = next;
    }

    Ok(all_posts)
}

fn checked_page(val: &Value, limit: usize) -> Result<(Vec<XPost>, Option<String>)> {
    let invalid = || LssError::Upstream {
        provider: "x_api_v2".into(),
        message: "Incomplete or inconsistent recent search response.".into(),
    };
    let count = val
        .pointer("/meta/result_count")
        .and_then(Value::as_u64)
        .ok_or_else(invalid)?;
    if val.pointer("/meta/next_token").is_some_and(|v| {
        !v.as_str()
            .is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric()))
    }) || val.get("errors").is_some()
        || val.get("error").is_some()
    {
        return Err(invalid());
    }
    if count == 0 && val.get("data").is_none() {
        return Ok((Vec::new(), None));
    }
    let items = val["data"].as_array().ok_or_else(invalid)?;
    let (posts, next) = parse_x_api_v2_search(val, limit);
    if count != items.len() as u64 || posts.len() != items.len().min(limit) {
        return Err(invalid());
    }
    Ok((posts, next))
}

async fn fetch_tweet_api_v2(
    client: &reqwest::Client,
    tweet_id: &str,
    bearer_token: &str,
) -> Result<XLookupOutcome> {
    pace_host("api.x.com", X_PACING_INTERVAL, X_MAX_WAIT).await?;
    let headers = official_headers(bearer_token)?;
    let url = format!(
        "{X_API_V2_BASE}/tweets/{tweet_id}?expansions=author_id,attachments.media_keys,referenced_tweets.id,referenced_tweets.id.author_id,in_reply_to_user_id&tweet.fields=created_at,lang,public_metrics,entities,note_tweet,referenced_tweets,conversation_id&user.fields=username,name,verified&media.fields=type,url,preview_image_url,alt_text,variants"
    );
    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "x_api_v2".to_string(),
            message: e.to_string(),
        })?;
    let status = resp.status().as_u16();
    if status == 429 {
        let delay = note_retry_after_headers("api.x.com", resp.headers())
            .unwrap_or(Duration::from_secs(15));
        note_retry_after("api.x.com", delay);
        return Err(LssError::RateLimited {
            provider: "x_api_v2".to_string(),
            reason: format!("HTTP 429 from api.x.com (retry after {}s)", delay.as_secs()),
        });
    }
    if status == 404 {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "x_api_v2".to_string(),
            message: format!("HTTP {status}"),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "x_api_v2".to_string(),
        message: e.to_string(),
    })?;
    match parse_x_api_v2_single(&val) {
        Some(post) => Ok(XLookupOutcome::Found(Box::new(post))),
        None => Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        }),
    }
}

pub fn parse_x_api_v2_search(val: &Value, limit: usize) -> (Vec<XPost>, Option<String>) {
    let users = index_api_v2_users(val);
    let media_map = index_api_v2_media(val);
    let ref_tweets = index_api_v2_tweets(val);
    let mut posts = Vec::new();
    if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
        for item in arr.iter().take(limit) {
            if let Some(post) = parse_x_api_v2_item(item, &users, &media_map, &ref_tweets, false) {
                posts.push(post);
            }
        }
    }
    let next = val
        .pointer("/meta/next_token")
        .and_then(|v| v.as_str())
        .map(String::from);
    (posts, next)
}

pub fn parse_x_api_v2_single(val: &Value) -> Option<XPost> {
    let users = index_api_v2_users(val);
    let media_map = index_api_v2_media(val);
    let ref_tweets = index_api_v2_tweets(val);
    let item = val.get("data")?;
    parse_x_api_v2_item(item, &users, &media_map, &ref_tweets, false)
}

fn index_api_v2_users(val: &Value) -> HashMap<String, &Value> {
    let mut map = HashMap::new();
    if let Some(arr) = val.pointer("/includes/users").and_then(|v| v.as_array()) {
        for u in arr {
            if let Some(id) = u.get("id").and_then(|v| v.as_str()) {
                map.insert(id.to_string(), u);
            }
        }
    }
    map
}

fn index_api_v2_media(val: &Value) -> HashMap<String, &Value> {
    let mut map = HashMap::new();
    if let Some(arr) = val.pointer("/includes/media").and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(k) = m.get("media_key").and_then(|v| v.as_str()) {
                map.insert(k.to_string(), m);
            }
        }
    }
    map
}

fn index_api_v2_tweets(val: &Value) -> HashMap<String, &Value> {
    let mut map = HashMap::new();
    if let Some(arr) = val.pointer("/includes/tweets").and_then(|v| v.as_array()) {
        for t in arr {
            if let Some(id) = t.get("id").and_then(|v| v.as_str()) {
                map.insert(id.to_string(), t);
            }
        }
    }
    map
}

fn parse_x_api_v2_item(
    item: &Value,
    users: &HashMap<String, &Value>,
    media_map: &HashMap<String, &Value>,
    ref_tweets: &HashMap<String, &Value>,
    nested: bool,
) -> Option<XPost> {
    let id = item.get("id").and_then(|v| v.as_str())?.to_string();
    let raw_text = item
        .pointer("/note_tweet/text")
        .or_else(|| item.get("text"))
        .and_then(|v| v.as_str())?;
    let (expanded_text, links) = expand_tweet_text_and_links(
        raw_text,
        item.pointer("/note_tweet/entities/urls")
            .or_else(|| item.pointer("/entities/urls")),
        None,
    );

    let author_id = item.get("author_id").and_then(|v| v.as_str()).unwrap_or("");
    let user = users.get(author_id).copied();
    let handle = user
        .and_then(|u| u.get("username"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let name = user
        .and_then(|u| u.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));
    let verified = user
        .and_then(|u| u.get("verified"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let metrics = item.get("public_metrics");
    let mut media = Vec::new();
    let mut media_urls = Vec::new();
    if let Some(keys) = item
        .pointer("/attachments/media_keys")
        .and_then(|v| v.as_array())
    {
        for k in keys {
            if let Some(ks) = k.as_str()
                && let Some(m) = media_map.get(ks)
            {
                let media_type = m
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("photo")
                    .to_string();
                let video_url = pick_best_video_variant_from_array(m.get("variants"));
                let thumb = m
                    .get("url")
                    .or_else(|| m.get("preview_image_url"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let primary = video_url.clone().or_else(|| thumb.clone());
                if let Some(u) = primary {
                    media_urls.push(u.clone());
                    media.push(XMedia {
                        media_type,
                        url: thumb.unwrap_or(u),
                        video_url,
                        alt: m
                            .get("alt_text")
                            .and_then(|v| v.as_str())
                            .map(|s| sanitize_external_text(s, 300)),
                    });
                }
            }
        }
    }

    let mut in_reply_to_id = None;
    let mut quoted = None;
    if let Some(refs) = item.get("referenced_tweets").and_then(|v| v.as_array()) {
        for r in refs {
            let kind = r.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let rid = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "replied_to" && !rid.is_empty() {
                in_reply_to_id = Some(rid.to_string());
            } else if kind == "quoted"
                && !nested
                && let Some(qobj) = ref_tweets.get(rid)
            {
                quoted =
                    parse_x_api_v2_item(qobj, users, media_map, ref_tweets, true).map(Box::new);
            }
        }
    }

    Some(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        author_verified: verified,
        text: sanitize_external_text(&expanded_text, 16_000),
        created_at: item
            .get("created_at")
            .and_then(|v| v.as_str())
            .map(String::from),
        lang: item.get("lang").and_then(|v| v.as_str()).map(String::from),
        truncated: false,
        edited: false,
        likes: metrics
            .and_then(|m| m.get("like_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        reposts: metrics
            .and_then(|m| m.get("retweet_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        replies: metrics
            .and_then(|m| m.get("reply_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        views: metrics
            .and_then(|m| m.get("impression_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        in_reply_to_id,
        in_reply_to_handle: None,
        links,
        media_urls,
        media,
        quoted,
        article: None,
        mode: "api_v2".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Tier 2a: Public zero-auth FxTwitter / VxTwitter Embed JSON API
// ---------------------------------------------------------------------------

async fn fetch_tweet_embed_api(
    client: &reqwest::Client,
    base_url: &str,
    handle_hint: Option<&str>,
    tweet_id: &str,
) -> Result<XLookupOutcome> {
    let base = base_url.trim_end_matches('/');
    let user = handle_hint.filter(|h| !h.is_empty()).unwrap_or("i");
    let url = format!("{base}/{user}/status/{tweet_id}");
    pace_url(&url, X_PACING_INTERVAL, X_MAX_WAIT).await?;

    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "x_embed_api".to_string(),
            message: e.to_string(),
        })?;

    let status = resp.status().as_u16();
    if status == 429 {
        if let Some(host) = resp.url().host_str() {
            let delay =
                note_retry_after_headers(host, resp.headers()).unwrap_or(Duration::from_secs(5));
            note_retry_after(host, delay);
        }
        return Err(LssError::RateLimited {
            provider: "x_embed_api".to_string(),
            reason: "HTTP 429 from public embed API".to_string(),
        });
    }
    if status == 404 {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "x_embed_api".to_string(),
            message: format!("HTTP {status}"),
        });
    }

    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "x_embed_api".to_string(),
        message: e.to_string(),
    })?;

    // FxTwitter returns `{"code": 404, "message": "NOT_FOUND"}` or `{"code": 200, "tweet": {...}}`.
    if let Some(code) = val.get("code").and_then(|v| v.as_u64())
        && code != 200
    {
        let reason = val
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("unavailable")
            .to_ascii_lowercase();
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason,
        });
    }

    if val.get("tweet").is_some() {
        let post = parse_fxtwitter_tweet(&val, tweet_id)?;
        return Ok(XLookupOutcome::Found(Box::new(post)));
    }
    if val.get("tweetID").is_some() || val.get("text").is_some() {
        let post = parse_vxtwitter_tweet(&val, tweet_id)?;
        return Ok(XLookupOutcome::Found(Box::new(post)));
    }

    Ok(XLookupOutcome::Missing {
        id: tweet_id.to_string(),
        reason: "empty_embed_response".to_string(),
    })
}

pub fn parse_fxtwitter_tweet(val: &Value, fallback_id: &str) -> Result<XPost> {
    let tweet = val.get("tweet").unwrap_or(val);
    parse_fxtwitter_tweet_inner(tweet, fallback_id, false)
}

fn parse_fxtwitter_tweet_inner(tweet: &Value, fallback_id: &str, nested: bool) -> Result<XPost> {
    let id = tweet
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_id)
        .to_string();
    let raw_text = tweet
        .get("text")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| tweet.pointer("/raw_text/text").and_then(|v| v.as_str()))
        .unwrap_or("");
    let article = parse_fxtwitter_article(tweet);

    let handle = tweet
        .pointer("/author/screen_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let name = tweet
        .pointer("/author/name")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));
    let verified = tweet
        .pointer("/author/verified")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || tweet
            .pointer("/author/verified_type")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty());

    let mut links = Vec::new();
    if let Some(facets) = tweet.pointer("/raw_text/facets").and_then(|v| v.as_array()) {
        for f in facets {
            if let Some(u) = f
                .get("replacement")
                .or_else(|| f.get("original"))
                .and_then(|v| v.as_str())
                && (u.starts_with("http://") || u.starts_with("https://"))
                && !links.iter().any(|x| x == u)
            {
                links.push(u.to_string());
            }
        }
    }

    let mut media = Vec::new();
    let mut media_urls = Vec::new();
    if let Some(all) = tweet.pointer("/media/all").and_then(|v| v.as_array()) {
        for m in all {
            push_fx_media(m, &mut media, &mut media_urls);
        }
    } else {
        if let Some(photos) = tweet.pointer("/media/photos").and_then(|v| v.as_array()) {
            for m in photos {
                push_fx_media(m, &mut media, &mut media_urls);
            }
        }
        if let Some(videos) = tweet.pointer("/media/videos").and_then(|v| v.as_array()) {
            for m in videos {
                push_fx_media(m, &mut media, &mut media_urls);
            }
        }
    }

    let quoted = if nested {
        None
    } else {
        tweet
            .get("quote")
            .filter(|q| q.is_object())
            .and_then(|q| {
                let qid = q.get("id").and_then(|v| v.as_str()).unwrap_or("");
                parse_fxtwitter_tweet_inner(q, qid, true).ok()
            })
            .map(Box::new)
    };

    if raw_text.trim().is_empty() && article.is_none() && media.is_empty() && quoted.is_none() {
        return Err(LssError::Parse {
            source_name: "fxtwitter".to_string(),
            message: "FxTwitter JSON missing text, article, media, and quote".to_string(),
        });
    }

    let display_text = if raw_text.trim().is_empty() {
        article
            .as_ref()
            .and_then(|a| a.title.clone().or_else(|| a.preview_text.clone()))
            .unwrap_or_default()
    } else {
        raw_text.to_string()
    };

    Ok(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        author_verified: verified,
        text: sanitize_external_text(&display_text, 16_000),
        created_at: tweet
            .get("created_at")
            .and_then(|v| v.as_str())
            .map(String::from),
        lang: tweet.get("lang").and_then(|v| v.as_str()).map(String::from),
        truncated: false,
        edited: tweet
            .get("edited")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        likes: tweet.get("likes").and_then(|v| v.as_u64()).unwrap_or(0),
        reposts: tweet.get("retweets").and_then(|v| v.as_u64()).unwrap_or(0),
        replies: tweet.get("replies").and_then(|v| v.as_u64()).unwrap_or(0),
        views: tweet.get("views").and_then(|v| v.as_u64()).unwrap_or(0),
        in_reply_to_id: tweet
            .get("replying_to_status")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        in_reply_to_handle: tweet
            .get("replying_to")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        links,
        media_urls,
        media,
        quoted,
        article,
        mode: "fxtwitter".to_string(),
    })
}

fn push_fx_media(m: &Value, media: &mut Vec<XMedia>, media_urls: &mut Vec<String>) {
    let media_type = m
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("photo")
        .to_string();
    let is_video = media_type == "video" || media_type == "gif";
    let video_url = if is_video {
        pick_best_video_variant_from_array(m.get("variants"))
            .or_else(|| m.get("url").and_then(|v| v.as_str()).map(String::from))
    } else {
        None
    };
    let thumb = m
        .get("thumbnail_url")
        .or_else(|| m.get("url"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let primary = video_url.clone().or_else(|| thumb.clone());
    if let Some(u) = primary {
        if !media_urls.iter().any(|x| x == &u) {
            media_urls.push(u.clone());
        }
        media.push(XMedia {
            media_type,
            url: thumb.unwrap_or(u),
            video_url,
            alt: m
                .get("altText")
                .or_else(|| m.get("alt_text"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| sanitize_external_text(s, 300)),
        });
    }
}

fn parse_fxtwitter_article(tweet: &Value) -> Option<XArticle> {
    let art = tweet.get("article").filter(|a| a.is_object())?;
    let id = art
        .get("id")
        .or_else(|| art.get("rest_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let title = art
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 300));
    let preview_text = art
        .get("preview_text")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 2000));
    let plain_text = art
        .get("plain_text")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| sanitize_external_text(s, 200_000))
        .or_else(|| extract_draftjs_blocks_text(art.pointer("/content/blocks")))
        .or_else(|| extract_draftjs_blocks_text(art.pointer("/content_state/blocks")));

    let cover_image_url = art
        .pointer("/cover_media/media_info/original_img_url")
        .or_else(|| art.pointer("/cover_media/url"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let mut media_urls = Vec::new();
    if let Some(cover) = &cover_image_url {
        media_urls.push(cover.clone());
    }
    if let Some(entities) = art.get("media_entities").and_then(|v| v.as_array()) {
        for m in entities {
            if let Some(u) = m
                .pointer("/media_info/original_img_url")
                .or_else(|| m.get("url"))
                .and_then(|v| v.as_str())
                && !media_urls.iter().any(|x| x == u)
            {
                media_urls.push(u.to_string());
            }
        }
    }

    Some(XArticle {
        id,
        title,
        preview_text,
        plain_text,
        cover_image_url,
        media_urls,
    })
}

pub fn parse_vxtwitter_tweet(val: &Value, fallback_id: &str) -> Result<XPost> {
    parse_vxtwitter_tweet_inner(val, fallback_id, false)
}

fn parse_vxtwitter_tweet_inner(val: &Value, fallback_id: &str, nested: bool) -> Result<XPost> {
    let text = val
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| LssError::Parse {
            source_name: "vxtwitter".to_string(),
            message: "VxTwitter JSON missing 'text' field".to_string(),
        })?;
    let id = val
        .get("tweetID")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_id)
        .to_string();
    let handle = val
        .get("user_screen_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let name = val
        .get("user_name")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));

    let mut media = Vec::new();
    let mut media_urls = Vec::new();
    if let Some(arr) = val.get("media_extended").and_then(|v| v.as_array()) {
        for m in arr {
            let media_type = m
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("image")
                .to_string();
            let u = m.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if u.is_empty() {
                continue;
            }
            let thumb = m
                .get("thumbnail_url")
                .and_then(|v| v.as_str())
                .unwrap_or(u)
                .to_string();
            let video_url = (media_type == "video" || media_type == "gif").then(|| u.to_string());
            media_urls.push(u.to_string());
            media.push(XMedia {
                media_type,
                url: thumb,
                video_url,
                alt: m
                    .get("altText")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| sanitize_external_text(s, 300)),
            });
        }
    }

    let quoted = if nested {
        None
    } else {
        val.get("qrt")
            .filter(|q| q.is_object())
            .and_then(|q| {
                let qid = q.get("tweetID").and_then(|v| v.as_str()).unwrap_or("");
                parse_vxtwitter_tweet_inner(q, qid, true).ok()
            })
            .map(Box::new)
    };

    Ok(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        author_verified: false,
        text: sanitize_external_text(text, 16_000),
        created_at: val.get("date").and_then(|v| v.as_str()).map(String::from),
        lang: val.get("lang").and_then(|v| v.as_str()).map(String::from),
        truncated: false,
        edited: false,
        likes: val.get("likes").and_then(|v| v.as_u64()).unwrap_or(0),
        reposts: val.get("retweets").and_then(|v| v.as_u64()).unwrap_or(0),
        replies: val.get("replies").and_then(|v| v.as_u64()).unwrap_or(0),
        views: 0,
        in_reply_to_id: val
            .get("replyingToID")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        in_reply_to_handle: val
            .get("replyingTo")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        links: Vec::new(),
        media_urls,
        media,
        quoted,
        article: None,
        mode: "vxtwitter".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Tier 2b: Public X Syndication (`cdn.syndication.twimg.com`)
// ---------------------------------------------------------------------------

async fn fetch_tweet_syndication(
    client: &reqwest::Client,
    tweet_id: &str,
) -> Result<XLookupOutcome> {
    pace_host("cdn.syndication.twimg.com", X_PACING_INTERVAL, X_MAX_WAIT).await?;
    let token = syndication_token(tweet_id);
    let url = format!(
        "https://cdn.syndication.twimg.com/tweet-result?id={tweet_id}&lang=en&token={token}"
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "x_syndication".to_string(),
            message: e.to_string(),
        })?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    }
    if status == 429 {
        let delay = note_retry_after_headers("cdn.syndication.twimg.com", resp.headers())
            .unwrap_or(Duration::from_secs(5));
        note_retry_after("cdn.syndication.twimg.com", delay);
        return Err(LssError::RateLimited {
            provider: "x_syndication".to_string(),
            reason: "HTTP 429 from X syndication".to_string(),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "x_syndication".to_string(),
            message: format!("HTTP {status}"),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "x_syndication".to_string(),
        message: e.to_string(),
    })?;
    if val.get("__typename").and_then(|v| v.as_str()) == Some("TweetTombstone") {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "tombstone".to_string(),
        });
    }
    let post = parse_syndication_tweet(&val, tweet_id)?;
    Ok(XLookupOutcome::Found(Box::new(post)))
}

pub fn parse_syndication_tweet(val: &Value, fallback_id: &str) -> Result<XPost> {
    parse_syndication_tweet_inner(val, fallback_id, false)
}

fn parse_syndication_tweet_inner(val: &Value, fallback_id: &str, nested: bool) -> Result<XPost> {
    let raw_text = val
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| LssError::Parse {
            source_name: "x_syndication".to_string(),
            message: "syndication JSON missing 'text' field (post may be deleted or protected)"
                .to_string(),
        })?;
    let (expanded_text, links) = expand_tweet_text_and_links(
        raw_text,
        val.pointer("/entities/urls"),
        val.pointer("/entities/media"),
    );
    let handle = val
        .pointer("/user/screen_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let name = val
        .pointer("/user/name")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));
    let verified = val
        .pointer("/user/is_blue_verified")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || val
            .pointer("/user/verified")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let id = val
        .get("id_str")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_id)
        .to_string();

    let (media, media_urls) = extract_syndication_media(val.get("mediaDetails"));
    let quoted = if nested {
        None
    } else {
        val.get("quoted_tweet")
            .and_then(|q| {
                let qid = q.get("id_str").and_then(|v| v.as_str())?;
                parse_syndication_tweet_inner(q, qid, true).ok()
            })
            .map(Box::new)
    };
    let article = val.get("article").filter(|a| a.is_object()).map(|art| {
        let cover = art
            .pointer("/cover_media/media_info/original_img_url")
            .and_then(|v| v.as_str())
            .map(String::from);
        let media_urls = cover.clone().into_iter().collect();
        XArticle {
            id: art
                .get("rest_id")
                .or_else(|| art.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            title: art
                .get("title")
                .and_then(|v| v.as_str())
                .map(|s| sanitize_external_text(s, 300)),
            preview_text: art
                .get("preview_text")
                .and_then(|v| v.as_str())
                .map(|s| sanitize_external_text(s, 2000)),
            plain_text: extract_draftjs_blocks_text(art.pointer("/content_state/blocks")),
            cover_image_url: cover,
            media_urls,
        }
    });

    Ok(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        author_verified: verified,
        text: sanitize_external_text(&expanded_text, 4000),
        created_at: val
            .get("created_at")
            .and_then(|v| v.as_str())
            .map(String::from),
        lang: val.get("lang").and_then(|v| v.as_str()).map(String::from),
        truncated: val.get("note_tweet").is_some_and(|v| !v.is_null()),
        edited: val
            .get("isEdited")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        likes: val
            .get("favorite_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        reposts: val
            .get("retweet_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        replies: val
            .get("conversation_count")
            .or_else(|| val.get("reply_count"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        views: 0,
        in_reply_to_id: val
            .get("in_reply_to_status_id_str")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        in_reply_to_handle: val
            .get("in_reply_to_screen_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        links,
        media_urls,
        media,
        quoted,
        article,
        mode: "syndication".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Tier 2c: Public oEmbed (`publish.twitter.com/oembed`)
// ---------------------------------------------------------------------------

async fn fetch_tweet_oembed(
    client: &reqwest::Client,
    handle_hint: Option<&str>,
    tweet_id: &str,
) -> Result<XLookupOutcome> {
    pace_host("publish.twitter.com", X_PACING_INTERVAL, X_MAX_WAIT).await?;
    let user = handle_hint.filter(|h| !h.is_empty()).unwrap_or("i");
    let target = format!("https://x.com/{user}/status/{tweet_id}");
    let url = format!(
        "https://publish.twitter.com/oembed?url={}&omit_script=true",
        urlencoding_component(&target)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "x_oembed".to_string(),
            message: e.to_string(),
        })?;
    if resp.status().as_u16() == 404 {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "x_oembed".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "x_oembed".to_string(),
        message: e.to_string(),
    })?;
    let post = parse_oembed_tweet(&val, tweet_id)?;
    Ok(XLookupOutcome::Found(Box::new(post)))
}

pub fn parse_oembed_tweet(val: &Value, fallback_id: &str) -> Result<XPost> {
    let html = val
        .get("html")
        .and_then(|v| v.as_str())
        .ok_or_else(|| LssError::Parse {
            source_name: "x_oembed".to_string(),
            message: "oEmbed JSON missing 'html' field".to_string(),
        })?;
    let clean = strip_simple_html_tags(html);
    let clean_trimmed = clean.trim();
    if clean_trimmed.is_empty() {
        return Err(LssError::Parse {
            source_name: "x_oembed".to_string(),
            message: "oEmbed HTML contained empty text".to_string(),
        });
    }
    let author_url = val.get("author_url").and_then(|v| v.as_str()).unwrap_or("");
    let canonical_url = val.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let (handle_from_url, id_from_url) = parse_x_url_parts(canonical_url);
    let handle = url::Url::parse(author_url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next().filter(|seg| !seg.is_empty()).map(String::from))
        })
        .unwrap_or(handle_from_url);
    let id = if id_from_url.is_empty() {
        fallback_id.to_string()
    } else {
        id_from_url
    };
    let name = val
        .get("author_name")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));

    Ok(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        text: sanitize_external_text(clean_trimmed, 4000),
        mode: "oembed".to_string(),
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// Tier 4: Wayback Machine CDX Snapshot Recovery
// ---------------------------------------------------------------------------

fn wayback_cdx_candidates(handle_hint: Option<&str>, tweet_id: &str) -> Vec<String> {
    match handle_hint.filter(|h| !h.is_empty()) {
        Some(h) => vec![
            format!("x.com/{h}/status/{tweet_id}"),
            format!("twitter.com/{h}/status/{tweet_id}"),
        ],
        None => vec![
            format!("x.com/i/web/status/{tweet_id}"),
            format!("twitter.com/i/web/status/{tweet_id}"),
        ],
    }
}

async fn fetch_tweet_wayback(
    client: &reqwest::Client,
    handle_hint: Option<&str>,
    tweet_id: &str,
) -> Result<Option<XPost>> {
    let mut found: Option<(String, String)> = None;
    for candidate in wayback_cdx_candidates(handle_hint, tweet_id) {
        pace_host("web.archive.org", Duration::from_millis(500), X_MAX_WAIT).await?;
        let cdx = format!(
            "https://web.archive.org/cdx/search/cdx?url={}&output=json&limit=1&filter=statuscode:200&fastLatest=true",
            urlencoding_component(&candidate)
        );
        let resp = client
            .get(&cdx)
            .send()
            .await
            .map_err(|e| LssError::Upstream {
                provider: "wayback".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            continue;
        }
        let rows: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Some(arr) = rows.as_array() else {
            continue;
        };
        if arr.len() < 2 {
            continue;
        }
        let ts = arr[1].get(1).and_then(|v| v.as_str()).unwrap_or("");
        let orig = arr[1].get(2).and_then(|v| v.as_str()).unwrap_or("");
        if !ts.is_empty() && !orig.is_empty() {
            found = Some((ts.to_string(), orig.to_string()));
            break;
        }
    }
    let Some((ts, orig)) = found else {
        return Ok(None);
    };
    let snapshot_url = format!("https://web.archive.org/web/{ts}id_/{orig}");
    let page = client
        .get(&snapshot_url)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "wayback".to_string(),
            message: e.to_string(),
        })?;
    if !page.status().is_success() {
        return Ok(None);
    }
    let html = page.text().await.unwrap_or_default();
    let (handle, _) = parse_x_url_parts(&orig);
    let Some(extracted) = extract_wayback_og_description(&html) else {
        return Ok(None);
    };
    Ok(Some(XPost {
        id: tweet_id.to_string(),
        url: snapshot_url,
        author_handle: handle,
        text: sanitize_external_text(extracted.trim(), 4000),
        created_at: Some(ts),
        mode: "wayback".to_string(),
        ..Default::default()
    }))
}

fn is_x_shell_boilerplate(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "javascript is not available",
        "javascript is disabled",
        "something went wrong",
        "from breaking news and entertainment",
        "log in to x",
        "sign up for x",
        "join the conversation",
        "don’t miss what’s happening",
        "don't miss what's happening",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn extract_wayback_og_description(html: &str) -> Option<String> {
    let doc = scraper::Html::parse_document(html);
    for sel_str in [
        "meta[property='og:description']",
        "meta[name='twitter:description']",
    ] {
        if let Ok(sel) = scraper::Selector::parse(sel_str)
            && let Some(el) = doc.select(&sel).next()
        {
            let text = el.value().attr("content").unwrap_or("").trim();
            if text.len() >= 8 && !is_x_shell_boilerplate(text) {
                return Some(text.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Offline compatibility helpers. Keyword search never contacts a mirror.
pub fn parse_nitter_rss(xml: &str, limit: usize) -> Vec<XPost> {
    let mut posts = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<item>") {
        if posts.len() >= limit {
            break;
        }
        let after = &rest[start + 6..];
        let Some(end) = after.find("</item>") else {
            break;
        };
        let block = &after[..end];
        rest = &after[end + 7..];

        let link = extract_tag(block, "link").unwrap_or_default();
        let creator = extract_tag(block, "dc:creator")
            .unwrap_or_default()
            .trim_start_matches('@')
            .to_string();
        let desc = extract_tag(block, "description").unwrap_or_default();
        let clean = strip_simple_html_tags(&desc.replace("<![CDATA[", "").replace("]]>", ""));
        let pub_date = extract_tag(block, "pubDate");
        let (fallback_handle, id) = parse_x_url_parts(&link);
        let handle = if creator.is_empty() {
            fallback_handle
        } else {
            creator
        };
        if clean.trim().is_empty() {
            continue;
        }
        let canonical = if !id.is_empty() && !handle.is_empty() {
            format!("https://x.com/{handle}/status/{id}")
        } else {
            link
        };
        posts.push(XPost {
            id,
            url: canonical,
            author_handle: handle,
            text: sanitize_external_text(clean.trim(), 2000),
            created_at: pub_date,
            mode: "nitter_rss".to_string(),
            ..Default::default()
        });
    }
    posts
}

pub fn build_web_index_x_query(query: &str) -> String {
    let mut handle: Option<String> = None;
    let mut terms = Vec::new();
    for tok in query.split_whitespace() {
        let low = tok.to_ascii_lowercase();
        if low.starts_with("from:") {
            let clean = tok[5..].trim_start_matches('@');
            if !clean.is_empty() {
                handle = Some(clean.to_string());
            }
        } else if low.starts_with("since:")
            || low.starts_with("until:")
            || low.starts_with("filter:")
            || low.starts_with("-filter:")
        {
            continue;
        } else {
            terms.push(tok);
        }
    }
    let site = match handle {
        Some(h) => format!("(site:x.com/{h}/status OR site:twitter.com/{h}/status)"),
        None => "(site:x.com OR site:twitter.com)".to_string(),
    };
    if terms.is_empty() {
        site
    } else {
        format!("{site} {}", terms.join(" "))
    }
}

pub fn is_x_host(url_str: &str) -> bool {
    url::Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| {
            h == "x.com"
                || h.ends_with(".x.com")
                || h == "twitter.com"
                || h.ends_with(".twitter.com")
        })
}

pub fn filter_web_index_x_hits(hits: Vec<crate::types::SearchHit>, limit: usize) -> Vec<XPost> {
    hits.into_iter()
        .filter(|h| is_x_host(&h.url))
        .take(limit)
        .map(|h| {
            let (handle, id) = parse_x_url_parts(&h.url);
            XPost {
                id,
                url: h.url,
                author_handle: handle,
                author_name: Some(h.title),
                text: h.snippet,
                created_at: h.published_at,
                mode: "web_index".to_string(),
                ..Default::default()
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Shared parsing & extraction helpers
// ---------------------------------------------------------------------------

fn extract_draftjs_blocks_text(blocks_val: Option<&Value>) -> Option<String> {
    let blocks = blocks_val?.as_array()?;
    let mut parts = Vec::new();
    for b in blocks {
        let text = b.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
        if text.is_empty() {
            continue;
        }
        let kind = b.get("type").and_then(|v| v.as_str()).unwrap_or("unstyled");
        let line = match kind {
            "header-one" => format!("# {text}"),
            "header-two" => format!("## {text}"),
            "header-three" => format!("### {text}"),
            "blockquote" => format!("> {text}"),
            "unordered-list-item" => format!("- {text}"),
            "ordered-list-item" => format!("1. {text}"),
            _ => text.to_string(),
        };
        parts.push(line);
    }
    if parts.is_empty() {
        None
    } else {
        Some(sanitize_external_text(&parts.join("\n\n"), 200_000))
    }
}

fn expand_tweet_text_and_links(
    raw_text: &str,
    urls_val: Option<&Value>,
    media_val: Option<&Value>,
) -> (String, Vec<String>) {
    let mut text = raw_text.to_string();
    let mut links = Vec::new();
    if let Some(arr) = urls_val.and_then(|v| v.as_array()) {
        for u in arr {
            let short = u.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let expanded = u
                .get("expanded_url")
                .or_else(|| u.get("unwound_url"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !expanded.is_empty() {
                if !short.is_empty() {
                    text = text.replace(short, expanded);
                }
                if !links.iter().any(|x| x == expanded) {
                    links.push(expanded.to_string());
                }
            }
        }
    }
    if let Some(arr) = media_val.and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(short) = m.get("url").and_then(|v| v.as_str())
                && !short.is_empty()
            {
                text = text.replace(short, "").trim().to_string();
            }
        }
    }
    (text, links)
}

fn extract_syndication_media(media_val: Option<&Value>) -> (Vec<XMedia>, Vec<String>) {
    let mut media = Vec::new();
    let mut media_urls = Vec::new();
    let Some(arr) = media_val.and_then(|v| v.as_array()) else {
        return (media, media_urls);
    };
    for m in arr {
        let media_type = m
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("photo")
            .to_string();
        let video_url = pick_best_video_variant_from_array(m.pointer("/video_info/variants"));
        let img = m
            .get("media_url_https")
            .and_then(|v| v.as_str())
            .map(String::from);
        let primary = video_url.clone().or_else(|| img.clone());
        if let Some(u) = primary {
            media_urls.push(u.clone());
            media.push(XMedia {
                media_type,
                url: img.unwrap_or(u),
                video_url,
                alt: m
                    .get("ext_alt_text")
                    .and_then(|v| v.as_str())
                    .map(|s| sanitize_external_text(s, 300)),
            });
        }
    }
    (media, media_urls)
}

fn pick_best_video_variant_from_array(variants_val: Option<&Value>) -> Option<String> {
    let variants = variants_val?.as_array()?;
    variants
        .iter()
        .filter(|v| {
            v.get("content_type")
                .and_then(|ct| ct.as_str())
                .is_some_and(|ct| ct == "video/mp4")
        })
        .max_by_key(|v| {
            v.get("bitrate")
                .or_else(|| v.get("bit_rate"))
                .and_then(|b| b.as_u64())
                .unwrap_or(0)
        })
        .and_then(|v| v.get("url"))
        .and_then(|u| u.as_str())
        .map(String::from)
}

fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)? + s;
    Some(xml[s..e].trim().to_string())
}

pub fn extract_tweet_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Some(trimmed.to_string());
    }
    if let Ok(u) = url::Url::parse(trimmed)
        && let Some(segs) = u.path_segments()
    {
        let parts: Vec<&str> = segs.filter(|s| !s.is_empty()).collect();
        for (i, seg) in parts.iter().enumerate() {
            if matches!(*seg, "status" | "statuses")
                && let Some(next) = parts.get(i + 1)
                && !next.is_empty()
                && next.chars().all(|c| c.is_ascii_digit())
            {
                return Some((*next).to_string());
            }
        }
    }
    for segment in trimmed.split(['/', '?', '#']) {
        if segment.len() >= 10 && segment.chars().all(|c| c.is_ascii_digit()) {
            return Some(segment.to_string());
        }
    }
    None
}

fn extract_handle_hint(input: &str) -> Option<String> {
    let u = url::Url::parse(input.trim()).ok()?;
    let seg = u.path_segments()?.next()?;
    if seg.is_empty() || matches!(seg, "i" | "status" | "web") {
        None
    } else {
        Some(seg.trim_start_matches('@').to_string())
    }
}

fn parse_x_url_parts(url: &str) -> (String, String) {
    let id = extract_tweet_id(url).unwrap_or_default();
    let handle = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next().filter(|seg| !seg.is_empty()).map(String::from))
        })
        .unwrap_or_else(|| "unknown".to_string());
    (handle, id)
}

/// Standard public syndication token formula used by X's embedded post widget.
fn syndication_token(tweet_id: &str) -> String {
    let id_num = tweet_id.parse::<f64>().unwrap_or(1.0);
    let val = (id_num / 1e15) * std::f64::consts::PI;
    let formatted = format!("{:.12}", val);
    formatted
        .chars()
        .filter(|c| *c != '0' && *c != '.')
        .take(12)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn redact_official_header_debug_output() {
        let headers = official_headers("synthetic").unwrap();
        assert!(headers[AUTHORIZATION].is_sensitive());
        assert!(!format!("{headers:?}").contains("synthetic"));
    }

    #[tokio::test]
    async fn explicit_proxy_rejection_never_retries_direct() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = Config::default();
        cfg.network.allow_private_urls = true;
        cfg.network.timeout_secs = 3;
        cfg.proxy.static_proxies = vec![format!("http://{}", proxy.local_addr().unwrap())];
        let pool = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
        let route = crate::http::resolve_transport(false, false, true, None, &cfg, Some(&pool))
            .await
            .unwrap();
        assert!(route.proxy_url.is_some());
        let client = build_client(&cfg.network, route.proxy_url.as_deref()).unwrap();
        let target = direct.local_addr().unwrap();
        let request = client
            .get(format!("https://{target}/"))
            .headers(official_headers("synthetic").unwrap())
            .send();
        let reject = async {
            let (mut socket, _) = proxy.accept().await.unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") && buf.len() < 8192 {
                buf.push(socket.read_u8().await.unwrap());
            }
            let text = String::from_utf8(buf).unwrap();
            assert!(text.starts_with(&format!("CONNECT {target} ")));
            assert!(!text.contains("synthetic"));
            socket
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(request, reject)
        })
        .await
        .unwrap();
        assert!(result.is_err());
        for listener in [&proxy, &direct] {
            assert!(
                tokio::time::timeout(Duration::from_millis(20), listener.accept())
                    .await
                    .is_err()
            );
        }
    }

    #[test]
    fn official_empty_and_error_are_distinct() {
        assert!(
            checked_page(&json!({"meta":{"result_count":0}}), 5)
                .unwrap()
                .0
                .is_empty()
        );
        for bad in [
            json!({}),
            json!({"meta":{"result_count":0},"errors":[{"detail":"private query"}]}),
            json!({"meta":{"result_count":0, "next_token":42}}),
            json!({"meta":{"result_count":0, "next_token":"  "},"data":[]}),
            json!({"meta":{"result_count":1},"data":[]}),
            json!({"meta":{"result_count":1},"data":[{}]}),
        ] {
            let error = checked_page(&bad, 5).unwrap_err().to_string();
            assert!(!error.contains("private query"));
        }
    }

    #[tokio::test]
    async fn no_search_without_access_even_with_configured_mirrors() {
        let mut cfg = Config::default();
        cfg.x.nitter_instances = vec!["invalid".into()];
        for access in [None, Some("   ".into())] {
            cfg.x.api_bearer_token = access;
            assert!(matches!(
                search_x("public topic", 1, &cfg, None).await,
                Err(LssError::MissingCredential { .. })
            ));
        }
    }

    #[test]
    fn parses_official_api_v2_search_notetweet_media_and_cursor() {
        let sample = json!({
            "data": [{
                "id": "1890000000000000001",
                "author_id": "42",
                "text": "Truncated...",
                "lang": "en",
                "created_at": "2026-12-01T12:00:00.000Z",
                "note_tweet": {
                    "text": "Full longform NoteTweet with https://t.co/abc",
                    "entities": {
                        "urls": [{
                            "url": "https://t.co/abc",
                            "expanded_url": "https://localstudio.ai/docs"
                        }]
                    }
                },
                "public_metrics": {
                    "like_count": 420,
                    "retweet_count": 88,
                    "reply_count": 12,
                    "impression_count": 98765
                },
                "attachments": { "media_keys": ["7_1"] },
                "referenced_tweets": [{ "type": "replied_to", "id": "1890000000000000000" }]
            }],
            "includes": {
                "users": [{ "id": "42", "username": "localstudio", "name": "Local Studio", "verified": true }],
                "media": [{
                    "media_key": "7_1",
                    "type": "video",
                    "preview_image_url": "https://pbs.twimg.com/thumb.jpg",
                    "variants": [
                        { "content_type": "video/mp4", "bit_rate": 432000, "url": "https://video.twimg.com/low.mp4" },
                        { "content_type": "video/mp4", "bit_rate": 2176000, "url": "https://video.twimg.com/hd.mp4" }
                    ]
                }]
            },
            "meta": { "result_count": 1, "next_token": "b26v89c19zqg8o3f" }
        });

        let (posts, next) = checked_page(&sample, 5).unwrap();
        assert_eq!(next.as_deref(), Some("b26v89c19zqg8o3f"));
        assert_eq!(posts.len(), 1);
        let p = &posts[0];
        assert_eq!(p.author_handle, "localstudio");
        assert!(p.author_verified);
        assert!(p.text.contains("https://localstudio.ai/docs"));
        assert_eq!(p.likes, 420);
        assert_eq!(p.views, 98765);
        assert_eq!(p.in_reply_to_id.as_deref(), Some("1890000000000000000"));
        assert_eq!(p.media_urls, vec!["https://video.twimg.com/hd.mp4"]);
        assert_eq!(p.mode, "api_v2");
    }

    #[test]
    fn parses_fxtwitter_article_media_quote_and_reply() {
        let sample = json!({
            "code": 200,
            "tweet": {
                "id": "1900000000000000010",
                "text": "Read the full writeup",
                "created_at": "Tue Dec 01 15:00:00 +0000 2026",
                "lang": "en",
                "likes": 150,
                "retweets": 30,
                "replies": 7,
                "views": 12000,
                "replying_to": "alice",
                "replying_to_status": "1900000000000000009",
                "author": { "screen_name": "bob", "name": "Bob", "verified": true },
                "media": {
                    "all": [{
                        "type": "photo",
                        "url": "https://pbs.twimg.com/media/abc.jpg",
                        "altText": "Architecture diagram"
                    }]
                },
                "quote": {
                    "id": "1900000000000000001",
                    "text": "Quoted original claim",
                    "author": { "screen_name": "carol", "name": "Carol" }
                },
                "article": {
                    "id": "art-42",
                    "title": "Zero-Ban Public Architecture",
                    "preview_text": "How to read public social data cleanly",
                    "cover_media": { "media_info": { "original_img_url": "https://pbs.twimg.com/cover.jpg" } },
                    "content": {
                        "blocks": [
                            { "type": "header-one", "text": "Overview" },
                            { "type": "unstyled", "text": "Public embed endpoints require zero cookies." }
                        ]
                    }
                }
            }
        });

        let post = parse_fxtwitter_tweet(&sample, "1900000000000000010").unwrap();
        assert_eq!(post.author_handle, "bob");
        assert_eq!(post.in_reply_to_id.as_deref(), Some("1900000000000000009"));
        assert_eq!(post.in_reply_to_handle.as_deref(), Some("alice"));
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].alt.as_deref(), Some("Architecture diagram"));
        assert_eq!(
            post.quoted.as_ref().map(|q| q.author_handle.as_str()),
            Some("carol")
        );
        let art = post.article.expect("article should be extracted");
        assert_eq!(art.title.as_deref(), Some("Zero-Ban Public Architecture"));
        assert!(
            art.plain_text
                .as_deref()
                .unwrap_or("")
                .contains("# Overview")
        );
        assert_eq!(
            art.cover_image_url.as_deref(),
            Some("https://pbs.twimg.com/cover.jpg")
        );
    }

    #[test]
    fn parses_syndication_and_oembed_cleanly() {
        let synd = json!({
            "id_str": "1890000000000000005",
            "text": "Check https://t.co/xyz",
            "lang": "en",
            "favorite_count": 99,
            "retweet_count": 12,
            "conversation_count": 4,
            "in_reply_to_status_id_str": "1890000000000000004",
            "in_reply_to_screen_name": "parent_user",
            "user": { "screen_name": "tester", "name": "Tester", "is_blue_verified": true },
            "entities": {
                "urls": [{ "url": "https://t.co/xyz", "expanded_url": "https://example.org/spec" }]
            },
            "quoted_tweet": {
                "id_str": "1890000000000000002",
                "text": "Original post",
                "user": { "screen_name": "orig", "name": "Orig" }
            }
        });
        let post = parse_syndication_tweet(&synd, "1890000000000000005").unwrap();
        assert_eq!(post.text, "Check https://example.org/spec");
        assert_eq!(post.links, vec!["https://example.org/spec"]);
        assert_eq!(post.in_reply_to_id.as_deref(), Some("1890000000000000004"));
        assert_eq!(
            post.quoted.as_ref().map(|q| q.author_handle.as_str()),
            Some("orig")
        );

        let oembed = json!({
            "url": "https://twitter.com/jack/status/20",
            "author_name": "jack",
            "author_url": "https://twitter.com/jack",
            "html": "<blockquote class=\"twitter-tweet\"><p>just setting up my twttr</p>&mdash; jack (@jack)</blockquote>"
        });
        let oe = parse_oembed_tweet(&oembed, "20").unwrap();
        assert_eq!(oe.author_handle, "jack");
        assert!(oe.text.contains("just setting up my twttr"));
        assert_eq!(oe.mode, "oembed");
    }

    #[test]
    fn web_index_fallback_rewrites_from_and_drops_non_x_hosts() {
        assert_eq!(
            build_web_index_x_query("from:@localstudio rust since:2026-01-01"),
            "(site:x.com/localstudio/status OR site:twitter.com/localstudio/status) rust"
        );
        assert_eq!(
            build_web_index_x_query("liquid ai"),
            "(site:x.com OR site:twitter.com) liquid ai"
        );

        let hits = vec![
            crate::types::SearchHit {
                title: "Wikipedia".into(),
                url: "https://en.wikipedia.org/wiki/X".into(),
                snippet: "unrelated".into(),
                source: "ddg".into(),
                category: "web".into(),
                published_at: None,
                author: None,
                score: 1.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            },
            crate::types::SearchHit {
                title: "Post".into(),
                url: "https://x.com/localstudio/status/1900000000000000099".into(),
                snippet: "real post".into(),
                source: "ddg".into(),
                category: "web".into(),
                published_at: None,
                author: None,
                score: 0.9,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            },
        ];
        let posts = filter_web_index_x_hits(hits, 10);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].author_handle, "localstudio");
        assert_eq!(posts[0].id, "1900000000000000099");
    }

    #[test]
    fn extracts_short_and_snowflake_tweet_ids() {
        assert_eq!(
            extract_tweet_id("https://x.com/jack/status/20").as_deref(),
            Some("20")
        );
        assert_eq!(extract_tweet_id("20").as_deref(), Some("20"));
        assert_eq!(
            extract_tweet_id("https://x.com/user/status/1890000000000000001?s=20").as_deref(),
            Some("1890000000000000001")
        );
        assert_eq!(extract_tweet_id("not-a-tweet"), None);
    }

    #[test]
    fn parses_nitter_rss_cleanly() {
        let xml = r#"<rss><channel><item><title>Note</title><dc:creator>@alice</dc:creator><description><![CDATA[<p>Hello &amp; welcome</p>]]></description><link>https://xcancel.com/alice/status/1900000000000000123#m</link><pubDate>Tue, 01 Dec 2026 12:00:00 GMT</pubDate></item></channel></rss>"#;
        let posts = parse_nitter_rss(xml, 5);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].author_handle, "alice");
        assert_eq!(posts[0].id, "1900000000000000123");
        assert_eq!(
            posts[0].url,
            "https://x.com/alice/status/1900000000000000123"
        );
        assert_eq!(posts[0].text, "Hello & welcome");
    }

    #[test]
    fn fxtwitter_accepts_media_only_and_quote_only_posts() {
        let media_only = serde_json::json!({
            "tweet": {
                "id": "1900000000000000501",
                "text": "",
                "author": { "screen_name": "artist", "name": "Artist" },
                "media": {
                    "all": [{ "type": "photo", "url": "https://pbs.twimg.com/media/abc.jpg" }]
                }
            }
        });
        let post = parse_fxtwitter_tweet(&media_only, "1900000000000000501").unwrap();
        assert_eq!(post.media_urls, vec!["https://pbs.twimg.com/media/abc.jpg"]);

        let quote_only = serde_json::json!({
            "tweet": {
                "id": "1900000000000000502",
                "text": "",
                "author": { "screen_name": "curator", "name": "Curator" },
                "quote": {
                    "id": "1900000000000000501",
                    "text": "",
                    "author": { "screen_name": "artist" },
                    "media": {
                        "all": [{ "type": "photo", "url": "https://pbs.twimg.com/media/abc.jpg" }]
                    }
                }
            }
        });
        let qp = parse_fxtwitter_tweet(&quote_only, "1900000000000000502").unwrap();
        assert!(qp.quoted.is_some());
    }

    #[test]
    fn wayback_candidates_avoid_wildcards_and_reject_js_shell() {
        let with_handle = wayback_cdx_candidates(Some("jack"), "20");
        assert_eq!(
            with_handle,
            vec!["x.com/jack/status/20", "twitter.com/jack/status/20"]
        );
        let no_handle = wayback_cdx_candidates(None, "20");
        assert!(no_handle.iter().all(|c| !c.contains('*')));

        let js_shell = r#"<html><head><title>JavaScript is not available.</title><meta property="og:description" content="JavaScript is not available. We’ve detected that JavaScript is disabled."></head><body>Please enable JavaScript</body></html>"#;
        assert_eq!(extract_wayback_og_description(js_shell), None);

        let real_snap = r#"<html><head><meta property="og:description" content="“just setting up my twttr”"></head></html>"#;
        assert_eq!(
            extract_wayback_og_description(real_snap).as_deref(),
            Some("“just setting up my twttr”")
        );
    }
}

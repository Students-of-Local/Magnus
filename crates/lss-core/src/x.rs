use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::config::{Config, XAccount};
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::build_client;
use crate::proxy::ProxyPool;
use crate::search::web::{search_ddg, strip_simple_html_tags};
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};
use crate::types::{XArticle, XMedia, XMissingPost, XPost, XSearchResponse, XThreadResponse};

/// Default GraphQL query IDs from X's web client (X rotates query IDs periodically;
/// override via `LSS_X_SEARCH_QUERY_ID` and `LSS_X_TWEET_QUERY_ID` without rebuilding).
const DEFAULT_SEARCH_TIMELINE_QID: &str = "QpEaoQd4jrW8rPdMhYNQgA";
const DEFAULT_SEARCH_OPERATION: &str = "SearchByRawQuery";
const DEFAULT_TWEET_BY_ID_QID: &str = "pyHCkM-yACMjHTdPLXruSQ";

#[derive(Debug, Clone)]
pub struct XSearchOptions {
    pub limit: usize,
    /// `"Top"` or `"Latest"` (chronological Scweet-style archiving uses `"Latest"`).
    pub product: String,
    /// When true, require configured `[[x.accounts]]` and fail closed on auth/rate errors
    /// instead of falling back to Nitter or web-index search.
    pub auth_only: bool,
    /// Maximum GraphQL cursor pages to walk (1..=20).
    pub max_pages: usize,
}

impl Default for XSearchOptions {
    fn default() -> Self {
        Self {
            limit: 12,
            product: "Top".to_string(),
            auth_only: false,
            max_pages: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub enum XLookupOutcome {
    Found(Box<XPost>),
    Missing { id: String, reason: String },
}

/// Scweet-inspired multi-tier X/Twitter search (default options).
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

/// Scweet-inspired multi-tier X/Twitter search with product (`Top`/`Latest`),
/// cursor pagination, and optional `--auth-only` fail-closed mode:
/// 1. Authenticated GraphQL SearchTimeline with cookie + sticky proxy rotation.
/// 2. Configured Nitter RSS feeds (zero login).
/// 3. Host-filtered DuckDuckGo `site:x.com` indexed search fallback (zero login).
pub async fn search_x_with_options(
    query: &str,
    opts: &XSearchOptions,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<XSearchResponse> {
    let started = Instant::now();
    let mut notes = Vec::new();
    let limit = opts.limit.clamp(1, 500);

    if opts.auth_only && cfg.x.accounts.is_empty() {
        return Err(LssError::MissingCredential {
            provider: "x_graphql".to_string(),
            env_var: "[[x.accounts]] in config.toml or LSS_X_ACCOUNTS".to_string(),
        });
    }

    // Tier 1: Scweet-style authenticated GraphQL with sticky per-account proxy & cursor pagination.
    if !cfg.x.accounts.is_empty() {
        let mut last_err: Option<LssError> = None;
        for account in &cfg.x.accounts {
            let sticky_proxy = match account.proxy.clone() {
                Some(p) if !p.is_empty() => Some(p),
                _ => match proxy_pool {
                    Some(pool) => pool.pick(Some(&account.label)).await,
                    None => None,
                },
            };

            match search_x_graphql_paginated(
                query,
                limit,
                &opts.product,
                opts.max_pages.clamp(1, 20),
                account,
                &cfg.x.public_bearer_token,
                &cfg.network,
                sticky_proxy.as_deref(),
            )
            .await
            {
                Ok(posts) if !posts.is_empty() || opts.auth_only => {
                    if let Some(p) = sticky_proxy.as_deref()
                        && let Some(pool) = proxy_pool
                    {
                        pool.report(p, true, Some(started.elapsed().as_millis() as u64))
                            .await;
                    }
                    return Ok(XSearchResponse {
                        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                        query: query.to_string(),
                        mode: "graphql_auth".to_string(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        posts,
                        notes,
                    });
                }
                Ok(_) => notes.push(format!(
                    "account '{}' returned 0 GraphQL posts",
                    account.label
                )),
                Err(e) => {
                    if let Some(p) = sticky_proxy.as_deref()
                        && let Some(pool) = proxy_pool
                    {
                        pool.report(p, false, None).await;
                    }
                    notes.push(format!("account '{}' GraphQL failed: {e}", account.label));
                    last_err = Some(e);
                }
            }
        }
        if opts.auth_only {
            return Err(last_err.unwrap_or_else(|| LssError::Upstream {
                provider: "x_graphql".to_string(),
                message: "all configured X accounts failed GraphQL search".to_string(),
            }));
        }
    }

    // Tier 2: Nitter RSS search across configured instances (zero login).
    let client = build_client(&cfg.network, None)?;
    for instance in &cfg.x.nitter_instances {
        match search_nitter_rss(&client, instance, query, limit).await {
            Ok(posts) if !posts.is_empty() => {
                return Ok(XSearchResponse {
                    safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
                    query: query.to_string(),
                    mode: "nitter_rss".to_string(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    posts,
                    notes,
                });
            }
            Ok(_) => {}
            Err(e) => notes.push(format!("nitter '{instance}' unavailable: {e}")),
        }
    }

    // Tier 3: Zero-key indexed search fallback, strictly filtered to x.com / twitter.com URLs.
    let fallback_query = build_web_index_x_query(query);
    let hits = search_ddg(&client, &fallback_query, limit.min(30)).await?;
    let posts = filter_web_index_x_hits(hits, limit);

    Ok(XSearchResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        mode: "web_index".to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        posts,
        notes,
    })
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
        Some(h) => format!("site:x.com/{h}/status"),
        None => "site:x.com".to_string(),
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

/// Zero-login single post lookup via X's public syndication endpoint (`cdn.syndication.twimg.com`).
pub async fn fetch_tweet_by_id(tweet_id_or_url: &str, cfg: &Config) -> Result<XPost> {
    match lookup_tweet_outcome(tweet_id_or_url, cfg, None).await? {
        XLookupOutcome::Found(post) => Ok(*post),
        XLookupOutcome::Missing { id, reason } => Err(LssError::Parse {
            source_name: "x_syndication".to_string(),
            message: format!("tweet {id} unavailable ({reason})"),
        }),
    }
}

/// Lookup one tweet by ID or URL, preferring authenticated GraphQL (for full NoteTweets and
/// X Article content_state) when `[[x.accounts]]` is configured, then falling back to public
/// syndication. Cleanly distinguishes deleted/unavailable posts from transient transport errors.
pub async fn lookup_tweet_outcome(
    tweet_id_or_url: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<XLookupOutcome> {
    let tweet_id = extract_tweet_id(tweet_id_or_url).ok_or_else(|| LssError::InvalidArgument {
        field: "tweet".to_string(),
        message: format!("could not extract numeric tweet ID from '{tweet_id_or_url}'"),
    })?;

    if !cfg.x.accounts.is_empty() {
        for account in &cfg.x.accounts {
            let sticky_proxy = match account.proxy.clone() {
                Some(p) if !p.is_empty() => Some(p),
                _ => match proxy_pool {
                    Some(pool) => pool.pick(Some(&account.label)).await,
                    None => None,
                },
            };
            if let Ok(outcome) = fetch_tweet_graphql(
                &tweet_id,
                account,
                &cfg.x.public_bearer_token,
                &cfg.network,
                sticky_proxy.as_deref(),
            )
            .await
            {
                return Ok(outcome);
            }
        }
    }

    fetch_tweet_syndication(&tweet_id, cfg).await
}

/// Walk upward through `in_reply_to_id` (oldest first, up to `max_posts`, cycle-safe).
pub async fn fetch_thread(
    tweet_id_or_url: &str,
    max_posts: usize,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<XThreadResponse> {
    let started = Instant::now();
    let start = extract_tweet_id(tweet_id_or_url).ok_or_else(|| LssError::InvalidArgument {
        field: "tweet".to_string(),
        message: format!("could not extract numeric tweet ID from '{tweet_id_or_url}'"),
    })?;
    let bound = max_posts.clamp(1, 20);
    let mut posts: Vec<XPost> = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(start.clone());
    let mut complete = false;
    let mut missing: Option<XMissingPost> = None;

    while let Some(id) = cur {
        if posts.len() >= bound || !seen.insert(id.clone()) {
            break;
        }
        if started.elapsed() >= Duration::from_secs(60) {
            missing = Some(XMissingPost {
                id,
                reason: "timeout".to_string(),
            });
            break;
        }
        match lookup_tweet_outcome(&id, cfg, proxy_pool).await {
            Ok(XLookupOutcome::Found(post)) => {
                let next = post.in_reply_to_id.clone();
                posts.push(*post);
                if next.is_none() {
                    complete = true;
                }
                cur = next;
            }
            Ok(XLookupOutcome::Missing { id, reason }) => {
                missing = Some(XMissingPost { id, reason });
                break;
            }
            Err(e) => {
                if !posts.is_empty() {
                    missing = Some(XMissingPost {
                        id,
                        reason: format!("upstream_error: {e}"),
                    });
                    break;
                }
                return Err(e);
            }
        }
    }

    posts.reverse();
    Ok(XThreadResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        start,
        posts,
        complete,
        missing,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

async fn fetch_tweet_syndication(tweet_id: &str, cfg: &Config) -> Result<XLookupOutcome> {
    let client = build_client(&cfg.network, None)?;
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

    if resp.status().as_u16() == 404 {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    }
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "x_syndication".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }

    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "x_syndication".to_string(),
        message: e.to_string(),
    })?;

    if val.get("__typename").and_then(|v| v.as_str()) == Some("TweetTombstone") {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "unavailable".to_string(),
        });
    }
    if val.as_object().is_some_and(|m| m.is_empty()) {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    }

    Ok(XLookupOutcome::Found(Box::new(parse_syndication_tweet(
        &val, tweet_id,
    )?)))
}

fn build_x_auth_headers(account: &XAccount, bearer_token: &str) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {bearer_token}"))
            .map_err(|e| LssError::Config(format!("invalid X bearer token header: {e}")))?,
    );
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!(
            "auth_token={}; ct0={}",
            account.auth_token, account.ct0
        ))
        .map_err(|e| LssError::Config(format!("invalid X cookie header: {e}")))?,
    );
    headers.insert(
        "x-csrf-token",
        HeaderValue::from_str(&account.ct0)
            .map_err(|e| LssError::Config(format!("invalid X ct0 header: {e}")))?,
    );
    headers.insert(
        "x-twitter-auth-type",
        HeaderValue::from_static("OAuth2Session"),
    );
    headers.insert("x-twitter-active-user", HeaderValue::from_static("yes"));
    headers.insert("x-twitter-client-language", HeaderValue::from_static("en"));
    headers.insert("origin", HeaderValue::from_static("https://x.com"));
    headers.insert("referer", HeaderValue::from_static("https://x.com/"));
    Ok(headers)
}

fn relay_provided_vars() -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert(
        "__relay_internal__pv__xclientsfeaturesappviewerisloggedinrelayprovider".to_string(),
        Value::Bool(true),
    );
    for k in [
        "__relay_internal__pv__xclientsfeaturestranslationgroktranslatedpostenabledrelayprovider",
        "__relay_internal__pv__replydownvoteenabledrelayprovider",
        "__relay_internal__pv__xclientsfeaturestweetcomponentspostctapostctafetchenabledrelayprovider",
        "__relay_internal__pv__xclientsfeaturestweetcomponentsgrokanalyzepostrelayprovider",
        "__relay_internal__pv__xclientsfeaturestranslationnoteautotranslationenabledrelayprovider",
        "__relay_internal__pv__liveeventpostcontextenabledrelayprovider",
        "__relay_internal__pv__xclientsfeaturestweetsportspostcontextenabledrelayprovider",
        "__relay_internal__pv__timelineuserbioautotranslationrelayprovider",
    ] {
        m.insert(k.to_string(), Value::Bool(false));
    }
    m
}

fn graphql_features() -> Value {
    json!({
        "rweb_tipjar_consumption_enabled": true,
        "responsive_web_graphql_exclude_directive_enabled": true,
        "verified_phone_label_enabled": false,
        "creator_subscriptions_tweet_preview_api_enabled": true,
        "responsive_web_graphql_timeline_navigation_enabled": true,
        "responsive_web_graphql_skip_user_profile_image_extensions_enabled": false,
        "longform_notetweets_consumption_enabled": true,
        "longform_notetweets_rich_text_read_enabled": true,
        "longform_notetweets_inline_media_enabled": true,
        "articles_preview_enabled": true,
        "freedom_of_speech_not_reach_fetch_enabled": true,
        "responsive_web_enhance_cards_enabled": false
    })
}

#[allow(clippy::too_many_arguments)]
async fn search_x_graphql_paginated(
    query: &str,
    limit: usize,
    product: &str,
    max_pages: usize,
    account: &XAccount,
    bearer_token: &str,
    net: &crate::config::NetworkConfig,
    proxy_url: Option<&str>,
) -> Result<Vec<XPost>> {
    let client = build_client(net, proxy_url)?;
    let qid = std::env::var("LSS_X_SEARCH_QUERY_ID")
        .unwrap_or_else(|_| DEFAULT_SEARCH_TIMELINE_QID.to_string());
    let op_name = std::env::var("LSS_X_SEARCH_OPERATION")
        .unwrap_or_else(|_| DEFAULT_SEARCH_OPERATION.to_string());
    let headers = build_x_auth_headers(account, bearer_token)?;
    let features = graphql_features();
    let product_val = if product.eq_ignore_ascii_case("latest") {
        "Latest"
    } else {
        "Top"
    };

    let mut all_posts = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut cursor: Option<String> = None;

    for page in 0..max_pages {
        if all_posts.len() >= limit {
            break;
        }
        let remaining = limit - all_posts.len();
        let mut vars_map = relay_provided_vars();
        vars_map.insert("rawQuery".to_string(), Value::String(query.to_string()));
        vars_map.insert("count".to_string(), Value::from(remaining.clamp(1, 40)));
        vars_map.insert(
            "querySource".to_string(),
            Value::String("typed_query".to_string()),
        );
        vars_map.insert(
            "product".to_string(),
            Value::String(product_val.to_string()),
        );
        vars_map.insert("withMediaGridTweet".to_string(), Value::Bool(false));
        if let Some(c) = cursor.as_deref() {
            vars_map.insert("cursor".to_string(), Value::String(c.to_string()));
        }
        let variables = Value::Object(vars_map);

        let url = format!(
            "https://x.com/i/api/graphql/{qid}/{op_name}?variables={}&features={}",
            urlencoding_component(&variables.to_string()),
            urlencoding_component(&features.to_string()),
        );

        let resp = client
            .get(&url)
            .headers(headers.clone())
            .send()
            .await
            .map_err(|e| LssError::Upstream {
                provider: "x_graphql".to_string(),
                message: e.to_string(),
            })?;

        let status = resp.status().as_u16();
        if status == 429 {
            return Err(LssError::RateLimited {
                provider: "x_graphql".to_string(),
                reason: "account hit X rate limit; rotate account or proxy".to_string(),
            });
        }
        if status == 401 || status == 403 {
            return Err(LssError::Upstream {
                provider: "x_graphql_auth".to_string(),
                message: format!("HTTP {status} (X session cookies expired or unauthorized)"),
            });
        }
        if !resp.status().is_success() {
            let body_snippet: String = resp
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect();
            return Err(LssError::Upstream {
                provider: "x_graphql".to_string(),
                message: format!("HTTP {status}: {body_snippet}"),
            });
        }

        let val: Value = resp.json().await.map_err(|e| LssError::Parse {
            source_name: "x_graphql".to_string(),
            message: e.to_string(),
        })?;

        let (page_posts, next_cursor) = parse_graphql_search_page(&val, remaining);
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
        if added == 0 || next_cursor.is_none() || next_cursor == cursor {
            break;
        }
        cursor = next_cursor;
        if page + 1 < max_pages && all_posts.len() < limit {
            tokio::time::sleep(Duration::from_millis(1200)).await;
        }
    }

    Ok(all_posts)
}

async fn fetch_tweet_graphql(
    tweet_id: &str,
    account: &XAccount,
    bearer_token: &str,
    net: &crate::config::NetworkConfig,
    proxy_url: Option<&str>,
) -> Result<XLookupOutcome> {
    let client = build_client(net, proxy_url)?;
    let qid = std::env::var("LSS_X_TWEET_QUERY_ID")
        .unwrap_or_else(|_| DEFAULT_TWEET_BY_ID_QID.to_string());
    let headers = build_x_auth_headers(account, bearer_token)?;
    let mut vars_map = relay_provided_vars();
    vars_map.insert("restId".to_string(), Value::String(tweet_id.to_string()));
    vars_map.insert("tweetId".to_string(), Value::String(tweet_id.to_string()));
    vars_map.insert("withFocalTweet".to_string(), Value::Bool(true));
    let variables = Value::Object(vars_map);
    let field_toggles = json!({
        "withArticleRichContentState": true,
        "withArticlePlainText": true,
        "withGrokAnalyze": false,
        "withDisallowedReplyControls": false
    });
    let url = format!(
        "https://x.com/i/api/graphql/{qid}/TweetResultByRestId?variables={}&features={}&fieldToggles={}",
        urlencoding_component(&variables.to_string()),
        urlencoding_component(&graphql_features().to_string()),
        urlencoding_component(&field_toggles.to_string()),
    );
    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "x_graphql".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "x_graphql".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "x_graphql".to_string(),
        message: e.to_string(),
    })?;
    let Some(result) = val
        .pointer("/data/tweet_result_by_rest_id/result")
        .or_else(|| val.pointer("/data/tweetResult/result"))
    else {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    };
    if result.get("__typename").and_then(|v| v.as_str()) == Some("TweetTombstone") {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "unavailable".to_string(),
        });
    }
    let Some(post) = parse_graphql_tweet_obj(result, false) else {
        return Ok(XLookupOutcome::Missing {
            id: tweet_id.to_string(),
            reason: "not_found".to_string(),
        });
    };
    Ok(XLookupOutcome::Found(Box::new(post)))
}

pub fn parse_graphql_search_timeline(val: &Value, limit: usize) -> Vec<XPost> {
    parse_graphql_search_page(val, limit).0
}

pub fn parse_graphql_search_page(val: &Value, limit: usize) -> (Vec<XPost>, Option<String>) {
    let mut posts = Vec::new();
    let mut bottom_cursor: Option<String> = None;
    let Some(instructions) = val
        .pointer("/data/search_by_raw_query/search_timeline/timeline/instructions")
        .and_then(|v| v.as_array())
    else {
        return (posts, None);
    };

    for instr in instructions {
        if let Some(entry) = instr.get("entry")
            && let Some(c) = extract_bottom_cursor(entry)
        {
            bottom_cursor = Some(c);
        }
        let Some(entries) = instr.get("entries").and_then(|e| e.as_array()) else {
            continue;
        };
        for entry in entries {
            if let Some(c) = extract_bottom_cursor(entry) {
                bottom_cursor = Some(c);
                continue;
            }
            if posts.len() >= limit {
                continue;
            }
            let Some(result) = entry
                .pointer("/content/content/tweet_results/result")
                .or_else(|| entry.pointer("/content/itemContent/tweet_results/result"))
            else {
                continue;
            };
            if let Some(post) = parse_graphql_tweet_obj(result, false) {
                posts.push(post);
            }
        }
    }
    (posts, bottom_cursor)
}

fn extract_bottom_cursor(entry: &Value) -> Option<String> {
    let entry_id = entry
        .get("entry_id")
        .or_else(|| entry.get("entryId"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let ctype = entry
        .pointer("/content/cursor_type")
        .or_else(|| entry.pointer("/content/cursorType"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if ctype.eq_ignore_ascii_case("bottom") || entry_id.starts_with("cursor-bottom-") {
        return entry
            .pointer("/content/value")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
    }
    None
}

pub fn parse_graphql_tweet_obj(result: &Value, nested: bool) -> Option<XPost> {
    let tweet_obj = result.get("tweet").unwrap_or(result);
    let legacy = tweet_obj.get("legacy");
    let details = tweet_obj.get("details");
    let counts = tweet_obj.get("counts");
    let id = tweet_obj
        .get("rest_id")
        .or_else(|| legacy.and_then(|l| l.get("id_str")))
        .and_then(|v| v.as_str())?
        .to_string();
    if id.is_empty() {
        return None;
    }

    let note_text = tweet_obj
        .pointer("/note_tweet/note_tweet_results/result/text")
        .and_then(|v| v.as_str());
    let raw_text = note_text
        .or_else(|| {
            details
                .and_then(|d| d.get("full_text"))
                .and_then(|v| v.as_str())
        })
        .or_else(|| {
            legacy
                .and_then(|l| l.get("full_text"))
                .and_then(|v| v.as_str())
        })?;
    if raw_text.is_empty() {
        return None;
    }

    let url_entities = tweet_obj
        .pointer("/note_tweet/note_tweet_results/result/entity_set/urls")
        .or_else(|| tweet_obj.get("url_entities"))
        .or_else(|| legacy.and_then(|l| l.pointer("/entities/urls")));
    let media_entities = tweet_obj
        .get("media_entities2")
        .or_else(|| legacy.and_then(|l| l.pointer("/entities/media")));
    let (expanded_text, links) =
        expand_tweet_text_and_links(raw_text, url_entities, media_entities);

    let user_res = tweet_obj.pointer("/core/user_results/result");
    let user_legacy = user_res.and_then(|u| u.get("legacy"));
    let handle = user_res
        .and_then(|u| u.pointer("/core/screen_name"))
        .or_else(|| user_legacy.and_then(|u| u.get("screen_name")))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let name = user_res
        .and_then(|u| u.pointer("/core/name"))
        .or_else(|| user_legacy.and_then(|u| u.get("name")))
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));
    let verified = user_res
        .and_then(|u| u.pointer("/verification/is_blue_verified"))
        .or_else(|| user_res.and_then(|u| u.get("is_blue_verified")))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || user_legacy
            .and_then(|u| u.get("verified"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

    let (media, media_urls) = extract_media_list(
        tweet_obj
            .get("media_entities2")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
            .or_else(|| legacy.and_then(|l| l.pointer("/extended_entities/media"))),
    );
    let quoted = if nested {
        None
    } else {
        tweet_obj
            .pointer("/quoted_status_result/result")
            .or_else(|| tweet_obj.pointer("/quoted_tweet_results/result"))
            .and_then(|q| parse_graphql_tweet_obj(q, true))
            .map(Box::new)
    };
    let article = parse_graphql_article(tweet_obj);
    let created_at = legacy
        .and_then(|l| l.get("created_at"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| {
            details
                .and_then(|d| d.get("created_at_ms"))
                .and_then(|v| v.as_i64())
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S.000Z").to_string())
        });

    Some(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        author_verified: verified,
        text: sanitize_external_text(&expanded_text, 16_000),
        created_at,
        lang: legacy
            .and_then(|l| l.get("lang"))
            .and_then(|v| v.as_str())
            .map(String::from),
        truncated: false,
        edited: tweet_obj
            .pointer("/edit_control/edit_tweet_ids")
            .and_then(|v| v.as_array())
            .is_some_and(|a| a.len() > 1),
        likes: counts
            .and_then(|c| c.get("favorite_count"))
            .or_else(|| legacy.and_then(|l| l.get("favorite_count")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        reposts: counts
            .and_then(|c| c.get("retweet_count"))
            .or_else(|| legacy.and_then(|l| l.get("retweet_count")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        replies: counts
            .and_then(|c| c.get("reply_count"))
            .or_else(|| legacy.and_then(|l| l.get("reply_count")))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        views: tweet_obj
            .pointer("/views/count")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0),
        in_reply_to_id: details
            .and_then(|d| d.get("in_reply_to_status_id_str"))
            .or_else(|| legacy.and_then(|l| l.get("in_reply_to_status_id_str")))
            .or_else(|| tweet_obj.pointer("/reply_to_status_results/rest_id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        in_reply_to_handle: details
            .and_then(|d| d.get("in_reply_to_screen_name"))
            .or_else(|| legacy.and_then(|l| l.get("in_reply_to_screen_name")))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        links,
        media_urls,
        media,
        quoted,
        article,
        mode: "graphql_auth".to_string(),
    })
}

fn parse_graphql_article(tweet_obj: &Value) -> Option<XArticle> {
    let art = tweet_obj.pointer("/article/article_results/result")?;
    let id = art
        .get("rest_id")
        .or_else(|| art.get("id"))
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
        .or_else(|| extract_article_content_state_text(art));
    let cover_image_url = art
        .pointer("/cover_media_results/result/media_info/original_img_url")
        .or_else(|| art.pointer("/cover_media/media_info/original_img_url"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let mut media_urls = Vec::new();
    if let Some(cover) = &cover_image_url {
        media_urls.push(cover.clone());
    }
    if let Some(entities) = art
        .get("media_entities_results")
        .or_else(|| art.get("media_entities"))
        .and_then(|v| v.as_array())
    {
        for m in entities {
            if let Some(u) = m
                .pointer("/result/media_info/original_img_url")
                .or_else(|| m.pointer("/media_info/original_img_url"))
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

fn extract_article_content_state_text(art: &Value) -> Option<String> {
    let blocks = art
        .pointer("/content_state/blocks")
        .and_then(|v| v.as_array())?;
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

    let (media, media_urls) = extract_media_list(val.get("mediaDetails"));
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
    let article = val.get("article").map(|art| {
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
            plain_text: None,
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

fn expand_tweet_text_and_links(
    raw: &str,
    url_entities: Option<&Value>,
    media_entities: Option<&Value>,
) -> (String, Vec<String>) {
    let mut text = raw.to_string();
    let mut links = Vec::new();
    if let Some(arr) = url_entities.and_then(|v| v.as_array()) {
        for u in arr {
            let short = u.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let expanded = u.get("expanded_url").and_then(|v| v.as_str()).unwrap_or("");
            if expanded.starts_with("http://") || expanded.starts_with("https://") {
                if !short.is_empty() {
                    text = text.replace(short, expanded);
                }
                if !links.iter().any(|l| l == expanded) && links.len() < 16 {
                    links.push(expanded.to_string());
                }
            }
        }
    }
    if let Some(arr) = media_entities.and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(short) = m.get("url").and_then(|v| v.as_str())
                && !short.is_empty()
            {
                text = text.replace(short, "");
            }
        }
    }
    (text.trim().to_string(), links)
}

fn extract_media_list(arr_val: Option<&Value>) -> (Vec<XMedia>, Vec<String>) {
    let mut media = Vec::new();
    let mut urls = Vec::new();
    let Some(arr) = arr_val.and_then(|v| v.as_array()) else {
        return (media, urls);
    };
    for m in arr.iter().take(8) {
        let raw_type = m.get("type").and_then(|v| v.as_str()).unwrap_or("photo");
        let media_type = match raw_type {
            "photo" | "video" | "animated_gif" => raw_type.to_string(),
            _ => "photo".to_string(),
        };
        let video_url = pick_best_video_variant(m);
        let img = m
            .get("media_url_https")
            .and_then(|v| v.as_str())
            .map(String::from);
        let primary = video_url.clone().or_else(|| img.clone());
        if let Some(p) = primary {
            urls.push(p);
        }
        if let Some(url) = img.or_else(|| video_url.clone()) {
            media.push(XMedia {
                media_type,
                url,
                video_url,
                alt: m
                    .get("ext_alt_text")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| sanitize_external_text(s, 400)),
            });
        }
    }
    (media, urls)
}

fn pick_best_video_variant(media_obj: &Value) -> Option<String> {
    let variants = media_obj.pointer("/video_info/variants")?.as_array()?;
    variants
        .iter()
        .filter(|v| {
            v.get("content_type")
                .and_then(|ct| ct.as_str())
                .is_some_and(|ct| ct == "video/mp4")
        })
        .max_by_key(|v| v.get("bitrate").and_then(|b| b.as_u64()).unwrap_or(0))
        .and_then(|v| v.get("url"))
        .and_then(|u| u.as_str())
        .map(String::from)
}

async fn search_nitter_rss(
    client: &reqwest::Client,
    instance: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<XPost>> {
    let url = format!(
        "{}/search/rss?f=tweets&q={}",
        instance.trim_end_matches('/'),
        urlencoding_component(query)
    );
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "nitter".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "nitter".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let xml = resp.text().await.map_err(|e| LssError::Upstream {
        provider: "nitter".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_nitter_rss(&xml, limit))
}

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

fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)? + s;
    Some(xml[s..e].trim().to_string())
}

pub fn extract_tweet_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.chars().all(|c| c.is_ascii_digit()) && trimmed.len() >= 5 {
        return Some(trimmed.to_string());
    }
    for segment in trimmed.split(['/', '?', '#']) {
        if segment.len() >= 10 && segment.chars().all(|c| c.is_ascii_digit()) {
            return Some(segment.to_string());
        }
    }
    None
}

fn parse_x_url_parts(url: &str) -> (String, String) {
    let id = extract_tweet_id(url).unwrap_or_default();
    let handle = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next().map(String::from))
        })
        .unwrap_or_else(|| "unknown".to_string());
    (handle, id)
}

/// Standard public syndication token formula used by X's embedded tweet widget:
/// `((id / 1e15) * PI).toString(36)` with `0` and `.` stripped.
fn syndication_token(tweet_id: &str) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let id_num = tweet_id.parse::<f64>().unwrap_or(1.0);
    let val = (id_num / 1e15) * std::f64::consts::PI;
    let mut int_part = val.trunc() as u64;
    let mut frac = val.fract();
    let mut int_chars = Vec::new();
    while int_part > 0 {
        let d = (int_part % 36) as usize;
        if d != 0 {
            int_chars.push(DIGITS[d] as char);
        }
        int_part /= 36;
    }
    int_chars.reverse();
    let mut out: String = int_chars.into_iter().collect();
    for _ in 0..12 {
        frac *= 36.0;
        let d = (frac.trunc() as usize).min(35);
        frac -= d as f64;
        if d != 0 {
            out.push(DIGITS[d] as char);
        }
        if out.len() >= 12 {
            break;
        }
    }
    if out.is_empty() { "1".to_string() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SearchHit;
    use std::collections::BTreeMap;

    #[test]
    fn parses_graphql_timeline_cursor_notetweet_article_and_best_video() {
        let sample: Value = serde_json::from_str(
            r#"{
            "data": {
                "search_by_raw_query": {
                    "search_timeline": {
                        "timeline": {
                            "instructions": [{
                                "entries": [
                                    {
                                        "entryId": "tweet-1890000000000000001",
                                        "content": {
                                            "itemContent": {
                                                "tweet_results": {
                                                    "result": {
                                                        "views": { "count": "98765" },
                                                        "core": {
                                                            "user_results": {
                                                                "result": {
                                                                    "is_blue_verified": true,
                                                                    "legacy": {
                                                                        "screen_name": "liquid_ai",
                                                                        "name": "Liquid AI"
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        "note_tweet": {
                                                            "note_tweet_results": {
                                                                "result": {
                                                                    "text": "Full long-form post https://t.co/abc",
                                                                    "entity_set": {
                                                                        "urls": [{
                                                                            "url": "https://t.co/abc",
                                                                            "expanded_url": "https://example.org/paper"
                                                                        }]
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        "article": {
                                                            "article_results": {
                                                                "result": {
                                                                    "rest_id": "2001",
                                                                    "title": "Deep Note",
                                                                    "content_state": {
                                                                        "blocks": [
                                                                            {"type": "header-one", "text": "Intro"},
                                                                            {"type": "unstyled", "text": "Body paragraph."}
                                                                        ]
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        "legacy": {
                                                            "id_str": "1890000000000000001",
                                                            "full_text": "Truncated...",
                                                            "lang": "en",
                                                            "in_reply_to_status_id_str": "1890000000000000000",
                                                            "in_reply_to_screen_name": "alice",
                                                            "favorite_count": 420,
                                                            "retweet_count": 88,
                                                            "reply_count": 12,
                                                            "extended_entities": {
                                                                "media": [{
                                                                    "type": "video",
                                                                    "media_url_https": "https://pbs.twimg.com/thumb.jpg",
                                                                    "video_info": {
                                                                        "variants": [
                                                                            {"content_type": "video/mp4", "bitrate": 432000, "url": "https://video.twimg.com/low.mp4"},
                                                                            {"content_type": "video/mp4", "bitrate": 2176000, "url": "https://video.twimg.com/hd.mp4"}
                                                                        ]
                                                                    }
                                                                }]
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    {
                                        "entryId": "cursor-bottom-1",
                                        "content": {
                                            "cursorType": "Bottom",
                                            "value": "DAACCgACF_next_cursor"
                                        }
                                    }
                                ]
                            }]
                        }
                    }
                }
            }
        }"#,
        )
        .unwrap();
        let (posts, cursor) = parse_graphql_search_page(&sample, 5);
        assert_eq!(cursor.as_deref(), Some("DAACCgACF_next_cursor"));
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].author_handle, "liquid_ai");
        assert!(posts[0].author_verified);
        assert_eq!(
            posts[0].text,
            "Full long-form post https://example.org/paper"
        );
        assert_eq!(posts[0].links, vec!["https://example.org/paper"]);
        assert_eq!(
            posts[0].in_reply_to_id.as_deref(),
            Some("1890000000000000000")
        );
        assert_eq!(posts[0].likes, 420);
        assert_eq!(posts[0].views, 98765);
        assert_eq!(posts[0].media_urls, vec!["https://video.twimg.com/hd.mp4"]);
        assert_eq!(posts[0].media[0].media_type, "video");
        let art = posts[0].article.as_ref().expect("article expected");
        assert_eq!(art.title.as_deref(), Some("Deep Note"));
        assert_eq!(
            art.plain_text.as_deref(),
            Some("# Intro\n\nBody paragraph.")
        );
    }

    #[test]
    fn parses_syndication_reply_quoted_links_and_article() {
        let sample = json!({
            "id_str": "2000000000000000002",
            "text": "See this https://t.co/xyz",
            "lang": "en",
            "created_at": "2026-12-02T04:08:16.000Z",
            "favorite_count": 55,
            "conversation_count": 7,
            "in_reply_to_status_id_str": "2000000000000000001",
            "in_reply_to_screen_name": "parent_user",
            "user": { "screen_name": "author1", "name": "Author One", "is_blue_verified": true },
            "entities": {
                "urls": [{ "url": "https://t.co/xyz", "expanded_url": "https://x.com/i/article/999" }]
            },
            "article": {
                "rest_id": "999",
                "title": "Sample Article",
                "preview_text": "Opening line",
                "cover_media": { "media_info": { "original_img_url": "https://pbs.twimg.com/media/cover.jpg" } }
            },
            "quoted_tweet": {
                "id_str": "2000000000000000000",
                "text": "Quoted text",
                "user": { "screen_name": "quoted_author", "name": "Quoted" }
            }
        });
        let post = parse_syndication_tweet(&sample, "2000000000000000002").unwrap();
        assert_eq!(post.text, "See this https://x.com/i/article/999");
        assert_eq!(post.links, vec!["https://x.com/i/article/999"]);
        assert_eq!(post.in_reply_to_id.as_deref(), Some("2000000000000000001"));
        assert_eq!(post.in_reply_to_handle.as_deref(), Some("parent_user"));
        assert_eq!(post.replies, 7);
        assert_eq!(
            post.quoted.as_ref().map(|q| q.author_handle.as_str()),
            Some("quoted_author")
        );
        assert_eq!(
            post.article.as_ref().and_then(|a| a.title.as_deref()),
            Some("Sample Article")
        );
    }

    #[test]
    fn web_index_fallback_rejects_non_x_hosts() {
        let mk = |url: &str| SearchHit {
            title: "t".to_string(),
            url: url.to_string(),
            snippet: "s".to_string(),
            source: "bing_rss".to_string(),
            category: "web".to_string(),
            published_at: None,
            author: None,
            score: 1.0,
            decisions: BTreeMap::new(),
            meta: BTreeMap::new(),
        };
        let filtered = filter_web_index_x_hits(
            vec![
                mk("https://en.wikipedia.org/wiki/From_(TV_series)"),
                mk("https://x.com/example/status/123456789012345"),
                mk("https://twitter.com/example/status/123456789012346"),
            ],
            10,
        );
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].id, "123456789012345");
        assert_eq!(filtered[1].id, "123456789012346");
        assert_eq!(
            build_web_index_x_query("from:example since:2026-01-01 until:2026-02-01 rust"),
            "site:x.com/example/status rust"
        );
    }

    #[test]
    fn parses_xweb_relay_search_entry_and_article_cover() {
        let sample: Value = serde_json::from_str(
            r#"{
            "data": {
                "search_by_raw_query": {
                    "search_timeline": {
                        "timeline": {
                            "instructions": [{
                                "entries": [
                                    {
                                        "entry_id": "tweet-2129396755322093835",
                                        "content": {
                                            "content": {
                                                "tweet_results": {
                                                    "result": {
                                                        "rest_id": "2129396755322093835",
                                                        "core": {
                                                            "user_results": {
                                                                "result": {
                                                                    "core": { "screen_name": "example_user", "name": "Example" },
                                                                    "verification": { "is_blue_verified": true }
                                                                }
                                                            }
                                                        },
                                                        "details": {
                                                            "full_text": "Read https://t.co/abc",
                                                            "created_at_ms": 1796184496000
                                                        },
                                                        "counts": { "favorite_count": 11, "retweet_count": 2, "reply_count": 3 },
                                                        "views": { "count": 400 },
                                                        "url_entities": [{ "url": "https://t.co/abc", "expanded_url": "https://x.com/i/article/900" }],
                                                        "legacy": { "lang": "en" },
                                                        "article": {
                                                            "article_results": {
                                                                "result": {
                                                                    "rest_id": "900",
                                                                    "title": "Relay Article",
                                                                    "cover_media_results": {
                                                                        "result": { "media_info": { "original_img_url": "https://pbs.twimg.com/media/c.jpg" } }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    {
                                        "entry_id": "cursor-bottom-0",
                                        "content": { "cursor_type": "Bottom", "value": "NEXT_CUR" }
                                    }
                                ]
                            }]
                        }
                    }
                }
            }
        }"#,
        )
        .unwrap();
        let (posts, cursor) = parse_graphql_search_page(&sample, 5);
        assert_eq!(cursor.as_deref(), Some("NEXT_CUR"));
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].id, "2129396755322093835");
        assert_eq!(posts[0].author_handle, "example_user");
        assert!(posts[0].author_verified);
        assert_eq!(
            posts[0].created_at.as_deref(),
            Some("2026-12-02T04:08:16.000Z")
        );
        assert_eq!(posts[0].likes, 11);
        assert_eq!(posts[0].views, 400);
        assert_eq!(posts[0].links, vec!["https://x.com/i/article/900"]);
        assert_eq!(
            posts[0]
                .article
                .as_ref()
                .and_then(|a| a.cover_image_url.as_deref()),
            Some("https://pbs.twimg.com/media/c.jpg")
        );
    }
}

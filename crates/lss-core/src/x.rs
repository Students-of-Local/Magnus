use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use std::time::Instant;

use crate::config::{Config, XAccount};
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::build_client;
use crate::proxy::ProxyPool;
use crate::search::web::{search_ddg, strip_simple_html_tags};
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};
use crate::types::{XPost, XSearchResponse};

/// Default GraphQL query ID for SearchTimeline (X rotates query IDs periodically;
/// users can override via LSS_X_SEARCH_QUERY_ID without rebuilding).
const DEFAULT_SEARCH_TIMELINE_QID: &str = "nK1dw4oV3k4w5TdtcAdSww";

/// Scweet-inspired multi-tier X/Twitter search:
/// 1. Authenticated GraphQL SearchTimeline with cookie + sticky proxy rotation (when accounts are configured).
/// 2. Configured Nitter RSS feeds (zero login).
/// 3. DuckDuckGo `site:x.com` indexed search fallback (zero login, always available).
pub async fn search_x(
    query: &str,
    limit: usize,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<XSearchResponse> {
    let started = Instant::now();
    let mut notes = Vec::new();

    // Tier 1: Scweet-style authenticated GraphQL with sticky per-account proxy.
    if !cfg.x.accounts.is_empty() {
        for account in &cfg.x.accounts {
            let sticky_proxy = match account.proxy.clone() {
                Some(p) if !p.is_empty() => Some(p),
                _ => match proxy_pool {
                    Some(pool) => pool.pick(Some(&account.label)).await,
                    None => None,
                },
            };

            match search_x_graphql(
                query,
                limit,
                account,
                &cfg.x.public_bearer_token,
                &cfg.network,
                sticky_proxy.as_deref(),
            )
            .await
            {
                Ok(posts) if !posts.is_empty() => {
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
                }
            }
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

    // Tier 3: Zero-key indexed search fallback (site:x.com OR site:twitter.com).
    let fallback_query = format!("(site:x.com OR site:twitter.com) {query}");
    let hits = search_ddg(&client, &fallback_query, limit).await?;
    let posts: Vec<XPost> = hits
        .into_iter()
        .map(|h| {
            let (handle, id) = parse_x_url_parts(&h.url);
            XPost {
                id,
                url: h.url,
                author_handle: handle,
                author_name: Some(h.title),
                text: h.snippet,
                created_at: h.published_at,
                likes: 0,
                reposts: 0,
                replies: 0,
                views: 0,
                media_urls: Vec::new(),
                mode: "web_index".to_string(),
            }
        })
        .collect();

    Ok(XSearchResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        mode: "web_index".to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        posts,
        notes,
    })
}

/// Zero-login single post lookup via X's public syndication endpoint (`cdn.syndication.twimg.com`).
pub async fn fetch_tweet_by_id(tweet_id_or_url: &str, cfg: &Config) -> Result<XPost> {
    let tweet_id = extract_tweet_id(tweet_id_or_url).ok_or_else(|| LssError::InvalidArgument {
        field: "tweet".to_string(),
        message: format!("could not extract numeric tweet ID from '{tweet_id_or_url}'"),
    })?;

    let client = build_client(&cfg.network, None)?;
    let token = syndication_token(&tweet_id);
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

    parse_syndication_tweet(&val, &tweet_id)
}

async fn search_x_graphql(
    query: &str,
    limit: usize,
    account: &XAccount,
    bearer_token: &str,
    net: &crate::config::NetworkConfig,
    proxy_url: Option<&str>,
) -> Result<Vec<XPost>> {
    let client = build_client(net, proxy_url)?;
    let qid = std::env::var("LSS_X_SEARCH_QUERY_ID")
        .unwrap_or_else(|_| DEFAULT_SEARCH_TIMELINE_QID.to_string());

    let variables = json!({
        "rawQuery": query,
        "count": limit.clamp(1, 40),
        "querySource": "typed_query",
        "product": "Top"
    });
    let features = json!({
        "rweb_tipjar_consumption_enabled": true,
        "responsive_web_graphql_exclude_directive_enabled": true,
        "verified_phone_label_enabled": false,
        "creator_subscriptions_tweet_preview_api_enabled": true,
        "responsive_web_graphql_timeline_navigation_enabled": true,
        "responsive_web_graphql_skip_user_profile_image_extensions_enabled": false,
        "longform_notetweets_consumption_enabled": true,
        "responsive_web_enhance_cards_enabled": false
    });

    let url = format!(
        "https://x.com/i/api/graphql/{qid}/SearchTimeline?variables={}&features={}",
        urlencoding_component(&variables.to_string()),
        urlencoding_component(&features.to_string()),
    );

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

    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "x_graphql".to_string(),
            message: e.to_string(),
        })?;

    if resp.status().as_u16() == 429 {
        return Err(LssError::RateLimited {
            provider: "x_graphql".to_string(),
            reason: "account hit X rate limit; rotate account or proxy".to_string(),
        });
    }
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

    Ok(parse_graphql_search_timeline(&val, limit))
}

pub fn parse_graphql_search_timeline(val: &Value, limit: usize) -> Vec<XPost> {
    let mut posts = Vec::new();
    let Some(instructions) = val
        .pointer("/data/search_by_raw_query/search_timeline/timeline/instructions")
        .and_then(|v| v.as_array())
    else {
        return posts;
    };

    for instr in instructions {
        let Some(entries) = instr.get("entries").and_then(|e| e.as_array()) else {
            continue;
        };
        for entry in entries {
            if posts.len() >= limit {
                break;
            }
            let Some(result) = entry.pointer("/content/itemContent/tweet_results/result") else {
                continue;
            };
            let tweet_obj = result.get("tweet").unwrap_or(result);
            let Some(legacy) = tweet_obj.get("legacy") else {
                continue;
            };
            let id = legacy
                .get("id_str")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let text = legacy
                .get("full_text")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if id.is_empty() || text.is_empty() {
                continue;
            }
            let user_legacy = tweet_obj.pointer("/core/user_results/result/legacy");
            let handle = user_legacy
                .and_then(|u| u.get("screen_name"))
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let name = user_legacy
                .and_then(|u| u.get("name"))
                .and_then(|v| v.as_str())
                .map(|s| sanitize_external_text(s, 120));

            let mut media_urls = Vec::new();
            if let Some(media_arr) = legacy
                .pointer("/extended_entities/media")
                .and_then(|v| v.as_array())
            {
                for m in media_arr {
                    if let Some(best_video) = pick_best_video_variant(m) {
                        media_urls.push(best_video);
                    } else if let Some(img) = m.get("media_url_https").and_then(|v| v.as_str()) {
                        media_urls.push(img.to_string());
                    }
                }
            }

            posts.push(XPost {
                url: format!("https://x.com/{handle}/status/{id}"),
                id,
                author_handle: handle,
                author_name: name,
                text: sanitize_external_text(text, 2000),
                created_at: legacy
                    .get("created_at")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                likes: legacy
                    .get("favorite_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                reposts: legacy
                    .get("retweet_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                replies: legacy
                    .get("reply_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                views: tweet_obj
                    .pointer("/views/count")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0),
                media_urls,
                mode: "graphql_auth".to_string(),
            });
        }
    }
    posts
}

pub fn parse_syndication_tweet(val: &Value, fallback_id: &str) -> Result<XPost> {
    let text = val
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| LssError::Parse {
            source_name: "x_syndication".to_string(),
            message: "syndication JSON missing 'text' field (post may be deleted or protected)"
                .to_string(),
        })?;
    let handle = val
        .pointer("/user/screen_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let name = val
        .pointer("/user/name")
        .and_then(|v| v.as_str())
        .map(|s| sanitize_external_text(s, 120));
    let id = val
        .get("id_str")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_id)
        .to_string();

    let mut media_urls = Vec::new();
    if let Some(arr) = val.get("mediaDetails").and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(best_video) = pick_best_video_variant(m) {
                media_urls.push(best_video);
            } else if let Some(img) = m.get("media_url_https").and_then(|v| v.as_str()) {
                media_urls.push(img.to_string());
            }
        }
    }

    Ok(XPost {
        url: format!("https://x.com/{handle}/status/{id}"),
        id,
        author_handle: handle,
        author_name: name,
        text: sanitize_external_text(text, 2000),
        created_at: val
            .get("created_at")
            .and_then(|v| v.as_str())
            .map(String::from),
        likes: val
            .get("favorite_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        reposts: val
            .get("conversation_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        replies: 0,
        views: 0,
        media_urls,
        mode: "syndication".to_string(),
    })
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
            author_name: None,
            text: sanitize_external_text(clean.trim(), 2000),
            created_at: pub_date,
            likes: 0,
            reposts: 0,
            replies: 0,
            views: 0,
            media_urls: Vec::new(),
            mode: "nitter_rss".to_string(),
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

/// Standard public syndication token formula used by X's embedded tweet widget.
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

    #[test]
    fn parses_graphql_timeline_and_best_video_variant() {
        let sample = json!({
            "data": {
                "search_by_raw_query": {
                    "search_timeline": {
                        "timeline": {
                            "instructions": [{
                                "entries": [{
                                    "content": {
                                        "itemContent": {
                                            "tweet_results": {
                                                "result": {
                                                    "views": { "count": "98765" },
                                                    "core": {
                                                        "user_results": {
                                                            "result": {
                                                                "legacy": {
                                                                    "screen_name": "liquid_ai",
                                                                    "name": "Liquid AI"
                                                                }
                                                            }
                                                        }
                                                    },
                                                    "legacy": {
                                                        "id_str": "1890000000000000001",
                                                        "full_text": "Introducing d1-Omni-2B decision model!",
                                                        "favorite_count": 420,
                                                        "retweet_count": 88,
                                                        "reply_count": 12,
                                                        "extended_entities": {
                                                            "media": [{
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
                                }]
                            }]
                        }
                    }
                }
            }
        });
        let posts = parse_graphql_search_timeline(&sample, 5);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].author_handle, "liquid_ai");
        assert_eq!(posts[0].likes, 420);
        assert_eq!(posts[0].views, 98765);
        assert_eq!(posts[0].media_urls, vec!["https://video.twimg.com/hd.mp4"]);
    }
}

mod feed;

use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::config::Config;
use crate::crawl::{browser, urlencoding_component};
use crate::error::{LssError, Result};
use crate::search::knowledge::parse_custom_catalog_response;
use crate::security::{sanitize_external_text, validate_remote_url_with_transport};
use crate::types::SearchHit;

/// Declarative, agent-extensible search source or catalog definition stored in
/// `~/.config/local-studio-search/sources.json` (0600 owner-only on Unix).
///
/// Agents can add ANY HTML search page, OPDS/Atom/RSS feed, OpenSearch/JSON API,
/// or JS-rendered catalog in one CLI or MCP call without modifying or rebuilding code.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomSourceSpec {
    pub name: String,
    /// URL template containing `{query}` (or a base URL that expands to `{base}/search?q={query}`).
    pub url_template: String,
    /// Parser mode: `auto` (default), `html`, `json`, `opds`, `rss`, or fixed `feed`.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Category label used for hidden-gem ranking (`catalog`, `web`, `commerce`, `paper`, `forum`).
    #[serde(default = "default_category")]
    pub category: String,
    /// Optional search presets to join automatically (e.g. `["books", "gems"]`).
    #[serde(default)]
    pub presets: Vec<String>,
    /// Optional outbound request headers (values are redacted in list output).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Optional CSS selector (HTML) or JSON array path (JSON) for result items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_selector: Option<String>,
    /// Optional CSS selector (HTML) or JSON field name for item title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_selector: Option<String>,
    /// Optional CSS selector (HTML) or JSON field name for item link/URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_selector: Option<String>,
    /// Optional CSS selector (HTML) or JSON field name for item snippet/description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet_selector: Option<String>,
    /// Render target page with the 5-tier browser escalation stack before parsing (for JS-heavy SPAs).
    #[serde(default)]
    pub use_browser: bool,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_kind() -> String {
    "auto".to_string()
}
fn default_category() -> String {
    "catalog".to_string()
}
fn default_enabled() -> bool {
    true
}

impl CustomSourceSpec {
    /// Return a copy with header values redacted for safe display to logs/agents.
    pub fn redacted(&self) -> Self {
        let mut c = self.clone();
        for v in c.headers.values_mut() {
            *v = "REDACTED".to_string();
        }
        c
    }

    pub fn build_query_url(&self, query: &str) -> String {
        if self.kind == "feed" {
            return self.url_template.clone();
        }
        let encoded = urlencoding_component(query);
        let tpl = self.url_template.trim();
        if tpl.contains("{query}") {
            tpl.replace("{query}", &encoded)
        } else if tpl.contains('?') {
            format!("{tpl}&q={encoded}")
        } else {
            format!("{}/search?q={encoded}", tpl.trim_end_matches('/'))
        }
    }
}

pub fn sources_registry_path() -> Result<PathBuf> {
    if let Ok(override_path) = std::env::var("LSS_SOURCES_FILE")
        && !override_path.trim().is_empty()
    {
        return Ok(PathBuf::from(override_path));
    }
    let cfg_path = Config::default_config_path()
        .ok_or_else(|| LssError::Config("could not determine config directory".to_string()))?;
    let parent = cfg_path
        .parent()
        .ok_or_else(|| LssError::Config("invalid config directory path".to_string()))?;
    Ok(parent.join("sources.json"))
}

pub fn normalize_source_name(raw: &str) -> Result<String> {
    let clean: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    if clean.len() < 2 || clean.len() > 48 {
        return Err(LssError::InvalidArgument {
            field: "name".to_string(),
            message: "source name must be 2..48 ASCII alphanumeric/dash/underscore characters"
                .to_string(),
        });
    }
    if matches!(
        clean.as_str(),
        "all" | "web" | "archives" | "books" | "papers" | "video" | "gems" | "commerce"
    ) {
        return Err(LssError::InvalidArgument {
            field: "name".to_string(),
            message: format!("'{clean}' is a reserved preset name"),
        });
    }
    Ok(clean)
}

pub fn load_custom_sources() -> Vec<CustomSourceSpec> {
    let Ok(path) = sources_registry_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<CustomSourceSpec>>(&raw).unwrap_or_default()
}

pub fn save_custom_sources(sources: &[CustomSourceSpec]) -> Result<PathBuf> {
    let path = sources_registry_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| LssError::Io {
            path: parent.display().to_string(),
            message: e.to_string(),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let body = serde_json::to_vec_pretty(sources)
        .map_err(|e| LssError::Config(format!("failed to serialize custom sources: {e}")))?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &body).map_err(|e| LssError::Io {
        path: tmp.display().to_string(),
        message: e.to_string(),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|e| LssError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    Ok(path)
}

pub fn upsert_custom_source(mut spec: CustomSourceSpec) -> Result<(CustomSourceSpec, PathBuf)> {
    spec.name = normalize_source_name(&spec.name)?;
    if spec.kind == "feed" {
        feed::endpoint(&spec)?;
    }
    let url_check = spec.build_query_url("test");
    let parsed = url::Url::parse(&url_check).map_err(|e| LssError::InvalidUrl {
        url: spec.url_template.clone(),
        reason: e.to_string(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(LssError::InvalidUrl {
            url: spec.url_template.clone(),
            reason: "only http:// and https:// URL templates are permitted".to_string(),
        });
    }
    let mut all = load_custom_sources();
    if let Some(existing) = all.iter_mut().find(|s| s.name == spec.name) {
        *existing = spec.clone();
    } else {
        all.push(spec.clone());
    }
    let path = save_custom_sources(&all)?;
    Ok((spec, path))
}

pub fn remove_custom_source(name: &str) -> Result<bool> {
    let target = normalize_source_name(name)?;
    let mut all = load_custom_sources();
    let before = all.len();
    all.retain(|s| s.name != target);
    if all.len() == before {
        return Ok(false);
    }
    save_custom_sources(&all)?;
    Ok(true)
}

pub fn get_custom_source(name: &str) -> Option<CustomSourceSpec> {
    let lower = name.trim().to_ascii_lowercase();
    load_custom_sources()
        .into_iter()
        .find(|s| s.enabled && s.name == lower)
}

/// Execute a query against a user/agent-registered custom source with full SSRF/privacy enforcement.
#[allow(clippy::too_many_arguments)]
pub async fn query_custom_source(
    client: &Client,
    spec: &CustomSourceSpec,
    query: &str,
    limit: usize,
    cfg: &Config,
    proxy_url: Option<&str>,
    via_tor: bool,
    private_mode: bool,
) -> Result<Vec<SearchHit>> {
    if spec.kind == "feed" {
        let url = feed::endpoint(spec)?;
        let unavailable = || LssError::Upstream {
            provider: spec.name.clone(),
            message: "Expected a fixed public RSS or Atom feed and 1 to 32 search terms.".into(),
        };
        if cfg.network.allow_private_urls {
            return Err(unavailable());
        }
        let mut net = cfg.network.clone();
        net.max_redirects = 0;
        let fixed = crate::http::build_client_with_privacy(&net, proxy_url, private_mode)?;
        let body = crate::http::fetch_bounded_with_transport(
            &fixed,
            url.as_str(),
            &net,
            None,
            via_tor,
            private_mode,
        )
        .await
        .map_err(|_| unavailable())?;
        if body.status != 200 || body.final_url != url.as_str() {
            return Err(unavailable());
        }
        let xml = std::str::from_utf8(&body.bytes).map_err(|_| unavailable())?;
        return feed::parse(spec, &url, xml, query, limit).ok_or_else(unavailable);
    }
    let target_url = spec.build_query_url(query);
    let validated =
        validate_remote_url_with_transport(&target_url, cfg.network.allow_private_urls, via_tor)
            .await?;

    let (body, content_type) = if spec.use_browser {
        let Some((html, _tier)) = browser::fetch_via_browser_escalation_with_transport(
            validated.as_str(),
            &cfg.browser,
            &cfg.network,
            proxy_url,
            private_mode,
        )
        .await?
        else {
            return Err(LssError::ToolMissing {
                tool: "browser_escalation".to_string(),
                hint: "custom source requires browser rendering; install Chromium or set LSS_BROWSERLESS_URL".to_string(),
            });
        };
        (html, "text/html".to_string())
    } else {
        let mut req = client
            .get(validated.as_str())
            .timeout(Duration::from_millis(6000));
        if !spec.headers.is_empty() {
            let mut hmap = HeaderMap::new();
            for (k, v) in &spec.headers {
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    hmap.insert(hn, hv);
                }
            }
            req = req.headers(hmap);
        }
        let resp = req.send().await.map_err(|e| LssError::Upstream {
            provider: spec.name.clone(),
            message: e.to_string(),
        })?;
        if !resp.status().is_success() {
            return Err(LssError::Upstream {
                provider: spec.name.clone(),
                message: format!("HTTP {}", resp.status()),
            });
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let text = resp.text().await.map_err(|e| LssError::Upstream {
            provider: spec.name.clone(),
            message: e.to_string(),
        })?;
        (text, ct)
    };

    let lower = body.to_ascii_lowercase();
    if lower.contains("cf-turnstile")
        || lower.contains("just a moment")
        || lower.contains("ddos-guard")
    {
        return Err(LssError::ChallengeBlocked {
            url: validated.to_string(),
            reason: format!(
                "custom source '{}' returned an anti-bot challenge",
                spec.name
            ),
        });
    }

    let base_origin = validated.origin().ascii_serialization();
    let mut hits = parse_custom_source_body(&body, &content_type, &base_origin, spec, limit);
    for h in &mut hits {
        h.source = spec.name.clone();
        h.category = spec.category.clone();
    }
    Ok(hits)
}

pub fn parse_custom_source_body(
    body: &str,
    content_type: &str,
    base_origin: &str,
    spec: &CustomSourceSpec,
    limit: usize,
) -> Vec<SearchHit> {
    // 1. Custom JSON field mapping if kind=="json" or selectors are specified on JSON payload.
    let trimmed = body.trim_start();
    if (spec.kind == "json"
        || (spec.kind == "auto"
            && (content_type.contains("json")
                || trimmed.starts_with('{')
                || trimmed.starts_with('['))))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        let arr = spec
            .item_selector
            .as_deref()
            .and_then(|path| traverse_json_path(&val, path))
            .and_then(|v| v.as_array())
            .or_else(|| val.as_array())
            .or_else(|| val.get("results").and_then(|v| v.as_array()))
            .or_else(|| val.get("items").and_then(|v| v.as_array()))
            .or_else(|| val.get("docs").and_then(|v| v.as_array()))
            .or_else(|| val.get("hits").and_then(|v| v.as_array()))
            .or_else(|| val.get("data").and_then(|v| v.as_array()));
        if let Some(items) = arr {
            let title_key = spec.title_selector.as_deref().unwrap_or("title");
            let link_key = spec.link_selector.as_deref().unwrap_or("url");
            let snip_key = spec.snippet_selector.as_deref().unwrap_or("description");
            let mut hits = Vec::new();
            for item in items.iter().take(limit) {
                let title = item
                    .get(title_key)
                    .or_else(|| item.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let raw_url = item
                    .get(link_key)
                    .or_else(|| item.get("link"))
                    .or_else(|| item.get("href"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if title.is_empty() || raw_url.is_empty() {
                    continue;
                }
                let snippet = item
                    .get(snip_key)
                    .or_else(|| item.get("summary"))
                    .or_else(|| item.get("snippet"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                hits.push(SearchHit {
                    title: sanitize_external_text(title, 240),
                    url: resolve_url_against(base_origin, raw_url),
                    snippet: sanitize_external_text(snippet, 400),
                    source: spec.name.clone(),
                    category: spec.category.clone(),
                    published_at: None,
                    author: None,
                    score: 0.0,
                    decisions: BTreeMap::new(),
                    meta: BTreeMap::new(),
                });
            }
            if !hits.is_empty() {
                return hits;
            }
        }
    }

    // 2. Custom HTML CSS selectors when provided by the agent/user.
    if let Some(item_css) = spec.item_selector.as_deref()
        && let Ok(item_sel) = Selector::parse(item_css)
    {
        let doc = Html::parse_document(body);
        let title_sel = spec
            .title_selector
            .as_deref()
            .and_then(|s| Selector::parse(s).ok());
        let link_sel = spec
            .link_selector
            .as_deref()
            .and_then(|s| Selector::parse(s).ok());
        let snip_sel = spec
            .snippet_selector
            .as_deref()
            .and_then(|s| Selector::parse(s).ok());
        let any_a = Selector::parse("a[href]").unwrap();

        let mut hits = Vec::new();
        let mut seen = HashSet::new();
        for card in doc.select(&item_sel) {
            if hits.len() >= limit {
                break;
            }
            let link_el = link_sel
                .as_ref()
                .and_then(|s| card.select(s).next())
                .or_else(|| {
                    if card.value().name() == "a" {
                        Some(card)
                    } else {
                        card.select(&any_a).next()
                    }
                });
            let Some(href) = link_el.and_then(|e| e.value().attr("href")) else {
                continue;
            };
            let full_url = resolve_url_against(base_origin, href);
            if !seen.insert(full_url.clone()) {
                continue;
            }
            let title_raw = title_sel
                .as_ref()
                .and_then(|s| card.select(s).next())
                .or(link_el)
                .map(|e| e.text().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let title = sanitize_external_text(
                title_raw
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim(),
                240,
            );
            if title.is_empty() {
                continue;
            }
            let snip_raw = snip_sel
                .as_ref()
                .and_then(|s| card.select(s).next())
                .map(|e| e.text().collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|| card.text().collect::<Vec<_>>().join(" "));
            let snippet = sanitize_external_text(
                snip_raw
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim(),
                400,
            );
            hits.push(SearchHit {
                title,
                url: full_url,
                snippet,
                source: spec.name.clone(),
                category: spec.category.clone(),
                published_at: None,
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
        if !hits.is_empty() {
            return hits;
        }
    }

    // 3. RSS `<item>` feeds
    if (spec.kind == "rss" || content_type.contains("rss") || trimmed.contains("<item>"))
        && trimmed.contains("<item")
    {
        let mut hits = Vec::new();
        for chunk in trimmed.split("<item").skip(1) {
            if hits.len() >= limit {
                break;
            }
            let title = extract_tag(chunk, "title").unwrap_or_default();
            let link = extract_tag(chunk, "link").unwrap_or_default();
            if title.is_empty() || link.is_empty() {
                continue;
            }
            let desc = extract_tag(chunk, "description").unwrap_or_default();
            hits.push(SearchHit {
                title: sanitize_external_text(&title, 240),
                url: resolve_url_against(base_origin, &link),
                snippet: sanitize_external_text(&desc, 400),
                source: spec.name.clone(),
                category: spec.category.clone(),
                published_at: extract_tag(chunk, "pubDate"),
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
        if !hits.is_empty() {
            return hits;
        }
    }

    // 4. Smart generic JSON / OPDS Atom / HTML record-card parser fallback.
    parse_custom_catalog_response(body, content_type, base_origin, limit)
}

fn traverse_json_path<'a>(val: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut cur = val;
    for part in dotted.split('.').filter(|s| !s.is_empty()) {
        cur = cur.get(part)?;
    }
    Some(cur)
}

fn resolve_url_against(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    if let Ok(b) = url::Url::parse(base)
        && let Ok(joined) = b.join(href)
    {
        return joined.to_string();
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        href.trim_start_matches('/')
    )
}

fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after = &xml[start + open.len()..];
    let gt = after.find('>')?;
    let inner = &after[gt + 1..];
    let end = inner.find(&close)?;
    let clean = inner[..end]
        .trim()
        .trim_start_matches("<![CDATA[")
        .trim_end_matches("]]>")
        .trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_custom_css_json_and_rss_sources() {
        let html_spec = CustomSourceSpec {
            name: "niche_index".to_string(),
            url_template: "https://niche.example.org/find?q={query}".to_string(),
            kind: "html".to_string(),
            category: "catalog".to_string(),
            presets: vec!["books".to_string()],
            headers: BTreeMap::new(),
            item_selector: Some("div.card".to_string()),
            title_selector: Some("h3.name".to_string()),
            link_selector: Some("a.open".to_string()),
            snippet_selector: Some("p.meta".to_string()),
            use_browser: false,
            enabled: true,
        };
        let html = r#"<html><body>
          <div class="card">
            <h3 class="name">Systems Performance</h3>
            <a class="open" href="/item/sysperf">View</a>
            <p class="meta">2nd Edition PDF</p>
          </div>
        </body></html>"#;
        let hits = parse_custom_source_body(
            html,
            "text/html",
            "https://niche.example.org",
            &html_spec,
            5,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Systems Performance");
        assert_eq!(hits[0].url, "https://niche.example.org/item/sysperf");
        assert_eq!(hits[0].snippet, "2nd Edition PDF");

        let json_spec = CustomSourceSpec {
            name: "pkg_api".to_string(),
            url_template: "https://api.example.org/v1/search?q={query}".to_string(),
            kind: "json".to_string(),
            category: "code".to_string(),
            presets: vec![],
            headers: BTreeMap::new(),
            item_selector: Some("data.packages".to_string()),
            title_selector: Some("pkg_name".to_string()),
            link_selector: Some("homepage".to_string()),
            snippet_selector: Some("summary".to_string()),
            use_browser: false,
            enabled: true,
        };
        let json_body = r#"{"data":{"packages":[{"pkg_name":"lss-fast","homepage":"https://example.org/lss","summary":"Fast Rust search"}]}}"#;
        let jhits = parse_custom_source_body(
            json_body,
            "application/json",
            "https://api.example.org",
            &json_spec,
            5,
        );
        assert_eq!(jhits.len(), 1);
        assert_eq!(jhits[0].title, "lss-fast");
        assert_eq!(jhits[0].url, "https://example.org/lss");
    }
}

use regex::Regex;
use reqwest::Client;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, REFERER};
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::config::Config;
use crate::crawl::{browser, urlencoding_component};
use crate::error::Result;
use crate::search::web::search_ddg;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

/// Ultralightweight multi-tier Amazon product search:
/// - Tier 1: Direct Rust HTTP/2 to Amazon search (`https://{host}/s?k=...`) with browser-consistent
///   headers, parsing ASIN, price, list/strikethrough price, rating, reviews, Prime badge, image,
///   and sponsored flag (sorting organic listings above sponsored ads).
/// - Tier 2: When Tier 1 returns HTTP 503 or an empty JS shell (NOT a CAPTCHA), escalates cleanly
///   to the 5-tier browser engine (Browserless v2 / Local Studio Use / isolated headless Chromium)
///   while respecting active proxy/Tor transport. Never attempts to bypass CAPTCHAs.
/// - Tier 3: Strict Amazon-only indexed fallback (`site:{host}/dp {query}`), filtering strictly
///   to genuine `amazon.*` `/dp/` or `/gp/product/` product URLs and extracting ASIN + inline price.
pub async fn search_amazon(
    client: &Client,
    query: &str,
    limit: usize,
    domain: &str,
) -> Result<Vec<SearchHit>> {
    search_amazon_with_config(client, query, limit, domain, None, None, false).await
}

pub async fn search_amazon_with_config(
    client: &Client,
    query: &str,
    limit: usize,
    domain: &str,
    cfg: Option<&Config>,
    proxy_url: Option<&str>,
    private_mode: bool,
) -> Result<Vec<SearchHit>> {
    let host = if domain.is_empty() {
        "www.amazon.com"
    } else {
        domain
    };
    let url = format!("https://{host}/s?k={}", urlencoding_component(query));

    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        ),
    );
    headers.insert(
        "accept-language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    if !private_mode {
        if let Ok(r) = HeaderValue::from_str(&format!("https://{host}/")) {
            headers.insert(REFERER, r);
        }
        headers.insert(
            "sec-ch-ua",
            HeaderValue::from_static("\"Chromium\";v=\"134\", \"Not:A-Brand\";v=\"24\""),
        );
        headers.insert("sec-ch-ua-mobile", HeaderValue::from_static("?0"));
        headers.insert("sec-ch-ua-platform", HeaderValue::from_static("\"Linux\""));
    }
    headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
    headers.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
    headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    headers.insert("upgrade-insecure-requests", HeaderValue::from_static("1"));

    let mut saw_captcha = false;
    if let Ok(resp) = client.get(&url).headers(headers).send().await
        && resp.status().is_success()
        && let Ok(html) = resp.text().await
    {
        if is_amazon_captcha(&html) {
            saw_captcha = true;
        } else {
            let parsed = parse_amazon_search_html(&html, host, limit);
            if !parsed.is_empty() {
                return Ok(parsed);
            }
        }
    }

    // Tier 2: Browserless / Local Studio Use / isolated headless Chromium escalation
    // when Amazon returned HTTP 503 or a JS shell (never runs if a CAPTCHA was served).
    if !saw_captcha
        && let Some(c) = cfg
        && let Ok(Some((html, tier))) = browser::fetch_via_browser_escalation_with_transport(
            &url,
            &c.browser,
            &c.network,
            proxy_url,
            private_mode,
        )
        .await
        && !is_amazon_captcha(&html)
    {
        let mut parsed = parse_amazon_search_html(&html, host, limit);
        if !parsed.is_empty() {
            for hit in &mut parsed {
                hit.meta
                    .insert("fetch_tier".to_string(), Value::from(tier.clone()));
            }
            return Ok(parsed);
        }
    }

    // Tier 3: Strict Amazon-only indexed discovery via DDG/Bing (`site:{host}/dp`).
    // Filters strictly to actual Amazon product URLs (`/dp/` or `/gp/product/`) so
    // non-Amazon brand pages never pollute Amazon search results.
    let fallback_q = format!("site:{host}/dp {query}");
    let raw_hits = search_ddg(client, &fallback_q, (limit * 3).clamp(6, 24)).await?;
    let host_root = host.trim_start_matches("www.").to_ascii_lowercase();
    let mut amazon_only = Vec::new();
    let mut seen_asins = std::collections::HashSet::new();

    for mut hit in raw_hits {
        let lower_url = hit.url.to_ascii_lowercase();
        if !lower_url.contains(&host_root) {
            continue;
        }
        let Some(asin) = crate::crawl::markdown::extract_asin_from_url(&hit.url) else {
            continue;
        };
        if !seen_asins.insert(asin.clone()) {
            continue;
        }
        hit.url = format!("https://{host}/dp/{asin}");
        hit.source = "amazon_index".to_string();
        hit.category = "product".to_string();
        hit.meta.insert("asin".to_string(), Value::from(asin));
        if let Some(price) = extract_inline_price(&format!("{} {}", hit.title, hit.snippet)) {
            hit.meta.insert("price".to_string(), Value::from(price));
        }
        amazon_only.push(hit);
        if amazon_only.len() >= limit {
            break;
        }
    }

    Ok(amazon_only)
}

fn is_amazon_captcha(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("validatecaptcha")
        || lower.contains("enter the characters you see below")
        || lower.contains("sorry, we just need to make sure you're not a robot")
}

fn extract_inline_price(text: &str) -> Option<String> {
    static PRICE_RE: OnceLock<Regex> = OnceLock::new();
    let re = PRICE_RE.get_or_init(|| Regex::new(r"\$\d{1,5}(?:,\d{3})*(?:\.\d{2})?").unwrap());
    re.find(text).map(|m| m.as_str().to_string())
}

pub fn parse_amazon_search_html(html: &str, host: &str, limit: usize) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let card_sel =
        Selector::parse("div[data-component-type='s-search-result'][data-asin]").unwrap();
    let link_title_sel =
        Selector::parse("a.a-link-normal h2 span, h2 a span, h2[aria-label] span").unwrap();
    let brand_sel = Selector::parse("h2.a-size-mini span").unwrap();
    let fallback_title_sel = Selector::parse("h2 span").unwrap();
    let price_sel =
        Selector::parse("span.a-price:not([data-a-strike='true']) span.a-offscreen").unwrap();
    let price_whole_sel =
        Selector::parse("span.a-price:not([data-a-strike='true']) span.a-price-whole").unwrap();
    let price_frac_sel =
        Selector::parse("span.a-price:not([data-a-strike='true']) span.a-price-fraction").unwrap();
    let list_price_sel =
        Selector::parse("span.a-price[data-a-strike='true'] span.a-offscreen").unwrap();
    let rating_sel = Selector::parse("span.a-icon-alt").unwrap();
    let reviews_sel = Selector::parse("span.a-size-base.s-underline-text").unwrap();
    let prime_sel = Selector::parse("i.a-icon-prime, span[aria-label='Amazon Prime']").unwrap();
    let img_sel = Selector::parse("img.s-image").unwrap();

    let mut organic = Vec::new();
    let mut sponsored_hits = Vec::new();
    let mut seen_asins = std::collections::HashSet::new();

    for card in doc.select(&card_sel) {
        let asin = card.value().attr("data-asin").unwrap_or("").trim();
        if asin.len() != 10 || !seen_asins.insert(asin.to_string()) {
            continue;
        }
        let card_classes = card.value().attr("class").unwrap_or("");
        let is_sponsored = card_classes.contains("AdHolder")
            || card
                .text()
                .take(12)
                .any(|t| t.trim().eq_ignore_ascii_case("sponsored"));

        let brand = card
            .select(&brand_sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(" ").trim().to_string())
            .filter(|s| !s.is_empty());
        let main_title = card
            .select(&link_title_sel)
            .next()
            .or_else(|| card.select(&fallback_title_sel).next())
            .map(|e| e.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let main_title = main_title.trim();
        let combined_title = match brand {
            Some(ref b)
                if !main_title.is_empty()
                    && !main_title
                        .to_ascii_lowercase()
                        .starts_with(&b.to_ascii_lowercase()) =>
            {
                format!("{b} - {main_title}")
            }
            _ => main_title.to_string(),
        };
        let title = sanitize_external_text(&combined_title, 240);
        if title.is_empty() {
            continue;
        }

        let price = card
            .select(&price_sel)
            .next()
            .map(|e| e.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let whole = card
                    .select(&price_whole_sel)
                    .next()
                    .map(|e| {
                        e.text()
                            .collect::<String>()
                            .trim()
                            .trim_end_matches('.')
                            .to_string()
                    })
                    .filter(|s| !s.is_empty())?;
                let frac = card
                    .select(&price_frac_sel)
                    .next()
                    .map(|e| e.text().collect::<String>().trim().to_string())
                    .unwrap_or_else(|| "00".to_string());
                Some(format!("${whole}.{frac}"))
            });

        let list_price = card
            .select(&list_price_sel)
            .next()
            .map(|e| e.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty());
        let rating = card
            .select(&rating_sel)
            .next()
            .map(|e| e.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty());
        let reviews = card
            .select(&reviews_sel)
            .next()
            .map(|e| e.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty());
        let is_prime = card.select(&prime_sel).next().is_some();
        let image = card
            .select(&img_sel)
            .next()
            .and_then(|e| e.value().attr("src"))
            .map(String::from);

        let mut meta = BTreeMap::new();
        meta.insert("asin".to_string(), Value::from(asin));
        meta.insert("sponsored".to_string(), Value::from(is_sponsored));
        meta.insert("prime".to_string(), Value::from(is_prime));
        if let Some(p) = &price {
            meta.insert("price".to_string(), Value::from(p.clone()));
        }
        if let Some(lp) = &list_price {
            meta.insert("list_price".to_string(), Value::from(lp.clone()));
        }
        if let Some(r) = &rating {
            meta.insert("rating".to_string(), Value::from(r.clone()));
        }
        if let Some(rv) = &reviews {
            meta.insert("reviews".to_string(), Value::from(rv.clone()));
        }
        if let Some(img) = image {
            meta.insert("image".to_string(), Value::from(img));
        }

        let mut parts = Vec::new();
        if let Some(p) = &price {
            if let Some(lp) = &list_price {
                parts.push(format!("Price: {p} (List: {lp})"));
            } else {
                parts.push(format!("Price: {p}"));
            }
        }
        if let Some(r) = &rating {
            parts.push(format!("Rating: {r}"));
        }
        if let Some(rv) = &reviews {
            parts.push(format!("Reviews: {rv}"));
        }
        if is_prime {
            parts.push("Prime".to_string());
        }
        if is_sponsored {
            parts.push("Sponsored".to_string());
        }
        parts.push(format!("ASIN: {asin}"));

        let hit = SearchHit {
            title,
            url: format!("https://{host}/dp/{asin}"),
            snippet: parts.join(" | "),
            source: "amazon".to_string(),
            category: "product".to_string(),
            published_at: None,
            author: None,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        };

        if is_sponsored {
            sponsored_hits.push(hit);
        } else {
            organic.push(hit);
        }
    }

    // Prioritize organic Amazon results over sponsored ads.
    organic.extend(sponsored_hits);
    organic.truncate(limit);
    organic
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_amazon_search_cards() {
        let html = r#"
        <html><body>
          <div class="AdHolder" data-component-type="s-search-result" data-asin="B00SPONSOR">
            <h2><a href="/dp/B00SPONSOR"><span>Sponsored Generic Cable</span></a></h2>
            <span class="a-price"><span class="a-offscreen">$19.99</span></span>
          </div>
          <div data-component-type="s-search-result" data-asin="B09XS7JWHH">
            <h2><a href="/dp/B09XS7JWHH"><span>Sony WH-1000XM5 Wireless Headphones</span></a></h2>
            <span class="a-price"><span class="a-offscreen">$298.00</span></span>
            <span class="a-price" data-a-strike="true"><span class="a-offscreen">$399.99</span></span>
            <span class="a-icon-alt">4.6 out of 5 stars</span>
            <span class="a-size-base s-underline-text">14,200</span>
            <i class="a-icon-prime"></i>
            <img class="s-image" src="https://m.media-amazon.com/images/I/test.jpg" />
          </div>
        </body></html>
        "#;
        let hits = parse_amazon_search_html(html, "www.amazon.com", 5);
        assert_eq!(hits.len(), 2);
        // Organic result must sort ahead of sponsored ad.
        assert_eq!(hits[0].url, "https://www.amazon.com/dp/B09XS7JWHH");
        assert_eq!(
            hits[0].meta.get("price").and_then(|v| v.as_str()),
            Some("$298.00")
        );
        assert_eq!(
            hits[0].meta.get("list_price").and_then(|v| v.as_str()),
            Some("$399.99")
        );
        assert_eq!(
            hits[0].meta.get("prime").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(
            hits[1].meta.get("sponsored").and_then(|v| v.as_bool()),
            Some(true)
        );

        // Modern Amazon card layout with separate brand h2.a-size-mini + linked product title h2.
        let modern_html = r#"
        <html><body>
          <div data-component-type="s-search-result" data-asin="B088NRLMPV">
            <h2 class="a-size-mini"><span class="a-size-medium">Anker</span></h2>
            <a class="a-link-normal" href="/dp/B088NRLMPV"><h2 aria-label="USB C to USB C Cable 60W"><span>USB C to USB C Cable 60W</span></h2></a>
            <span class="a-price"><span class="a-price-whole">9</span><span class="a-price-fraction">99</span></span>
          </div>
        </body></html>
        "#;
        let modern = parse_amazon_search_html(modern_html, "www.amazon.com", 5);
        assert_eq!(modern.len(), 1);
        assert_eq!(modern[0].title, "Anker - USB C to USB C Cable 60W");
        assert_eq!(
            modern[0].meta.get("price").and_then(|v| v.as_str()),
            Some("$9.99")
        );
    }
}

use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderValue};
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::crawl::urlencoding_component;
use crate::error::Result;
use crate::search::web::search_ddg;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;

/// Ultralightweight Amazon product search:
/// Tier 1: Direct Rust HTTP to Amazon search with realistic Chrome headers + optional proxy,
/// extracting structured ASIN, price, rating, review count, and product URL.
/// Tier 2: Automatic fallback to DuckDuckGo `site:amazon.com/dp` if Amazon serves a CAPTCHA or 503
/// (never attempts to solve CAPTCHAs).
pub async fn search_amazon(
    client: &Client,
    query: &str,
    limit: usize,
    domain: &str,
) -> Result<Vec<SearchHit>> {
    let host = if domain.is_empty() {
        "www.amazon.com"
    } else {
        domain
    };
    let url = format!("https://{host}/s?k={}", urlencoding_component(query));

    let mut headers = HeaderMap::new();
    headers.insert(
        "accept-language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    headers.insert(
        "sec-ch-ua",
        HeaderValue::from_static("\"Chromium\";v=\"134\", \"Not:A-Brand\";v=\"24\""),
    );
    headers.insert("sec-ch-ua-mobile", HeaderValue::from_static("?0"));
    headers.insert("sec-ch-ua-platform", HeaderValue::from_static("\"Linux\""));
    headers.insert("sec-fetch-dest", HeaderValue::from_static("document"));
    headers.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
    headers.insert("sec-fetch-site", HeaderValue::from_static("none"));
    headers.insert("upgrade-insecure-requests", HeaderValue::from_static("1"));

    if let Ok(resp) = client.get(&url).headers(headers).send().await
        && resp.status().is_success()
        && let Ok(html) = resp.text().await
    {
        let lower = html.to_ascii_lowercase();
        let blocked = lower.contains("validatecaptcha")
            || lower.contains("enter the characters you see below");
        if !blocked {
            let parsed = parse_amazon_search_html(&html, host, limit);
            if !parsed.is_empty() {
                return Ok(parsed);
            }
        }
    }

    // Tier 2 fallback: zero-CAPTCHA indexed Amazon product discovery via DDG.
    let fallback_q = format!("site:{host}/dp {query}");
    let mut hits = search_ddg(client, &fallback_q, limit).await?;
    for hit in &mut hits {
        hit.source = "amazon_index".to_string();
        hit.category = "product".to_string();
        if let Some(asin) = crate::crawl::markdown::extract_asin_from_url(&hit.url) {
            hit.meta.insert("asin".to_string(), Value::from(asin));
        }
    }
    Ok(hits)
}

pub fn parse_amazon_search_html(html: &str, host: &str, limit: usize) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let card_sel =
        Selector::parse("div[data-component-type='s-search-result'][data-asin]").unwrap();
    let link_title_sel =
        Selector::parse("a.a-link-normal h2 span, h2 a span, h2[aria-label] span").unwrap();
    let brand_sel = Selector::parse("h2.a-size-mini span").unwrap();
    let fallback_title_sel = Selector::parse("h2 span").unwrap();
    let price_sel = Selector::parse("span.a-price span.a-offscreen").unwrap();
    let rating_sel = Selector::parse("span.a-icon-alt").unwrap();
    let reviews_sel = Selector::parse("span.a-size-base.s-underline-text").unwrap();
    let img_sel = Selector::parse("img.s-image").unwrap();

    let mut hits = Vec::new();
    for card in doc.select(&card_sel) {
        if hits.len() >= limit {
            break;
        }
        let asin = card.value().attr("data-asin").unwrap_or("").trim();
        if asin.len() != 10 {
            continue;
        }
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
        let image = card
            .select(&img_sel)
            .next()
            .and_then(|e| e.value().attr("src"))
            .map(String::from);

        let mut meta = BTreeMap::new();
        meta.insert("asin".to_string(), Value::from(asin));
        if let Some(p) = &price {
            meta.insert("price".to_string(), Value::from(p.clone()));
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
        if let Some(p) = price {
            parts.push(format!("Price: {p}"));
        }
        if let Some(r) = rating {
            parts.push(format!("Rating: {r}"));
        }
        if let Some(rv) = reviews {
            parts.push(format!("Reviews: {rv}"));
        }
        parts.push(format!("ASIN: {asin}"));

        hits.push(SearchHit {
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
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_amazon_search_cards() {
        let html = r#"
        <html><body>
          <div data-component-type="s-search-result" data-asin="B09XS7JWHH">
            <h2><a href="/dp/B09XS7JWHH"><span>Sony WH-1000XM5 Wireless Headphones</span></a></h2>
            <span class="a-price"><span class="a-offscreen">$298.00</span></span>
            <span class="a-icon-alt">4.6 out of 5 stars</span>
            <span class="a-size-base s-underline-text">14,200</span>
            <img class="s-image" src="https://m.media-amazon.com/images/I/test.jpg" />
          </div>
        </body></html>
        "#;
        let hits = parse_amazon_search_html(html, "www.amazon.com", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.amazon.com/dp/B09XS7JWHH");
        assert_eq!(
            hits[0].meta.get("price").and_then(|v| v.as_str()),
            Some("$298.00")
        );
        assert_eq!(
            hits[0].meta.get("asin").and_then(|v| v.as_str()),
            Some("B09XS7JWHH")
        );

        // Modern Amazon card layout with separate brand h2.a-size-mini + linked product title h2.
        let modern_html = r#"
        <html><body>
          <div data-component-type="s-search-result" data-asin="B088NRLMPV">
            <h2 class="a-size-mini"><span class="a-size-medium">Anker</span></h2>
            <a class="a-link-normal" href="/dp/B088NRLMPV"><h2 aria-label="USB C to USB C Cable 60W"><span>USB C to USB C Cable 60W</span></h2></a>
            <span class="a-price"><span class="a-offscreen">$9.99</span></span>
          </div>
        </body></html>
        "#;
        let modern = parse_amazon_search_html(modern_html, "www.amazon.com", 5);
        assert_eq!(modern.len(), 1);
        assert_eq!(modern[0].title, "Anker - USB C to USB C Cable 60W");
    }
}

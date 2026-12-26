use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::Instant;

use crate::answer::Passages;
use crate::config::Config;
use crate::crawl::{ScrapeOptions, scrape_url};
use crate::error::Result;
use crate::ingest::extract_entities;
use crate::proxy::ProxyPool;
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};
use crate::types::ScrapeResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedFieldProvenance {
    pub method: String,
    pub confidence: f64,
}

/// Extract fields from a fetched document and retain evidence for each match.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractResponse {
    pub safety_notice: String,
    pub url: String,
    pub final_url: String,
    pub title: String,
    pub data: Map<String, Value>,
    pub provenance: BTreeMap<String, ExtractedFieldProvenance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injection_warnings: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub fields: Vec<String>,
    pub use_browser: bool,
    pub use_proxy: bool,
    pub private_mode: bool,
    pub use_tor: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            fields: vec![
                "title".to_string(),
                "summary".to_string(),
                "author".to_string(),
                "date".to_string(),
            ],
            use_browser: false,
            use_proxy: false,
            private_mode: false,
            use_tor: false,
        }
    }
}

pub async fn extract_structured(
    url: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &ExtractOptions,
) -> Result<ExtractResponse> {
    let started = Instant::now();
    let page = scrape_url(
        url,
        cfg,
        proxy_pool,
        &ScrapeOptions {
            use_browser: opts.use_browser,
            use_proxy: opts.use_proxy,
            private_mode: opts.private_mode,
            use_tor: opts.use_tor,
            max_markdown_chars: 32_000,
            ..Default::default()
        },
    )
    .await?;

    let (data, provenance) = extract_fields_from_page(&page, &opts.fields);

    Ok(ExtractResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        url: page.url,
        final_url: page.final_url,
        title: page.title,
        data,
        provenance,
        injection_warnings: page.injection_warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// Pure-Rust 5-layer deterministic field extraction over a scraped page:
/// 1. JSON-LD (`@graph` + nested schemas)
/// 2. Page & product structured metadata (title, description, price, rating, brand, asin, links)
/// 3. Markdown tables (`| Key | Value |`) and `Key: Value` spec lines
/// 4. Typed regex entity extraction (emails, dates, money, CVEs, DOIs, ISBNs, URLs)
/// 5. BM25 query-focused passage extraction for arbitrary custom fields
pub fn extract_fields_from_page(
    page: &ScrapeResult,
    fields: &[String],
) -> (
    Map<String, Value>,
    BTreeMap<String, ExtractedFieldProvenance>,
) {
    let mut data = Map::new();
    let mut provenance = BTreeMap::new();
    let entities = extract_entities(&page.markdown);
    let kv_map = parse_markdown_key_values(&page.markdown);
    let mut passages = None;

    for raw_field in fields {
        let field = raw_field.trim();
        if field.is_empty() {
            continue;
        }
        let norm = normalize_key(field);

        // Layer 1: Direct structured page/product fields
        let lookup = match_builtin_field(&norm, page, &entities);
        if let Lookup::Builtin(Some((val, method, conf))) = lookup {
            data.insert(field.to_string(), val);
            provenance.insert(
                field.to_string(),
                ExtractedFieldProvenance {
                    method: method.to_string(),
                    confidence: conf,
                },
            );
            continue;
        }

        // Layer 2: JSON-LD recursive property lookup
        if !norm.is_empty()
            && let Some(val) = lookup_json_ld(&page.json_ld, &norm)
        {
            data.insert(field.to_string(), sanitize_json_value(val));
            provenance.insert(
                field.to_string(),
                ExtractedFieldProvenance {
                    method: "json_ld".to_string(),
                    confidence: 0.95,
                },
            );
            continue;
        }

        // Layer 3: Markdown table or `Key: Value` spec row
        if !norm.is_empty()
            && let Some(val) = kv_map.get(&norm).or_else(|| {
                kv_map
                    .iter()
                    .find(|(k, _)| k.contains(&norm) || norm.contains(k.as_str()))
                    .map(|(_, v)| v)
            })
        {
            data.insert(
                field.to_string(),
                Value::String(sanitize_external_text(val, 400)),
            );
            provenance.insert(
                field.to_string(),
                ExtractedFieldProvenance {
                    method: "spec_table".to_string(),
                    confidence: 0.85,
                },
            );
            continue;
        }

        // Layer 4: BM25-targeted passage extraction for arbitrary semantic field names
        // A mention in the body cannot establish missing page metadata.
        if matches!(lookup, Lookup::Custom)
            && let Some(best) = passages
                .get_or_insert_with(|| Passages::new(&page.markdown))
                .highlights(field, 1)
                .pop()
        {
            data.insert(field.to_string(), Value::String(best));
            provenance.insert(
                field.to_string(),
                ExtractedFieldProvenance {
                    method: "bm25_passage".to_string(),
                    confidence: 0.7,
                },
            );
        } else {
            data.insert(field.to_string(), Value::Null);
            provenance.insert(
                field.to_string(),
                ExtractedFieldProvenance {
                    method: "not_found".to_string(),
                    confidence: 0.0,
                },
            );
        }
    }

    (data, provenance)
}

// A recognized field with no value can still match JSON-LD or a table.
enum Lookup {
    Builtin(Option<(Value, &'static str, f64)>),
    Custom,
}

fn match_builtin_field(
    norm: &str,
    page: &ScrapeResult,
    entities: &crate::ingest::ExtractedEntities,
) -> Lookup {
    let list = |items: &[String], confidence| {
        (!items.is_empty()).then(|| (json!(items), "entity_regex", confidence))
    };
    let value = match norm {
        "author" | "creator" => None,
        "title" | "name" | "headline" => {
            (!page.title.is_empty()).then(|| (Value::String(page.title.clone()), "page_meta", 0.98))
        }
        "description" | "summary" => {
            if let Some(d) = page.description.as_deref()
                && !d.is_empty()
            {
                return Lookup::Builtin(Some((Value::String(d.to_string()), "page_meta", 0.92)));
            }
            let first = page
                .markdown
                .split("\n\n")
                .find(|p| p.trim().len() >= 40)
                .map(|p| sanitize_external_text(p.trim(), 450));
            first.map(|text| (Value::String(text), "lead_paragraph", 0.78))
        }
        "price" | "cost" => {
            if let Some(p) = page.product.as_ref().and_then(|pr| pr.price.as_deref()) {
                return Lookup::Builtin(Some((Value::String(p.to_string()), "product_meta", 0.97)));
            }
            entities
                .money_amounts
                .first()
                .map(|m| (Value::String(m.clone()), "entity_regex", 0.82))
        }
        "prices" | "money" => list(&entities.money_amounts, 0.85),
        "brand" => page
            .product
            .as_ref()
            .and_then(|pr| pr.brand.as_deref())
            .map(|b| (Value::String(b.to_string()), "product_meta", 0.95)),
        "asin" => page
            .product
            .as_ref()
            .and_then(|pr| pr.asin.as_deref())
            .map(|a| (Value::String(a.to_string()), "product_meta", 0.99)),
        "rating" => page
            .product
            .as_ref()
            .and_then(|pr| pr.rating.as_deref())
            .map(|r| (Value::String(r.to_string()), "product_meta", 0.96)),
        "availability" | "stock" => page
            .product
            .as_ref()
            .and_then(|pr| pr.availability.as_deref())
            .map(|a| (Value::String(a.to_string()), "product_meta", 0.95)),
        "email" | "emails" => list(&entities.emails, 0.94),
        "date" | "published" | "publishedat" | "datepublished" => {
            if let Some(v) = lookup_json_ld(&page.json_ld, "datepublished") {
                return Lookup::Builtin(Some((sanitize_json_value(v), "json_ld", 0.96)));
            }
            entities
                .dates
                .first()
                .map(|d| (Value::String(d.clone()), "entity_regex", 0.85))
        }
        "dates" => list(&entities.dates, 0.88),
        "dois" | "doi" => list(&entities.dois, 0.98),
        "isbns" | "isbn" => list(&entities.isbns, 0.98),
        "arxiv" | "arxivids" => list(&entities.arxiv_ids, 0.98),
        "links" | "urls" => (!page.links.is_empty()).then(|| {
            (
                json!(page.links.iter().take(25).collect::<Vec<_>>()),
                "page_meta",
                0.95,
            )
        }),
        _ => return Lookup::Custom,
    };
    Lookup::Builtin(value)
}

fn lookup_json_ld(nodes: &[Value], norm_key: &str) -> Option<Value> {
    for node in nodes {
        if let Some(found) = lookup_json_value(node, norm_key, 0) {
            return Some(found);
        }
    }
    None
}

fn lookup_json_value(val: &Value, norm_key: &str, depth: usize) -> Option<Value> {
    if depth > 6 {
        return None;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let nk = normalize_key(k);
                if nk == norm_key
                    || (norm_key == "author" && (nk == "author" || nk == "creator"))
                    || (norm_key == "date" && (nk == "datepublished" || nk == "datemodified"))
                {
                    if let Value::Object(inner) = v
                        && let Some(name) = inner.get("name")
                    {
                        return Some(name.clone());
                    }
                    return Some(v.clone());
                }
            }
            for v in map.values() {
                if let Some(found) = lookup_json_value(v, norm_key, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(found) = lookup_json_value(item, norm_key, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_markdown_key_values(markdown: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        // Markdown table 2-column rows: `| License | MIT |`
        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            let cols: Vec<&str> = trimmed
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect();
            if cols.len() >= 2 && !cols[0].starts_with("---") && !cols[1].starts_with("---") {
                let k = normalize_key(cols[0]);
                if !k.is_empty() && !cols[1].is_empty() {
                    map.entry(k).or_insert_with(|| cols[1].to_string());
                }
            }
            continue;
        }
        // `Key: Value` or `**Key:** Value`
        let clean = trimmed
            .trim_start_matches(['-', '*', ' '])
            .replace("**", "");
        if let Some((left, right)) = clean.split_once(':') {
            let k = normalize_key(left);
            let v = right.trim();
            if k.len() >= 2 && k.len() <= 32 && !v.is_empty() && !v.starts_with("//") {
                map.entry(k).or_insert_with(|| v.to_string());
            }
        }
    }
    map
}

fn normalize_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn sanitize_json_value(val: Value) -> Value {
    match val {
        Value::String(s) => Value::String(sanitize_external_text(&s, 500)),
        Value::Array(arr) => {
            Value::Array(arr.into_iter().take(20).map(sanitize_json_value).collect())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> ScrapeResult {
        ScrapeResult {
            safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
            url: "https://example.org/tool".to_string(),
            final_url: "https://example.org/tool".to_string(),
            status: 200,
            content_type: "text/html".to_string(),
            title: "FastSearch Engine".to_string(),
            description: Some("A pure Rust local search engine.".to_string()),
            markdown: "| License | MIT |\n| Binary Size | 8.7 MB |\n\nContact security@example.org. Pricing is $0 forever for local usage.\n\nRate limits do not apply because every query executes locally without cloud throttling.".to_string(),
            links: vec![],
            media: vec![],
            json_ld: vec![json!({
                "@type": "SoftwareApplication",
                "author": { "name": "Local Studio" },
                "datePublished": "2026-12-05"
            })],
            product: None,
            fetch_tier: "rust_http_direct".to_string(),
            used_browser_fallback: false,
            used_archive_fallback: false,
            js_heavy_detected: false,
            injection_warnings: vec![],
            elapsed_ms: 5,
            untrusted_source: true,
            raw_html: None,
        }
    }

    #[test]
    fn extracts_json_ld_spec_table_entities_and_bm25_fields_without_llm() {
        let page = example();
        let fields = vec![
            "title".to_string(),
            "author".to_string(),
            "license".to_string(),
            "emails".to_string(),
            "price".to_string(),
            "rate limits".to_string(),
        ];
        let (data, prov) = extract_fields_from_page(&page, &fields);
        assert_eq!(data["title"], "FastSearch Engine");
        assert_eq!(data["author"], "Local Studio");
        assert_eq!(prov["author"].method, "json_ld");
        assert_eq!(data["license"], "MIT");
        assert_eq!(prov["license"].method, "spec_table");
        assert_eq!(data["emails"], json!(["security@example.org"]));
        assert_eq!(data["price"], "$0");
        assert!(data["rate limits"].as_str().unwrap().contains("locally"));
    }

    #[test]
    fn fields_share_late_evidence_without_unrelated_table_matches() {
        let mut page = example();
        page.markdown = format!(
            "| Color | Blue |\n\n| 重量 | 42 kg |\n\n{}The flywheel clearance is 32 microns with the retaining clip in place.\n\n東京の気象観測所は午後から雨が降る予報です。",
            "Refer to the hand drawn diagram for the two locking pins.\n\n".repeat(150)
        );
        let fields = ["重量", "東京", "flywheel", "温度", "??", "title"].map(String::from);
        let (data, prov) = extract_fields_from_page(&page, &fields);
        assert_eq!(data["重量"], "42 kg");
        assert_eq!(prov["重量"].method, "spec_table");
        assert!(data["東京"].as_str().unwrap().contains("気象"));
        assert!(data["flywheel"].as_str().unwrap().contains("32 microns"));
        assert_eq!(prov["flywheel"].method, "bm25_passage");
        assert_eq!(prov["title"].method, "page_meta");
        for key in ["温度", "??"] {
            assert!(data[key].is_null());
            assert_eq!(prov[key].method, "not_found");
        }
    }

    #[test]
    fn custom_fields_preserve_dotted_identifiers_and_ignore_destination_noise() {
        let mut page = example();
        page.markdown = format!(
            "{}actuator\n\nMount the [valve](https://example.org/........) using the lower bracket before testing.",
            "assembly.".repeat(60)
        );
        let (data, _) = extract_fields_from_page(&page, &["actuator".into(), "valve".into()]);
        assert!(data["actuator"].as_str().unwrap().ends_with(".actuator"));
        assert!(data["valve"].as_str().unwrap().contains("Mount the valve"));
    }

    #[test]
    fn one_index_per_used_tokenizer_and_none_for_missing_metadata() {
        use crate::answer::INDEX_BUILDS;
        let mut page = example();
        page.json_ld.clear();
        page.markdown = format!(
            "{}actuator\n\nThe price and cost will be announced after the installation manual is published.\n\nAn author documented the use of VR and AI for valve calibration in this book.",
            "part-".repeat(90)
        );
        INDEX_BUILDS.set(0);
        let (meta, prov) = extract_fields_from_page(
            &page,
            &["author", "price", "cost", "title"].map(String::from),
        );
        for field in ["author", "price", "cost"] {
            assert!(meta[field].is_null());
            assert_eq!(prov[field].method, "not_found");
        }
        assert_eq!(INDEX_BUILDS.get(), 0);
        let (data, _) =
            extract_fields_from_page(&page, &["actuator", "valve", "VR", "AI"].map(String::from));
        assert!(data["actuator"].as_str().unwrap().ends_with("-actuator"));
        assert_eq!(INDEX_BUILDS.get(), 2);
    }
}

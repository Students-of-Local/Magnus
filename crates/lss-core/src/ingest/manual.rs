//! Local matching within one selected manual. A navigation lead is never a fetched passage.
use super::AgentChunk;
use crate::crawl::markdown::inline_text;
use crate::security::{sanitize_external_text, validate_url_syntax};
use scraper::{Html, Selector};
use serde_json::{Value, json};
use std::collections::HashSet;
use url::Url;

fn concept(word: &str) -> &str {
    match word {
        "gas" | "gasoline" | "petrol" => "fuel",
        "flap" | "doors" => "door",
        "stuck" | "jammed" => "cannot",
        "beeps" | "beeping" | "beeper" | "chirp" | "chirps" | "chirping" | "chime" => "beep",
        "fob" | "transmitter" => "remote",
        "leaving" | "leave" | "walking" => "walk",
        "tyres" | "tyre" | "tires" => "tire",
        "boot" => "trunk",
        "bonnet" => "hood",
        "windscreen" => "windshield",
        "defrost" | "defroster" | "demister" => "defogger",
        "bulbs" => "bulb",
        "fuses" => "fuse",
        "mirrors" => "mirror",
        "locks" | "locking" => "lock",
        "unlocks" | "unlocking" => "unlock",
        "lights" => "light",
        "wipers" => "wiper",
        _ => word,
    }
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

pub(super) struct Topic {
    terms: HashSet<String>,
    phrase: String,
}

impl Topic {
    pub fn parse(query: Option<&str>) -> crate::error::Result<Option<Self>> {
        let Some(raw) = query.and_then(|q| q.strip_prefix("manual: ")) else {
            return Ok(None);
        };
        if !raw.chars().any(char::is_alphanumeric) || raw.chars().count() > 240 {
            return Err(crate::error::LssError::InvalidArgument {
                field: "query".into(),
                message: "Use a manual topic of 1 to 240 characters.".into(),
            });
        }
        let phrase = raw.trim().to_lowercase();
        const STOP: &[&str] = &[
            "a", "an", "the", "to", "and", "when", "why", "how", "my", "i", "is", "are", "do",
            "does", "it", "car", "vehicle", "in", "on", "of", "for", "with",
        ];
        let terms = words(&phrase)
            .filter(|w| !STOP.contains(w))
            .map(|w| concept(w).to_owned())
            .collect();
        Ok(Some(Self { terms, phrase }))
    }

    fn score(&self, text: &str, heading: &str) -> usize {
        let text = text.to_lowercase();
        let heading = heading.to_lowercase();
        let matched = |w: &&str| self.terms.contains(*w);
        let titles: HashSet<_> = words(&heading).map(concept).filter(matched).collect();
        let mut all = titles.clone();
        all.extend(words(&text).map(concept).filter(matched));
        if all.is_empty() {
            return 0;
        }
        // Coverage dominates. Prefer headings and literal phrases over repeated mentions.
        let exact = text.match_indices(&self.phrase).any(|(i, _)| {
            !text[..i].ends_with(char::is_alphanumeric)
                && !text[i + self.phrase.len()..].starts_with(char::is_alphanumeric)
        });
        8 * all.len() + 2 * titles.len().min(2) + 3 * usize::from(exact)
    }

    pub fn rank(&self, chunks: &mut Vec<AgentChunk>, full: &str, size: usize) {
        // Mask destinations before chunking. Keep whitespace and UTF-8 widths
        // identical so overlaps and long URLs split at the same byte offsets.
        let scoring = full.contains("](").then(|| {
            let (mut depth, mut label) = (0usize, false);
            let masked: String = full
                .chars()
                .map(|c| {
                    if c == '(' && (depth > 0 || label) {
                        depth += 1;
                    } else if c == ')' {
                        depth = depth.saturating_sub(1);
                    } else if c == '\n' {
                        depth = 0;
                    }
                    label = c == ']';
                    if depth == 0 || c.is_whitespace() {
                        c
                    } else {
                        ['.', '·', '•', '🔗'][c.len_utf8() - 1]
                    }
                })
                .collect();
            super::chunk_markdown(&masked, size, 160)
        });
        for chunk in chunks.iter_mut() {
            let view = scoring.as_ref().map_or(&*chunk, |v| &v[chunk.index]);
            chunk.score = self.score(&view.text, view.heading.as_deref().unwrap_or("")) as f64;
        }
        chunks.retain(|c| c.score > 0.0);
        chunks.sort_by_key(|c| std::cmp::Reverse(c.score as usize));
    }

    pub fn leads(&self, doc: &Html, source: &str, base: Option<&Url>) -> Value {
        let mut rows = Vec::new();
        let mut at_limit = false;
        if let Ok(source) = validate_url_syntax(source, false)
            && source.scheme() == "https"
            && let Ok(dir) = source.join(".")
            && let Some(base) = base
        {
            let selector = Selector::parse("a[href]").unwrap();
            for (i, a) in doc.select(&selector).enumerate() {
                if i == 4096 {
                    at_limit = true;
                    break;
                }
                let href = a.value().attr("href").unwrap_or("").trim();
                let Some(url) = destination(base, &dir, href) else {
                    continue;
                };
                if url == source {
                    continue;
                }
                let label = sanitize_external_text(&inline_text(a, Some(&mut at_limit)), 180);
                let score = self.score(&label, "");
                if score > 0 {
                    rows.push((score, url, label));
                }
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        let mut seen = HashSet::new();
        let mut leads: Vec<_> = rows
            .into_iter()
            .filter(|(_, url, _)| seen.insert(url.clone()))
            .take(6)
            .map(|(_, url, label)| json!({"label":label,"url":url}))
            .collect();
        at_limit |= leads.len() > 5;
        leads.truncate(5);
        json!({"leads":leads,"at_limit":at_limit,"check_edition":true})
    }
}

pub(super) fn document_base(doc: &Html, source: &str) -> Option<Url> {
    let url = validate_url_syntax(source, false).ok()?;
    let Some(el) = doc.select(&Selector::parse("base[href]").unwrap()).next() else {
        return Some(url);
    };
    destination(&url, &url.join(".").ok()?, el.value().attr("href")?.trim())
}

fn destination(base: &Url, dir: &Url, href: &str) -> Option<Url> {
    if href.is_empty()
        || href.len() > 1024
        || href.contains(['%', '\\'])
        || href.contains("..")
        || href
            .split_once('#')
            .is_some_and(|(_, id)| id.contains(['?', '=', '&', '@']))
        || href.chars().any(char::is_control)
    {
        return None;
    }
    let target = base.join(href).ok()?;
    if target.origin() != base.origin()
        || !target.path().starts_with(dir.path())
        || !target.username().is_empty()
        || target.password().is_some()
        || target
            .query()
            .is_some_and(|q| q.len() > 12 || !q.bytes().all(|b| b.is_ascii_alphanumeric()))
        || target.as_str().len() > 1536
    {
        return None;
    }
    Some(target)
}

#[cfg(test)]
mod manual_tests {
    use crate::ingest::{IngestOptions, IngestResult, ingest_bytes};

    async fn lookup(html: &str, query: &str) -> IngestResult {
        ingest_bytes(
            html.as_bytes(),
            "https://example.org/2024/index.html",
            Some("text/html"),
            &IngestOptions {
                query: Some(query.to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn manual_recovers_late_links_without_leaving_the_selected_directory() {
        let mut html = String::from("<html><title>Civic 2024</title><body><nav>");
        for i in 0..320 {
            html.push_str(&format!(r#"<a href="page{i}">Chapter {i}</a>"#));
        }
        for bad in [
            "../2023/doors",
            "/20240/door",
            "https://other.org/door",
            "https://name@example.org/2024/door",
            "file:///door",
            "details/%2e%2e/bad",
            "details/%255cfoo",
            r"details\door",
            "door?token=private",
        ] {
            html.push_str(&format!(r#"<a href="{bad}">Fuel door</a>"#));
        }
        html.push_str(
            r#"<div hidden><a href="trap">Fuel door</a></div>
          <a href="empty"><span style="display:none">fuel door</span></a>
          <a href="details/70975.html#lever">If you cannot unlock the <b>fuel fill door</b></a>
          <a href="door2023">Fuel door, 2023</a></nav><p>Fuel economy</p></body></html>"#,
        );
        let res = lookup(&html, "manual: my gas flap is stuck").await;
        let info = &res.metadata["manual"];
        assert_eq!(
            info["leads"][0]["url"],
            "https://example.org/2024/details/70975.html#lever"
        );
        assert_eq!(info["leads"].as_array().unwrap().len(), 2);
        assert_eq!(info["check_edition"], true);
        assert_eq!(info["at_limit"], false);
        assert_eq!(res.title, "Civic 2024");
        assert!(
            !lookup(&html, "gas flap")
                .await
                .metadata
                .contains_key("manual")
        );
    }

    #[tokio::test]
    async fn manual_ranks_chirping_above_mechanical_key_and_avoids_empty_hits() {
        let html = r#"<html><body><h2>Using a key</h2><p>Use the key in the car door with a key.</p>
          <h2>Walk away auto lock</h2><p>Carry the keyless remote. A beeper sounds.</p></body></html>"#;
        let res = lookup(html, "manual: key fob chirps when I leave car").await;
        assert_eq!(
            res.chunks[0].heading.as_deref(),
            Some("Walk away auto lock")
        );
        assert!(res.chunks[0].text.contains("A beeper sounds."));
        assert!(lookup(html, "manual: windshield").await.chunks.is_empty());
    }
    #[tokio::test]
    async fn manual_uses_visible_words_and_resolves_contents_bases() {
        let html = r#"<p><a href="fuel-door.html">Contact support</a></p><aside><nav>
          <a href="w">Wind<span>shield</span> wipers</a><a href="key">Key<span>less</span></a>
          <a href="f">Gas <em>flap</em></a><a hidden href="hidden">Windshield</a></nav></aside>"#;
        let search = |base: &str| {
            format!(r#"<html><head><base href="{base}"></head><body>{html}</body></html>"#)
        };
        for base in ["./", "detail/", "../"] {
            let data = lookup(&search(base), "manual: windshield").await;
            let leads = data.metadata["manual"]["leads"].as_array().unwrap();
            if base == "../" {
                assert!(leads.is_empty());
            } else {
                assert_eq!(leads.len(), 1);
                assert_eq!(leads[0]["label"], "Windshield wipers");
                assert_eq!(
                    leads[0]["url"],
                    if base == "./" {
                        "https://example.org/2024/w"
                    } else {
                        "https://example.org/2024/detail/w"
                    }
                );
            }
        }
        let data = lookup(&search("./"), "manual: gas flap").await;
        assert!(data.chunks.is_empty());
        assert_eq!(data.metadata["manual"]["leads"][0]["label"], "Gas flap");
        assert_eq!(
            lookup(&search("./"), "manual: key").await.metadata["manual"]["leads"],
            serde_json::json!([])
        );
    }

    #[tokio::test]
    async fn manual_rejects_loading_shells_even_when_the_placeholder_matches() {
        for query in ["manual: gas flap", "manual: loading"] {
            let opts = IngestOptions {
                query: Some(query.into()),
                ..Default::default()
            };
            let result = ingest_bytes(
                b"<main>Loading article...</main>",
                "civic.html",
                Some("text/html"),
                &opts,
            )
            .await;
            assert!(result.unwrap_err().to_string().contains("still loading"));
        }
    }

    #[tokio::test]
    async fn manual_ignores_nested_destinations_across_chunks() {
        for prefix in [String::new(), "x".repeat(18000)] {
            let html = format!(
                r#"<p><a href="details(({prefix}/fuel-door)).html">Contact support</a></p>"#
            );
            assert!(lookup(&html, "manual: gas flap").await.chunks.is_empty());
            let found = lookup(&html, "manual: contact").await;
            assert!(found.chunks[0].text.contains("Contact support"));
        }
    }

    #[tokio::test]
    async fn manual_labels_keep_block_boundaries_and_nested_bases() {
        let html = r#"<base href="detail/"><nav><a href="x"><div>Fu<span>el</span></div><div>Door</div></a></nav>
            <p><a href="other">Fuel door</a></p>"#;
        let data = lookup(html, "manual: gas flap").await;
        assert_eq!(data.metadata["manual"]["leads"][0]["label"], "Fuel Door");
        assert!(
            data.chunks[0]
                .text
                .contains("https://example.org/2024/detail/other")
        );
    }

    #[tokio::test]
    async fn manual_reports_truncated_contents_labels() {
        for label in ["x".repeat(6000), "<span></span>".repeat(520)] {
            let html = format!(r#"<nav><a href="x">{label} Fuel door</a></nav>"#);
            let data = lookup(&html, "manual: gas flap").await;
            assert_eq!(data.metadata["manual"]["at_limit"], true);
            assert_eq!(data.metadata["manual"]["leads"], serde_json::json!([]));
        }
    }

    #[test]
    fn manual_coverage_and_specificity() {
        let topic = super::Topic::parse(Some("manual: tire")).unwrap().unwrap();
        assert!(topic.score("Tire", "") > topic.score("retire the old tyre", ""));
        assert!(topic.score("Tire", "tire") > topic.score("Tire", ""));
        for (count, hits) in [(4096, 5), (4097, 5), (6, 6)] {
            let html: String = (0..count)
                .map(|i| {
                    format!(
                        "<a href='p{i}'>{}</a>",
                        if i < hits { "tire" } else { "other" }
                    )
                })
                .collect();
            let info = topic.leads(
                &scraper::Html::parse_document(&html),
                "https://example.org/index.html",
                Some(&url::Url::parse("https://example.org/index.html").unwrap()),
            );
            assert_eq!(info["leads"].as_array().unwrap().len(), 5);
            assert_eq!(info["leads"][4]["url"], "https://example.org/p4");
            assert_eq!(info["at_limit"], count > 4096 || hits > 5);
        }
    }
}

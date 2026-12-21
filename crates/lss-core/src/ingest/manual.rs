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
        8 * all.len() + 2 * titles.len().min(2) + 3 * usize::from(text.contains(&self.phrase))
    }

    pub fn rank(&self, chunks: &mut Vec<AgentChunk>) {
        for chunk in chunks.iter_mut() {
            chunk.score = self.score(&chunk.text, chunk.heading.as_deref().unwrap_or("")) as f64;
        }
        chunks.retain(|c| c.score > 0.0);
        chunks.sort_by_key(|c| std::cmp::Reverse(c.score as usize));
    }

    pub fn leads(&self, doc: &Html, source: &str) -> Value {
        let mut rows = Vec::new();
        let mut at_limit = doc
            .select(&Selector::parse("base[href]").unwrap())
            .next()
            .is_some();
        if !at_limit
            && let Ok(base) = validate_url_syntax(source, false)
            && base.scheme() == "https"
            && let Ok(dir) = base.join(".")
        {
            let selector = Selector::parse("a[href]").unwrap();
            for (i, a) in doc.select(&selector).enumerate() {
                if i == 4096 {
                    at_limit = true;
                    break;
                }
                let href = a.value().attr("href").unwrap_or("").trim();
                let Some(url) = destination(&base, &dir, href) else {
                    continue;
                };
                let label = sanitize_external_text(&inline_text(a, true), 180);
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

fn destination(base: &Url, dir: &Url, href: &str) -> Option<String> {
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
        || target == *base
        || target
            .query()
            .is_some_and(|q| q.len() > 12 || !q.bytes().all(|b| b.is_ascii_alphanumeric()))
        || target.as_str().len() > 1536
    {
        return None;
    }
    Some(target.into())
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
}

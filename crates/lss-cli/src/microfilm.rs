use lss_core::{
    config::NetworkConfig,
    error::{LssError, Result},
    http::{ResolvedTransport, build_client_with_privacy, fetch_bounded_with_transport},
    security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

#[derive(clap::Args)]
pub struct Frame {
    item: String,
    /// Total image count, including any covers.
    count: u32,
    /// Last frame known to sort before the target (excluded).
    #[arg(long)]
    after: Option<u32>,
    /// First frame known to sort after the target (excluded).
    #[arg(long)]
    before: Option<u32>,
}

impl Frame {
    pub fn next(&self) -> Result<Value> {
        let item = &self.item;
        let stop = self.before.unwrap_or(self.count);
        if item.len() > 100
            || !item.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !item
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || self.count == 0
            || self.before.is_some_and(|b| b >= self.count)
            || self.after.is_some_and(|a| a >= stop)
        {
            return Err(LssError::Config("Use a simple Archive item ID, a positive image count and ordered, zero-based bounds within it.".into()));
        }
        let first = self.after.map_or(0, |a| a + 1);
        let mut result = json!({"item":item,"count":self.count,"remaining":stop-first,
            "exhausted":first == stop,"safety_notice":UNTRUSTED_DATA_NOTICE});
        if first < stop {
            result["frame"] = links(item, first + (stop - first - 1) / 2);
        }
        Ok(result)
    }
}

fn links(item: &str, n: u32) -> Value {
    json!({"n":n, "viewer":format!("https://archive.org/details/{item}/page/n{n}/mode/1up"),
        "jpeg":format!("https://archive.org/download/{item}/page/n{n}_w1000.jpg")})
}

pub struct Series {
    prefix: String,
    code: String,
}

fn soundex(raw: &str) -> Option<String> {
    let (letter, digits) = raw.split_at_checked(1)?;
    let digits = digits.strip_prefix('-').unwrap_or(digits);
    (letter.as_bytes()[0].is_ascii_alphabetic()
        && digits.len() == 3
        && digits.bytes().all(|b| (b'0'..=b'6').contains(&b)))
    .then(|| format!("{}{digits}", letter.to_ascii_uppercase()))
}

fn unavailable() -> LssError {
    LssError::Upstream {
        provider: "archive.org".into(),
        message: "Could not read the bounded 1920 Soundex catalog.".into(),
    }
}

impl Series {
    pub fn new(state: &str, raw: &str) -> Result<Self> {
        if state.len() == 2
            && state.bytes().all(|b| b.is_ascii_alphabetic())
            && let Some(code) = soundex(raw)
        {
            return Ok(Self {
                prefix: format!("soundex1920{}", state.to_ascii_lowercase()),
                code,
            });
        }
        Err(LssError::Config(
            "Use a two-letter state and a census code such as PA T-615.".into(),
        ))
    }

    fn url(&self) -> String {
        format!(
            "https://archive.org/advancedsearch.php?q=identifier%3A{}%2A&fl%5B%5D=identifier%2Cvolume%2Cimagecount&sort%5B%5D=identifier%20asc&rows=5000&output=json",
            self.prefix
        )
    }

    pub async fn search(&self, net: &NetworkConfig, route: &ResolvedTransport) -> Result<Value> {
        let mut net = net.clone();
        net.max_redirects = 0;
        net.allow_private_urls = false;
        // An exact fill may be a clipped response. Keep a sentinel byte.
        net.max_body_bytes = net.max_body_bytes.min(2_000_001);
        let client =
            build_client_with_privacy(&net, route.proxy_url.as_deref(), route.private_mode)?;
        let url = self.url();
        let response = tokio::time::timeout(
            Duration::from_secs(15),
            fetch_bounded_with_transport(
                &client,
                &url,
                &net,
                None,
                route.via_tor,
                route.private_mode,
            ),
        )
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
        if response.status != 200 || response.bytes.len() >= net.max_body_bytes {
            return Err(unavailable());
        }
        let data: Value = serde_json::from_slice(&response.bytes).map_err(|_| unavailable())?;
        self.select(&data["response"])
    }

    fn select(&self, page: &Value) -> Result<Value> {
        let total = page["numFound"].as_u64().ok_or_else(unavailable)?;
        let docs = page["docs"].as_array().ok_or_else(unavailable)?;
        if page["start"] != 0 || docs.len() > 5000 || docs.len() as u64 > total {
            return Err(unavailable());
        }
        let mut incomplete = docs.is_empty() || total > docs.len() as u64;
        let mut reels = BTreeMap::new();
        for doc in docs {
            let Some((roll, item)) = self.item(doc) else {
                incomplete = true;
                continue;
            };
            // Never choose between conflicting entries for one roll.
            if reels.insert(roll, Some((item, doc))).is_some() {
                reels.insert(roll, None);
                incomplete = true;
            }
        }
        let mut matches = Vec::new();
        let mut last = 0;
        for (roll, entry) in reels {
            incomplete |= roll - last != 1;
            last = roll;
            let Some((item, doc)) = entry else { continue };
            let volume = doc["volume"].as_str().unwrap_or_default();
            // California lists ranges without a reel number. Do not promote a
            // numeric item suffix to an archival citation.
            let ca = (self.prefix == "soundex1920ca")
                .then(|| volume.strip_prefix("CALIFORNIA - M1551 - "))
                .flatten();
            let span = if let Some(span) = ca {
                incomplete = true;
                Some(span)
            } else {
                volume
                    .split_once(" Reel ")
                    .and_then(|(_, rest)| rest.split_once('.'))
                    .filter(|(label, _)| number(label) == Some(roll))
                    .map(|(_, span)| span)
            };
            let Some((lo, hi)) = span.and_then(range) else {
                incomplete = true;
                continue;
            };
            let count = doc["imagecount"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0);
            incomplete |= count.is_none();
            if lo <= self.code && self.code <= hi {
                if matches.len() == 20 {
                    incomplete = true;
                    break;
                }
                matches.push(
                    json!({"item":item, "roll":ca.is_none().then_some(roll), "volume":sanitize_external_text(volume,200),
                    "url":format!("https://archive.org/details/{item}"), "count":count,
                    "frame":count.map(|n|links(item,(n-1)/2))}),
                );
            }
        }
        Ok(
            json!({"safety_notice":UNTRUSTED_DATA_NOTICE,"series":self.prefix,"code":self.code,
            "returned":docs.len(),"total":total,"incomplete":incomplete,"matches":matches}),
        )
    }

    fn item<'a>(&self, doc: &'a Value) -> Option<(u32, &'a str)> {
        let id = doc["identifier"].as_str()?;
        let roll = number(id.strip_prefix(&self.prefix)?)?;
        Some((roll, id))
    }
}

fn number(raw: &str) -> Option<u32> {
    (raw.len() <= 10 && raw.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
    raw.parse().ok().filter(|v| *v > 0)
}

// e.g. "Pennsylvania M1584 Reel 650. T- 614 Earnest - T- 620 Zackaria."
fn range(span: &str) -> Option<(String, String)> {
    fn endpoint(raw: &str) -> Option<String> {
        let (letter, tail) = raw.trim().split_once('-')?;
        (letter.len() == 1).then_some(())?;
        let digits = tail.split_whitespace().next()?;
        (digits.len() == 3).then_some(())?;
        soundex(&format!("{letter}{digits}"))
    }
    let (left, right) = span.split_once(" - ").or_else(|| span.split_once("--"))?;
    if right.contains(" - ") || right.contains("--") || left.contains("--") {
        return None;
    }
    let (lo, hi) = (endpoint(left)?, endpoint(right)?);
    (lo <= hi).then_some((lo, hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reel(n: u32, span: &str) -> Value {
        json!({"identifier":format!("soundex1920pa{n:03}"),"imagecount":2379,
            "volume":format!("Test Reel {n}. {span}")})
    }

    #[test]
    fn sends_only_the_series() {
        let series = Series::new("pA", "t-615").unwrap();
        assert_eq!(series.url(), Series::new("PA", "A000").unwrap().url());
        assert_eq!(
            series.url(),
            "https://archive.org/advancedsearch.php?q=identifier%3Asoundex1920pa%2A&fl%5B%5D=identifier%2Cvolume%2Cimagecount&sort%5B%5D=identifier%20asc&rows=5000&output=json"
        );
        for (state, code) in [
            ("é", "A000"),
            ("P*", "A000"),
            ("PA", "T--615"),
            ("PA", "T667"),
            ("PA", "é123"),
            ("PA", "T000x"),
        ] {
            assert!(Series::new(state, code).is_err());
        }
    }

    #[tokio::test]
    async fn stalled_private_route_returns_no_catalog() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let route = ResolvedTransport {
            private_mode: true,
            via_tor: true,
            label: "test".into(),
            proxy_url: Some(format!("socks5h://{}", listener.local_addr().unwrap())),
        };
        let net = NetworkConfig {
            timeout_secs: 1,
            ..NetworkConfig::default()
        };
        let error = Series::new("PA", "T615")
            .unwrap()
            .search(&net, &route)
            .await
            .unwrap_err();
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_ok());
        assert_eq!(error.to_string(), unavailable().to_string());
    }

    #[test]
    fn shared_edges_and_gaps() {
        let series = Series::new("PA", "T615").unwrap();
        let a = reel(1, "T- 614 A - T- 615 B.");
        let b = reel(2, "T-615 C--T-620 D.");
        let page = |docs: Vec<Value>| {
            series
                .select(&json!({"numFound":docs.len(),"start":0,"docs":docs}))
                .unwrap()
        };
        let result = page(vec![b.clone(), a.clone()]);
        assert_eq!(result["incomplete"], false);
        assert_eq!(result["matches"][0]["roll"], 1);
        assert_eq!(result["matches"][1]["frame"]["n"], 1189);
        let mut bad = b.clone();
        bad["identifier"] = json!("soundex1920pa02");
        let mut sparse = reel(650, "T- 614 A - T- 620 B.");
        sparse["imagecount"] = json!(0);
        let result = page(vec![b, bad, sparse]);
        assert_eq!(result["incomplete"], true);
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["matches"][0]["roll"], 650);
        assert!(result["matches"][0]["frame"].is_null());
        assert!(series.select(&json!({"start":0,"numFound":1})).is_err());
        assert_eq!(page(vec![])["incomplete"], true);
        assert_eq!(
            series
                .select(&json!({"start":0,"numFound":2,"docs":[a]}))
                .unwrap()["incomplete"],
            true
        );
        let many = page((1..=21).map(|n| reel(n, "T-614 A - T-620 B")).collect());
        assert_eq!(many["matches"].as_array().unwrap().len(), 20);
        assert_eq!(many["incomplete"], true);
    }

    #[test]
    fn no_guessed_or_reversed_reels() {
        let series = Series::new("PA", "T615").unwrap();
        let mut docs = vec![
            reel(1, "T-616 A - T-614 B"),
            reel(2, "T- 614 A - Institutions"),
            reel(3, "T--614 A - T-620 B"),
            reel(4, "T-614 A - T-620 B - T-630 C"),
        ];
        for id in [
            "soundex1920pa006",
            "soundex1920oh005",
            "soundex1920pa5/evil",
        ] {
            let mut row = reel(5, "T-614 A - T-620 B");
            row["identifier"] = json!(id);
            docs.push(row);
        }
        let r = series
            .select(&json!({"start":0,"numFound":docs.len(),"docs":docs}))
            .unwrap();
        assert_eq!(r["incomplete"], true);
        assert_eq!(r["matches"], json!([]));
    }

    #[test]
    fn item_without_a_reel_label() {
        let doc = json!({"identifier":"soundex1920ca001","imagecount":5725,"volume":"CALIFORNIA - M1551 - A-000 First--A-165 Last"});
        let r = Series::new("CA", "A165")
            .unwrap()
            .select(&json!({"numFound":1,"start":0,"docs":[doc]}))
            .unwrap();
        assert_eq!(r["matches"][0]["item"], "soundex1920ca001");
        assert!(r["matches"][0]["roll"].is_null());
        assert_eq!(r["incomplete"], true);
    }

    #[test]
    fn exclusive_frame_bounds() {
        let step = |item: &str, count, after, before| {
            Frame {
                item: item.to_string(),
                count,
                after,
                before,
            }
            .next()
        };
        assert_eq!(step("x", 1, None, None).unwrap()["frame"]["n"], 0);
        assert_eq!(
            step("x", 2379, Some(222), Some(297)).unwrap()["frame"]["n"],
            259
        );
        assert_eq!(step("x", 2, Some(0), Some(1)).unwrap()["exhausted"], true);
        assert_eq!(
            step("x", u32::MAX, Some(u32::MAX - 2), None).unwrap()["frame"]["n"],
            u32::MAX - 1
        );
        for (after, before) in [(Some(1), Some(1)), (Some(2), None), (None, Some(2))] {
            assert!(step("x", 2, after, before).is_err());
        }
        for item in ["", "a/b", "..", "a?b", "a%2f"] {
            assert!(step(item, 10, None, None).is_err());
        }
    }
}

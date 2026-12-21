//! One explicit, uncached Helix call. No ambient account, proxy or fallback.
use chrono::{DateTime, Utc};
use lss_core::error::{LssError, Result};
use lss_core::security::{
    is_private_or_reserved_ip, sanitize_external_text, wrap_untrusted_content,
};
use reqwest::{Client, Request, Response, header::HeaderValue};
use serde_json::{Value, json};
use std::{collections::HashSet, io::Read, time::Duration};

const HOST: &str = "api.twitch.tv";
const ENDPOINT: &str = "https://api.twitch.tv/helix/search/channels";
const MAX: usize = 256 * 1024;

fn unavailable() -> LssError {
    LssError::Upstream {
        provider: "twitch".into(),
        message: "Live channel data unavailable or inconsistent.".into(),
    }
}

fn invalid() -> LssError {
    LssError::InvalidArgument {
        field:"live".into(),
        message:"Use public terms and --twitch-stdin with a two-line credential pipe. Direct access only.".into(),
    }
}

#[cfg(unix)]
fn pipe() -> bool {
    use std::{os::fd::AsFd, os::unix::fs::FileTypeExt};
    std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .and_then(|fd| std::fs::File::from(fd).metadata())
        .is_ok_and(|m| m.file_type().is_fifo())
}

#[cfg(windows)]
fn pipe() -> bool {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(h: std::os::windows::io::RawHandle) -> u32;
    }
    // SAFETY: stdin is borrowed for the call. FILE_TYPE_PIPE is 3.
    unsafe { GetFileType(std::io::stdin().as_raw_handle()) == 3 }
}

struct Access {
    client_id: String,
    token: String,
}

fn access(query: &str, limit: u8, permitted: bool, input: impl Read) -> Result<Access> {
    if !permitted
        || !(1..=20).contains(&limit)
        || query.len() > 200
        || !query.chars().any(char::is_alphanumeric)
        || query.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    let mut raw = String::new();
    input
        .take(517)
        .read_to_string(&mut raw)
        .map_err(|_| invalid())?;
    let mut lines = raw.lines();
    let mut next = || {
        lines
            .next()
            .filter(|s| {
                (12..=256).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .ok_or_else(invalid)
    };
    let client_id = next()?.to_owned();
    let token = next()?.to_owned();
    let auth = Access { client_id, token };
    if raw.len() > 516 || lines.next().is_some() || auth.reflected(query) {
        return Err(invalid());
    }
    Ok(auth)
}

impl Access {
    fn reflected(&self, s: &str) -> bool {
        let text = s.to_ascii_lowercase();
        text.contains(&self.client_id.to_ascii_lowercase())
            || text.contains(&self.token.to_ascii_lowercase())
    }

    fn request(&self, client: &Client, query: &str, limit: u8) -> Result<Request> {
        let mut id = HeaderValue::from_str(&self.client_id).map_err(|_| invalid())?;
        id.set_sensitive(true);
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {}", self.token)).map_err(|_| invalid())?;
        bearer.set_sensitive(true);
        client
            .get(ENDPOINT)
            .query(&[
                ("query", query),
                ("live_only", "true"),
                ("first", &limit.to_string()),
            ])
            .header("Client-Id", id)
            .header("Authorization", bearer)
            .build()
            .map_err(|_| invalid())
    }
}

fn parse(auth: &Access, bytes: &[u8], limit: u8, now: DateTime<Utc>) -> Result<String> {
    let body: Value = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
    let rows = body["data"].as_array().ok_or_else(unavailable)?;
    if !body["error"].is_null()
        || rows.len() > usize::from(limit)
        || body.get("pagination").is_some_and(|v| !v.is_object())
    {
        return Err(unavailable());
    }
    let more = match body.pointer("/pagination/cursor") {
        None => false,
        Some(Value::String(c)) => !c.is_empty(),
        _ => return Err(unavailable()),
    };
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for row in rows {
        if row["is_live"] != true {
            continue;
        }
        let Some(login) = row["broadcaster_login"].as_str().filter(|s| {
            (1..=25).contains(&s.len())
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        }) else {
            continue;
        };
        let Some(start) = row["started_at"]
            .as_str()
            .filter(|s| s.ends_with('Z'))
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        else {
            continue;
        };
        let fields = ["title", "game_name", "broadcaster_language"];
        if fields.iter().any(|k| !row[*k].is_string()) {
            continue;
        }
        if fields
            .iter()
            .any(|k| auth.reflected(row[*k].as_str().unwrap_or_default()))
        {
            return Err(unavailable());
        }
        if start > now || !seen.insert(login) {
            continue;
        }
        let field = |k: &str, n| sanitize_external_text(row[k].as_str().unwrap_or(""), n);
        items.push(
            json!({"url":format!("https://www.twitch.tv/{login}"),"title":field("title",180),
            "category":field("game_name",100),"language":field("broadcaster_language",16),
            "started_at":start.to_rfc3339()}),
        );
    }
    if !rows.is_empty() && items.is_empty() {
        return Err(unavailable());
    }
    let data = json!({"source":"Twitch Helix", "observed_at":now.to_rfc3339(), "more":more,
        "skipped":rows.len()-items.len(), "items":items});
    let report = wrap_untrusted_content("twitch_live", &data.to_string());
    if auth.reflected(&report) {
        return Err(unavailable());
    }
    Ok(report)
}

async fn receive(mut response: Response) -> Result<Vec<u8>> {
    if matches!(response.status().as_u16(), 401 | 403) {
        return Err(LssError::Upstream {
            provider: "twitch".into(),
            message: "Twitch declined live search authorization.".into(),
        });
    }
    if response.status().as_u16() != 200
        || response.content_length().is_some_and(|n| n > MAX as u64)
    {
        return Err(unavailable());
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > MAX - data.len() {
            return Err(unavailable());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

async fn fetch(auth: &Access, query: &str, limit: u8) -> Result<Vec<u8>> {
    let addresses: Vec<_> = tokio::net::lookup_host((HOST, 443))
        .await
        .map_err(|_| unavailable())?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|a| is_private_or_reserved_ip(a.ip())) {
        return Err(unavailable());
    }
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .resolve_to_addrs(HOST, &addresses)
        .build()
        .map_err(|_| unavailable())?;
    let request = auth.request(&client, query, limit)?;
    receive(client.execute(request).await.map_err(|_| unavailable())?).await
}

pub(super) async fn search(
    query: &str,
    limit: u8,
    requested: bool,
    restricted: bool,
) -> Result<String> {
    if !requested || restricted || !pipe() {
        return Err(invalid());
    }
    // A writer can forget to close the pipe. A CLI-only reader thread lets the
    // process exit on timeout without waiting for a blocked runtime worker.
    let (send, recv) = tokio::sync::oneshot::channel();
    let topic = query.to_owned();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = send.send(access(&topic, limit, true, std::io::stdin().lock()));
        })
        .map_err(|_| invalid())?;
    let auth = tokio::time::timeout(Duration::from_secs(3), recv)
        .await
        .map_err(|_| invalid())?
        .map_err(|_| invalid())??;
    let bytes = tokio::time::timeout(Duration::from_secs(8), fetch(&auth, query, limit))
        .await
        .map_err(|_| unavailable())??;
    parse(&auth, &bytes, limit, Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    const FIXTURE: &[u8] = b"testClientOnly\nnotASecret12345\n";

    #[test]
    fn requires_permission_and_valid_input_before_reading() {
        struct Never;
        impl Read for Never {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("unexpected read")
            }
        }
        assert!(crate::Cli::try_parse_from(["lss", "media", "live", "chess"]).is_err());
        assert!(
            crate::Cli::try_parse_from(["lss", "media", "live", "chess", "--twitch-stdin"]).is_ok()
        );
        for (query, limit, allowed) in [
            ("topic", 5, false),
            (" ", 2, true),
            ("topic", 0, true),
            ("topic", 21, true),
            ("x\n", 5, true),
        ] {
            assert!(access(query, limit, allowed, Never).is_err());
        }
        for data in [
            "",
            "x\ny",
            "testClientOnly\nbad token value",
            "testClientOnly\nnotASecret12345\nextra",
            &"x".repeat(600),
        ] {
            assert!(access("test", 5, true, data.as_bytes()).is_err());
        }
        assert!(access("testClientOnly", 5, true, FIXTURE).is_err());
    }

    #[test]
    fn only_the_fixed_endpoint_receives_sensitive_headers() {
        let q = "chess & 日本?live_only=false";
        let auth = access(q, 5, true, FIXTURE).unwrap();
        let req = auth.request(&Client::new(), q, 5).unwrap();
        assert_eq!(
            req.url().as_str().split('?').next(),
            Some("https://api.twitch.tv/helix/search/channels")
        );
        assert_eq!(req.method(), reqwest::Method::GET);
        assert_eq!(req.headers()["authorization"], "Bearer notASecret12345");
        assert_eq!(req.headers()["client-id"], "testClientOnly");
        assert_eq!(
            req.url().query_pairs().collect::<Vec<_>>(),
            [
                ("query".into(), q.into()),
                ("live_only".into(), "true".into()),
                ("first".into(), "5".into())
            ]
        );
        for key in ["authorization", "client-id"] {
            assert!(req.headers()[key].is_sensitive());
        }
        assert!(!auth.reflected(&format!("{req:?}")));
    }

    #[test]
    fn distinct_live_rows_and_empty_results() {
        let auth = access("chess", 5, true, FIXTURE).unwrap();
        let now = "2026-05-10T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let report = |rows: Value| {
            parse(
                &auth,
                &json!({"data":rows,"pagination":{"cursor":"opaque"}})
                    .to_string()
                    .into_bytes(),
                5,
                now,
            )
        };
        let live = json!({"is_live":true,"broadcaster_login":"chess_tv","started_at":"2026-05-09T23:00:00Z",
            "game_name":"Chess","title":"Finals 日本\u{200b}","broadcaster_language":"ja"});
        for bad in [json!(null), json!(false), json!("bad")] {
            assert!(
                parse(
                    &auth,
                    json!({"data":[],"pagination":bad}).to_string().as_bytes(),
                    5,
                    now
                )
                .is_err()
            );
        }
        assert!(parse(&auth, br#"{"data":[],"pagination":{}}"#, 5, now).is_ok());
        let mut partial = live.clone();
        partial["title"] = Value::Null;
        assert!(report(json!([partial])).is_err());
        assert!(report(json!([partial, live])).is_ok());
        let mut echo = live.clone();
        echo["title"] = json!(format!("{}notASecret12345", "t".repeat(175)));
        assert!(report(json!([echo])).is_err());
        let out = report(json!([live,live,{"is_live":false}])).unwrap();
        assert!(out.starts_with("[BEGIN UNTRUSTED EXTERNAL DATA") && !out.contains("opaque"));
        let row: Value = serde_json::from_str(out.lines().nth(1).unwrap()).unwrap();
        assert_eq!(row["items"][0]["url"], "https://www.twitch.tv/chess_tv");
        assert_eq!(row["items"][0]["title"], "Finals 日本");
        assert_eq!(row["more"], true);
        assert_eq!(row["skipped"], 2);
        assert!(report(json!([])).is_ok());
        assert!(report(json!(null)).is_err());
        assert!(report(json!([live, live, live, live, live, live])).is_err());
        for (key, bad) in [
            ("is_live", json!(false)),
            ("title", json!("notASecret12345")),
            ("game_name", json!("TestClientOnly")),
            ("broadcaster_login", json!("../video")),
            ("started_at", json!("2026-05-11T00:00:00Z")),
            ("started_at", json!("yesterday")),
        ] {
            let mut item = live.clone();
            item[key] = bad;
            let err = report(json!([item])).unwrap_err();
            assert!(!auth.reflected(&err.to_string()));
        }
    }

    #[tokio::test]
    async fn never_echo_a_failed_body_or_trust_its_size_header() {
        for (status, size) in [(200, MAX + 1), (302, 0), (401, 0), (403, 0), (429, 0)] {
            let mut bytes = FIXTURE.to_vec();
            bytes.resize(size.max(bytes.len()), 0);
            let response = axum::http::Response::builder()
                .status(status)
                .body(reqwest::Body::from(bytes))
                .unwrap();
            let error = receive(response.into()).await.unwrap_err();
            assert!(!error.to_string().contains("notASecret"));
        }
    }
}

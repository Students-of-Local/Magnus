//! One provider per process. Never use the daemon, shared HTTP pool or application config.
use lss_core::error::{LssError, Result};
use lss_core::search::{archives, private_catalog, web};
use lss_core::security::{UNTRUSTED_DATA_NOTICE, strip_tracking_params, validate_url_syntax};
use lss_core::types::SearchHit;
use reqwest::dns::{Name, Resolve, Resolving};
use reqwest::{Client, Proxy, redirect};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

#[derive(clap::Args)]
pub struct Args {
    #[arg(long, value_parser = ["web", "arxiv", "github", "github_issues", "hf_models", "hf_datasets", "hf_spaces", "forum", "records", "onion", "news", "places", "weather", "alerts", "ip"], default_value = "web")]
    source: String,
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(1..=10))]
    limit: u8,
}

pub fn invalid() -> LssError {
    LssError::Config(
        "Check private-search options and pipe one UTF-8 query of at most 1024 bytes.".into(),
    )
}

fn unavailable() -> LssError {
    LssError::Config("Private search unavailable. Check the local Tor listener and provider. No direct fallback.".into())
}

fn query(input: impl Read) -> Result<String> {
    let mut text = String::new();
    input
        .take(1027)
        .read_to_string(&mut text)
        .map_err(|_| invalid())?;
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if line.len() > 1024 || line.trim().is_empty() || line.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(line.trim().to_owned())
}

// Even an unexpected attempt to resolve the destination locally must fail.
struct NoDns;
impl Resolve for NoDns {
    fn resolve(&self, _: Name) -> Resolving {
        Box::pin(async { Err("Local DNS disabled".into()) })
    }
}

fn client(port: NonZeroU16) -> Result<Client> {
    let proxy = Proxy::all(format!("socks5h://127.0.0.1:{port}")).map_err(|_| unavailable())?;
    Client::builder()
        .no_proxy()
        .proxy(proxy)
        .dns_resolver(Arc::new(NoDns))
        .https_only(true)
        .redirect(redirect::Policy::none())
        .referer(false)
        .user_agent("local-studio-search/1.0")
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| unavailable())
}

async fn bounded(mut response: reqwest::Response) -> Result<Vec<u8>> {
    if response.status() != reqwest::StatusCode::OK {
        return Err(unavailable());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > 2_000_000 - body.len() {
            return Err(unavailable());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn web_report(response: reqwest::Response, limit: usize) -> Result<Value> {
    let body = bounded(response).await?;
    let html = std::str::from_utf8(&body).map_err(|_| unavailable())?;
    // Allow a bounded number of unusable cards before the requested results.
    report("web", web::parse_ddg_html(html, limit + 16), limit, None)
}

fn report(
    source: &str,
    hits: Vec<SearchHit>,
    limit: usize,
    updated_at: Option<String>,
) -> Result<Value> {
    let had_candidates = !hits.is_empty();
    let hits: Vec<_> = hits
        .into_iter()
        .filter_map(|h| {
            if h.url.len() > 2048 {
                return None;
            }
            let url = validate_url_syntax(&h.url, false).ok()?;
            let mut row = json!({"title":h.title, "url":strip_tracking_params(&url).as_str(), "snippet":h.snippet});
            if let Some(date) = h.published_at {row["published_at"] = date.into();}
            if source == "alerts" {
                for key in ["effective_at", "expires_at"] {
                    row[key] = h.meta.get(key)?.clone();
                }
            }
            Some(row)
        })
        .take(limit)
        .collect();
    if had_candidates && hits.is_empty() {
        return Err(unavailable());
    }
    let provider = match source {
        // A block page or discarded links can look like an empty search.
        "web" if hits.is_empty() => return Err(unavailable()),
        "web" => "duckduckgo",
        _ => source,
    };
    let mut result = json!({"route":"loopback_socks5h","provider":provider,"hits":hits,
        "untrusted_source":true,"safety_notice":UNTRUSTED_DATA_NOTICE});
    if let Some(updated) = updated_at {
        result["updated_at"] = updated.into();
    }
    if result.to_string().len() > 60 * 1024 {
        return Err(unavailable());
    }
    Ok(result)
}

fn quoted(terms: &str) -> Result<String> {
    if terms.contains(['"', '\\']) || !terms.chars().any(char::is_alphanumeric) {
        return Err(invalid());
    }
    Ok(format!(r#""{terms}""#))
}

async fn search(args: Args, terms: &str, port: NonZeroU16) -> Result<Value> {
    let client = client(port)?;
    let limit = usize::from(args.limit);
    let source = args.source.as_str();
    match source {
        "web" | "records" => {
            let phrase;
            let terms = if source == "records" {
                phrase = quoted(terms)?;
                &phrase
            } else {
                terms
            };
            let response = client
                .post("https://html.duckduckgo.com/html/")
                .form(&[("q", terms)])
                .send()
                .await
                .map_err(|_| unavailable())?;
            web_report(response, limit).await
        }
        "arxiv" => report(
            "arxiv",
            archives::search_arxiv(&client, terms, limit)
                .await
                .map_err(|_| unavailable())?,
            limit,
            None,
        ),
        _ => {
            let url = private_catalog::request(source, terms, limit).ok_or_else(invalid)?;
            let response = client
                .get(url)
                .header(
                    "User-Agent",
                    concat!(
                        "local-studio-search/",
                        env!("CARGO_PKG_VERSION"),
                        " (",
                        env!("CARGO_PKG_REPOSITORY"),
                        ")"
                    ),
                )
                .send()
                .await
                .map_err(|_| unavailable())?;
            let body = bounded(response).await?;
            let hits = private_catalog::parse(source, terms, &body, chrono::Utc::now())
                .ok_or_else(unavailable)?;
            report(source, hits.hits, limit, hits.updated_at)
        }
    }
}

pub async fn run(args: Args) -> Result<()> {
    if std::io::stdin().is_terminal() {
        return Err(invalid());
    }
    let port = std::env::var_os("LSS_PRIVATE_TOR_PORT").unwrap_or_else(|| "9050".into());
    let port = port
        .to_str()
        .and_then(|p| p.parse().ok())
        .ok_or_else(invalid)?;
    let terms = query(std::io::stdin().lock())?;
    let output = search(args, &terms, port).await?;
    println!("{output}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn stdin_only_one_bounded_query() {
        assert_eq!(query("café\r\n".as_bytes()).unwrap(), "café");
        assert!(query("é".repeat(512).as_bytes()).is_ok());
        for bad in ["", "  ", "one\ntwo", "\0", &"é".repeat(513)] {
            assert!(query(bad.as_bytes()).is_err());
        }
        assert!(query([255].as_slice()).is_err());
    }

    #[test]
    fn only_quote_one_public_phrase() {
        for q in ["(202) 555-0100", "office@example.org", "17 Main Street"] {
            assert_eq!(quoted(q).unwrap(), format!("\"{q}\""));
        }
        assert!(quoted("A\" OR B").is_err());
    }

    #[tokio::test]
    async fn reject_oversize_and_unrecognized_pages() {
        let redirect = axum::http::Response::builder()
            .status(302)
            .header("Location", "https://example.org")
            .body("[]")
            .unwrap();
        assert!(bounded(redirect.into()).await.is_err());
        let response = |body: String| axum::http::Response::new(body).into();
        let html = r#"<div class="result"><a class="result__a" href="https://example.org/?utm_source=test">Evidence</a></div>"#;
        let out = web_report(response(html.into()), 1).await.unwrap();
        assert_eq!(out["hits"][0]["title"], "Evidence");
        assert!(!out.to_string().contains("utm_source"));
        assert!(
            web_report(response("<style>.no-results{}</style>".into()), 1)
                .await
                .is_err()
        );
        assert!(
            web_report(response(format!("{html}{}", "x".repeat(2_000_000))), 1)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unusable_web_results_do_not_look_like_a_successful_search() {
        let response = |body: String| axum::http::Response::new(body).into();
        let card = |path: &str| {
            format!(
                r#"<div class="result"><a class="result__a" href="https://example.org/{path}">Evidence</a></div>"#
            )
        };
        let rejected = card(&"x".repeat(2049));
        let error = web_report(response(rejected.clone()), 1).await.unwrap_err();
        assert_eq!(error.to_string(), unavailable().to_string());
        let mixed = rejected + &card("first") + &card("second");
        let out = web_report(response(mixed), 1).await.unwrap();
        assert_eq!(out["hits"].as_array().unwrap().len(), 1);
        assert_eq!(out["hits"][0]["url"], "https://example.org/first");
        assert_eq!(report("arxiv", vec![], 1, None).unwrap()["hits"], json!([]));
    }

    #[test]
    fn alert_times_survive_empty_and_populated_reports() {
        let now = "2026-12-21T12:00:00Z".parse().unwrap();
        let updated = "2026-12-21T11:58:00Z";
        let mut data = json!({"type":"FeatureCollection","updated":updated,"features":[]});
        let run = |data: &Value| {
            let out =
                private_catalog::parse("alerts", "1,2", &serde_json::to_vec(data).unwrap(), now)
                    .unwrap();
            report("alerts", out.hits, 1, out.updated_at).unwrap()
        };
        assert_eq!(run(&data)["updated_at"], updated);
        data["features"] = json!([{"id":"https://api.weather.gov/alerts/urn:oid:1",
            "properties":{"id":"urn:oid:1","status":"Actual","messageType":"Alert",
            "effective":"2026-12-21T11:00:00Z","expires":"2026-12-21T13:00:00Z",
            "severity":"Severe","event":"Wind","description":"Example"}}]);
        let result = run(&data);
        assert_eq!(result["updated_at"], updated);
        assert_eq!(
            result["hits"][0]["effective_at"],
            "2026-12-21T11:00:00+00:00"
        );
        assert_eq!(result["hits"][0]["expires_at"], "2026-12-21T13:00:00+00:00");
    }

    #[tokio::test]
    async fn only_send_hostname_to_loopback_on_refusal() {
        for (source, host, terms) in [
            ("web", "html.duckduckgo.com", "private-marker"),
            ("records", "html.duckduckgo.com", "office@example.org"),
            ("arxiv", "export.arxiv.org", "private-marker"),
            ("github", "api.github.com", "private-marker"),
            ("github_issues", "api.github.com", "repo:org/tool"),
            ("hf_models", "huggingface.co", "private-marker"),
            ("hf_datasets", "huggingface.co", "private-marker"),
            ("hf_spaces", "huggingface.co", "private-marker"),
            ("forum", "hn.algolia.com", "private-marker"),
            ("onion", "raw.githubusercontent.com", "private-marker"),
            ("news", "news.un.org", "private-marker"),
            ("places", "geocoding-api.open-meteo.com", "private-marker"),
            ("weather", "api.open-meteo.com", "0,0"),
            ("alerts", "api.weather.gov", "38,-77"),
            ("ip", "stat.ripe.net", "1.1.1.1"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = NonZeroU16::new(listener.local_addr().unwrap().port()).unwrap();
            let proxy = async {
                let (mut sock, _) = listener.accept().await.unwrap();
                assert_eq!(sock.read_u8().await.unwrap(), 5);
                let mut methods = vec![0; sock.read_u8().await.unwrap().into()];
                sock.read_exact(&mut methods).await.unwrap();
                assert_eq!(methods, [0]);
                sock.write_all(&[5, 0]).await.unwrap();
                let mut header = [0; 5];
                sock.read_exact(&mut header).await.unwrap();
                assert_eq!(header, [5, 1, 0, 3, host.len() as u8]);
                let mut name = vec![0; host.len()];
                sock.read_exact(&mut name).await.unwrap();
                assert_eq!(name, host.as_bytes());
                assert_eq!(sock.read_u16().await.unwrap(), 443);
                sock.write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0])
                    .await
                    .unwrap();
            };
            let request = search(
                Args {
                    source: source.into(),
                    limit: 1,
                },
                terms,
                port,
            );
            let ((), err) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(proxy, request)
            })
            .await
            .unwrap();
            assert_eq!(err.unwrap_err().to_string(), unavailable().to_string());
        }
    }
}

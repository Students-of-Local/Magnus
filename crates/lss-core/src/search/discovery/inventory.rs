//! Reuse only the publisher's compressed public index. Never store a query or result.
use super::{FetchedBody, LssError, Result, SearchHit, symbols};
use crate::{cache, config::NetworkConfig, http::ResolvedTransport, search::SearchOptions};
use base64::{Engine, engine::general_purpose::STANDARD};

pub(in crate::search) fn budget(
    opts: &SearchOptions,
    network: &NetworkConfig,
    transport: &ResolvedTransport,
) -> Option<usize> {
    if opts.no_cache
        || opts.private_mode
        || opts.use_tor
        || opts.use_proxy
        || network.private_mode
        || network.allow_private_urls
        || transport.private_mode
        || transport.via_tor
        || transport.proxy_url.is_some()
    {
        return None;
    }
    Some(network.max_body_bytes.min(2_000_000))
}

pub(super) async fn lookup(
    query: &str,
    limit: usize,
    reuse: Option<usize>,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    let invalid = || LssError::Upstream {
        provider: symbols::SOURCE.into(),
        message: "Unavailable or inconsistent public records.".into(),
    };
    let (_, root) = symbols::project(query).ok_or_else(invalid)?;
    let url = format!("{root}objects.inv");
    let key = cache::cache_key("docs-index-v1", &[&url]);
    if let Some(max) = reuse
        && let Some(encoded) = cache::get_cached::<String>(&key)
        && encoded.len() <= max.div_ceil(3) * 4
        && let Ok(bytes) = STANDARD.decode(encoded)
        && bytes.len() <= max
        && let Some(mut rows) = symbols::parse(query, &bytes, limit)
    {
        for hit in &mut rows {
            hit.meta.insert("index_cached".into(), true.into());
        }
        return Ok(rows);
    }
    let body = fetch(url.clone()).await.map_err(|_| invalid())?;
    // The bounded transport and the publisher parser enforce the network and
    // format limits. A storage budget cannot turn a fresh result into an error.
    if body.status != 200 || body.final_url != url {
        return Err(invalid());
    }
    let rows = symbols::parse(query, &body.bytes, limit).ok_or_else(invalid)?;
    if reuse.is_some_and(|max| body.bytes.len() <= max) {
        cache::put_cached(&key, &STANDARD.encode(&body.bytes), 3600);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::discovery::{pinpoint, search_with_index};
    use flate2::{Compression, write::ZlibEncoder};
    use std::{io::Write, process::Command};

    const URL: &str = "https://docs.python.org/3/objects.inv";
    const QUERY: &str = "Python math.isclose private-query-marker";

    fn body() -> FetchedBody {
        let mut bytes = b"# Sphinx inventory version 2\n# Project: Python\n# Version: 3.15\n# The remainder of this file is compressed using zlib.\n".to_vec();
        let mut z = ZlibEncoder::new(&mut bytes, Compression::fast());
        writeln!(z, "math.isclose py:function 1 library/math.html#$ -").unwrap();
        writeln!(z, "os.remove py:function 1 library/os.html#$ -").unwrap();
        z.finish().unwrap();
        // Equal encoded lengths at the limit and one byte below it.
        while !bytes.len().is_multiple_of(3) {
            let end = bytes.iter().position(|b| *b == b'3').unwrap();
            bytes.insert(end, b'0');
        }
        FetchedBody {
            bytes,
            final_url: URL.into(),
            status: 200,
            content_type: "application/octet-stream".into(),
        }
    }

    #[test]
    fn only_direct_public_searches_reuse_an_index() {
        let opts = SearchOptions::default();
        let net = NetworkConfig::default();
        let transport = ResolvedTransport {
            label: "direct".into(),
            proxy_url: None,
            via_tor: false,
            private_mode: false,
        };
        assert!(budget(&opts, &net, &transport).is_some());
        for private in [
            SearchOptions {
                no_cache: true,
                ..opts.clone()
            },
            SearchOptions {
                use_tor: true,
                ..opts.clone()
            },
            SearchOptions {
                private_mode: true,
                ..opts.clone()
            },
            SearchOptions {
                use_proxy: true,
                ..opts.clone()
            },
        ] {
            assert_eq!(budget(&private, &net, &transport), None);
        }
        for network in [
            NetworkConfig {
                private_mode: true,
                ..net.clone()
            },
            NetworkConfig {
                allow_private_urls: true,
                ..net.clone()
            },
        ] {
            assert_eq!(budget(&opts, &network, &transport), None);
        }
        for actual in [
            ResolvedTransport {
                private_mode: true,
                ..transport.clone()
            },
            ResolvedTransport {
                via_tor: true,
                ..transport.clone()
            },
            ResolvedTransport {
                proxy_url: Some("http://proxy.invalid".into()),
                ..transport.clone()
            },
        ] {
            assert_eq!(budget(&opts, &net, &actual), None);
        }
    }

    // A subprocess keeps both cache layers isolated from all other tests.
    #[tokio::test]
    async fn reuse_across_queries() {
        if std::env::var_os("LSS_RUN_INVENTORY_FIXTURE").is_none() {
            let dir = tempfile::tempdir().unwrap();
            let run = |phase: &str, disabled: &str| {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "search::discovery::inventory::tests::reuse_across_queries",
                    ])
                    .env("LSS_RUN_INVENTORY_FIXTURE", phase)
                    .env("LSS_CACHE_DIR", dir.path())
                    .env("LSS_NO_CACHE", disabled)
                    .status()
                    .unwrap();
                assert!(status.success(), "{phase}");
            };
            let now = || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            };
            run("uncached", "0");
            assert_eq!(dir.path().read_dir().unwrap().count(), 0);
            let before = now();
            run("cold", "0");
            let path = dir.path().join(format!(
                "{}.json",
                cache::cache_key("docs-index-v1", &[URL])
            ));
            let raw = std::fs::read(&path).unwrap();
            let mut env: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            assert!(
                (before + 3600..=now() + 3600).contains(&env["expires_at_unix"].as_u64().unwrap())
            );
            assert_eq!(env["payload"], STANDARD.encode(body().bytes));
            run("warm", "0");
            run("bypass", "1");
            assert_eq!(std::fs::read(&path).unwrap(), raw);
            env["expires_at_unix"] = 0.into();
            std::fs::write(&path, env.to_string()).unwrap();
            run("expired", "0");
            env["expires_at_unix"] = u64::MAX.into();
            env["payload"] = STANDARD.encode(b"corrupt").into();
            std::fs::write(&path, env.to_string()).unwrap();
            run("corrupt", "0");
            return;
        }
        let phase = std::env::var("LSS_RUN_INVENTORY_FIXTURE").unwrap();
        let len = body().bytes.len();
        let cap = Some(len);
        if phase == "uncached" {
            for limit in [None, Some(len - 1)] {
                let hits = lookup(QUERY, 1, limit, async |_| Ok(body())).await.unwrap();
                assert_eq!(
                    hits[0].url,
                    "https://docs.python.org/3/library/math.html#math.isclose"
                );
            }
            return;
        }
        if phase == "warm" {
            let lookup = pinpoint::plan("Python os.remove").unwrap();
            let rows = lookup
                .search_with_index(cap, async |_| panic!("unexpected fetch"))
                .await
                .unwrap();
            assert_eq!(
                rows[0].url,
                "https://docs.python.org/3/library/os.html#os.remove"
            );
            assert_eq!(rows[0].meta["index_cached"], true);
            assert!(
                super::lookup(QUERY, 1, Some(len - 1), async |_| Err(
                    LssError::BudgetExceeded {
                        resource: "fixture".into(),
                        limit: len - 1,
                    }
                ))
                .await
                .is_err()
            );
            assert!(
                super::lookup(QUERY, 1, None, async |_| Err(LssError::Upstream {
                    provider: "fixture".into(),
                    message: "offline".into()
                }))
                .await
                .is_err()
            );
            return;
        }
        if phase == "cold" {
            for invalid in [
                FetchedBody {
                    status: 403,
                    ..body()
                },
                FetchedBody {
                    final_url: "https://example.org/".into(),
                    ..body()
                },
                FetchedBody {
                    bytes: vec![1],
                    ..body()
                },
            ] {
                assert!(lookup(QUERY, 1, cap, async |_| Ok(invalid)).await.is_err());
            }
            assert!(
                lookup("NumPy math.isclose", 1, cap, async |_| Ok(FetchedBody {
                    final_url: "https://numpy.org/doc/stable/objects.inv".into(),
                    ..body()
                }))
                .await
                .is_err()
            );
        }
        let rows = search_with_index(cap, symbols::SOURCE, QUERY, 1, async |url| {
            assert_eq!(url, URL);
            let mut fresh = body();
            if phase == "bypass" {
                let pos = fresh.bytes.iter().position(|b| *b == b'3').unwrap();
                fresh.bytes[pos] = b'4';
            }
            Ok(fresh)
        })
        .await
        .unwrap();
        assert_eq!(rows[0].title, "math.isclose");
        assert!(!rows[0].meta.contains_key("index_cached"));
    }
}

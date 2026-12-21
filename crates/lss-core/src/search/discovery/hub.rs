//! Opt-in repository discovery. Tags describe associations supplied by the Hub.
use super::{SearchHit, Url, Value, clean, hit, json};
use regex::Regex;
use std::sync::LazyLock;

pub(super) const PREFIX: &str = "builtin:hf:";
const SAMPLE: usize = 30;
static PAPER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^arxiv:[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}$").unwrap());

pub(super) fn valid(kind: &str, query: &str) -> bool {
    matches!(kind, "models" | "datasets" | "spaces")
        && (!query.to_ascii_lowercase().starts_with("arxiv:") || PAPER.is_match(query))
}

pub(super) fn request(kind: &str, query: &str) -> String {
    let mut url = Url::parse("https://huggingface.co/api/").unwrap();
    url.path_segments_mut().unwrap().pop_if_empty().push(kind);
    let key = if PAPER.is_match(query) {
        "filter"
    } else {
        "search"
    };
    {
        let mut params = url.query_pairs_mut();
        params
            .append_pair(key, query)
            .append_pair("limit", &SAMPLE.to_string());
        for field in ["private", "tags", "createdAt", "gated"] {
            if field != "gated" || kind != "spaces" {
                params.append_pair("expand[]", field);
            }
        }
    }
    url.into()
}

fn repo_name(id: &str) -> bool {
    id.split('/').count() <= 2
        && !id.ends_with(".git")
        && id.split('/').all(|part| {
            !part.is_empty()
                && part.len() <= 96
                && !part.starts_with(['.', '-'])
                && !part.ends_with(['.', '-'])
                && !part.contains("--")
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
}

pub(super) fn parse(source: &str, kind: &str, query: &str, data: &Value) -> Option<Vec<SearchHit>> {
    let items = data.as_array()?;
    if items.len() > SAMPLE {
        return None;
    }
    let filter = PAPER.is_match(query);
    let mut rows = vec![];
    for item in items {
        if item["private"].as_bool()? {
            continue;
        }
        let id = item["id"].as_str()?;
        if !repo_name(id) {
            continue;
        }
        let tags = item["tags"]
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()?;
        if filter && !tags.contains(&query) {
            continue;
        }
        let mut papers = Vec::new();
        for tag in std::iter::once(query)
            .filter(|_| filter)
            .chain(tags.iter().copied())
        {
            if PAPER.is_match(tag) && !papers.contains(&tag) {
                papers.push(tag);
            }
            if papers.len() == 3 {
                break;
            }
        }
        let links: Vec<_> = papers
            .iter()
            .map(|t| format!("https://arxiv.org/abs/{}", &t[6..]))
            .collect();
        let (prefix, category) = match kind {
            "models" => ("", "model"),
            "datasets" => ("datasets/", "dataset"),
            "spaces" => ("spaces/", "space"),
            _ => return None,
        };
        let mut row = hit(
            source,
            category,
            id,
            format!("https://huggingface.co/{prefix}{id}"),
            &format!(
                "Hugging Face {category}. Check the repository card and any paper links before citing."
            ),
        )?;
        row.meta.insert("papers".into(), json!(links));
        if let Some(license) = tags.iter().find_map(|v| {
            v.strip_prefix("license:")
                .filter(|s| !s.is_empty() && s.len() <= 80 && clean(s, 80) == *s)
        }) {
            row.meta.insert("license".into(), json!(license));
        }
        let access = match &item["gated"] {
            Value::Bool(false) => "ungated",
            Value::Bool(true) => "gated",
            Value::String(s) if matches!(s.as_str(), "auto" | "manual") => "gated",
            _ => "unknown",
        };
        row.meta.insert("access".into(), json!(access));
        row.published_at = item["createdAt"]
            .as_str()
            .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
            .map(|v| v.to_rfc3339());
        let rank = if query.eq_ignore_ascii_case(id) {
            0
        } else if query.eq_ignore_ascii_case(id.rsplit('/').next()?) {
            1
        } else {
            2
        };
        rows.push((rank, row));
    }
    rows.sort_by_key(|(rank, _)| *rank);
    Some(rows.into_iter().map(|(_, row)| row).collect())
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;
    const SRC: &str = "builtin:hf:models";

    fn repo(id: &str) -> Value {
        json!({"id":id,"private":false,"tags":["license:mit","arxiv:2401.0111","arxiv:2402.0111","arxiv:2403.0111","arxiv:2404.0111","arxiv:2404.0111","arxiv:2401.1234?x"]})
    }

    #[test]
    fn name_lookup_keeps_the_first_three_distinct_paper_links() {
        let mut entry = repo("org/name");
        entry["tags"] = json!([
            "arxiv:2401.1111",
            "arxiv:2401.1111",
            "arxiv:2402.2222",
            "arxiv:2403.3333",
            "arxiv:2404.4444"
        ]);
        let rows = parse(SRC, "models", "name", &json!([entry])).unwrap();
        assert_eq!(
            rows[0].meta["papers"],
            json!([
                "https://arxiv.org/abs/2401.1111",
                "https://arxiv.org/abs/2402.2222",
                "https://arxiv.org/abs/2403.3333"
            ])
        );
    }

    #[test]
    fn hub_requests_limit_the_sample_and_ask_for_supported_fields() {
        for kind in ["models", "datasets", "spaces"] {
            for query in ["org/name", "arxiv:2401.1111"] {
                let url = Url::parse(&request(kind, query)).unwrap();
                let values = |key: &str| {
                    url.query_pairs()
                        .filter(|(k, _)| k == key)
                        .map(|(_, v)| v.into_owned())
                        .collect::<Vec<_>>()
                };
                assert_eq!(values("limit"), ["30"]);
                let mut expected = vec!["private", "tags", "createdAt"];
                if kind != "spaces" {
                    expected.push("gated");
                }
                assert_eq!(values("expand[]"), expected);
            }
        }
    }

    #[tokio::test]
    async fn upstream_failures_are_not_empty_searches() {
        use crate::error::LssError;
        for (status, redirect) in [(0, false), (503, false), (200, true)] {
            let error = search(SRC, "name", 5, async |url| {
                if status == 0 {
                    return Err(LssError::Config("transport detail".into()));
                }
                Ok(FetchedBody {
                    final_url: if redirect {
                        format!("{url}&changed=1")
                    } else {
                        url
                    },
                    status,
                    content_type: "application/json".into(),
                    bytes: b"[]".to_vec(),
                })
            })
            .await
            .unwrap_err();
            assert!(matches!(error, LssError::Upstream { provider, message }
                if provider==SRC && !message.contains("transport detail")));
        }
    }

    #[tokio::test]
    async fn paper_filter_is_checked_before_truncation_for_all_routes() {
        for (kind, path) in [
            ("models", "org/name"),
            ("datasets", "datasets/org/name"),
            ("spaces", "spaces/org/name"),
        ] {
            let source = format!("{PREFIX}{kind}");
            let q = "arxiv:2404.0111";
            assert!(plan(std::slice::from_ref(&source), q).unwrap());
            let mut entry = repo("org/name");
            entry["gated"] = json!("manual");
            let rows = search(&source, q, 1, async |url| {
                let parsed = Url::parse(&url).unwrap();
                assert_eq!(
                    parsed.origin().ascii_serialization(),
                    "https://huggingface.co"
                );
                assert_eq!(parsed.path(), format!("/api/{kind}"));
                assert!(parsed.query_pairs().any(|(k, v)| k == "filter" && v == q));
                assert!(!parsed.query_pairs().any(|(k, _)| k == "search"));
                let unrelated = json!({"id":"other","private":false,"tags":["arxiv:2404.01110"]});
                Ok(FetchedBody {
                    final_url: url,
                    status: 200,
                    content_type: "application/json".into(),
                    bytes: json!([unrelated, entry]).to_string().into_bytes(),
                })
            })
            .await
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].url, format!("https://huggingface.co/{path}"));
            let meta = &rows[0].meta;
            assert_eq!(meta["license"], "mit");
            assert_eq!(meta["access"], "gated");
            assert_eq!(
                meta["papers"],
                json!([
                    "https://arxiv.org/abs/2404.0111",
                    "https://arxiv.org/abs/2401.0111",
                    "https://arxiv.org/abs/2402.0111"
                ])
            );
        }
    }

    #[test]
    fn exact_names_first_in_bounded_public_sample() {
        let parse_rows = |v: &Value| parse(SRC, "models", "name", v);
        let mut hidden = repo("private");
        hidden["private"] = json!(true);
        let mut public = repo("name");
        public["gated"] = json!(false);
        let rows = parse_rows(&json!([
            repo("names"),
            hidden,
            repo("org/name"),
            repo("org/../a"),
            repo("a?x"),
            public
        ]))
        .unwrap();
        assert_eq!(
            rows.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
            ["name", "org/name", "names"]
        );
        assert_eq!(rows[0].meta["access"], "ungated");
        assert_eq!(rows[1].meta["access"], "unknown");
        assert!(parse_rows(&json!([])).unwrap().is_empty());
        assert!(parse_rows(&json!({"error":"failed"})).is_none());
        assert!(parse_rows(&json!([{"id":"name","tags":[]}])).is_none());
        assert_eq!(
            parse_rows(&Value::Array(vec![repo("name"); SAMPLE]))
                .unwrap()
                .len(),
            SAMPLE
        );
        assert!(parse_rows(&Value::Array(vec![repo("name"); SAMPLE + 1])).is_none());
        for bad in [
            "arxiv:2400.0123",
            "arxiv:2413.0123",
            "arxiv:2401.1234v1",
            "arxiv:2401.12345&x",
        ] {
            assert!(plan(&[SRC.into()], bad).is_err());
        }
        assert!(plan(&[SRC.into(), "github".into()], "abc").is_err());
        assert!(plan(&["builtin:hf:unknown".into()], "abc").is_err());
        assert!(!plan(&["builtin:frontier".into()], "abc").unwrap());
        let url = Url::parse(&request("models", "org/name&limit=90")).unwrap();
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == "search" && v == "org/name&limit=90")
        );
        assert_eq!(url.query_pairs().filter(|(k, _)| k == "limit").count(), 1);
    }
}

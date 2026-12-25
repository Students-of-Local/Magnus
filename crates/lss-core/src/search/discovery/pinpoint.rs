//! A precise public identifier may use one of frontier's six slots.
use super::{FetchedBody, LssError, Result, SearchHit, Value, hit, symbols};

const GITHUB: &str = "github-repository";

pub(in crate::search) struct Lookup {
    pub(in crate::search) source: &'static str,
    query: String,
}

fn hub_id(id: &str) -> bool {
    id.split('/').count() == 2
        && id.split('/').all(|s| {
            !s.is_empty()
                && s.len() <= 96
                && !s.starts_with(['.', '-'])
                && !s.ends_with(['.', '-'])
                && !s.contains("..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}

pub(super) fn github_id(id: &str) -> bool {
    let Some((owner, name)) = id.split_once('/') else {
        return false;
    };
    !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !matches!(name, "" | "." | "..")
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub(in crate::search) fn plan(q: &str) -> Option<Lookup> {
    if q.len() > 512 || q.contains(char::is_control) {
        return None;
    }
    let q = q.trim();
    let words: Vec<_> = q.split_whitespace().collect();
    let lower = q.to_ascii_lowercase();
    let mut candidates = Vec::new();
    let mut add = |source, query: String| candidates.push(Lookup { source, query });
    if let Some(name) = q.strip_suffix("公式サイト") {
        add("builtin:sites:ja", name.trim().into());
    }
    for ending in [" official website", " official site"] {
        if let Some(name) = lower.strip_suffix(ending) {
            add("builtin:sites:en", q[..name.len()].trim().into());
        }
    }
    let contains = |s: &str| words.iter().any(|w| w.eq_ignore_ascii_case(s));
    let projects: Vec<_> = ["Python", "numpy", "scipy", "pandas"]
        .into_iter()
        .filter(|p| contains(p))
        .collect();
    let dotted: Vec<_> = words
        .iter()
        .filter(|w| w.contains('.'))
        .filter_map(|w| symbols::query_name(w))
        .collect();
    let hostname = [
        "dns",
        "hostname",
        "domain",
        "hostnames",
        "domains",
        "nameserver",
    ]
    .iter()
    .any(|s| contains(s));
    if let [symbol] = dotted.as_slice()
        && !hostname
    {
        let prefix = symbol.split('.').next()?.to_ascii_lowercase();
        let inferred =
            matches!(prefix.as_str(), "numpy" | "scipy" | "pandas").then_some(prefix.as_str());
        let project = match projects.as_slice() {
            [] => inferred,
            [p] if inferred.is_none_or(|i| i.eq_ignore_ascii_case(p)) => Some(*p),
            _ => None,
        };
        if let Some(p) = project {
            add(symbols::SOURCE, format!("{p} {symbol}"));
        }
    }
    let ids: Vec<_> = words.iter().filter(|s| s.contains('/')).collect();
    let github = contains("github");
    let hub = contains("huggingface")
        || words
            .windows(2)
            .any(|p| p[0].eq_ignore_ascii_case("hugging") && p[1].eq_ignore_ascii_case("face"));
    if github && hub {
        return None;
    }
    if let [id] = ids.as_slice() {
        if [
            "ci/cd",
            "i/o",
            "tcp/ip",
            "client/server",
            "and/or",
            "train/test",
            "input/output",
            "read/write",
        ]
        .iter()
        .any(|w| id.eq_ignore_ascii_case(w))
        {
            return None;
        }
        let adjacent = |hints: &[&str]| {
            words.windows(2).any(|p| {
                hints.iter().any(|w| {
                    (p[1] == **id && p[0].eq_ignore_ascii_case(w))
                        || (p[0] == **id && p[1].eq_ignore_ascii_case(w))
                })
            })
        };
        if github
            && github_id(id)
            && adjacent(&[
                "github",
                "repository",
                "repo",
                "python",
                "rust",
                "typescript",
            ])
        {
            add(GITHUB, id.to_string());
        }
        if hub && hub_id(id) {
            let mut typed = false;
            for (kind, source) in [
                ("dataset", "builtin:hf:datasets"),
                ("model", "builtin:hf:models"),
                ("space", "builtin:hf:spaces"),
            ] {
                if contains(kind) || contains(&format!("{kind}s")) {
                    if !adjacent(&[
                        kind,
                        &format!("{kind}s"),
                        "huggingface",
                        "face",
                        "repository",
                        "repo",
                    ]) {
                        return None;
                    }
                    typed = true;
                    add(source, id.to_string());
                }
            }
            if !typed
                && (words.len() == 3 && lower.starts_with("hugging face ")
                    || words.len() == 2 && contains("huggingface"))
            {
                add("builtin:hf:models", id.to_string());
            }
        }
    }
    if candidates.len() != 1 {
        return None;
    }
    let lookup = candidates.pop()?;
    if lookup.source != GITHUB && !super::plan(&[lookup.source.into()], &lookup.query).ok()? {
        return None;
    }
    Some(lookup)
}

impl Lookup {
    #[cfg(test)]
    async fn search(
        &self,
        fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
    ) -> Result<Vec<SearchHit>> {
        self.search_with_index(None, fetch).await
    }

    pub(in crate::search) async fn search_with_index(
        &self,
        reuse: Option<usize>,
        fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
    ) -> Result<Vec<SearchHit>> {
        if self.source == GITHUB {
            let invalid = || LssError::Upstream {
                provider: GITHUB.into(),
                message: "Unavailable or inconsistent public repository.".into(),
            };
            let url = format!("https://api.github.com/repos/{}", self.query);
            let body = fetch(url.clone()).await.map_err(|_| invalid())?;
            if body.status != 200 || body.final_url != url {
                return Err(invalid());
            }
            let row: Value = serde_json::from_slice(&body.bytes).map_err(|_| invalid())?;
            let name = row["full_name"]
                .as_str()
                .filter(|id| id.eq_ignore_ascii_case(&self.query))
                .ok_or_else(invalid)?;
            if row["private"] != false || row["visibility"] != "public" {
                return Err(invalid());
            }
            return Ok(vec![
                hit(
                    GITHUB,
                    "repository",
                    name,
                    format!("https://github.com/{name}"),
                    "Public GitHub repository. Check its README and license.",
                )
                .ok_or_else(invalid)?,
            ]);
        }
        // The symbol parser compares full or project-relative names on dotted
        // lookups. Two matching definitions are enough to establish ambiguity.
        let mut rows = super::search_with_index(reuse, self.source, &self.query, 30, fetch).await?;
        rows.retain(|h| match self.source {
            symbols::SOURCE => true,
            "builtin:sites:ja" | "builtin:sites:en" => h.meta["partial"] == false,
            _ => h.title.eq_ignore_ascii_case(&self.query),
        });
        if rows.len() != 1 {
            rows.clear();
        }
        Ok(rows)
    }
}

pub(in crate::search) fn is_lookup(source: &str) -> bool {
    matches!(
        source,
        GITHUB
            | symbols::SOURCE
            | "builtin:hf:models"
            | "builtin:hf:datasets"
            | "builtin:hf:spaces"
            | "builtin:sites:en"
            | "builtin:sites:ja"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_repository_intent_from_slash_phrases_and_hosts() {
        for q in [
            "GitHub tokio-rs/tokio release notes",
            "tokio-rs/tokio GitHub repository",
            "tokio-rs/tokio repository on GitHub",
            "find GitHub repository tokio-rs/tokio",
        ] {
            assert_eq!(plan(q).unwrap().source, GITHUB);
        }
        for q in [
            "Hugging Face model CI/CD tutorial",
            "Hugging Face model training train/test split",
            "Hugging Face dataset processing before/after splits",
            "Python DNS lookup for example.com",
            "Python hostname example.org",
            "Python domain docs.python.org",
        ] {
            assert!(plan(q).is_none(), "{q}");
        }
        assert_eq!(
            plan("Python socket.gethostname").unwrap().source,
            symbols::SOURCE
        );
        assert_eq!(
            plan("Hugging Face team/repo model card").unwrap().source,
            "builtin:hf:models"
        );
    }

    #[test]
    fn identifies_precise_lookups_only() {
        for (q, source, term) in [
            (
                "scipy.signal.zoom_fft",
                symbols::SOURCE,
                "scipy scipy.signal.zoom_fft",
            ),
            (
                "NumPy numpy.take_along_axis reference",
                symbols::SOURCE,
                "numpy numpy.take_along_axis",
            ),
            (
                "pandas DataFrame.merge validate",
                symbols::SOURCE,
                "pandas DataFrame.merge",
            ),
            (
                "Hugging Face datasets org/name",
                "builtin:hf:datasets",
                "org/name",
            ),
            (
                "HuggingFace space org/name",
                "builtin:hf:spaces",
                "org/name",
            ),
            ("Hugging Face org/acme-4", "builtin:hf:models", "org/acme-4"),
            ("GitHub github/.github", GITHUB, "github/.github"),
            ("GitHub Python org/lib.py", GITHUB, "org/lib.py"),
            (
                "Python asyncio.wait_for() timeout",
                symbols::SOURCE,
                "Python asyncio.wait_for",
            ),
            (
                "NumPy numpy.linalg.solve()",
                symbols::SOURCE,
                "numpy numpy.linalg.solve",
            ),
            (
                "scipy.signal.zoom_fft()",
                symbols::SOURCE,
                "scipy scipy.signal.zoom_fft",
            ),
            ("Python 3.12 os.remove", symbols::SOURCE, "Python os.remove"),
            ("GitHub repo rust-lang/rust", GITHUB, "rust-lang/rust"),
            (
                "World Bank official website",
                "builtin:sites:en",
                "World Bank",
            ),
            (
                "東京国立博物館 公式サイト",
                "builtin:sites:ja",
                "東京国立博物館",
            ),
        ] {
            let lookup = plan(q).unwrap();
            assert_eq!((lookup.source, lookup.query.as_str()), (source, term));
        }
        for q in [
            "GitHub Actions CI/CD tutorial",
            "GitHub CI/CD",
            "GitHub and/or",
            "GitHub Hugging Face org/name",
            "Hugging Face GitHub org/name",
            "HuggingFace org/name GitHub",
            "github huggingface a/b",
            "github a/.",
            "github a/..",
            "github .a/b",
            "github a/a/b",
            "python things",
            "how to zip a file",
            "two scipy.foo scipy.bar",
            "Python asyncio.wait_for() os.remove",
            "Python domain example.org()",
            "Python os.remove(filename)",
            "Python os.remove()()",
            "NumPy scipy.zeros()",
            "org/repo",
            "github ../repo",
            "github a/b/c",
            "github a/b?redirect",
            "github a/b c/d",
            "github a/b official website",
            "hugging face model dataset a/b",
            "numpy scipy.zeros",
            "Hugging Face org/name dataset model",
            "GitHub a/%2e%2e",
            "公式サイト",
        ] {
            assert!(plan(q).is_none(), "{q}");
        }
    }

    fn body(url: String, data: Value) -> FetchedBody {
        FetchedBody {
            final_url: url,
            status: 200,
            content_type: "application/json".into(),
            bytes: serde_json::to_vec(&data).unwrap(),
        }
    }

    #[tokio::test]
    async fn one_exact_listing_required() {
        let site = serde_json::json!({"success":1,"entities":{"Q1":{"id":"Q1","type":"item","sitelinks":{"enwiki":{"site":"enwiki","title":"World Bank"}},
            "claims":{"P856":[{"rank":"normal","mainsnak":{"snaktype":"value","datatype":"url","property":"P856","datavalue":{"type":"string","value":"https://www.worldbank.org/"}}}]}}}});
        for (q, n) in [
            ("World Bank official site", 1),
            ("World Bank Group official site", 0),
        ] {
            let rows = plan(q)
                .unwrap()
                .search(async |url| Ok(body(url, site.clone())))
                .await
                .unwrap();
            assert_eq!(rows.len(), n);
        }
        let repo = serde_json::json!({"id":"a/m","private":false,"tags":[]});
        for n in 0..=2 {
            let rows = plan("Hugging Face model a/m")
                .unwrap()
                .search(async |url| Ok(body(url, Value::Array(vec![repo.clone(); n]))))
                .await
                .unwrap();
            assert_eq!(rows.len(), usize::from(n == 1));
        }
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        for ambiguous in [false, true] {
            let mut bytes=b"# Sphinx inventory version 2\n# Project: Python\n# Version: 3.15\n# The remainder of this file is compressed using zlib.\n".to_vec();
            let mut z = ZlibEncoder::new(&mut bytes, Compression::fast());
            writeln!(z, "os.remove py:function 1 library/os.html#$ -").unwrap();
            if ambiguous {
                writeln!(z, "os.remove py:function 1 library/other.html#$ -").unwrap();
            }
            z.finish().unwrap();
            for query in ["Python os.remove", "Python os.remove()"] {
                let rows = plan(query)
                    .unwrap()
                    .search(async |url| {
                        assert_eq!(url, "https://docs.python.org/3/objects.inv");
                        Ok(FetchedBody {
                            bytes: bytes.clone(),
                            ..body(url, Value::Null)
                        })
                    })
                    .await
                    .unwrap();
                assert_eq!(rows.len(), usize::from(!ambiguous));
                if !ambiguous {
                    assert_eq!(rows[0].source, symbols::SOURCE);
                }
            }
        }
    }

    #[tokio::test]
    async fn fixed_requests_and_response_identity() {
        let repo = plan("GitHub Foo/lib please").unwrap();
        let public = serde_json::json!({"full_name":"foo/Lib","private":false,"visibility":"public","html_url":"https://other.example"});
        let rows = repo
            .search(async |url| {
                assert_eq!(url, "https://api.github.com/repos/Foo/lib");
                Ok(body(url, public.clone()))
            })
            .await
            .unwrap();
        assert_eq!(rows[0].url, "https://github.com/foo/Lib");
        for (key, value) in [
            ("private", Value::Bool(true)),
            ("full_name", "other/lib".into()),
            ("visibility", "internal".into()),
        ] {
            let mut row = public.clone();
            row[key] = value;
            assert!(repo.search(async |url| Ok(body(url, row))).await.is_err());
        }
        assert!(
            repo.search(async |_| Ok(body("https://other.example".into(), public)))
                .await
                .is_err()
        );
        let hub = plan("Hugging Face model a/m unrelated").unwrap();
        let rows = hub
            .search(async |url| {
                assert!(url.starts_with("https://huggingface.co/api/models?search=a%2Fm&"));
                assert!(!url.contains("unrelated"));
                Ok(body(
                    url,
                    serde_json::json!([{"id":"foo/a-m","private":false,"tags":[]}]),
                ))
            })
            .await
            .unwrap();
        assert!(rows.is_empty());
        for (q, prefix) in [
            (
                "Python os.remove unrelated",
                "https://docs.python.org/3/objects.inv",
            ),
            (
                "World Bank official website",
                "https://www.wikidata.org/w/api.php?",
            ),
        ] {
            assert!(
                plan(q)
                    .unwrap()
                    .search(async |url| {
                        assert!(
                            url.starts_with(prefix)
                                && !url.contains("unrelated")
                                && !url.contains("official")
                        );
                        Ok(body(url, Value::Null))
                    })
                    .await
                    .is_err()
            );
        }
    }
}

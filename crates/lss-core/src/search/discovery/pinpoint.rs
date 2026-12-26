//! A precise public identifier may use one of frontier's six slots.
use super::{FetchedBody, LssError, Result, SearchHit, Value, hit, symbols};

const GITHUB: &str = "github-repository";

pub(in crate::search) struct Lookup {
    pub(in crate::search) source: &'static str,
    query: String,
    // Minimum English name length. The listing supplies the actual word boundary.
    min_prefix: Option<usize>,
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

fn slash_idiom(id: &str) -> bool {
    const IDIOMS: &str = "search/replace find/replace encode/decode encrypt/decrypt upload/download login/logout open/close start/stop before/after on/off true/false yes/no up/down import/export request/response push/pull build/test dev/prod http/https ui/ux ci/cd i/o tcp/ip client/server and/or train/test input/output read/write";
    IDIOMS
        .split_ascii_whitespace()
        .any(|term| id.eq_ignore_ascii_case(term))
}

// A plain two-word topic is not an owner/name pair. Accept explicit attribution,
// a GitHub handle, or a mixed-case owner with an internal capital (BurntSushi).
fn repository_request(words: &[&str]) -> Option<String> {
    let words = match words {
        [verb, rest @ ..]
            if verb.eq_ignore_ascii_case("find") || verb.eq_ignore_ascii_case("show") =>
        {
            rest
        }
        _ => words,
    };
    let [host, kind, rest @ ..] = words else {
        return None;
    };
    if !host.eq_ignore_ascii_case("github")
        || !matches!(
            kind.to_ascii_lowercase().as_str(),
            "repo" | "repository" | "project"
        )
    {
        return None;
    }
    let rest = match rest {
        [prep, rest @ ..] if prep.eq_ignore_ascii_case("for") => rest,
        _ => rest,
    };
    // Keep the explicit @ spelling available for accounts named like topics.
    let keyword = |word: &str, terms: &str| {
        terms
            .split_ascii_whitespace()
            .any(|t| word.eq_ignore_ascii_case(t))
    };
    const OPERATIONS: &str =
        "sort filter group order rank search find list browse sorted grouped ranked filtered";
    const TOPICS: &str = "api apis extension extensions plugins plugin code snippets label license labels licenses example examples sample samples guide guides docs tutorial tutorials migration projects repositories alternatives libraries tools template templates integration support issues stars language";
    const HOSTS_AND_LANGUAGES: &str = "github gitlab bitbucket codeberg sourceforge huggingface javascript typescript powershell html css python webassembly";
    // An internal lower-to-upper-to-lower transition distinguishes a compound
    // handle from an initialism or a product ending in one (VSCode, OpenAI).
    let compound = |owner: &str| {
        owner.as_bytes().windows(3).any(|w| {
            w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase() && w[2].is_ascii_lowercase()
        })
    };
    let id = match rest {
        [id] => id.to_string(),
        [name, by, owner]
            if by.eq_ignore_ascii_case("by")
                && (owner.starts_with('@')
                    || (!keyword(name, OPERATIONS)
                        && !keyword(name, TOPICS)
                        && !keyword(owner, TOPICS))) =>
        {
            format!("{}/{name}", owner.strip_prefix('@').unwrap_or(owner))
        }
        [owner, name]
            if owner.starts_with('@')
                || (compound(owner)
                    && !keyword(owner, HOSTS_AND_LANGUAGES)
                    && !keyword(name, TOPICS)) =>
        {
            format!("{}/{name}", owner.strip_prefix('@').unwrap_or(owner))
        }
        _ => return None,
    };
    (github_id(&id) && !slash_idiom(&id)).then_some(id)
}

fn institution(q: &str, words: &[&str]) -> Option<Lookup> {
    if let Some((lang, _)) = super::sites::museum(words) {
        let source = match lang {
            "es" => "builtin:sites:es",
            "fr" => "builtin:sites:fr",
            "it" => "builtin:sites:it",
            _ => return None,
        };
        return Some(Lookup {
            source,
            query: q.into(),
            min_prefix: None,
        });
    }
    if let [name] = words
        && ["博物館", "美術館", "図書館", "大学", "研究所"]
            .iter()
            .any(|suffix| name.strip_suffix(suffix).is_some_and(|p| !p.is_empty()))
        && name
            .chars()
            .all(|c| matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ' | '一'..='鿿' | 'ー' | '々'))
    {
        return Some(Lookup {
            source: "builtin:sites:ja",
            query: q.into(),
            min_prefix: None,
        });
    }
    if !(2..=12).contains(&words.len())
        || !q.bytes().all(|b| b.is_ascii_alphabetic() || b == b' ')
        || !words[0].starts_with(char::is_uppercase)
        || words
            .iter()
            .any(|w| matches!(*w, "OR" | "AND" | "NOT" | "or" | "and"))
    {
        return None;
    }
    let named = |s: &&str| s.starts_with(char::is_uppercase);
    let mut nouns = words.iter().enumerate().filter(|(_, w)| {
        super::sites::ENGLISH_NOUNS
            .split_ascii_whitespace()
            .any(|n| n == **w)
    });
    let end = if let Some((i, _)) = nouns.next() {
        if nouns.next().is_some() || !words[..i].iter().all(named) {
            return None;
        }
        let mut end = i + 1;
        if matches!(words.get(end), Some(&"of" | &"for")) {
            end += 1;
            if words.get(end) == Some(&"the") {
                end += 1;
            }
            if !words.get(end).is_some_and(named) {
                return None;
            }
            end += 1;
        }
        if end == 1 {
            return None;
        }
        end
    } else if (3..=6).contains(&words[0].len())
        && words[0].bytes().all(|b| b.is_ascii_uppercase())
        && words.len() >= 3
        && words[1..].iter().all(|w| w.starts_with(char::is_lowercase))
        && words[1..]
            .iter()
            .any(|w| matches!(*w, "data" | "dataset" | "datasets" | "statistics"))
    {
        1
    } else {
        return None;
    };
    Some(Lookup {
        source: "builtin:sites:en",
        query: q.into(),
        min_prefix: (end < words.len()).then(|| words[..end].join(" ").len()),
    })
}

#[cfg(test)]
pub(in crate::search) fn plan(q: &str) -> Option<Lookup> {
    plan_for(q, true)
}

pub(in crate::search) fn plan_for(q: &str, infer_sites: bool) -> Option<Lookup> {
    if q.len() > 512 || q.contains(char::is_control) {
        return None;
    }
    let q = q.trim();
    let words: Vec<_> = q.split_whitespace().collect();
    let lower = q.to_ascii_lowercase();
    let mut candidates = Vec::new();
    let mut add = |source, query: String| {
        candidates.push(Lookup {
            source,
            query,
            min_prefix: None,
        })
    };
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
    let repository = github.then(|| repository_request(&words)).flatten();
    if let [id] = ids.as_slice() {
        if slash_idiom(id) {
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
            && (repository.as_deref() == Some(**id)
                || adjacent(&[
                    "github",
                    "repository",
                    "repo",
                    "python",
                    "rust",
                    "typescript",
                ]))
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
    if ids.is_empty()
        && let Some(id) = repository
    {
        add(GITHUB, id);
    }
    if candidates.is_empty() && infer_sites && !github && !hub && projects.is_empty() {
        candidates.push(institution(q, &words)?);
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
    pub(in crate::search) fn for_slot(&self, source: &str) -> Option<&Self> {
        (source == "hn").then_some(self)
    }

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
        let prefix = self
            .min_prefix
            .filter(|_| !rows.iter().any(|h| h.meta["partial"] == false));
        rows.retain(|h| match self.source {
            symbols::SOURCE => true,
            s if s.starts_with(super::sites::PREFIX) => {
                let n = h.title.len();
                h.meta["partial"] == false
                    || prefix.is_some_and(|min| {
                        n >= min
                            && self.query.as_bytes().get(n) == Some(&b' ')
                            && self.query[..n].eq_ignore_ascii_case(&h.title)
                    })
            }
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
    ) || source.starts_with(super::sites::PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn natural_repository_requests_use_one_confirmed_public_record() {
        let q = "GitHub repository for BurntSushi ripgrep";
        let sources = crate::search::frontier::plan(&["builtin:frontier".into()], q).unwrap();
        assert_eq!(sources.len(), 6);
        assert_eq!(sources.iter().filter(|s| s.as_str() == "hn").count(), 1);
        let lookup = plan(q).unwrap();
        assert_eq!(lookup.source, GITHUB);
        let mut calls = 0;
        let rows=lookup.search(async |url|{
            calls+=1;
            assert_eq!(url,"https://api.github.com/repos/BurntSushi/ripgrep");
            Ok(body(url,serde_json::json!({"full_name":"BurntSushi/ripgrep","private":false,"visibility":"public"})))
        }).await.unwrap();
        assert_eq!(calls, 1);
        assert_eq!(rows[0].url, "https://github.com/BurntSushi/ripgrep");
        assert!(lookup.search(async |url| Ok(body(url,serde_json::json!({"full_name":"other/ripgrep","private":false,"visibility":"public"})))).await.is_err());
        for q in [
            "find GitHub repo for tokio-rs/tokio",
            "GitHub project tokio by tokio-rs",
            "Show GitHub repository for @tokio-rs tokio",
        ] {
            assert_eq!(plan(q).unwrap().query, "tokio-rs/tokio");
        }
        for q in [
            "GitHub repo for JavaScript examples",
            "GitHub repo for GitLab migration",
            "GitHub repo for before/after",
            "GitHub project for on/off",
            "GitHub repo for CD by CI",
            "GitHub repo for sort by stars",
            "GitHub project for filter by language",
            "GitHub repository for machine learning",
            "GitHub repo for Rust examples",
            "GitHub repo for CI/CD",
            "GitHub repo for @owner ..",
            "GitHub repo for @owner @name",
            "GitHub repository for BurntSushi ripgrep or alternatives",
            "GitHub repo for OpenAI model Hugging Face",
            "GitHub repo for @owner a/b",
        ] {
            assert!(plan(q).is_none(), "{q}");
        }
    }

    #[test]
    fn attributed_accounts_override_topic_words_but_grouping_stays_broad() {
        for query in [
            "GitHub project for search by @owner",
            "GitHub project for @owner search",
        ] {
            let lookup = plan(query).unwrap();
            assert_eq!(lookup.source, GITHUB);
            assert_eq!(lookup.query, "owner/search");
        }
        for query in [
            "GitHub repo for VSCode extensions",
            "GitHub repo for OpenAI API",
            "GitHub repo for search/replace",
            "GitHub project for encode/decode",
            "GitHub repo for issues by label",
            "GitHub repository for repositories by license",
            "GitHub repo for TypeScript starter",
            "GitHub repo for OpenAI starter",
        ] {
            assert!(plan(query).is_none(), "{query}");
        }
    }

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
    async fn one_museum_request_rejects_competing_matches_and_preserves_failure() {
        let full = "Museo Nacional del Puerto";
        let short = "Museo del Puerto";
        let lookup = plan(full).unwrap();
        let item = |id: &str, title: &str| {
            serde_json::json!({"id":id,"type":"item",
            "sitelinks":{"eswiki":{"site":"eswiki","title":title}},
            "claims":{
                "P1448":[{"type":"statement","rank":"preferred","mainsnak":{"property":"P1448",
                    "snaktype":"value","datatype":"monolingualtext","datavalue":{"type":"monolingualtext",
                    "value":{"text":full,"language":"es"}}}}],
                "P856":[{"rank":"normal","mainsnak":{"property":"P856","snaktype":"value",
                    "datatype":"url","datavalue":{"type":"string","value":"https://example.org/"}}}]
            }})
        };
        let mut data = serde_json::json!({"success":1,"entities":{"Q1":item("Q1",short)}});
        let mut calls = 0;
        let hits = lookup
            .search(async |url| {
                calls += 1;
                let request = url::Url::parse(&url).unwrap();
                let params: std::collections::HashMap<_, _> = request.query_pairs().collect();
                assert_eq!(request.host_str(), Some("www.wikidata.org"));
                assert_eq!(params["sites"], "eswiki");
                assert_eq!(
                    params["titles"],
                    "Museo Nacional del Puerto|Museo del Puerto|Nacional del Puerto|Museo Nacional"
                );
                Ok(body(url, data.clone()))
            })
            .await
            .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(hits.len(), 1);
        data["entities"]["Q2"] = item("Q2", full);
        assert!(
            lookup
                .search(async |url| Ok(body(url, data.clone())))
                .await
                .unwrap()
                .is_empty()
        );
        data["entities"]["Q1"]["claims"]["P1448"] = serde_json::json!([]);
        let hits = lookup
            .search(async |url| Ok(body(url, data)))
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, full);
        assert!(!hits[0].meta.contains_key("name_record_url"));
        assert!(
            lookup
                .search(async |url| Ok(body(url, serde_json::json!({"error":{}}))))
                .await
                .is_err()
        );
    }

    #[test]
    fn local_museum_names_require_a_distinct_language() {
        for (name, source) in [
            ("Museo Nacional del Puerto", "builtin:sites:es"),
            ("Museo de Bellas Artes", "builtin:sites:es"),
            ("Musée du Fleuve", "builtin:sites:fr"),
            ("Galleria degli Artisti", "builtin:sites:it"),
            ("Museo Nazionale di Roma", "builtin:sites:it"),
        ] {
            assert_eq!(plan(name).map(|p| p.source), Some(source), "{name}");
            assert!(plan_for(name, false).is_none());
            assert!(is_lookup(source));
        }
        for name in [
            "Museo Aurora",
            "Museo del Río",
            "Museo Nacional",
            "Museo Nacional di Roma",
            "Museo Nacional Di Roma",
            "Museo Nacional DEGLI Artisti",
            "Musée Du",
            "Musée du Порт",
            "Musée du Pоrt",
            "Musée Du Port Museum",
            "Galleria Della",
            "Musée Nacional del Puerto",
            "Musée du Port OR Musée du Quai",
            "Musée en ligne",
            "Musée En Ligne",
            "Musée National En Ligne",
            "Musée National EN LIGNE",
            "Museo Nacional En Línea",
            "Galleria Nazionale Online",
            "Musée Ouvert Maintenant",
            "Musée du Port site:example.org",
            "Galleria di Python",
            "Museo de ab/cd",
        ] {
            assert!(plan(name).is_none(), "{name}");
        }
    }

    #[test]
    fn institution_names_route_without_a_site_operator() {
        for (q, source) in [
            ("National Gallery of Art", "builtin:sites:en"),
            ("Galleria Borghese Museum", "builtin:sites:en"),
            ("Library of Congress American Memory", "builtin:sites:en"),
            ("Pacific Bank annual report", "builtin:sites:en"),
            ("XYZ rainfall data", "builtin:sites:en"),
            ("京都国立博物館", "builtin:sites:ja"),
        ] {
            assert_eq!(plan(q).map(|l| l.source), Some(source), "{q}");
        }
    }

    #[test]
    fn software_libraries_do_not_trigger_institution_search() {
        for q in [
            "Python Standard Library",
            "NumPy Library",
            "Pandas Library",
            "SciPy Library",
        ] {
            assert!(plan(q).is_none(), "{q}");
        }
        assert_eq!(plan("NumPy numpy.zeros").unwrap().source, symbols::SOURCE);
    }

    #[test]
    fn inference_requires_a_public_unambiguous_name() {
        for q in [
            "museum near me",
            "Library",
            "Bank of",
            "National Bank OR University",
            "Ocean Museum and Sky Gallery",
            "Museum of art",
            "JSON data",
            "ABC XYZ data",
            "a@b.org Museum",
            "a/b Museum",
            "Lake Museum -site:example.org",
            "博物館",
            "東京゠大学",
            "GitHub Sample Library",
            "Hugging Face Library",
            "FAQ: Lake Museum",
        ] {
            assert!(plan(q).is_none(), "{q}");
        }
    }

    #[tokio::test]
    async fn institution_slot_keeps_only_a_full_or_unique_prefix_listing() {
        let q = "Hill Museum Summer Program";
        let lookup = plan(q).unwrap();
        let slots = crate::search::frontier::plan(&["builtin:frontier".into()], q).unwrap();
        let routed: Vec<_> = slots
            .iter()
            .map(|s| lookup.for_slot(s).map_or(s.as_str(), |p| p.source))
            .collect();
        assert_eq!(routed.len(), 6);
        assert_eq!(routed.iter().filter(|s| **s == lookup.source).count(), 1);
        assert!(!routed.contains(&"hn"));
        let response = |titles: &[&str]| {
            let mut entities = serde_json::json!({});
            for (i, title) in titles.iter().enumerate() {
                let id = format!("Q{}", i + 1);
                entities[&id] = serde_json::json!({
                    "id":id, "type":"item", "sitelinks":{"enwiki":{"site":"enwiki","title":title}},
                    "claims":{"P856":[{"rank":"normal","mainsnak":{"property":"P856","snaktype":"value",
                        "datatype":"url","datavalue":{"type":"string","value":format!("https://museum{i}.org/")}}}]}
                });
            }
            serde_json::json!({"success":1,"entities":entities})
        };
        let mut calls = vec![];
        let rows = lookup
            .search(async |url| {
                calls.push(url.clone());
                Ok(body(url, response(&["Hill Museum", "Summer Program"])))
            })
            .await
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("https://www.wikidata.org/w/api.php?"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Hill Museum");
        assert_eq!(rows[0].meta["partial"], true);
        assert_eq!(
            rows[0].meta["record_url"],
            "https://www.wikidata.org/wiki/Q1#P856"
        );
        for titles in [
            vec!["Summer Program"],
            vec!["Hill Museum", "Hill Museum"],
            vec![q, q],
        ] {
            assert!(
                lookup
                    .search(async |url| Ok(body(url, response(&titles))))
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        let school = plan("New York University tuition").unwrap();
        for (name, n) in [("New York", 0), ("New York University", 1)] {
            let hits = school
                .search(async |url| Ok(body(url, response(&[name]))))
                .await
                .unwrap();
            assert_eq!(hits.len(), n);
            assert!(hits.iter().all(|h| h.meta["partial"] == true));
        }
        let multi = plan("University of New Mexico tuition").unwrap();
        let title = "University of New Mexico";
        for (titles, n) in [(vec![title], 1), (vec!["University of New", title], 0)] {
            let hits = multi
                .search(async |url| Ok(body(url, response(&titles))))
                .await
                .unwrap();
            assert_eq!(hits.len(), n);
        }
        let exact = lookup
            .search(async |url| Ok(body(url, response(&["Hill Museum", q]))))
            .await
            .unwrap();
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].meta["partial"], false);
        assert!(
            lookup
                .search(async |url| Ok(body(url, serde_json::json!({}))))
                .await
                .is_err()
        );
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

//! Search one Wikipedia edition for articles explicitly linked to another.
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;
use serde::Deserialize;
use serde_json::json;
use url::Url;

const PREFIX: &str = "builtin:wiki:";
pub(super) const LANGS: &str =
    "ar bn cs da de el en es fa fi fr he hi hu id it ja ko nl no pl pt ro ru sv th tr uk ur vi zh";

pub(crate) fn selected(raw: &[String]) -> bool {
    raw.iter()
        .any(|s| s.trim().to_ascii_lowercase().starts_with(PREFIX))
}

#[derive(Copy, Clone)]
pub(super) struct Pair {
    from: &'static str,
    to: &'static str,
}

pub(super) fn plan(raw: &[String], query: &str) -> Result<Option<Pair>> {
    if !selected(raw) {
        return Ok(None);
    }
    let invalid = || LssError::InvalidArgument {
        field: "sources".into(),
        message: format!(
            "Use builtin:wiki:FROM:TO alone with a public topic and two different codes from {LANGS}."
        ),
    };
    if raw.len() != 1 || !query.chars().any(char::is_alphanumeric) {
        return Err(invalid());
    }
    let source = raw[0].trim().to_ascii_lowercase();
    let (from, to) = source[PREFIX.len()..].split_once(':').ok_or_else(invalid)?;
    if from == to {
        return Err(invalid());
    }
    let code = |s: &str| {
        LANGS
            .split_whitespace()
            .find(|&lang| lang == s)
            .ok_or_else(invalid)
    };
    Ok(Some(Pair {
        from: code(from)?,
        to: code(to)?,
    }))
}

#[derive(Deserialize)]
struct Batch {
    batchcomplete: bool,
    #[serde(default)]
    query: Pages,
    error: Option<serde_json::Value>,
    warnings: Option<serde_json::Value>,
}
#[derive(Deserialize, Default)]
struct Pages {
    pages: Vec<Page>,
}
#[derive(Deserialize)]
struct Page {
    index: usize,
    title: String,
    #[serde(default)]
    langlinks: Vec<Link>,
}
#[derive(Deserialize)]
struct Link {
    lang: String,
    title: String,
}

fn failed() -> LssError {
    LssError::Upstream {
        provider: "wikipedia".into(),
        message: "Incomplete language links or invalid Wikipedia response.".into(),
    }
}

fn article(lang: &str, title: &str) -> Result<String> {
    if title.trim().is_empty()
        || matches!(title, "." | "..")
        || sanitize_external_text(title, 512) != title
    {
        return Err(failed());
    }
    let slug: String =
        url::form_urlencoded::byte_serialize(title.replace(' ', "_").as_bytes()).collect();
    Ok(format!("https://{lang}.wikipedia.org/wiki/{slug}"))
}

impl Pair {
    pub(super) fn request(self, query: &str, limit: usize) -> Url {
        let mut url =
            Url::parse(&format!("https://{}.wikipedia.org/w/api.php", self.from)).unwrap();
        url.query_pairs_mut().extend_pairs([
            ("action", "query"),
            ("format", "json"),
            ("formatversion", "2"),
            ("generator", "search"),
            ("gsrsearch", query),
            ("gsrlimit", &limit.clamp(10, 30).to_string()),
            ("prop", "langlinks"),
            ("lllang", self.to),
            ("lllimit", "50"),
        ]);
        url
    }

    pub(super) fn parse(self, body: FetchedBody, limit: usize) -> Result<Vec<SearchHit>> {
        let batch: Batch = serde_json::from_slice(&body.bytes).map_err(|_| failed())?;
        if body.status != 200
            || !batch.batchcomplete
            || batch.error.is_some()
            || batch.warnings.is_some()
        {
            return Err(failed());
        }
        let mut pages = batch.query.pages;
        pages.sort_by_key(|p| p.index);
        if pages.len() > limit.clamp(10, 30)
            || pages.first().is_some_and(|p| p.index == 0)
            || pages.windows(2).any(|w| w[0].index == w[1].index)
        {
            return Err(failed());
        }
        let mut hits = Vec::new();
        for page in pages {
            let [link] = page.langlinks.as_slice() else {
                if page.langlinks.is_empty() {
                    continue;
                }
                return Err(failed());
            };
            if link.lang != self.to {
                return Err(failed());
            }
            let origin = article(self.from, &page.title)?;
            hits.push(SearchHit {
                title: link.title.clone(),
                url: article(self.to, &link.title)?,
                snippet: format!(
                    "{} ({}) → {} ({})",
                    page.title, self.from, link.title, self.to
                ),
                source: format!("{PREFIX}{}:{}", self.from, self.to),
                category: "encyclopedia".into(),
                score: 0.,
                author: None,
                published_at: None,
                decisions: Default::default(),
                meta: [
                    ("origin_url".into(), json!(origin)),
                    ("origin_title".into(), json!(page.title)),
                ]
                .into(),
            });
        }
        Ok(hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(data: serde_json::Value) -> Result<Vec<SearchHit>> {
        let pair = plan(&["builtin:wiki:en:ja".into()], "museum")?.unwrap();
        pair.parse(
            FetchedBody {
                bytes: serde_json::to_vec(&data).unwrap(),
                status: 200,
                final_url: String::new(),
                content_type: "application/json".into(),
            },
            5,
        )
    }

    #[test]
    fn one_fixed_edition_and_encoded_topic() {
        let source = "builtin:wiki:en:ja".to_owned();
        let pair = plan(std::slice::from_ref(&source), "museum")
            .unwrap()
            .unwrap();
        let url = pair.request("museum &lllang=de", 5);
        assert_eq!(url.host_str(), Some("en.wikipedia.org"));
        assert_eq!(url.query_pairs().filter(|(k, _)| k == "lllang").count(), 1);
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == "gsrsearch" && v == "museum &lllang=de")
        );
        for (requested, expected) in [(9, 10), (10, 10), (11, 11), (29, 29), (30, 30), (31, 30)] {
            let url = pair.request("museum", requested);
            assert!(
                url.query_pairs()
                    .any(|(k, v)| k == "gsrlimit" && v == expected.to_string())
            );
            assert!(url.query_pairs().any(|(k, v)| k == "lllang" && v == "ja"));
        }
        assert!(plan(&[source, "web".into()], "museum").is_err());
        for codes in ["en:en", "xx:ja", "en:ja:de", "de.example:ja", "en:"] {
            assert!(plan(&[format!("{PREFIX}{codes}")], "museum").is_err());
        }
    }

    #[test]
    fn link_by_language_and_rank_not_response_order() {
        let hits = parse(json!({"batchcomplete":true,"query":{"pages":[
            {"index":3,"title":"Tokyo","langlinks":[{"lang":"ja","title":"東京都"}]},
            {"index":2,"title":"No link"},
            {"index":1,"title":"A & B","langlinks":[{"lang":"ja","title":"博物館/資料","url":"https://example.org"}]}
        ]}})).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "博物館/資料");
        assert_eq!(
            hits[0].meta["origin_url"],
            "https://en.wikipedia.org/wiki/A_%26_B"
        );
        assert!(hits[0].url.starts_with("https://ja.wikipedia.org/wiki/"));
        assert!(hits[0].url.contains("%2F"));
    }

    #[test]
    fn missing_is_distinct_from_incomplete() {
        assert!(parse(json!({"batchcomplete":true})).unwrap().is_empty());
        let sample = |n| json!({"batchcomplete":true,"query":{"pages":(1..=n).map(|i| json!({"index":i,"title":"x"})).collect::<Vec<_>>()}});
        assert!(parse(sample(10)).is_ok());
        assert!(parse(sample(11)).is_err());
        for data in [
            json!({"batchcomplete":true,"query":null}),
            json!({"batchcomplete":false}),
            json!({"batchcomplete":true,"query":{"pages":[{"index":0,"title":"x"}]}}),
            json!({"batchcomplete":true,"query":{"pages":[{"index":1,"title":"x"},{"index":1,"title":"y"}]}}),
            json!({"continue":{"llcontinue":"next"}}),
            json!({"batchcomplete":true,"error":{"code":"bad"}}),
            json!({"batchcomplete":true,"query":{"pages":[{"index":1,"title":"A","langlinks":[{"lang":"de","title":"B"}]}]}}),
        ] {
            assert!(parse(data).is_err());
        }
    }
}

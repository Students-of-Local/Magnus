//! Keep the requested identifier, returned record and publisher PDF together.
use super::*;
use crate::http::{note_retry_after_headers, pace_host};
use regex::Regex;
use std::sync::LazyLock;
use std::time::Duration;

static ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}(?:v[1-9][0-9]{0,8})?$").unwrap()
});
static LEGACY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[A-Za-z][A-Za-z.\-]{0,48}/[0-9]{2}(?:0[1-9]|1[0-2])[0-9]{3}(?:v[1-9][0-9]{0,8})?$",
    )
    .unwrap()
});

// Only a standalone number or a marked identifier, never a decimal in prose.
pub(in crate::search) fn lookup(q: &str) -> Option<(&str, bool)> {
    let mut found = None;
    let mut marker = false;
    let mut words = q.split_whitespace().peekable();
    let mut first = true;
    while let Some(word) = words.next() {
        let word = word
            .trim_start_matches(['(', '[', '{', '"', '“', '\'', '‘', '«'])
            .trim_end_matches([
                ')', ']', '}', '"', '”', '.', ',', ';', '!', '?', ':', '\'', '’', '»',
            ]);
        let prefixed = word
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("arxiv:"))
            && word.len() > 6;
        let candidate = if prefixed { &word[6..] } else { word };
        if ID.is_match(candidate) {
            if found.is_some() || !(prefixed || marker || first && words.peek().is_none()) {
                return None;
            }
            found = Some((
                candidate,
                words.peek().is_none() && (first || (marker && q.split_whitespace().count() == 2)),
            ));
        } else if prefixed || marker && candidate.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        marker = word.eq_ignore_ascii_case("arxiv") || word.eq_ignore_ascii_case("arxiv:");
        first = false;
    }
    found
}

fn same_id(expected: &str, actual: &str) -> bool {
    actual == expected
        || (!expected.contains('v')
            && actual
                .split_once('v')
                .is_some_and(|(base, _)| base == expected))
}

fn endpoint(query: &str, limit: usize) -> String {
    let args = if let Some((id, _)) = lookup(query) {
        format!("id_list={id}&max_results=1")
    } else {
        format!(
            "search_query=all:{}&start=0&max_results={}",
            urlencoding_component(query),
            limit.clamp(1, 25)
        )
    };
    format!("https://export.arxiv.org/api/query?{args}")
}

fn invalid() -> LssError {
    LssError::Upstream {
        provider: "arxiv".into(),
        message: "Unavailable or inconsistent arXiv feed.".into(),
    }
}

pub(super) async fn search(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = endpoint(query, limit);
    pace_host(
        "export.arxiv.org",
        Duration::from_secs(3),
        Duration::from_secs(5),
    )
    .await?;
    let mut response = client.get(&url).send().await.map_err(|_| invalid())?;
    if response.status().as_u16() != 200 || response.url().as_str() != url {
        note_retry_after_headers("export.arxiv.org", response.headers());
        return Err(LssError::Upstream {
            provider: "arxiv".into(),
            message: format!("Unexpected response (HTTP {}).", response.status().as_u16()),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        if bytes.len() + chunk.len() > 2_000_000 {
            return Err(invalid());
        }
        bytes.extend_from_slice(&chunk);
    }
    parse(
        std::str::from_utf8(&bytes).map_err(|_| invalid())?,
        limit,
        lookup(query).map(|v| v.0),
    )
}

fn path_id<'a>(url: &'a str, kind: &str) -> Option<&'a str> {
    let path = url
        .strip_prefix("https://arxiv.org/")
        .or_else(|| url.strip_prefix("http://arxiv.org/"))?;
    let id = path.strip_prefix(kind)?;
    (ID.is_match(id) || LEGACY.is_match(id)).then_some(id)
}

pub(super) fn parse(xml: &str, limit: usize, expected: Option<&str>) -> Result<Vec<SearchHit>> {
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )
    .map_err(|_| invalid())?;
    let root = doc.root_element();
    let ns = root.tag_name().namespace();
    if !root.has_tag_name("feed") || !matches!(ns, None | Some("http://www.w3.org/2005/Atom")) {
        return Err(invalid());
    }
    let mut hits = Vec::new();
    for entry in root
        .children()
        .filter(|n| n.has_tag_name("entry") && n.tag_name().namespace() == ns)
    {
        let field = |tag: &str| {
            entry
                .children()
                .find(|n| n.has_tag_name(tag) && n.tag_name().namespace() == ns)
                .and_then(|n| n.text())
                .map(str::trim)
        };
        let mut ids = entry
            .children()
            .filter(|n| n.has_tag_name("id") && n.tag_name().namespace() == ns);
        let identity = ids.next().ok_or_else(invalid)?;
        if ids.next().is_some()
            || identity.children().count() != 1
            || !identity.first_child().is_some_and(|n| n.is_text())
        {
            return Err(invalid());
        }
        let id = identity
            .text()
            .and_then(|s| path_id(s.trim(), "abs/"))
            .ok_or_else(invalid)?;
        if expected.is_some_and(|wanted| !same_id(wanted, id) || !hits.is_empty()) {
            return Err(invalid());
        }
        let text = |s: &str, n| {
            sanitize_external_text(&s.split_whitespace().collect::<Vec<_>>().join(" "), n)
        };
        let title = text(field("title").unwrap_or_default(), 240);
        if title.is_empty() {
            return Err(invalid());
        }
        let mut meta = BTreeMap::new();
        for link in entry
            .children()
            .filter(|n| n.has_tag_name("link") && n.tag_name().namespace() == ns)
        {
            if link.attribute("type") == Some("application/pdf")
                && let Some(href) = link.attribute("href")
                && path_id(href, "pdf/") == Some(id)
            {
                meta.insert(
                    "pdf_url".into(),
                    Value::from(format!("https://arxiv.org/pdf/{id}")),
                );
            }
        }
        let author = entry
            .children()
            .find(|n| n.has_tag_name("author") && n.tag_name().namespace() == ns)
            .and_then(|a| {
                a.children()
                    .find(|n| n.has_tag_name("name") && n.tag_name().namespace() == ns)
            })
            .and_then(|n| n.text())
            .map(|s| text(s, 200));
        hits.push(SearchHit {
            title,
            url: format!("https://arxiv.org/abs/{id}"),
            snippet: text(field("summary").unwrap_or_default(), 500),
            source: "arxiv".into(),
            category: "paper".into(),
            published_at: field("published").map(|s| text(s, 64)),
            author,
            score: 0.,
            decisions: Default::default(),
            meta,
        });
        if expected.is_none() && hits.len() >= limit {
            break;
        }
    }
    hits.truncate(limit);
    Ok(hits)
}

pub(in crate::search) fn project(
    mut hits: Vec<SearchHit>,
    filters: &crate::search::operators::ParsedQuery,
) -> Vec<SearchHit> {
    if filters.filetype.as_deref() != Some("pdf") {
        return hits;
    }
    hits.retain_mut(|h| {
        let Some(pdf) = h.meta.get("pdf_url").and_then(Value::as_str) else {
            return false;
        };
        let abstract_url = std::mem::replace(&mut h.url, pdf.into());
        h.meta
            .insert("abstract_url".into(), Value::from(abstract_url));
        true
    });
    hits
}

pub(in crate::search) fn exact(hit: &SearchHit, id: &str) -> bool {
    hit.source.split('+').any(|s| s == "arxiv")
        && path_id(&hit.url, "abs/")
            .or_else(|| path_id(&hit.url, "pdf/"))
            .is_some_and(|actual| same_id(id, actual))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{frontier, operators::ParsedQuery};

    fn feed(id: &str, pdf: &str) -> String {
        format!(
            r#"<a:feed xmlns:a="http://www.w3.org/2005/Atom">
          <a:entry><a:id>http://arxiv.org/abs/{id}</a:id>
          <a:title>Earth &amp;
          Moon</a:title><a:summary>Orbital motion</a:summary>
          <a:author><a:name>Ada</a:name></a:author>
          <a:link type="application/pdf" href="{pdf}"/></a:entry></a:feed>"#
        )
    }

    #[test]
    fn prose_quotes_and_colons_cannot_conceal_conflicting_versions() {
        let query = "arXiv:1706.03762v1: explain the architecture";
        assert!(endpoint(query, 1).contains("id_list=1706.03762v1"));
        assert_eq!(
            frontier::plan(&["builtin:frontier".into()], query).unwrap()[5],
            "arxiv"
        );
        for cited in [
            "'arXiv:1706.03762v2'",
            "‘arXiv:1706.03762v2’",
            "«arXiv:1706.03762v2»",
        ] {
            for q in [
                format!("Compare arXiv:1706.03762v1 with {cited}."),
                format!("Compare {cited} with arXiv:1706.03762v1."),
            ] {
                assert!(lookup(&q).is_none());
                assert!(!endpoint(&q, 1).contains("id_list="));
            }
        }
    }

    #[test]
    fn keep_official_metadata_regardless_of_arrival_order() {
        let id = "1706.03762v1";
        let official = parse(&feed(id, "https://arxiv.org/pdf/1706.03762v1"), 1, None)
            .unwrap()
            .remove(0);
        let mut other = official.clone();
        other.source = "web".into();
        other.meta.clear();
        other.snippet = "A much longer third-party excerpt about a different revision. ".repeat(4);
        for order in [[&official, &other], [&other, &official]] {
            let mut by_key = std::collections::HashMap::new();
            for h in order {
                crate::search::add_source_hits(&mut by_key, vec![h.clone()], false, None);
            }
            assert_eq!(by_key.len(), 1);
            for q in ["arxiv:1706.03762", "earth"] {
                let mut hits = crate::search::rank_hits(q, by_key.clone(), false);
                frontier::order(q, &mut hits);
                assert_eq!(hits[0].source, "arxiv+web");
                assert_eq!(hits[0].meta, official.meta);
                assert_eq!(hits[0].snippet, official.snippet);
            }
        }
    }

    #[test]
    fn paper_duplicates_do_not_displace_scoped_records() {
        let paper = parse(&feed("1706.03762v1", ""), 1, None).unwrap().remove(0);
        for source in ["law:us", "local:notes"] {
            let mut scoped = paper.clone();
            scoped.source = source.into();
            scoped.snippet = "Scoped excerpt".into();
            scoped.meta.clear();
            for order in [[&paper, &scoped], [&scoped, &paper]] {
                let lists = order.map(|h| vec![h.clone()]).to_vec();
                let hits = crate::search::fuse_rrf_for_query("earth", lists, false);
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].source, format!("{source}+arxiv"));
                assert_eq!(hits[0].snippet, scoped.snippet);
                assert_eq!(hits[0].meta, scoped.meta);
            }
        }
    }

    #[test]
    fn route_only_an_unambiguous_identifier() {
        let sources = ["builtin:frontier".into()];
        for q in [
            "1706.03762",
            "arXiv:1706.03762",
            "ARXIV: 1706.03762",
            "arxiv 1706.03762",
        ] {
            assert_eq!(frontier::plan(&sources, q).unwrap(), ["arxiv"]);
            assert!(endpoint(q, 10).ends_with("?id_list=1706.03762&max_results=1"));
        }
        for q in [
            "Explain arXiv:1706.03762v1.",
            "Read (arXiv:1706.03762v1), please",
            "See [arXiv 1706.03762v1].",
        ] {
            assert_eq!(lookup(q), Some(("1706.03762v1", false)));
            assert!(endpoint(q, 1).contains("id_list=1706.03762v1"));
            assert_eq!(frontier::plan(&sources, q).unwrap().len(), 6);
        }
        for suffix in [
            "arXiv 1706.03762v2.",
            "arxiv:1706.03762v2",
            "arxiv 1706.03762v0",
            "arxiv 1706.03762/v",
        ] {
            assert!(lookup(&format!("Compare arXiv:1706.03762v1 with {suffix}")).is_none());
        }
        let filtered = ParsedQuery::parse("arXiv:1706.03762 filetype:pdf", &[], &[], None);
        assert_eq!(
            frontier::plan(&sources, &filtered.clean_query).unwrap(),
            ["arxiv"]
        );
        assert!(endpoint(&filtered.clean_query, 5).contains("id_list=1706.03762"));
        assert!(!frontier::selected(&["github".into()]));
        let q = "medical dataset arXiv:0704.1234v2 for research";
        assert_eq!(lookup(q), Some(("0704.1234v2", false)));
        let planned = frontier::plan(&sources, q).unwrap();
        assert_eq!(planned.len(), 6);
        assert_eq!(planned[5], "arxiv");
        for q in [
            "speed 1706.03762",
            "0000.1234",
            "9913.1234",
            "1706.12345v0",
            "arxiv:1706.12345v",
            "arxiv:1706.12345&x=9",
            "xarxiv:1706.12345",
            "arxiv:1706.12345 1706.12346",
            "arxiv:1706.12345 arxiv:1706.12346",
        ] {
            assert_eq!(lookup(q), None, "{q}");
        }
        assert!(endpoint("earth & moon", 50).contains("%26"));
    }

    #[test]
    fn require_matching_identity_and_publisher_pdf() {
        let id = "1706.03762v2";
        let xml = feed(id, "https://arxiv.org/pdf/1706.03762v2");
        for bad in [
            "<html/>",
            "<feed>",
            "<feed xmlns='urn:wrong'/>",
            &feed("bad", ""),
        ] {
            assert!(parse(bad, 5, None).is_err());
        }
        for extra in [
            "<!--split-->0",
            "<t>0</t>",
            "</a:id><a:id>https://arxiv.org/abs/1706.03762v4",
        ] {
            assert!(
                parse(
                    &xml.replace("</a:id>", &format!("{extra}</a:id>")),
                    5,
                    Some(id)
                )
                .is_err()
            );
        }
        let filters = |q| ParsedQuery::parse(q, &[], &[], None);
        for (q, path) in [
            ("arxiv:1706.03762", "abs"),
            ("arxiv:1706.03762 ext:pdf", "pdf"),
            ("arxiv:1706.03762 filetype:pdf", "pdf"),
        ] {
            let records = project(parse(&xml, 5, Some(id)).unwrap(), &filters(q));
            assert_eq!(records[0].url, format!("https://arxiv.org/{path}/{id}"));
            assert_eq!(
                records[0].meta["pdf_url"],
                format!("https://arxiv.org/pdf/{id}")
            );
            if path == "pdf" {
                assert_eq!(
                    records[0].meta["abstract_url"],
                    format!("https://arxiv.org/abs/{id}")
                );
            }
        }
        for wrong in ["1706.03762v1", "1706.03763"] {
            assert!(parse(&xml, 5, Some(wrong)).is_err());
        }
        assert_eq!(
            parse(&feed("hep-th/9901001v1", ""), 1, None).unwrap().len(),
            1
        );
        for pdf in [
            "https://arxiv.org/pdf/1706.03762",
            "https://arxiv.org/pdf/1706.03762v3",
            "https://arxiv.org/pdf/1706.03763v2",
            "https://user@arxiv.org/pdf/1706.03762v2",
            "https://arxiv.org.evil.org/pdf/1706.03762v2",
            "https://arxiv.org/pdf/1706.03762v2?q",
            "https://arxiv.org/pdf/1706.03762v2#ref",
        ] {
            let records = parse(&feed(id, pdf), 1, Some(id)).unwrap();
            assert!(!records[0].meta.contains_key("pdf_url"));
            let records = project(records, &filters("ext:pdf"));
            assert!(records.is_empty());
        }
        let hits = parse(&xml, 5, Some("1706.03762")).unwrap();
        assert_eq!(hits[0].title, "Earth & Moon");
        assert_eq!(hits[0].author.as_deref(), Some("Ada"));
        let abstract_url = hits[0].url.clone();
        let mut hits = project(hits, &filters("filetype:pdf"));
        assert_eq!(hits[0].meta["abstract_url"], abstract_url);
        assert_eq!(hits[0].url, "https://arxiv.org/pdf/1706.03762v2");
        for (query, ok) in [
            ("filetype:pdf intitle:earth site:arxiv.org", true),
            ("ext:pdf", true),
            ("ext:mp3", false),
            ("-site:arxiv.org", false),
            ("intitle:venus", false),
        ] {
            assert_eq!(
                ParsedQuery::parse(query, &[], &[], None).matches_hit(&hits[0]),
                ok
            );
        }
        let query = "research arxiv:1706.03762";
        let mut unrelated = hits[0].clone();
        unrelated.title = query.into();
        unrelated.source = "other".into();
        hits.insert(0, unrelated);
        frontier::order(query, &mut hits);
        assert_eq!(hits[0].source, "arxiv");
    }
}

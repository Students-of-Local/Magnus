//! Discover local codes by state. Only query a publisher after resolving its ID.
use super::law_sites::SITES;
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;
use scraper::{ElementRef, Html, Selector};
use std::collections::BTreeMap;

const DIRECTORY: &str = "https://www.icccodesolutions.org/text-library/";
const ECODE: &str = "https://ecode360.com/";
const AMERICAN: &str = "https://codelibrary.amlegal.com/codes/";

fn bad(message: &str) -> LssError {
    LssError::InvalidArgument {
        field: "local".into(),
        message: message.into(),
    }
}
fn unavailable() -> LssError {
    LssError::Upstream {
        provider: "local".into(),
        message: "Cannot verify the local code response. Check the city's or county's own site."
            .into(),
    }
}
fn select(s: &str) -> Selector {
    Selector::parse(s).expect("static selector")
}
fn text(e: ElementRef, n: usize) -> String {
    sanitize_external_text(
        &e.text()
            .flat_map(str::split_whitespace)
            .collect::<Vec<_>>()
            .join(" "),
        n,
    )
}
fn page(body: FetchedBody, url: &str) -> Result<Html> {
    if body.status != 200 || body.final_url != url {
        return Err(unavailable());
    }
    let raw = std::str::from_utf8(&body.bytes).map_err(|_| unavailable())?;
    if !raw.contains("</html>") {
        return Err(unavailable());
    }
    Ok(Html::parse_document(raw))
}
fn ecode(url: &str) -> Option<&str> {
    let id = url.strip_prefix(ECODE)?;
    ((6..=16).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && id.as_bytes()[0].is_ascii_uppercase()
        && id.bytes().any(|c| c.is_ascii_digit()))
    .then_some(id)
}
fn supported(url: &str) -> bool {
    ecode(url).is_some()
        || url
            .strip_prefix(AMERICAN)
            .and_then(|s| s.strip_suffix("/latest/overview"))
            .is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= 96
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            })
}

type Index = Vec<(String, String, String)>;

fn directory(body: FetchedBody, state: &str) -> Result<Index> {
    let dom = page(body, DIRECTORY)?;
    let state_block = select(&format!("div.state.{state}"));
    let mut blocks = dom.select(&state_block);
    let block = blocks.next().ok_or_else(unavailable)?;
    if blocks.next().is_some()
        || block.select(&select("div.state")).next().is_some()
        || block
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|e| e.value().classes().any(|c| c == "state"))
        || !block
            .select(&select("a.stateAnchor"))
            .map(|e| e.attr("id"))
            .eq([Some(state)])
    {
        return Err(unavailable());
    }
    let links = select(".codeLink");
    let counties = select(".codeCounty");
    let mut records = Vec::new();
    for row in block.select(&select(".listItem")) {
        let mut anchors = row.select(&links);
        let a = anchors.next().ok_or_else(unavailable)?;
        if anchors.next().is_some() {
            return Err(unavailable());
        }
        let name = text(a, 160);
        let county = row
            .select(&counties)
            .next()
            .map(|e| text(e, 120))
            .unwrap_or_default();
        let url = a.attr("href").unwrap_or("");
        if name.is_empty() {
            return Err(unavailable());
        } else {
            records.push((
                name,
                county,
                if supported(url) {
                    url.to_owned()
                } else {
                    String::new()
                },
            ));
        }
    }
    if records.len() != block.select(&links).count()
        || block
            .select(&select(".listItem .listItem"))
            .next()
            .is_some()
        || !records.iter().any(|r| !r.2.is_empty())
    {
        return Err(unavailable());
    }
    Ok(records)
}
fn resolve(records: Index, state: &str, place: &str, keyword: bool) -> Result<Vec<SearchHit>> {
    let q = place.to_lowercase();
    let mut matches = Vec::new();
    let mut exact_count = 0;
    for (name, county, url) in records {
        let id = ecode(&url);
        let lower = name.to_lowercase();
        let exact = lower == q
            || lower.split_once(" of ").is_some_and(|(kind, p)| {
                matches!(
                    kind,
                    "city"
                        | "town"
                        | "borough"
                        | "township"
                        | "village"
                        | "county"
                        | "municipality"
                        | "parish"
                ) && p == q
            })
            || id.is_some_and(|s| s.eq_ignore_ascii_case(place));
        if !exact {
            continue;
        }
        exact_count += 1;
        if !supported(&url) {
            continue;
        }
        let mut meta = BTreeMap::from([
            ("jurisdiction".into(), name.clone().into()),
            ("state".into(), state.into()),
            ("county".into(), county.clone().into()),
            ("directory".into(), DIRECTORY.into()),
            ("verified_in_force".into(), false.into()),
        ]);
        if let Some(id) = id {
            meta.insert("publisher_id".into(), id.into());
        }
        let hit = SearchHit {
            title: format!("{name}, {state} {county}"),
            url,
            snippet:
                "Publisher directory lead only. Check the government site and later ordinances."
                    .into(),
            source: format!("local:{}", state.to_ascii_lowercase()),
            category: "legal_locator".into(),
            published_at: None,
            author: None,
            meta,
            score: 0.0,
            decisions: BTreeMap::new(),
        };
        matches.push(hit);
    }
    if keyword && (exact_count != 1 || matches.len() != 1 || ecode(&matches[0].url).is_none()) {
        return Err(bad(
            "Find the place without keywords first. Choose one matching eCode360 publisher_id and use ID | terms. Some publishers support links only.",
        ));
    }
    if matches.is_empty() && exact_count > 0 {
        return Err(bad(
            "Publisher unsupported. Check the municipal or county website.",
        ));
    }
    Ok(matches)
}

fn sections(
    body: FetchedBody,
    url: &str,
    place: &SearchHit,
    terms: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let doc = page(body, url)?;
    let id = ecode(&place.url).ok_or_else(unavailable)?;
    let header = doc
        .select(&select("body#searchResults"))
        .next()
        .ok_or_else(unavailable)?;
    let containers = select("#searchResultsPageContainer");
    let mut groups = header.select(&containers);
    let info = groups.next().ok_or_else(unavailable)?;
    if groups.next().is_some() {
        return Err(unavailable());
    }
    let expected = format!(
        "{}, {}",
        place.meta["jurisdiction"].as_str().unwrap_or(""),
        place.meta["state"].as_str().unwrap_or("")
    );
    if header.attr("data-cust-id") != Some(id)
        || header.attr("data-customer-name") != Some(expected.as_str())
        || info.attr("data-query") != Some(terms)
        || info.attr("data-scope") != Some("code")
    {
        return Err(unavailable());
    }
    let count = info
        .attr("data-total-result-count")
        .and_then(|n| n.parse::<usize>().ok())
        .ok_or_else(unavailable)?;
    // A nested card would let the outer jurisdiction inherit a different title or snippet.
    if info
        .select(&select(".resultPaper .resultPaper"))
        .next()
        .is_some()
    {
        return Err(unavailable());
    }
    let label = select(".resultTitleLine a.titleLink");
    let excerpt = select(".resultSnippetLine");
    let mut hits = vec![];
    for row in info.select(&select("section.resultPaper[data-type=code]")) {
        if row.attr("data-cust-id") != Some(id) {
            continue;
        }
        let Some(a) = row.select(&label).next() else {
            continue;
        };
        let Some(href) = a.attr("href").filter(|h| Some(*h) == row.attr("data-url")) else {
            continue;
        };
        let Some(n) = href
            .split(['?', '#'])
            .next()
            .and_then(|p| p.strip_prefix('/'))
        else {
            continue;
        };
        if n.is_empty()
            || n.len() > 16
            || !n.bytes().all(|b| b.is_ascii_digit())
            || !href.ends_with(&format!("#{n}"))
        {
            continue;
        }
        let title = text(a, 220).replace(" .", ".");
        if title.is_empty() {
            continue;
        }
        let mut hit = place.clone();
        hit.meta.insert("code_portal".into(), hit.url.into());
        hit.url = format!("{ECODE}{n}#{n}");
        hit.title = format!("{expected} | {title}");
        hit.category = "legal_lead".into();
        hit.snippet = row
            .select(&excerpt)
            .next()
            .map(|e| text(e, 460))
            .unwrap_or_default();
        hits.push(hit);
        if hits.len() >= limit {
            break;
        }
    }
    if (count == 0) != hits.is_empty() {
        return Err(unavailable());
    }
    Ok(hits)
}

pub(super) async fn search<F: Future<Output = Result<FetchedBody>>>(
    source: &str,
    query: &str,
    limit: usize,
    reuse: Option<usize>,
    fetch: impl Fn(String) -> F,
) -> Result<Vec<SearchHit>> {
    let code = source.strip_prefix("local:").unwrap_or_default();
    if code == "us" || !SITES.iter().any(|s| s.0 == code) {
        return Err(bad("Use local: and a US state or DC postal code."));
    }
    let (place, terms) = query
        .split_once('|')
        .map_or((query, None), |(p, t)| (p, Some(t.trim())));
    let place = place.trim();
    if place.is_empty()
        || place.len() > 160
        || terms.is_some_and(|s| s.is_empty() || s.len() > 240 || s.contains('|'))
    {
        return Err(bad(
            "Use a place name, or a single place | short public phrase.",
        ));
    }
    let state = code.to_ascii_uppercase();
    let key = reuse.map(|cap| {
        crate::cache::cache_key("city-index-v3", &[DIRECTORY, &state, &cap.to_string()])
    });
    let records = if let Some(rows) = key.as_deref().and_then(crate::cache::get_cached::<Index>) {
        rows
    } else {
        let body = fetch(DIRECTORY.into()).await.map_err(|_| unavailable())?;
        let rows = directory(body, &state)?;
        if let Some(key) = key {
            crate::cache::put_cached(&key, &rows, 3600);
        }
        rows
    };
    let mut choices = resolve(records, &state, place, terms.is_some())?;
    if let Some(t) = terms {
        let place = choices.pop().ok_or_else(unavailable)?;
        let url = format!(
            "{}/search?query={}&scope=code",
            place.url,
            urlencoding_component(t)
        );
        return sections(
            fetch(url.clone()).await.map_err(|_| unavailable())?,
            &url,
            &place,
            t,
            limit,
        );
    }
    choices.truncate(limit);
    Ok(choices)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn page_at(url: String, html: &str) -> Result<FetchedBody> {
        Ok(FetchedBody {
            final_url: url,
            status: 200,
            content_type: "text/html".into(),
            bytes: format!("<html>{html}</html>").into_bytes(),
        })
    }
    fn index(extra: &str) -> String {
        format!(
            r#"<div class="state PA"><a class=stateAnchor id=PA></a>
        <div class=listItem><a class=codeLink href="https://ecode360.com/AA1234">Borough of Alpha</a><div class=codeCounty>Washington County</div></div>
        <div class=listItem><a class=codeLink href="https://ecode360.com.bad/XX9999">Alpha Hills</a></div>{extra}</div>
        <div class="state NJ"><a class=stateAnchor id=NJ></a><div class=listItem><a class=codeLink href="https://ecode360.com/BB1234">City of Alpha</a></div></div>"#
        )
    }
    fn results() -> String {
        let row = |id: &str| {
            format!(
                r#"<section class=resultPaper data-type=code data-cust-id="{id}" data-url="/123?searchId=7#123"><h2 class=resultTitleLine><a class=titleLink href="/123?searchId=7#123">§ 1 Noise</a></h2><div class=resultSnippetLine>Quiet hours.</div></section>"#
            )
        };
        format!(
            r#"<body id=searchResults data-cust-id=AA1234 data-customer-name="Borough of Alpha, PA"><div id=searchResultsPageContainer data-scope=code data-total-result-count=2 data-query="A &amp; B">{}{}</div></body>"#,
            row("BB1234")
                .replace("Quiet hours.", "Wrong town.")
                .replace("Noise", "Other"),
            row("AA1234")
        )
    }

    #[tokio::test]
    async fn verify_state_before_query_and_keep_only_matching_sections() {
        let find = |url: String| async move {
            if url == DIRECTORY {
                return page_at(url, &index(""));
            }
            assert_eq!(
                url,
                "https://ecode360.com/AA1234/search?query=A+%26+B&scope=code"
            );
            page_at(url, &results())
        };
        let dirs = search("local:pa", "Alpha", 10, None, find).await.unwrap();
        assert!(
            search("local:pa", "Alph", 10, None, find)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].meta["county"], "Washington County");
        for query in ["Alpha | A & B", "AA1234 | A & B"] {
            let rows = search("local:pa", query, 3, None, find).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].url, "https://ecode360.com/123#123");
            assert_eq!(rows[0].meta["verified_in_force"], false);
            assert_eq!(rows[0].snippet, "Quiet hours.");
            assert!(rows[0].title.ends_with("Noise"));
        }
    }

    #[tokio::test]
    async fn ambiguity_and_wrong_ids_stop_at_the_directory() {
        for query in ["Alpha | private", "BB1234 | private"] {
            let err=search("local:pa",query,1,None,|url|async move {
                assert_eq!(url,DIRECTORY);
                page_at(url,&index(r#"<div class=listItem><a class=codeLink href="https://ecode360.com/XY1234">Township of Alpha</a></div>"#))
            }).await.unwrap_err();
            assert!(!err.to_string().contains("private"));
        }
        assert!(
            search("local:xx", "Alpha", 1, None, |_| async { panic!() })
                .await
                .is_err()
        );
        for wrong in [
            results().replace("AA1234", "BB1234"),
            results().replace("/123?", "//other.invalid/123?"),
            results().replace(", PA", ", NJ"),
            "unavailable".into(),
        ] {
            assert!(
                search("local:pa", "Alpha | A & B", 10, None, |u| {
                    let wrong = &wrong;
                    async move {
                        if u == DIRECTORY {
                            page_at(u, &index(""))
                        } else {
                            page_at(u, wrong)
                        }
                    }
                })
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn partial_names_missing_links_and_nested_states_cannot_select_a_publisher() {
        let extra = r#"<div class=listItem><a class=codeLink>Township of Alpha</a></div>
            <div class=listItem><a class=codeLink href="https://ecode360.com/XY9999">King of Prussia</a></div>"#;
        for query in ["Alpha | noise", "Prussia | noise", "Alpha Hills"] {
            assert!(
                search("local:pa", query, 1, None, |url| async move {
                    assert_eq!(url, DIRECTORY);
                    page_at(url, &index(extra))
                })
                .await
                .is_err()
            );
        }
        let nested = index("").replace("</div>\n        <div class=", "<div class=");
        assert!(directory(page_at(DIRECTORY.into(), &nested).unwrap(), "PA").is_err());
        assert!(
            search("local:pa", "Alpha", 1, None, |_| async {
                Err(unavailable())
            })
            .await
            .is_err()
        );
        let mut down = page_at(DIRECTORY.into(), &index("")).unwrap();
        down.status = 503;
        assert!(directory(down, "PA").is_err());
    }
    #[test]
    fn reject_results_outside_the_verified_group_and_accept_empty() {
        let rows = directory(page_at(DIRECTORY.into(), &index("")).unwrap(), "PA").unwrap();
        let place = resolve(rows, "PA", "Alpha", true).unwrap().pop().unwrap();
        let stray = results().replacen("><section", "></div><section", 1);
        let read = |html: &str| {
            sections(
                page_at("test".into(), html).unwrap(),
                "test",
                &place,
                "A & B",
                10,
            )
        };
        assert!(read(&stray).is_err());
        assert!(
            read(&stray.replace("count=2", "count=0"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            super::super::expand_sources(&["local:PA".into()], &Default::default()),
            ["local:pa"]
        );
        assert!(super::super::law_lookup(&["LOCAL:PA".into()]));
    }

    #[test]
    fn nested_foreign_results_and_unwrapped_places_are_rejected() {
        let malformed =
            index(r#"<a class=codeLink href="https://ecode360.com/CC1234">Town of Alpha</a>"#);
        assert!(directory(page_at(DIRECTORY.into(), &malformed).unwrap(), "PA").is_err());
        let rows = directory(page_at(DIRECTORY.into(), &index("")).unwrap(), "PA").unwrap();
        let place = resolve(rows, "PA", "Alpha", true).unwrap().pop().unwrap();
        let html = results();
        let start = html.find("<section").unwrap();
        let split = html.find("</section>").unwrap() + "</section>".len();
        let foreign = &html[start..split];
        let clean = html.replace(foreign, "");
        for nested in [
            clean.replace("<h2 ", &format!("{foreign}<h2 ")),
            clean.replace("<div class=resultSnippetLine>Quiet hours.</div>", foreign),
        ] {
            assert!(
                sections(
                    page_at("test".into(), &nested).unwrap(),
                    "test",
                    &place,
                    "A & B",
                    10
                )
                .is_err()
            );
        }
    }
}

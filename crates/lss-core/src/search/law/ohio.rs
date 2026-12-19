//! Public Ohio Revised Code search. Do not mislabel generic web hits as section text.
use super::*;
use scraper::{ElementRef, Html, Selector};

const ENDPOINT: &str = "https://codes.ohio.gov/ohio-revised-code/search";

fn unavailable() -> LssError {
    LssError::Upstream {
        provider: "law:oh".into(),
        message: "Could not confirm Ohio code results. Try directory or an exact section.".into(),
    }
}

fn text(row: ElementRef, n: usize) -> String {
    sanitize_external_text(
        &row.text()
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        n,
    )
}

pub(super) async fn search(
    query: &str,
    limit: usize,
    mut meta: BTreeMap<String, serde_json::Value>,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    let phrase = query.trim().trim_matches('"').trim();
    let term = if phrase.contains(char::is_whitespace) {
        format!("\"{phrase}\"")
    } else {
        phrase.to_string()
    };
    if phrase.is_empty() || term.encode_utf16().count() > 100 || phrase.contains('"') {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message: "Use one short phrase for Ohio code search.".into(),
        });
    }
    let url = format!("{ENDPOINT}?keywords={}", urlencoding_component(&term));
    let body = fetch(url.clone()).await.map_err(|_| unavailable())?;
    if body.status != 200 || body.final_url != url {
        return Err(unavailable());
    }
    let html = std::str::from_utf8(&body.bytes).map_err(|_| unavailable())?;
    let doc = Html::parse_document(html);
    let sel = |s: &str| Selector::parse(s).expect("static Ohio selector");
    if doc
        .select(&sel("input#keywords"))
        .next()
        .and_then(|e| e.attr("value"))
        != Some(term.as_str())
    {
        return Err(unavailable());
    }
    let anchor = sel("a[href]");
    let snippet = sel(".search-results-snippet");
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    meta.insert("index".into(), "Ohio Revised Code".into());
    for cell in doc.select(&sel(".search-results td.name-cell")) {
        let Some(link) = cell.select(&anchor).next() else {
            continue;
        };
        let Some(id) = link
            .attr("href")
            .and_then(|h| h.strip_prefix("/ohio-revised-code/section-"))
        else {
            continue;
        };
        let Some(url) = citation("oh", id).filter(|url| url.ends_with(&format!("section-{id}")))
        else {
            continue;
        };
        let title = text(link, 300);
        if !title.starts_with(&format!("Section {id} | ")) || !seen.insert(url.clone()) {
            continue;
        }
        let snippet = cell
            .select(&snippet)
            .next()
            .map(|s| text(s, 480))
            .unwrap_or_default();
        let mut fields = meta.clone();
        fields.insert("section".into(), id.into());
        rows.push(SearchHit {
            title,
            url,
            snippet,
            source: "law:oh".into(),
            category: "legal_lead".into(),
            published_at: None,
            author: None,
            meta: fields,
            score: 0.,
            decisions: BTreeMap::new(),
        });
    }
    if rows.is_empty()
        && (doc.select(&sel(".search-results td")).next().is_some()
            || !doc
                .select(&sel(".search-results-empty-container"))
                .any(|e| text(e, 160) == "No records found"))
    {
        return Err(unavailable());
    }
    let key = phrase.to_lowercase();
    let phrase = regex::Regex::new(&format!(
        r"(?i)(?:^|[^[:alnum:]]){}{}(?:$|[^[:alnum:]])",
        regex::escape(&key),
        if key.ends_with('s') { "" } else { "s?" }
    ))
    .map_err(|_| unavailable())?;
    rows.sort_by_key(|h| {
        let title = h
            .title
            .split_once(" | ")
            .map_or("", |(_, v)| v)
            .trim_end_matches('.');
        if title.eq_ignore_ascii_case(&key) {
            0
        } else if phrase.is_match(title) {
            1
        } else {
            2
        }
    });
    rows.truncate(limit);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn page(url: String, content: &str) -> Result<FetchedBody> {
        Ok(FetchedBody {
            final_url: url,
            status: 200,
            content_type: "text/html".into(),
            bytes: format!(r#"<input id="keywords" value="&quot;rent &amp; fees&quot;">{content}"#)
                .into_bytes(),
        })
    }
    fn table(rows: &[(&str, &str)]) -> String {
        let mut html = String::from("<table class=search-results>");
        for (url, label) in rows {
            html += &format!(
                r#"<tr><td class=name-cell><a href="{url}">{label}</a>
            <p class=search-results-snippet>Rent &amp; fees here</p></td></tr>"#
            );
        }
        html + "</table>"
    }
    #[tokio::test]
    async fn title_beats_incidental_mentions_and_sections_are_checked() {
        let html = table(&[
            (
                "https://other.example/section-123.45",
                "Section 123.45 | Rent &amp; fees",
            ),
            (
                "/ohio-revised-code/section-123.45",
                "Section 123.45 | Definitions",
            ),
            (
                "/ohio-revised-code/section-234.56",
                "Section 234.56 | Rent &amp; fees",
            ),
            (
                "/ohio-revised-code/section-234.56?x",
                "Section 234.56 | Bad",
            ),
        ]);
        for cap in [1, 10] {
            let rows = super::super::search("law:oh", "rent & fees", cap, async |url| {
                assert_eq!(url, format!("{ENDPOINT}?keywords=%22rent+%26+fees%22"));
                page(url, &html)
            })
            .await
            .unwrap();
            assert_eq!(rows.len(), cap.min(2));
            assert_eq!(
                rows[0].url,
                "https://codes.ohio.gov/ohio-revised-code/section-234.56"
            );
            assert_eq!(rows[0].meta["verified_in_force"], false);
        }
    }

    #[tokio::test]
    async fn prefer_exact_title_and_require_matching_canonical_sections() {
        let rows = table(&[
            (
                "/ohio-revised-code/section-123.45",
                "Section 123.45 | Pa<mark>rent</mark>al obligations",
            ),
            (
                "/ohio-revised-code/section-345.67",
                "Section 345.67 | Rents in court",
            ),
            (
                "/ohio-revised-code/section-§123.45",
                "Section §123.45 | Rent",
            ),
            ("/ohio-revised-code/section-234.56", "Section 111.11 | Rent"),
            (
                "/ohio-revised-code/section-234.56",
                "Section 234.56 | Rent.",
            ),
            (
                "/ohio-revised-code/section-234.56",
                "Section 234.56 | Rent.",
            ),
        ]);
        for limit in [1, 10] {
            let hits = search("rent", limit, BTreeMap::new(), async |url| {
                page(url, &rows).map(|mut b| {
                    b.bytes = String::from_utf8(b.bytes)
                        .unwrap()
                        .replace("&quot;rent &amp; fees&quot;", "rent")
                        .into_bytes();
                    b
                })
            })
            .await
            .unwrap();
            assert_eq!(hits.len(), limit.min(3));
            assert_eq!(hits[0].meta["section"], "234.56");
            if limit > 1 {
                assert_eq!(hits[1].meta["section"], "345.67");
            }
        }
    }

    #[tokio::test]
    async fn broken_search_is_not_zero_matches() {
        let empty = "<div class=search-results-empty-container>No records found</div>";
        assert!(
            search("rent & fees", 4, BTreeMap::new(), async |u| page(u, empty))
                .await
                .unwrap()
                .is_empty()
        );
        for body in [
            "<div class=search-results-empty-container>No records found because service unavailable</div>",
            "<html>challenge</html>",
            &table(&[("/bad", "Bill")]),
        ] {
            assert!(
                search("rent & fees", 4, BTreeMap::new(), async |u| page(u, body))
                    .await
                    .is_err()
            );
        }
        assert!(
            search("other", 4, BTreeMap::new(), async |u| page(u, empty))
                .await
                .is_err()
        );
        assert!(
            search("rent & fees", 4, BTreeMap::new(), async |_| page(
                "https://other.example/".into(),
                empty
            ))
            .await
            .is_err()
        );
        let error = search("private terms", 4, BTreeMap::new(), async |u| {
            Err(LssError::Config(u))
        })
        .await
        .unwrap_err();
        assert!(!error.to_string().contains("private"));
    }
}

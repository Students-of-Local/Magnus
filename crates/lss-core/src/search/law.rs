//! Jurisdiction-specific leads. A locator never establishes legal effect.
use super::law_sites::SITES;
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::{sanitize_external_text, validate_url_syntax};
use crate::types::SearchHit;
use std::collections::BTreeMap;

// Parse only explicit, bounded identifiers. Preserve case in section suffixes.
fn citation(code: &str, query: &str) -> Option<String> {
    let parts: Vec<_> = query.split_whitespace().filter(|s| *s != "§").collect();
    let numeric = |s: &str| !s.is_empty() && s.len() <= 3 && s.bytes().all(|c| c.is_ascii_digit());
    let tag = |s: &str| (2..=8).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphabetic());
    let section = parts.last()?.trim_start_matches('§');
    if section.len() > 40
        || !section.starts_with(|c: char| c.is_ascii_digit())
        || !section
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        || section.contains("..")
        || section.ends_with(['.', '-'])
    {
        return None;
    }
    match (code, parts.as_slice()) {
        ("us", [title, usc, _])
            if numeric(title) && usc.replace('.', "").eq_ignore_ascii_case("usc") =>
        {
            Some(format!(
                "https://www.govinfo.gov/link/uscode/{title}/{section}"
            ))
        }
        ("wa", [_]) if section.matches('.').count() == 2 => Some(format!(
            "https://app.leg.wa.gov/RCW/default.aspx?cite={section}"
        )),
        ("oh", [_]) if section.contains('.') => Some(format!(
            "https://codes.ohio.gov/ohio-revised-code/section-{section}"
        )),
        ("va", [_]) if section.contains('-') => {
            Some(format!("https://law.lis.virginia.gov/vacode/{section}/"))
        }
        ("ca", [book, _]) if tag(book) => Some(format!(
            "https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode={}&sectionNum={section}.",
            book.to_ascii_uppercase()
        )),
        ("ny", [book, _]) if tag(book) => Some(format!(
            "https://www.nysenate.gov/legislation/laws/{}/{}",
            book.to_ascii_uppercase(),
            section.to_ascii_uppercase()
        )),
        _ => None,
    }
}

fn scoped(raw: &str, host: &str) -> bool {
    raw.len() <= 2048
        && sanitize_external_text(raw, 2048) == raw
        && validate_url_syntax(raw, false).is_ok_and(|u| {
            u.scheme() == "https" && u.port().is_none() && u.host_str() == Some(host)
        })
}

pub(super) async fn search(
    source: &str,
    query: &str,
    limit: usize,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    let code = source.strip_prefix("law:").unwrap_or("");
    let &(_, state, root) =
        SITES
            .iter()
            .find(|x| x.0 == code)
            .ok_or_else(|| LssError::InvalidArgument {
                field: "sources".into(),
                message: "use law:US or law: followed by a state or DC postal code".into(),
            })?;
    let meta = BTreeMap::from([
        ("jurisdiction".into(), state.into()),
        ("directory".into(), root.into()),
        ("verified_in_force".into(), false.into()),
    ]);
    let directory = query.trim().eq_ignore_ascii_case("directory");
    let direct = if directory {
        Some(root.to_owned())
    } else {
        citation(code, query)
    };
    if let Some(url) = direct {
        let label = if directory {
            "code directory".into()
        } else {
            sanitize_external_text(query, 80)
        };
        return Ok(vec![SearchHit{
            title:format!("{state} | {label}"), url,
            snippet:"Lookup link only. Verify the actual text, edition, effective date and later amendments.".into(),
            source:source.into(),category:"legal_locator".into(),published_at:None,author:None,
            meta,score:0.0,decisions:BTreeMap::new()
        }]);
    }
    let root_url = validate_url_syntax(root, false)?;
    let host = root_url.host_str().expect("validated host");
    // A keyword search uses a public index. Restrict returned links again
    // because search engines may ignore a site operator.
    let terms = urlencoding_component(&format!("site:{host} {state} statutes {query}"));
    let failed = || LssError::Upstream {
        provider: source.into(),
        message: "jurisdiction index unavailable. Search for directory to get the code portal."
            .into(),
    };
    let body = fetch(format!(
        "https://www.bing.com/search?format=rss&count=25&q={terms}"
    ))
    .await
    .map_err(|_| failed())?;
    if body.status != 200 {
        return Err(failed());
    }
    let xml = std::str::from_utf8(&body.bytes).map_err(|_| failed())?;
    if !xml.contains("<rss") || !xml.contains("</rss>") {
        return Err(failed());
    }
    Ok(super::web::parse_bing_rss(xml, 25)
        .into_iter()
        .filter(|hit| scoped(&hit.url, host))
        .take(limit)
        .map(|mut hit| {
            hit.source = source.into();
            hit.category = "legal_lead".into();
            hit.meta = meta.clone();
            hit.meta.insert("index".into(), "bing_rss".into());
            // A web index timestamp is not the date a law took effect.
            hit.published_at = None;
            hit
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifiers_are_scoped_and_bounded() {
        assert_eq!(
            citation("us", "17 U.S.C. § 107").unwrap(),
            "https://www.govinfo.gov/link/uscode/17/107"
        );
        for (key, text) in [
            ("ca", "CIV 1542"),
            ("va", "55.1-1200"),
            ("ny", "RPP 235-B"),
            ("wa", "59.18.060"),
            ("oh", "3105.01"),
        ] {
            assert!(citation(key, text).is_some());
        }
        for text in [
            "17 USC 10/7",
            "17 USC ../1",
            "17 USC 107?x",
            "17 USC 1#2",
            "17 USC 12..3",
        ] {
            assert!(citation("us", text).is_none());
        }
        for raw in [
            "https://a.gov.bad.org/",
            "https://a.gov@bad.org/",
            "http://a.gov/",
            "https://a.gov:8081/",
        ] {
            assert!(!scoped(raw, "a.gov"));
        }
    }

    #[tokio::test]
    async fn directories_are_distinct_from_laws_and_need_no_search_engine() {
        let expected = "al ak az ar ca co ct de dc fl ga hi id il in ia ks ky la me md ma mi mn ms mo mt ne nv nh nj nm ny nc nd oh ok or pa ri sc sd tn tx ut vt va wa wv wi wy us";
        assert_eq!(SITES.len(), 52);
        for code in expected.split_whitespace() {
            let rows = search(&format!("law:{code}"), "directory", 1, async |_| {
                panic!("offline")
            })
            .await
            .unwrap();
            assert_eq!(rows[0].category, "legal_locator");
            assert_eq!(rows[0].meta["verified_in_force"], false);
            validate_url_syntax(&rows[0].url, false).unwrap();
        }
        assert!(
            search("law:zz", "test", 1, async |_| panic!("unknown state"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn discard_offsite_results_and_do_not_leak_failed_queries() {
        let root = SITES.iter().find(|s| s.0 == "oh").unwrap().2;
        let rows = search("law:oh", "leases & deposits", 3, async |url| {
            assert!(url.contains("%26"));
            let item = |link: &str| format!("<item><title>Bill</title><link>{link}</link></item>");
            Ok(FetchedBody {
                status: 200,
                final_url: url,
                content_type: "application/rss+xml".into(),
                bytes: format!("<rss>{}{}</rss>", item("https://fake.invalid/"), item(root))
                    .into_bytes(),
            })
        })
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].category, "legal_lead");
        let e = search("law:oh", "unpublished", 1, async |url| {
            Err(LssError::Config(url))
        })
        .await
        .unwrap_err();
        assert!(!e.to_string().contains("unpublished"));
    }
}

#[tokio::test]
async fn focused_lookup_keeps_the_good_jurisdiction_and_reports_the_bad_one() {
    use crate::research::{ResearchOptions, deep_research};
    let opts = ResearchOptions {
        sources: vec!["law:WA".into(), "law:xx".into()],
        crawl_top: 0,
        rerank_with_liquid: false,
        ..Default::default()
    };
    let d = deep_research("59.18.060", &Default::default(), None, &opts)
        .await
        .unwrap();
    assert_eq!(d.hits.len(), 1);
    assert_eq!(d.hits[0].source, "law:wa");
    assert_eq!(d.diagnostics.len(), 2);
    assert!(d.diagnostics.iter().any(|r| r.source == "law:xx" && !r.ok));
}

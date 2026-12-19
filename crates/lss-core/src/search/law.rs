//! Jurisdiction-specific leads. A locator never establishes legal effect.
mod ohio;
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
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|x| x.is_ascii_digit());
    match (code, parts.as_slice()) {
        ("us", [title, usc, _])
            if numeric(title) && usc.replace('.', "").eq_ignore_ascii_case("usc") =>
        {
            Some(format!(
                "https://www.govinfo.gov/link/uscode/{title}/{section}"
            ))
        }
        ("wa", [_]) if section.matches('.').count() == 2 && section.split('.').all(digits) => Some(
            format!("https://app.leg.wa.gov/RCW/default.aspx?cite={section}"),
        ),
        ("oh", [_])
            if section
                .split_once('.')
                .is_some_and(|(a, b)| digits(a) && digits(b) && b.len() >= 2) =>
        {
            Some(format!(
                "https://codes.ohio.gov/ohio-revised-code/section-{section}"
            ))
        }
        ("va", [_])
            if section.split_once('-').is_some_and(|(a, b)| {
                [a, b]
                    .iter()
                    .all(|v| v.matches('.').count() <= 1 && v.split('.').all(digits))
            }) =>
        {
            Some(format!("https://law.lis.virginia.gov/vacode/{section}/"))
        }
        ("ca", [book, _])
            if matches!(
                book.to_ascii_uppercase().as_str(),
                "CIV" | "PEN" | "CCP" | "LAB" | "GOV" | "VEH" | "EDC" | "BPC" | "FAM" | "HSC"
            ) =>
        {
            Some(format!(
                "https://leginfo.legislature.ca.gov/faces/codes_displaySection.xhtml?lawCode={}&sectionNum={section}.",
                book.to_ascii_uppercase()
            ))
        }
        ("ny", [book, _])
            if matches!(
                book.to_ascii_uppercase().as_str(),
                "RPP" | "RPA" | "PEN" | "CPL" | "CVP" | "LAB" | "EDN" | "GBS" | "VTL"
            ) =>
        {
            Some(format!(
                "https://www.nysenate.gov/legislation/laws/{}/{}",
                book.to_ascii_uppercase(),
                section.to_ascii_uppercase()
            ))
        }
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
    if ["wa", "va", "oh", "us", "ny", "ca"]
        .iter()
        .any(|s| citation(s, query).is_some())
    {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message: "section format does not match this jurisdiction".into(),
        });
    }
    if code == "oh" {
        return ohio::search(query, limit, meta, fetch).await;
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
    if super::operators::is_engine_suspended("bing") {
        return Err(failed());
    }
    let body = fetch(format!(
        "https://www.bing.com/search?format=rss&count=25&q={terms}"
    ))
    .await
    .inspect_err(|_| super::operators::record_engine_outcome("bing", false))
    .map_err(|_| failed())?;
    if body.status != 200 {
        super::operators::record_engine_outcome("bing", false);
        return Err(failed());
    }
    let xml = std::str::from_utf8(&body.bytes).map_err(|_| failed())?;
    if !xml.contains("<rss")
        || !xml.contains("</rss>")
        || xml.matches("<item>").count() != xml.matches("</item>").count()
        || xml.matches("<channel>").count() != 1
        || xml.matches("</channel>").count() != 1
        || xml.contains("<error")
    {
        super::operators::record_engine_outcome("bing", false);
        return Err(failed());
    }
    super::operators::record_engine_outcome("bing", true);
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
            let host = match key {
                "ca" => "leginfo.legislature.ca.gov",
                "va" => "law.lis.virginia.gov",
                "ny" => "www.nysenate.gov",
                "wa" => "app.leg.wa.gov",
                "oh" => "codes.ohio.gov",
                _ => unreachable!(),
            };
            let link = citation(key, text).unwrap();
            assert!(scoped(&link, host));
            assert!(link.contains(text.split_whitespace().last().unwrap()));
            assert!(scoped(SITES.iter().find(|x| x.0 == key).unwrap().2, host));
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
        let root = SITES.iter().find(|s| s.0 == "wa").unwrap().2;
        let rows = search("law:wa", "leases & deposits", 3, async |url| {
            assert!(url.contains("%26"));
            let item = |link: &str| format!("<item><title>Bill</title><link>{link}</link></item>");
            Ok(FetchedBody {
                status: 200,
                final_url: url,
                content_type: "application/rss+xml".into(),
                bytes: format!(
                    "<rss><channel>{}{}</channel></rss>",
                    item("https://fake.invalid/"),
                    item(root)
                )
                .into_bytes(),
            })
        })
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].category, "legal_lead");
        let e = search("law:wa", "unpublished", 1, async |url| {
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

#[test]
fn bills_and_keywords_do_not_form_code_citations() {
    for state in ["ca", "ny"] {
        for q in ["AB 1234", "SB 42", "rent 2026", "chapter 7", "taxes 2026"] {
            assert_eq!(citation(state, q), None);
        }
    }
}

#[tokio::test]
async fn legal_fusion_keeps_the_jurisdiction_in_either_order() {
    let rows = search("law:oh", "3105.01", 1, async |_| panic!())
        .await
        .unwrap();
    let mut generic = rows[0].clone();
    generic.meta.clear();
    generic.source = "bing".into();
    generic.category = "web".into();
    generic.published_at = Some("unknown".into());
    generic.snippet = "news".repeat(80);
    for list in [
        vec![generic.clone(), rows[0].clone()],
        vec![rows[0].clone(), generic],
    ] {
        let fused = super::fuse_rrf(vec![list], false);
        assert_eq!(fused[0].meta["jurisdiction"], "Ohio");
        assert_eq!(fused[0].category, "legal_locator");
        assert_eq!(fused[0].published_at, None);
        assert_eq!(fused[0].snippet, rows[0].snippet);
    }
}

#[tokio::test]
async fn malformed_source_does_not_share_valid_cached_results() {
    let mut opts = super::SearchOptions {
        sources: vec!["law:oh".into(), "law:wa".into()],
        ..Default::default()
    };
    let run = async |opts: &super::SearchOptions| {
        super::meta_search("directory", &Default::default(), None, opts)
            .await
            .unwrap()
    };
    assert_eq!(run(&opts).await.hits.len(), 2);
    opts.sources = vec!["law:oh,law:wa".into()];
    let bad = run(&opts).await;
    assert!(bad.hits.is_empty());
    assert!(!bad.diagnostics[0].ok);
}

#[tokio::test]
async fn mixed_state_sections_never_invent_another_jurisdiction_or_request_keywords() {
    for (owner, section) in [("wa", "59.18.060"), ("oh", "3105.01"), ("va", "55.1-1200")] {
        for code in ["wa", "oh", "va"] {
            let rows = search(&format!("law:{code}"), section, 1, async |_| {
                panic!("unexpected index request")
            })
            .await;
            assert_eq!(rows.is_ok(), owner == code);
            if let Ok(hits) = rows {
                assert!(hits[0].url.contains(section));
            }
        }
    }
}

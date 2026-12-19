use super::*;
use crate::search::{SearchOptions, expand_sources, knowledge::parse_loc_json};
use serde_json::json;

fn body(data: Value) -> Result<FetchedBody> {
    Ok(FetchedBody {
        final_url: String::new(),
        status: 200,
        content_type: "application/json".into(),
        bytes: data.to_string().into_bytes(),
    })
}

#[tokio::test]
async fn presets_make_one_direct_request_and_never_retry_elsewhere() {
    let expand = |names: &[String]| expand_sources(names, &Default::default());
    for names in [
        SearchOptions::default().sources.as_slice(),
        &["all".into(), "papers".into(), "archives".into()],
    ] {
        assert!(
            expand(names)
                .iter()
                .all(|s| !matches!(s.as_str(), "builtin:crossref" | "builtin:federal_register"))
        );
    }
    for (preset, src, host, empty) in [
        (
            "builtin:crossref",
            "crossref",
            "api.crossref.org",
            json!({"message":{"items":[]}}),
        ),
        (
            "builtin:federal_register",
            "federal_register",
            "www.federalregister.gov",
            json!({"results":[]}),
        ),
    ] {
        assert_eq!(expand(&[preset.into()]), [preset]);
        assert_ne!(
            super::super::custom_sources::normalize_source_name(preset).unwrap(),
            preset
        );
        for old in ["journals", "records", "crossref", "federal_register"] {
            assert!(
                !expand(&[old.into()])
                    .iter()
                    .any(|s| s.starts_with("builtin:"))
            );
        }
        let mut calls = Vec::new();
        let hits = search(src, "snow & rain", 100, async |url| {
            calls.push(url);
            body(empty)
        })
        .await
        .unwrap();
        assert!(hits.is_empty());
        assert_eq!(calls.len(), 1);
        let url = url::Url::parse(&calls[0]).unwrap();
        assert_eq!(url.host_str(), Some(host));
        let param = if src == "crossref" {
            "query.bibliographic"
        } else {
            "conditions[term]"
        };
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == param && v == "snow & rain")
        );
        assert!(
            search(src, "q", 1, async |_| {
                let mut r = body(json!({"results":[],"message":{"items":[]}}))?;
                r.status = 429;
                Ok(r)
            })
            .await
            .is_err()
        );
        assert!(calls[0].ends_with("=25"));
        let err = search(src, "private query", 1, async |url| {
            Err(LssError::Config(url))
        })
        .await
        .unwrap_err();
        assert!(!err.to_string().contains("private"));
        assert!(
            search(src, "test", 1, async |_| body(json!({"results":false})))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn records_use_real_identifiers_and_whitelisted_links() {
    let hits = search("crossref","balloon",3,async |url| {
        assert!(url.contains("filter=type:journal-article"));
        body(json!({"message":{"items":[null,{"title":["junk"],"type":"journal-article","DOI":"bad"},
            {"title":["Balloon\u{200b} flights"],"type":"journal-article","DOI":"10.1234/t#1",
             "published":{"date-parts":[[2025,3]]},"container-title":["Journal"],"author":[{"family":"Jones"}]}]}}))
    }).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Balloon flights");
    assert_eq!(hits[0].url, "https://doi.org/10.1234/t%231");
    assert_eq!(hits[0].meta["journal"], "Journal");
    assert_eq!(hits[0].published_at.as_deref(), Some("2025"));
    let mut mirror = hits[0].clone();
    mirror.source = "web".into();
    mirror.meta.clear();
    mirror.url.push_str("?utm_source=mirror");
    let merged = super::super::fuse_rrf_for_query("balloon", vec![vec![mirror], hits], false);
    assert_eq!(merged[0].url, "https://doi.org/10.1234/t%231");
    assert!(merged[0].source.contains("builtin:crossref"));
    assert_eq!(merged[0].meta["doi"], "10.1234/t#1");
    let doc = json!({"title":"Airworthiness Directives","type":"Rule","document_number":"2025-19532",
        "publication_date":"2025-10-10","html_url":"https://www.federalregister.gov/documents/2025/10/10/2025-19532/airworthiness-directives",
        "pdf_url":"https://www.govinfo.gov/content/pkg/FR-2025-10-10/pdf/2025-19532.pdf"});
    let hits = search("federal_register", "balloon", 1, async |_| {
        body(json!({"results":[doc,doc]}))
    })
    .await
    .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].meta["pdf_url"], doc["pdf_url"]);
    assert_eq!(hits[0].meta["document_number"], "2025-19532");
    let mut mirror = hits[0].clone();
    mirror.source = "web".into();
    mirror.meta.clear();
    mirror.url.push_str("?utm_source=x");
    for lists in [
        vec![vec![mirror.clone()], hits.clone()],
        vec![hits, vec![mirror]],
    ] {
        let fused = super::super::fuse_rrf_for_query("airworthiness", lists, false);
        assert_eq!(fused.len(), 1);
        assert_eq!(fused[0].meta["document_number"], "2025-19532");
        assert_eq!(fused[0].url, doc["html_url"]);
    }
    let mut bad = doc;
    bad["html_url"] =
        "https://www.federalregister.gov/documents/foo/bar/baz/2025-19532/example".into();
    assert!(record("federal_register", &bad).is_none());
    bad["html_url"] =
        "https://www.federalregister.gov.example.org/documents/2025/10/10/2025-19532/".into();
    assert!(record("federal_register", &bad).is_none());
}

#[test]
fn loc_distinguishes_catalog_fields_from_the_call_number() {
    let hits = parse_loc_json(
        &json!({"results":[{"url":"file:///tmp/bad"},
        {"id":"https://www.loc.gov/item/abc/","shelf_id":"sortkey","partof_collection":["Prints"],
         "number_lccn":["abc"],"item":{"call_number":["LC 123"],"created_published":["ca. 1900"]}},
        {"url":"https://www.loc.gov/item/def/","shelf_id":"sortkey"}]}),
        3,
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].meta["item_id"], hits[0].url);
    assert_eq!(hits[0].meta["call_number"], "LC 123");
    assert_eq!(hits[0].meta["collection"], "Prints");
    assert_eq!(hits[0].published_at.as_deref(), Some("ca. 1900"));
    assert!(!hits[1].meta.contains_key("call_number"));
}

#[test]
fn canonical_duplicate_preserves_record_metadata_in_either_order() {
    let hit = record(
        "crossref",
        &json!({"type":"journal-article","DOI":"10.1234/example","title":["Original"]}),
    )
    .unwrap();
    let mut mirror = hit.clone();
    mirror.source = "web".into();
    mirror.meta.clear();
    mirror.url.push_str("?utm_source=x");
    for pair in [[hit.clone(), mirror.clone()], [mirror, hit]] {
        let result = crate::search::fuse_rrf_for_query(
            "example",
            pair.into_iter().map(|h| vec![h]).collect(),
            false,
        );
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].url, "https://doi.org/10.1234/example");
        assert_eq!(result[0].meta["doi"], "10.1234/example");
    }
}

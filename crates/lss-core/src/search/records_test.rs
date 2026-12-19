use super::*;
use serde_json::json;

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

//! Dated catalogue leads from The National Archives Discovery.
use super::{NaiveDate, SearchHit, Url, Value, clean, hit, json};
use std::collections::HashSet;

pub(super) const SOURCE: &str = "builtin:uk-records";
const ROOT: &str = "https://discovery.nationalarchives.gov.uk/API";

fn terms(query: &str) -> Option<(i32, i32, &str)> {
    let (range, words) = query.trim().split_once(char::is_whitespace)?;
    let words = words.trim();
    let (from, to) = range.split_once('-')?;
    if [from, to]
        .iter()
        .any(|v| v.len() != 4 || !v.bytes().all(|b| b.is_ascii_digit()))
        || !words.chars().any(char::is_alphabetic)
        || !words
            .chars()
            .all(|c| c.is_alphanumeric() || " .'-’".contains(c))
    {
        return None;
    }
    let (from, to) = (from.parse().ok()?, to.parse().ok()?);
    (1000 <= from && from <= to && to <= 1899).then_some((from, to, words))
}

pub(super) fn request(query: &str) -> Option<String> {
    let (from, to, words) = terms(query)?;
    let mut url = Url::parse(&format!("{ROOT}/search/v1/records")).ok()?;
    url.query_pairs_mut().extend_pairs([
        ("SearchQuery", words),
        ("DateFrom", &format!("{from}-01-01")),
        ("DateTo", &format!("{to}-12-31")),
        ("ResultsPageSize", "30"),
    ]);
    Some(url.into())
}

fn record_id(id: &str) -> bool {
    if let Some(digits) = id.strip_prefix('C')
        && (1..=128).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn date(value: &Value) -> Option<NaiveDate> {
    let number = value.as_u64()?;
    if !(10101..=99991231).contains(&number) {
        return None;
    }
    NaiveDate::parse_from_str(&format!("{number:08}"), "%Y%m%d").ok()
}

fn label(field: &Value, max: usize) -> Option<String> {
    let text = field.as_str()?.trim();
    if text.chars().count() > max {
        return None;
    }
    let text = clean(text, max);
    (!text.is_empty()).then_some(text)
}

fn record(row: &Value, from: NaiveDate, to: NaiveDate) -> Option<((bool, i64), SearchHit)> {
    let id = row["id"].as_str()?;
    if !record_id(id) || !matches!(row["catalogueLevel"].as_u64()?, 6 | 7 | 9) {
        return None;
    }
    let id = if id.len() == 36 && id.contains('-') {
        id.to_ascii_lowercase()
    } else {
        id.to_string()
    };
    let start = date(&row["numStartDate"])?;
    let end = date(&row["numEndDate"])?;
    if start > end || end < from || start > to {
        return None;
    }
    let overlap = start < from || end > to;
    let status = if overlap { "overlap" } else { "within" };
    let reference = label(&row["reference"], 110)?;
    let repository = row["heldBy"]
        .as_array()?
        .iter()
        .find_map(|field| label(field, 120))?;
    let dates = label(&row["coveringDates"], 120)?;
    let excerpt = ["description", "title"].iter().find_map(|key| {
        let text = clean(row[*key].as_str()?.trim(), 600);
        (!text.is_empty()).then_some(text)
    })?;
    let title = format!("{reference} | {repository} | {dates} ({status})");
    let mut result = hit(
        SOURCE,
        "archival_record",
        &title,
        format!("{ROOT}/records/v1/details/{id}"),
        &excerpt,
    )?;
    for (key, value) in [
        ("reference", reference.as_str()),
        ("repository", &repository),
        ("covering_dates", &dates),
        ("date_match", status),
    ] {
        result.meta.insert(key.into(), json!(value));
    }
    Some(((overlap, (end - start).num_days()), result))
}

pub(super) fn parse(query: &str, data: &Value) -> Option<Vec<SearchHit>> {
    let (from, to, _) = terms(query)?;
    let start = NaiveDate::from_ymd_opt(from, 1, 1)?;
    let end = NaiveDate::from_ymd_opt(to, 12, 31)?;
    let rows = data["records"].as_array()?;
    let count = data["count"].as_u64()?;
    if rows.len() > 30
        || count < rows.len() as u64
        || (count == 0) != rows.is_empty()
        || rows.iter().any(|row| !row.is_object())
    {
        return None;
    }
    let mut leads: Vec<_> = rows.iter().filter_map(|r| record(r, start, end)).collect();
    leads.sort_by_key(|(rank, _)| *rank);
    let mut seen = HashSet::new();
    Some(
        leads
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| seen.insert(r.url.clone()))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;
    const Q: &str = "1200-1299 St John's";
    fn item(id: &str, start: u64, end: u64) -> Value {
        json!({"id":id,"reference":format!("Roll {id}"),"catalogueLevel":6,
            "numStartDate":start,"numEndDate":end,"heldBy":["County Archives"],
            "coveringDates":"c. 1276?","title":"Grant"})
    }
    #[tokio::test]
    async fn bounded_date_search_preserves_references_before_limit() {
        let src = [SOURCE.to_string()];
        for bad in [
            "1200 oak",
            "1299-1200 oak",
            "0999-1000 oak",
            "1899-1900 oak",
            "1200-1299",
            "1200-1299 a&b",
            "1200-1299 *",
        ] {
            assert!(plan(&src, bad).is_err());
        }
        assert!(plan(&[SOURCE.into(), "github".into()], Q).is_err());
        assert!(plan(&["builtin:uk-records:x".into()], Q).is_err());
        assert!(plan(&src, Q).unwrap());
        let uuid = "db755fc0-42c6-44a1-b221-9b9762c3c89c";
        let mut single = item(uuid, 12760328, 12760328);
        single["catalogueLevel"] = json!(9);
        single["description"] = json!("Grant of land".repeat(100));
        single["heldBy"] = json!(["", "County Archives"]);
        let data = json!({"count":5,"records":[
            item("C21",12991231,13000101), item("C22",12000101,12991231),
            single, item(&uuid.to_ascii_uppercase(),12760328,12760328),
            item("C23",12760328,12760328)
        ]});
        let hits = search(SOURCE, Q, 2, async |url| {
            let expected = format!("{ROOT}/search/v1/records?SearchQuery=St+John%27s&DateFrom=1200-01-01&DateTo=1299-12-31&ResultsPageSize=30");
            assert_eq!(url, expected);
            Ok(FetchedBody {
                final_url: url,
                status: 200,
                content_type: "application/json".into(),
                bytes: serde_json::to_vec(&data).unwrap(),
            })
        }).await.unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].url.ends_with(uuid));
        assert!(
            hits[0]
                .title
                .contains("County Archives | c. 1276? (within)")
        );
        assert!(hits[0].snippet.starts_with("Grant of land") && hits[0].snippet.len() <= 610);
        assert_eq!(hits[1].meta["reference"], "Roll C23");
        assert_eq!(hits[1].snippet, "Grant");
        let all = parse(Q, &data).unwrap();
        assert_eq!(all[2].meta["reference"], "Roll C22");
        assert_eq!(all[3].meta["date_match"], "overlap");
    }

    #[test]
    fn include_a_record_crossing_the_earliest_search_year() {
        let data = json!({"count":1,"records":[item("C0123",9991231,10000101)]});
        let hits = parse("1000-1000 land", &data).unwrap();
        assert_eq!(hits[0].meta["date_match"], "overlap");
        assert!(hits[0].url.ends_with("/C0123"));
    }

    #[test]
    fn skip_collection_headings_bad_ids_and_impossible_dates() {
        let good = item("C1", 12760328, 12760328);
        let mut collection = item("C2", 12760328, 12760328);
        collection["catalogueLevel"] = json!(3);
        let rows = json!([
            collection,
            item("../C2", 12760328, 12760328),
            item("C3", 12760231, 12760328),
            item("C4", 13000101, 13000101),
            item("C5", 12760328, 12760327),
            good
        ]);
        let kept = parse(Q, &json!({"count":6,"records":rows})).unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept[0].url.ends_with("/C1"));
        for bad in [
            json!({}),
            json!({"count":1,"records":[]}),
            json!({"count":1,"records":[null]}),
        ] {
            assert!(parse(Q, &bad).is_none());
        }
    }
}

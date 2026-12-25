//! Archive item declarations are leads. They never clear an individual clip for reuse.
use super::{SearchHit, Url, Value, clean, hit, json};

pub(crate) const SOURCE: &str = "builtin:public_domain";
const MARK: &str = "creativecommons.org/publicdomain/mark/1.0/";
const ZERO: &str = "creativecommons.org/publicdomain/zero/1.0/";

fn valid_id(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn kind(s: &str) -> Option<&'static str> {
    Some(match s {
        "video" => "movies",
        "image" => "image",
        "audio" => "audio",
        _ => return None,
    })
}

pub(super) fn request(query: &str) -> Option<String> {
    let (mode, topic) = query.split_once(' ')?;
    if mode == "verify" {
        return valid_id(topic).then(|| format!("https://archive.org/metadata/{topic}/metadata"));
    }
    let medium = kind(mode)?;
    let words: Vec<_> = topic.split_whitespace().collect();
    if topic.len() > 160
        || words.is_empty()
        || words.len() > 12
        || words.iter().any(|w| !w.chars().all(char::is_alphanumeric))
    {
        return None;
    }
    let titles = words
        .iter()
        .map(|word| format!(r#"title:"{word}""#))
        .collect::<Vec<_>>()
        .join(" AND ");
    let q = format!(
        r#"{titles} AND mediatype:{medium} AND (licenseurl:"http://{MARK}" OR licenseurl:"https://{MARK}" OR licenseurl:"http://{ZERO}" OR licenseurl:"https://{ZERO}")"#
    );
    let mut url = Url::parse("https://archive.org/advancedsearch.php").ok()?;
    url.query_pairs_mut().extend_pairs([
        ("q", q.as_str()),
        (
            "fl[]",
            "identifier,title,creator,licenseurl,mediatype,rights,date,runtime",
        ),
        ("rows", "50"),
        ("sort[]", "downloads desc"),
        ("output", "json"),
    ]);
    Some(url.into())
}

fn declaration(row: &Value) -> Option<(&'static str, &'static str)> {
    let url = row["licenseurl"].as_str()?;
    match url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?
    {
        MARK => Some(("Public Domain Mark 1.0", MARK)),
        ZERO => Some(("CC0 1.0", ZERO)),
        _ => None,
    }
}

fn note(value: &Value, max: usize) -> Option<String> {
    if let Some(values) = value.as_array() {
        let notes = values
            .iter()
            .filter_map(Value::as_str)
            .take(5)
            .map(|v| clean(v, max))
            .collect::<Vec<_>>();
        return (!notes.is_empty()).then(|| clean(&notes.join(" | "), max));
    }
    value.as_str().map(|s| clean(s, max))
}

fn record(row: &Value, direct: bool) -> Option<SearchHit> {
    let id = row["identifier"].as_str().filter(|s| valid_id(s))?;
    let medium = row["mediatype"].as_str()?;
    let license = declaration(row);
    if !direct && license.is_none() {
        return None;
    }
    let label = license.map_or("Unknown or other license", |(name, _)| name);
    let mut lead = hit(
        SOURCE,
        "rights_record",
        row["title"].as_str()?,
        format!("https://archive.org/details/{id}"),
        &format!(
            "{label}. Archive item metadata only. Check the original, component rights and jurisdiction before reuse."
        ),
    )?;
    lead.author = note(&row["creator"], 120);
    lead.published_at = row["date"].as_str().map(|s| clean(s, 40));
    lead.meta
        .insert("media_type".into(), json!(clean(medium, 32)));
    lead.meta.insert(
        "rights_source".into(),
        json!(if direct {
            "item_metadata"
        } else {
            "search_index"
        }),
    );
    lead.meta.insert("license".into(), json!(label));
    if let Some((_, root)) = license {
        lead.meta
            .insert("license_url".into(), json!(format!("https://{root}")));
    }
    for key in ["rights", "runtime"] {
        if let Some(value) = note(&row[key], 280) {
            lead.meta.insert(key.into(), json!(value));
        }
    }
    Some(lead)
}

// Derived structs reject repeated keys, including escaped spellings, before
// the JSON value parser could silently replace an earlier declaration.
#[derive(serde::Deserialize)]
struct Claims {
    #[serde(rename = "licenseurl", default)]
    _license: Value,
    #[serde(rename = "identifier")]
    _id: String,
    #[serde(rename = "title")]
    _title: String,
    #[serde(rename = "mediatype")]
    _medium: String,
}
#[derive(serde::Deserialize)]
struct Envelope {
    result: Option<Claims>,
    response: Option<Page>,
}
#[derive(serde::Deserialize)]
struct Page {
    docs: Vec<Claims>,
}

pub(super) fn decode(query: &str, bytes: &[u8]) -> Option<Vec<SearchHit>> {
    let envelope: Envelope = serde_json::from_slice(bytes).ok()?;
    match (envelope.result, envelope.response) {
        (Some(_), None) if query.starts_with("verify ") => {}
        (None, Some(p)) if !query.starts_with("verify ") && p.docs.len() <= 50 => {}
        _ => return None,
    }
    let data: Value = serde_json::from_slice(bytes).ok()?;
    if !data["error"].is_null() {
        return None;
    }
    parse(query, &data)
}

pub(super) fn parse(query: &str, data: &Value) -> Option<Vec<SearchHit>> {
    let (mode, topic) = query.split_once(' ')?;
    if mode == "verify" {
        let row = &data["result"];
        return (row["identifier"].as_str()? == topic)
            .then(|| record(row, true).map(|r| vec![r]))?;
    }
    let medium = kind(mode)?;
    let result = &data["response"];
    let rows = result["docs"].as_array()?;
    let total = result["numFound"].as_u64()?;
    if data["responseHeader"]["status"].as_u64()? != 0
        || rows.len() != total.min(50) as usize
        || result["start"].as_u64()? != 0
    {
        return None;
    }
    let terms = topic.to_lowercase();
    let mut hits = Vec::new();
    for row in rows {
        if row["mediatype"].as_str()? != medium {
            continue;
        }
        let Some(lead) = record(row, false) else {
            continue;
        };
        let title = row["title"].as_str()?.to_lowercase();
        if terms
            .split_whitespace()
            .all(|w| title.split(|c: char| !c.is_alphanumeric()).any(|v| v == w))
        {
            hits.push(lead);
        }
    }
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;

    #[test]
    fn never_overwrite_an_earlier_declaration() {
        for (a, b) in [(ZERO, "other"), ("other", ZERO)] {
            let item = format!(
                r#"{{"identifier":"moon","mediatype":"movies","title":"Moon","licenseurl":"https://{a}","license\u0075rl":"https://{b}"}}"#
            );
            let direct = format!(r#"{{"result":{item}}}"#);
            let page = format!(
                r#"{{"responseHeader":{{"status":0}},"response":{{"numFound":1,"start":0,"docs":[{item}]}}}}"#
            );
            assert!(decode("verify moon", direct.as_bytes()).is_none());
            assert!(decode("video moon", page.as_bytes()).is_none());
        }
        let mut d =
            json!({"responseHeader":{"status":0},"response":{"numFound":0,"start":0,"docs":[]}});
        assert!(
            decode("video moon", d.to_string().as_bytes())
                .unwrap()
                .is_empty()
        );
        d["response"] = json!({"numFound":1,"start":0,"docs":[{"identifier":"moon"}]});
        assert!(decode("video moon", d.to_string().as_bytes()).is_none());
    }

    #[tokio::test]
    async fn check_media_before_limiting() {
        for query in [
            "verify ..",
            "verify a/b",
            "verify @foo",
            "video",
            "image title:city",
            "video foo OR *",
            "book sun",
        ] {
            assert!(plan(&[SOURCE.into()], query).is_err());
        }
        for mode in ["video", "image", "audio"] {
            let q = format!("{mode} Apollo 11");
            assert!(plan(&[SOURCE.into()], &q).unwrap());
            let row = json!({"title":"APOLLO-11","identifier":"a-1","mediatype":kind(mode),"licenseurl":format!("http://{MARK}")});
            let mut rows = Vec::new();
            for (field, value) in [
                ("title", json!("Apollo 111")),
                ("mediatype", json!("texts")),
                ("identifier", json!("../x")),
                ("licenseurl", json!(format!("https://{MARK}foo"))),
                ("licenseurl", json!(format!("https://evil@{ZERO}"))),
                ("licenseurl", json!([format!("https://{MARK}"), "other"])),
                (
                    "licenseurl",
                    json!("https://creativecommons.org.evil/publicdomain/zero/1.0/"),
                ),
            ] {
                let mut bad = row.clone();
                bad[field] = value;
                rows.push(bad);
            }
            rows.extend([row.clone(), row]);
            let data = json!({"responseHeader":{"status":0},"response":{"docs":rows,"numFound":rows.len(),"start":0}});
            let hits = search(SOURCE, &q, 1, async |url| {
                assert!(url.starts_with("https://archive.org/advancedsearch.php?"));
                assert!(
                    Url::parse(&url)
                        .unwrap()
                        .query_pairs()
                        .any(|(k, v)| k == "q"
                            && v.contains("licenseurl:")
                            && v.contains("title:\"Apollo\""))
                );
                Ok(FetchedBody {
                    final_url: url,
                    status: 200,
                    content_type: "application/json".into(),
                    bytes: data.to_string().into_bytes(),
                })
            })
            .await
            .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].meta["license"], "Public Domain Mark 1.0");
            assert_eq!(hits[0].title, "APOLLO-11");
            assert_eq!(parse(&q, &data).unwrap().len(), 2);
        }
        assert!(parse("video moon", &json!({"response":{"docs":[]}})).is_none());
    }

    #[tokio::test]
    async fn exact_item_refetch_reports_changed_or_missing_declaration() {
        let q = "verify archive-id";
        let mut data =
            json!({"result":{"identifier":"other","title":"Public Domain","mediatype":"audio"}});
        assert!(parse(q, &data).is_none());
        data["result"]["identifier"] = json!("archive-id");
        for license in [json!(format!("https://{ZERO}")), Value::Null] {
            data["result"]["licenseurl"] = license.clone();
            let hits = search(SOURCE, q, 1, async |url| {
                assert_eq!(url, "https://archive.org/metadata/archive-id/metadata");
                Ok(FetchedBody {
                    final_url: url,
                    status: 200,
                    content_type: "application/json".into(),
                    bytes: data.to_string().into_bytes(),
                })
            })
            .await
            .unwrap();
            assert_eq!(hits[0].meta["rights_source"], "item_metadata");
            assert_eq!(hits[0].meta.contains_key("license_url"), !license.is_null());
            assert_eq!(
                hits[0].meta["license"],
                if license.is_null() {
                    "Unknown or other license"
                } else {
                    "CC0 1.0"
                }
            );
        }
    }
}

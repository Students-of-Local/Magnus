//! Explicit, source-ordered searches. Never expand a topic into other providers.
pub(super) mod audio;
pub(super) mod books;
pub(super) mod catalogs;
mod hub;
pub(super) mod inventory;
pub(super) mod licenses;
pub(super) mod opportunities;
pub(super) mod phase;
pub(super) mod pinpoint;
pub(super) mod prices;
pub mod private_catalog;
mod records;
pub(super) mod rights;
pub(super) mod scans;
mod sites;
pub(super) mod suppliers;
mod symbols;
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::sanitize_external_text as clean;
use crate::types::SearchHit;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use url::Url;

const RECENT: &str = "builtin:recent";
const PLACES: &str = "builtin:places";
const NEWS: &str = "builtin:news";
const FEED: &str = "https://news.un.org/feed/subscribe/en/news/all/rss.xml";

pub(super) fn selected(raw: &[String]) -> bool {
    raw.iter().any(|s| {
        let source = s.trim().to_ascii_lowercase();
        matches!(source.as_str(), RECENT | NEWS | PLACES)
            || source.starts_with(licenses::SOURCE)
            || catalogs::selected(&source)
            || opportunities::selected(&source)
            || source.starts_with(phase::SOURCE)
            || source.starts_with(scans::SOURCE)
            || source.starts_with(rights::SOURCE)
            || source.starts_with(records::SOURCE)
            || source.starts_with(sites::PREFIX)
            || source.starts_with(suppliers::SOURCE)
            || source.starts_with(hub::PREFIX)
            || audio::selected(&source)
            || source.starts_with(books::SOURCE)
            || source.starts_with(prices::SOURCE)
            || source.starts_with(symbols::SOURCE)
    })
}

pub(super) fn plan(raw: &[String], query: &str) -> Result<bool> {
    if !selected(raw) {
        return Ok(false);
    }
    let source = raw[0].trim().to_ascii_lowercase();
    if source.starts_with(licenses::SOURCE)
        && (source != licenses::SOURCE || !licenses::valid(query))
    {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message: "Use one SPDX ID or plain license name.".into(),
        });
    }
    if opportunities::selected(&source) && opportunities::request(&source, query).is_none() {
        return Err(LssError::InvalidArgument { field: "query".into(),
            message: "Use a public topic up to 160 bytes. For an Ashby board use its slug | job keywords.".into() });
    }
    if catalogs::selected(&source) && !catalogs::valid(&source, query) {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message: "Use MMPDS, NASA and topic, RFC and number, an agent catalog with a name, prs/tests with owner/repo, or prs with owner/repo#42 and optional words."
                .into(),
        });
    }
    if source.starts_with(rights::SOURCE)
        && (source != rights::SOURCE || rights::request(query).is_none())
    {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message:
                "Use video, image or audio with up to 12 title words, or verify and one Archive ID."
                    .into(),
        });
    }
    if source.starts_with(phase::SOURCE)
        && (source != phase::SOURCE || phase::request(query).is_none())
    {
        return Err(LssError::InvalidArgument { field:"query".into(), message:"Use a public name alone or CAS number, triple/boil/fusion/critical and optional comment words, e.g. 7782-39-0 triple equilibrium.".into() });
    }
    if source.starts_with(scans::SOURCE)
        && (source != scans::SOURCE || scans::request(query).is_none())
    {
        return Err(LssError::InvalidArgument { field:"query".into(),
            message:"Use builtin:scans with an edition code and a short public phrase, e.g. en William of Malmesbury.".into() });
    }
    if source.starts_with(prices::SOURCE)
        && (source != prices::SOURCE || prices::request(query).is_none())
    {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message:
                "Use eggs, milk, bread, gasoline, CPI or unemployment with an optional YYYY-MM."
                    .into(),
        });
    }
    if source.starts_with(symbols::SOURCE)
        && (source != symbols::SOURCE || symbols::project(query).is_none())
    {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message:
                "Use builtin:docs with Python, NumPy, SciPy or pandas followed by an API name."
                    .into(),
        });
    }
    if source.starts_with(suppliers::SOURCE)
        && (source != suppliers::SOURCE || suppliers::request(query).is_none())
    {
        return Err(LssError::InvalidArgument {
            field: "query".into(),
            message: "Use browse, plain topic words or fees and one Shopify app handle.".into(),
        });
    }
    if raw.len() != 1
        || (audio::selected(&source) && audio::request(&source, query).is_none())
        || source
            .strip_prefix(hub::PREFIX)
            .is_some_and(|kind| !hub::valid(kind, query))
        || source
            .strip_prefix(sites::PREFIX)
            .is_some_and(|lang| !sites::valid(lang, query))
        || (source.starts_with(books::SOURCE) && (source != books::SOURCE || !books::valid(query)))
        || query.len() > 512
        || (source.starts_with(records::SOURCE)
            && (source != records::SOURCE || records::request(query).is_none()))
        || !query.chars().any(char::is_alphanumeric)
        || (raw[0].trim().eq_ignore_ascii_case(RECENT) && query.contains(['"', '\\', '*', '?']))
    {
        return Err(LssError::InvalidArgument {
            field: "sources".into(),
            message: "Use one discovery source with a plain public topic up to 512 bytes.".into(),
        });
    }
    Ok(true)
}

fn request(source: &str, query: &str, limit: usize, today: NaiveDate) -> String {
    if source == prices::SOURCE {
        return prices::request(query).expect("validated series");
    }
    if let Some(lang) = source.strip_prefix(sites::PREFIX) {
        return sites::request(lang, query);
    }
    if let Some(kind) = source.strip_prefix(hub::PREFIX) {
        return hub::request(kind, query);
    }
    if source == records::SOURCE {
        return records::request(query).expect("validated record query");
    }
    if source == suppliers::SOURCE {
        return suppliers::request(query).expect("validated supplier request");
    }
    let mut url = match source {
        books::SOURCE => return books::request(query),
        NEWS => return FEED.into(),
        RECENT => Url::parse("https://www.ebi.ac.uk/europepmc/webservices/rest/search").unwrap(),
        PLACES => Url::parse("https://geocoding-api.open-meteo.com/v1/search").unwrap(),
        _ => unreachable!(),
    };
    if source == RECENT {
        let start = today - Duration::days(29);
        let terms = format!(
            r#"TITLE_ABS:"{query}" AND SRC:MED AND FIRST_PDATE:[{start} TO {today}] sort_date:y"#
        );
        url.query_pairs_mut().extend_pairs([
            ("query", terms.as_str()),
            ("format", "json"),
            ("resultType", "core"),
            ("pageSize", &limit.max(10).to_string()),
        ]);
    } else {
        url.query_pairs_mut()
            .extend_pairs([("name", query), ("count", &limit.to_string())]);
    }
    url.into()
}

#[cfg(test)]
async fn search(
    source: &str,
    query: &str,
    limit: usize,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    search_with_index(None, source, query, limit, fetch).await
}

pub(super) async fn search_with_index(
    reuse: Option<usize>,
    source: &str,
    query: &str,
    limit: usize,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    let now = Utc::now();

    let invalid = || LssError::Upstream {
        provider: source.into(),
        message: "Unavailable or inconsistent public records.".into(),
    };
    if source == licenses::SOURCE {
        let body = fetch(licenses::URL.into()).await.map_err(|_| invalid())?;
        if body.status != 200 || body.final_url != licenses::URL || body.bytes.len() > 1_000_000 {
            return Err(invalid());
        }
        let data: Value = serde_json::from_slice(&body.bytes).map_err(|_| invalid())?;
        let mut hits = licenses::parse(query, &data).ok_or_else(invalid)?;
        hits.truncate(limit);
        return Ok(hits);
    }
    if source == symbols::SOURCE {
        return inventory::lookup(query, limit, reuse, fetch).await;
    }
    if source == phase::SOURCE {
        let url = phase::request(query).ok_or_else(invalid)?;
        let body = {
            let _slot = phase::reserve().await;
            fetch(url.clone()).await.map_err(|_| invalid())?
        };
        if !phase::accepts(&body, &url) {
            return Err(invalid());
        }
        return phase::parse(query, &body.bytes, limit).ok_or_else(invalid);
    }
    let url = if opportunities::selected(source) {
        opportunities::request(source, query).ok_or_else(invalid)?
    } else if audio::selected(source) {
        audio::request(source, query).ok_or_else(invalid)?
    } else if source == rights::SOURCE {
        rights::request(query).ok_or_else(invalid)?
    } else if source == scans::SOURCE {
        scans::request(query).ok_or_else(invalid)?
    } else {
        request(source, query, limit, now.date_naive())
    };
    let _slot = if source == audio::MUSIC {
        Some(audio::reserve().await)
    } else {
        None
    };
    let _reservation = if source == books::SOURCE {
        Some(books::reserve().await)
    } else {
        None
    };
    let body = fetch(url.clone()).await.map_err(|_| invalid())?;
    if body.status != 200 || body.final_url != url {
        return Err(invalid());
    }
    if opportunities::selected(source) {
        // Apply site filters before the final result limit.
        return opportunities::parse(source, query, now.date_naive(), &body.bytes)
            .ok_or_else(invalid);
    }
    let mut hits = if source == scans::SOURCE {
        let malformed = || LssError::Parse {
            source_name: source.into(),
            message: "Invalid scan search response.".into(),
        };
        let data: Value = serde_json::from_slice(&body.bytes).map_err(|_| malformed())?;
        if !data["error"].is_null() {
            return Err(invalid());
        }
        scans::parse(query, &data).ok_or_else(malformed)?
    } else {
        parse(source, query, now, &body.bytes).ok_or_else(invalid)?
    };
    hits.truncate(limit);
    Ok(hits)
}

fn parse(source: &str, query: &str, now: DateTime<Utc>, body: &[u8]) -> Option<Vec<SearchHit>> {
    if source == rights::SOURCE {
        return rights::decode(query, body);
    }
    if source == NEWS {
        return news(std::str::from_utf8(body).ok()?, query, now);
    }
    if source == suppliers::SOURCE {
        return suppliers::parse(query, body);
    }
    let data: Value = serde_json::from_slice(body).ok()?;
    if !data["error"].is_null() {
        return None;
    }
    if let Some(lang) = source.strip_prefix(sites::PREFIX) {
        return sites::parse(source, lang, query, &data);
    }
    if let Some(kind) = source.strip_prefix(hub::PREFIX) {
        return hub::parse(source, kind, query, &data);
    }
    if source == prices::SOURCE {
        return prices::parse(query, now.date_naive(), &data);
    }
    if audio::selected(source) {
        return audio::parse(source, query, now, &data);
    }
    if source == records::SOURCE {
        return records::parse(query, &data);
    }
    if source == books::SOURCE {
        return books::parse(&data);
    }
    if source == PLACES {
        if data.get("results").is_none() && data["generationtime_ms"].is_number() {
            return Some(vec![]);
        }
        let rows = data["results"].as_array()?;
        if rows.len() > 30 {
            return None;
        }
        return rows.iter().map(place).collect();
    }
    let rows = data["resultList"]["result"].as_array()?;
    let total = data["hitCount"].as_u64()?;
    if rows.len() > 30 || total < rows.len() as u64 || (total == 0) != rows.is_empty() {
        return None;
    }
    let mut hits = Vec::new();
    for row in rows {
        if let Some(hit) = article(row, query, now.date_naive())? {
            hits.push(hit);
        }
    }
    // Ask for date order upstream and keep ties stable.
    hits.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    Some(hits)
}

fn hit(source: &str, category: &str, title: &str, url: String, snippet: &str) -> Option<SearchHit> {
    let title = clean(title.trim(), 400);
    (!title.is_empty()).then(|| SearchHit {
        source: source.into(),
        category: category.into(),
        title,
        url,
        snippet: clean(snippet, 600),
        published_at: None,
        author: None,
        decisions: Default::default(),
        score: 0.,
        meta: Default::default(),
    })
}

fn article(row: &Value, query: &str, today: NaiveDate) -> Option<Option<SearchHit>> {
    let date: NaiveDate = row["firstPublicationDate"].as_str()?.parse().ok()?;
    let types = row["pubTypeList"]["pubType"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    if let Some(list) = row.get("commentCorrectionList") {
        for link in list.get("commentCorrection")?.as_array()? {
            let kind = link.get("type")?.as_str()?.trim();
            if kind.is_empty() {
                return None;
            }
            if kind.to_lowercase().contains("retract") {
                return Some(None);
            }
        }
    }
    if !(today - Duration::days(29)..=today).contains(&date)
        || !types
            .iter()
            .any(|t| t.eq_ignore_ascii_case("Journal Article"))
        || types
            .iter()
            .any(|t| t.to_ascii_lowercase().contains("retract"))
        || row
            .get("isRetracted")
            .is_some_and(|v| v != "N" && v != false)
    {
        return Some(None);
    }
    let pmid = row["pmid"].as_str()?;
    if row["source"] != "MED"
        || pmid.is_empty()
        || pmid.len() > 10
        || !pmid.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let title = row["title"].as_str()?;
    let abstract_text = row["abstractText"].as_str().unwrap_or("");
    let normalize = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let phrase = normalize(query);
    if ![title, abstract_text]
        .iter()
        .any(|s| super::contains_term(&normalize(s), &phrase))
    {
        return Some(None);
    }
    let journal = clean(row["journalInfo"]["journal"]["title"].as_str()?, 220);
    let mut h = hit(
        RECENT,
        "paper",
        title,
        format!("https://pubmed.ncbi.nlm.nih.gov/{pmid}/"),
        abstract_text,
    )?;
    let author = clean(row["authorString"].as_str().unwrap_or("").trim(), 250);
    if author.is_empty() || journal.trim().is_empty() {
        return Some(None);
    }
    h.author = Some(author);
    h.published_at = Some(date.to_string());
    let indexed: NaiveDate = row["firstIndexDate"].as_str()?.parse().ok()?;
    h.meta.insert("first_indexed".into(), json!(indexed));
    h.meta.insert("pmid".into(), json!(pmid));
    h.meta.insert("journal".into(), json!(journal));
    h.meta.insert(
        "publication_types".into(),
        json!(clean(&types.join(", "), 240)),
    );
    if let Some(doi) = row["doi"].as_str()
        && doi.starts_with("10.")
        && doi.contains('/')
        && !doi.contains(char::is_whitespace)
        && clean(doi, 200) == doi
    {
        h.meta.insert("doi".into(), json!(doi));
    }
    Some(Some(h))
}

fn place(row: &Value) -> Option<SearchHit> {
    let lat = row["latitude"].as_f64()?;
    let lon = row["longitude"].as_f64()?;
    if lat.abs() > 90. || lon.abs() > 180. {
        return None;
    }
    let region = ["admin1", "country"]
        .iter()
        .filter_map(|k| row[*k].as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut h = hit(
        PLACES,
        "place",
        row["name"].as_str()?,
        format!("https://www.openstreetmap.org/?mlat={lat}&mlon={lon}#map=11/{lat}/{lon}"),
        &region,
    )?;
    h.meta.insert("latitude".into(), json!(lat));
    h.meta.insert("longitude".into(), json!(lon));
    h.meta
        .insert("geonames_id".into(), json!(row["id"].as_u64()?));
    h.meta
        .insert("publisher".into(), json!("Open-Meteo / GeoNames"));
    Some(h)
}

fn news(xml: &str, query: &str, now: DateTime<Utc>) -> Option<Vec<SearchHit>> {
    news_feed(xml, query, now, false)
}

fn news_feed(
    xml: &str,
    query: &str,
    now: DateTime<Utc>,
    require_current: bool,
) -> Option<Vec<SearchHit>> {
    let mut current = false;
    let options = roxmltree::ParsingOptions {
        nodes_limit: 10000,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, options).ok()?;
    let rss = doc.root_element();
    if !rss.has_tag_name("rss") {
        return None;
    }
    let channel = rss.children().find(|n| n.has_tag_name("channel"))?;
    let mut hits = Vec::new();
    let phrase = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut items = channel
        .children()
        .filter(|n| n.has_tag_name("item"))
        .peekable();
    items.peek()?;
    for item in items {
        let read = |name: &str| item.children().find(|n| n.has_tag_name(name))?.text();
        let date = DateTime::parse_from_rfc2822(read("pubDate")?)
            .ok()?
            .with_timezone(&Utc);
        let title = read("title")?;
        let desc = read("description").unwrap_or("");
        if !(now - Duration::days(7)..=now).contains(&date) {
            continue;
        }
        let matches = [title, desc].iter().any(|s| {
            super::contains_term(
                &s.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase(),
                &phrase,
            )
        });
        if !matches && !require_current {
            continue;
        }
        let guid = read("guid")?;
        let path = guid.strip_prefix("https://news.un.org/en/story/")?;
        let segments = path.split('/').collect::<Vec<_>>();
        if segments.len() != 3
            || segments
                .iter()
                .any(|s| s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        let mut h = hit(NEWS, "news", title, guid.into(), desc)?;
        current = true;
        if !matches {
            continue;
        }
        h.published_at = Some(date.to_rfc3339());
        h.meta.insert("publisher".into(), json!("UN News"));
        hits.push(h);
    }
    (current || !require_current).then_some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn now() -> DateTime<Utc> {
        "2026-02-01T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn explicit_public_routes_are_isolated() {
        for source in [NEWS, PLACES, RECENT] {
            assert!(plan(&[source.into()], "a").unwrap());
            assert!(plan(&[source.into(), "all".into()], "a").is_err());
            assert!(parse(source, "a", now(), b"{}").is_none());
        }
        assert!(plan(&[RECENT.into()], r#"x" OR *"#).is_err());
        assert_eq!(request(NEWS, "secret", 4, now().date_naive()), FEED);
        let url = Url::parse(&request(RECENT, "A & B", 3, now().date_naive())).unwrap();
        assert_eq!(
            url.query_pairs().next().unwrap().1,
            r#"TITLE_ABS:"A & B" AND SRC:MED AND FIRST_PDATE:[2026-01-03 TO 2026-02-01] sort_date:y"#
        );
        assert!(
            request(PLACES, "München", 3, now().date_naive())
                .ends_with("name=M%C3%BCnchen&count=3")
        );
    }

    #[test]
    fn publication_window_ignores_index_date_and_citations() {
        let row = |date: &str, kind: &str| {
            json!({"source":"MED","pmid":"1234","doi":"10.1000/xyz","authorString":"B Example",
            "firstPublicationDate":date,"firstIndexDate":"2026-01-31","title":"New evidence","abstractText":"Topic  X",
            "journalInfo":{"journal":{"title":"Journal"}},"pubTypeList":{"pubType":["Journal Article",kind]}})
        };
        let mut example = row("2026-02-01", "Trial");
        example["title"] = json!("Health outcomes in Spain");
        assert!(
            article(&example, "pain", now().date_naive())
                .unwrap()
                .is_none()
        );
        example["title"] = json!("Symptoms (pain), effects of PD-1");
        for term in ["pain", "PD-1", " Topic    X "] {
            assert!(
                article(&example, term, now().date_naive())
                    .unwrap()
                    .is_some()
            );
        }
        for invalid in [
            json!(null),
            json!({}),
            json!({"type":"Retraction in"}),
            json!([{}]),
            json!([{"type":4}]),
            json!([{"type":" "}]),
        ] {
            example["commentCorrectionList"] = json!({"commentCorrection": invalid});
            assert!(article(&example, "pain", now().date_naive()).is_none());
        }
        let mut flagged = row("2026-02-01", "Trial");
        flagged["doi"] = json!(format!("10.1234/{}", "x".repeat(210)));
        assert!(
            !article(&flagged, "topic x", now().date_naive())
                .unwrap()
                .unwrap()
                .meta
                .contains_key("doi")
        );
        flagged["isRetracted"] = json!("Y");
        assert!(
            article(&flagged, "topic x", now().date_naive())
                .unwrap()
                .is_none()
        );
        let mut linked = row("2026-02-01", "Trial");
        linked["commentCorrectionList"] = json!({"commentCorrection":[{"type":"Retraction in"}]});
        let data = json!({"hitCount":6,"resultList":{"result":[row("2026-01-02","Review"),
            row("2026-01-03","Review"),row("2026-02-02","Trial"),
            row("2026-02-01","Retracted Publication"),linked,row("2026-02-01","Trial")]}});
        let hits = parse(RECENT, "topic x", now(), data.to_string().as_bytes()).unwrap();
        assert_eq!(hits.len(), 2);
        let h = &hits[0];
        assert_eq!(h.published_at.as_deref(), Some("2026-02-01"));
        assert_eq!(h.meta["journal"], "Journal");
        assert_eq!(h.meta["publication_types"], "Journal Article, Trial");
        assert_eq!(h.meta["first_indexed"], "2026-01-31");
        assert_eq!(h.meta["doi"], "10.1000/xyz");
        assert_eq!(h.url, "https://pubmed.ncbi.nlm.nih.gov/1234/");
        assert!(
            parse(RECENT, "else", now(), data.to_string().as_bytes())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn only_recent_original_reporting() {
        let story = |seconds| {
            format!(
                "<item><title>Space &amp; time</title><guid>https://news.un.org/en/story/2026/01/1</guid><pubDate>{}</pubDate></item>",
                (now() + Duration::seconds(seconds)).to_rfc2822()
            )
        };
        let items = [0, 1, -604800, -604801].map(story).join("");
        let feed = format!("<rss><channel>{items}</channel></rss>");
        let hits = news(&feed, "space", now()).unwrap();
        assert!(
            news(
                &feed.replace("Space", "UN awards science prize"),
                "war",
                now()
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            news(&feed.replace("Space", "War, peace"), "war", now())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].meta["publisher"], "UN News");
        assert_eq!(hits[0].title, "Space & time");
        assert_eq!(
            hits[1].published_at.as_deref(),
            Some("2026-01-25T00:00:00+00:00")
        );
        assert!(news(&feed.replace("news.un.org", "other.org"), "space", now()).is_none());
        assert!(news(&feed.replace("pubDate", "date"), "space", now()).is_none());
        assert!(news(&feed[..feed.len() - 1], "space", now()).is_none());
    }

    #[test]
    fn map_links_only_take_valid_coordinates() {
        let mut p =
            json!({"latitude":48.0,"longitude":11.0,"id":123,"name":"Munich","country":"Germany"});
        let h = place(&p).unwrap();
        assert_eq!(
            h.url,
            "https://www.openstreetmap.org/?mlat=48&mlon=11#map=11/48/11"
        );
        assert_eq!(h.meta["geonames_id"], 123);
        p["longitude"] = json!(-181);
        assert!(place(&p).is_none());
        assert!(
            parse(PLACES, "q", now(), br#"{"generationtime_ms":0.1}"#)
                .unwrap()
                .is_empty()
        );
    }
}

//! Goodreads identifiers are leads from Open Library, never fetched here.
use super::{SearchHit, Url, Value, clean, hit, json};
use std::collections::HashSet;
use std::time::Duration;
use tokio::{sync::Mutex, time::Instant};

pub(in crate::search) const SOURCE: &str = "builtin:goodreads";
const FIELDS: &str =
    "key,title,author_name,id_goodreads,editions,editions.key,editions.title,editions.id_goodreads";

// Serialize this low-volume route. The shared HTTP transport also honors Retry-After.
static NEXT: Mutex<Option<Instant>> = Mutex::const_new(None);

pub(super) struct Reservation(tokio::sync::MutexGuard<'static, Option<Instant>>);

impl Drop for Reservation {
    fn drop(&mut self) {
        // Count from completion, even on an error or cancelled fetch. Transport
        // backoff and DNS can delay the actual request past its original slot.
        *self.0 = Some(Instant::now() + Duration::from_secs(1));
    }
}

pub(super) async fn reserve() -> Reservation {
    let next = NEXT.lock().await;
    if let Some(t) = *next {
        tokio::time::sleep_until(t).await;
    }
    Reservation(next)
}

pub(super) fn valid(query: &str) -> bool {
    static PLAIN: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}\p{M} .,’'&-]+$").unwrap());
    PLAIN.is_match(query)
        && !query.contains("&&")
        && !query
            .split_whitespace()
            .any(|s| s.starts_with('-') || matches!(s, "AND" | "OR" | "NOT"))
}

pub(super) fn request(query: &str) -> String {
    let mut url = Url::parse("https://openlibrary.org/search.json").unwrap();
    url.query_pairs_mut()
        .extend_pairs([("q", query), ("fields", FIELDS), ("limit", "15")]);
    url.into()
}

fn numeric(s: &str) -> bool {
    (1..=18).contains(&s.len()) && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

fn key(row: &Value, edition: bool) -> Option<&str> {
    let key = row["key"].as_str()?;
    let (prefix, suffix) = if edition {
        ("/books/OL", 'M')
    } else {
        ("/works/OL", 'W')
    };
    numeric(key.strip_prefix(prefix)?.strip_suffix(suffix)?).then_some(key)
}

fn ids(row: &Value) -> impl Iterator<Item = &str> {
    row["id_goodreads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| numeric(s))
}

fn lead(work: &Value) -> Option<(SearchHit, &str)> {
    let work_key = key(work, false)?;
    let title = work["title"].as_str()?.trim();
    if clean(title, 400).is_empty() {
        return None;
    }
    // Only pair an edition with an identifier on that very edition. A work
    // aggregates many translations and printings in no guaranteed order.
    let edition = work
        .pointer("/editions/docs")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter().find_map(|row| {
                let title = row["title"].as_str()?.trim();
                if clean(title, 400).is_empty() {
                    return None;
                }
                Some((key(row, true)?, title, ids(row).next()?, "edition"))
            })
        });
    let (path, title, id, scope) = match edition {
        Some(e) => e,
        None => (work_key, title, ids(work).next()?, "work"),
    };
    let mut row = hit(
        SOURCE,
        "book",
        title,
        format!("https://openlibrary.org{path}"),
        if scope == "edition" {
            "Open Library lists this Goodreads ID for the edition. Verify the listing."
        } else {
            "Open Library links this work to a Goodreads edition. The printing or language may differ."
        },
    )?;
    row.author = work
        .pointer("/author_name/0")
        .and_then(Value::as_str)
        .map(|s| clean(s, 160))
        .filter(|s| !s.is_empty());
    row.meta.insert(
        "goodreads_url".into(),
        json!(format!("https://www.goodreads.com/book/show/{id}")),
    );
    row.meta.insert("scope".into(), json!(scope));
    Some((row, work_key))
}

pub(super) fn parse(data: &Value) -> Option<Vec<SearchHit>> {
    let total = data["numFound"].as_u64()?;
    let docs = data["docs"].as_array()?;
    if data.get("errors").is_some()
        || data["start"] != 0
        || docs.len() > 15
        || docs.len() as u64 > total
        || (total == 0) != docs.is_empty()
    {
        return None;
    }
    let (mut works, mut links) = (HashSet::new(), HashSet::new());
    let mut out = vec![];
    for (row, work) in docs.iter().filter_map(lead) {
        if !works.contains(work) && links.insert(row.meta["goodreads_url"].as_str()?.to_owned()) {
            works.insert(work);
            out.push(row);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;

    fn work(id: &str, gr: &str) -> Value {
        json!({"key":format!("/works/OL{id}W"), "title":"Collected Poems", "author_name":["A. Poet"], "id_goodreads":[gr]})
    }

    #[tokio::test]
    async fn book_request_is_explicit_and_limited_after_deduplication() {
        let src = SOURCE.to_owned();
        assert!(plan(&[src.clone(), "web".into()], "Poems").is_err());
        assert!(plan(&[format!("{SOURCE}:other")], "Poems").is_err());
        for bad in [
            "Poems -translations",
            "title:book",
            "a OR b",
            "foo*",
            "?q=1",
            "(a|b)",
        ] {
            assert!(plan(std::slice::from_ref(&src), bad).is_err());
        }
        for title in ["978-1-56619-909-4", "Sainte-Beuve", "Café", "गोदान"] {
            assert!(plan(std::slice::from_ref(&src), title).unwrap());
        }
        let q = "Español & English";
        assert!(plan(&[src], q).unwrap());
        let hits = search(SOURCE,q,2,async |url| {
            let target = Url::parse(&url).unwrap();
            assert_eq!(target.origin().ascii_serialization(),"https://openlibrary.org");
            assert_eq!(target.path(), "/search.json");
            assert!(target.query_pairs().eq([("q".into(),q.into()),("fields".into(),"key,title,author_name,id_goodreads,editions,editions.key,editions.title,editions.id_goodreads".into()),("limit".into(),"15".into())]));
            Ok(FetchedBody{status:200,final_url:url,content_type:"application/json".into(),
                bytes:json!({"numFound":6, "start":0, "docs":[work("1","8"),work("1","3"),work("2","8"),work("3","../4"),work("4","3"),work("5","7")]}).to_string().into_bytes()})
        }).await.unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].url, "https://openlibrary.org/works/OL4W");
        assert_eq!(hits[1].meta["scope"], "work");
        assert_eq!(
            hits[1].meta["goodreads_url"],
            "https://www.goodreads.com/book/show/3"
        );
        assert_eq!(hits[1].author.as_deref(), Some("A. Poet"));
    }

    #[test]
    fn edition_ids_are_not_borrowed_from_the_work_or_a_sibling() {
        let mut w = work("7", "94");
        w["editions"] = json!({"docs":[
            {"key":"/books/OL1M","title":"Translation"},
            {"key":"/books/OL2M","title":"Second edition","id_goodreads":["x","83"]},
            {"key":"/books/OL3M","title":"Third","id_goodreads":["77"]}]});
        let (row, _) = lead(&w).unwrap();
        assert_eq!(row.title, "Second edition");
        assert_eq!(row.url, "https://openlibrary.org/books/OL2M");
        assert_eq!(row.meta["scope"], "edition");
        assert_eq!(
            row.meta["goodreads_url"],
            "https://www.goodreads.com/book/show/83"
        );
        w["editions"]["docs"].as_array_mut().unwrap().truncate(1);
        let (row, _) = lead(&w).unwrap();
        assert_eq!(row.meta["scope"], "work");
        assert_eq!(
            row.meta["goodreads_url"],
            "https://www.goodreads.com/book/show/94"
        );
        w["id_goodreads"] = json!([null, "0", "01", "9?x", 42]);
        assert!(lead(&w).is_none());
        assert!(lead(&work("1/../2", "8")).is_none());
    }

    #[test]
    fn only_a_real_empty_envelope_is_a_clean_catalog_miss() {
        assert!(
            parse(&json!({"numFound":0,"start":0,"docs":[]}))
                .unwrap()
                .is_empty()
        );
        for n in [15, 16] {
            let docs = vec![work("1", "1"); n];
            assert_eq!(
                parse(&json!({"numFound":n,"start":0,"docs":docs})).is_some(),
                n == 15
            );
        }
        for bad in [
            json!({}),
            json!({"numFound":0,"start":0,"docs":[],"errors":["denied"]}),
            json!({"numFound":1,"start":0,"docs":[]}),
            json!({"numFound":0,"start":0,"docs":[{}]}),
        ] {
            assert!(parse(&bad).is_none());
        }
    }

    #[tokio::test]
    async fn a_delayed_dispatch_cannot_consume_the_next_cooldown() {
        let first = reserve().await;
        // Model a queued request held up by transport backoff past its reservation.
        tokio::time::sleep(Duration::from_millis(1050)).await;
        let second = tokio::spawn(async {
            let _guard = reserve().await;
            Instant::now()
        });
        let started = Instant::now();
        drop(first);
        assert!(second.await.unwrap().duration_since(started) >= Duration::from_millis(990));
    }
}

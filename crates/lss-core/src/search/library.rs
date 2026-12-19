//! One bounded catalog request. A catalog entry does not license the underlying book.
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::FetchedBody;
use crate::security::sanitize_external_text;
use crate::types::SearchHit;
use serde_json::Value;
use std::collections::BTreeMap;

const TEXTBOOKS: &str = "builtin:textbooks";
const REFERENCE: &str = "builtin:reference";
const PUBLIC_DOMAIN: &str = "builtin:public-domain";

pub(super) fn accepts(source: &str) -> bool {
    matches!(source, TEXTBOOKS | REFERENCE | PUBLIC_DOMAIN)
}

pub(super) async fn search(
    source: &str,
    query: &str,
    limit: usize,
    fetch: impl AsyncFnOnce(String) -> Result<FetchedBody>,
) -> Result<Vec<SearchHit>> {
    let invalid = |field: &str| LssError::InvalidArgument {
        field: field.into(),
        message: "expected a library source and nonempty term or positive Gutenberg id".into(),
    };
    let term = query.trim();
    if term.is_empty() {
        return Err(invalid("query"));
    }
    let q = urlencoding_component(term);
    let rows = limit.clamp(1, 25);
    let mut wanted = None;
    let (host, path, key) = match source {
        TEXTBOOKS => (
            "open.umn.edu",
            format!("opentextbooks/textbooks.json?q={q}"),
            "data",
        ),
        REFERENCE => (
            "openlibrary.org",
            format!(
                "search.json?q={q}&limit={rows}&fields=key,title,first_publish_year,author_name,editions,editions.key,editions.title,editions.edition_name,editions.publish_date,editions.publisher,editions.isbn"
            ),
            "docs",
        ),
        PUBLIC_DOMAIN => {
            let path = if let Some(raw) = term.strip_prefix("id:") {
                let id = raw
                    .trim()
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("query"))?;
                wanted = Some(id);
                format!("books/{id}/")
            } else {
                format!("books/?search={q}")
            };
            ("gutendex.com", path, "results")
        }
        _ => return Err(invalid("source")),
    };
    let upstream = |message| LssError::Upstream {
        provider: source.into(),
        message,
    };
    let response = fetch(format!("https://{host}/{path}"))
        .await
        .map_err(|_| upstream("catalog request failed".into()))?;
    if !(200..300).contains(&response.status) {
        return Err(upstream(format!("HTTP {}", response.status)));
    }
    if !response.final_url.starts_with(&format!("https://{host}/")) {
        return Err(upstream("unexpected catalog origin".into()));
    }
    let malformed = || LssError::Parse {
        source_name: source.into(),
        message: "invalid catalog response".into(),
    };
    let value: Value = serde_json::from_slice(&response.bytes).map_err(|_| malformed())?;
    let books = if let Some(id) = wanted {
        if value["id"] != id {
            return Err(malformed());
        }
        std::slice::from_ref(&value)
    } else {
        value[key].as_array().ok_or_else(malformed)?.as_slice()
    };
    // Gutendex lists at most 32 results. Check each record's rights locally.
    let hits: Vec<_> = books
        .iter()
        .take(32)
        .filter_map(|b| book(source, b))
        .take(limit.min(25))
        .collect();
    let filtered = source == PUBLIC_DOMAIN
        && books.iter().take(32).any(|b| {
            b["id"].as_u64().is_some_and(|id| id > 0)
                && text(&b["title"]).is_some()
                && b["media_type"].is_string()
                && (b["media_type"] != "Text" || b["copyright"] != false)
        });
    if hits.is_empty() && !books.is_empty() && !filtered && limit > 0 {
        return Err(malformed());
    }
    Ok(hits)
}

fn text(value: &Value) -> Option<String> {
    fields(value).next()
}

fn fields(value: &Value) -> impl Iterator<Item = String> + '_ {
    value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
        .iter()
        .take(32)
        .filter_map(Value::as_str)
        .map(|x| sanitize_external_text(x.trim(), 240))
        .filter(|s| !s.trim().is_empty())
}

fn field(key: &str, value: &Value) -> Option<String> {
    if !key.starts_with("isbn") {
        return text(value);
    }
    fields(value).find_map(|raw| {
        let n: String = raw.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
        let check = match n.len() {
            13 if key != "isbn10"
                && (n.starts_with("978") || n.starts_with("979"))
                && n.bytes().all(|c| c.is_ascii_digit()) =>
            {
                n.bytes()
                    .enumerate()
                    .map(|(i, c)| usize::from(c - b'0') * (1 + 2 * (i % 2)))
                    .sum::<usize>()
                    % 10
            }
            10 if key != "isbn13"
                && n.bytes()
                    .enumerate()
                    .all(|(i, c)| c.is_ascii_digit() || (i == 9 && c == b'X')) =>
            {
                n.bytes()
                    .enumerate()
                    .map(|(i, c)| (if c == b'X' { 10 } else { usize::from(c - b'0') }) * (10 - i))
                    .sum::<usize>()
                    % 11
            }
            _ => return None,
        };
        (check == 0).then_some(n)
    })
}

fn ol_key<'a>(item: &'a Value, prefix: &str, suffix: char) -> Option<&'a str> {
    let key = item["key"].as_str()?;
    let digits = key.strip_prefix(prefix)?.strip_suffix(suffix)?;
    (!digits.is_empty() && digits.len() <= 18 && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some(key)
}

fn book(source: &str, b: &Value) -> Option<SearchHit> {
    let mut meta = BTreeMap::<String, Value>::new();
    let mut title = text(&b["title"])?;
    let (catalog, category, url, author, published_at) = match source {
        TEXTBOOKS => {
            let id = b["id"].as_u64().filter(|n| *n > 0)?;
            let url = b["url"].as_str()?;
            let slug = url.strip_prefix("https://open.umn.edu/opentextbooks/textbooks/")?;
            if slug.is_empty()
                || slug.len() > 512
                || !slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return None;
            }
            meta.insert("textbook_id".into(), id.into());
            if let Some(year) = b["copyright_year"]
                .as_u64()
                .filter(|y| (1000..=9999).contains(y))
            {
                meta.insert("copyright_year".into(), year.into());
            }
            for (key, v) in [
                ("edition", &b["edition_statement"]),
                ("license", &b["license"]),
                ("isbn13", &b["isbn13"]),
                ("isbn10", &b["isbn10"]),
                ("publisher", &b["publishers"][0]["name"]),
            ] {
                if let Some(s) = field(key, v) {
                    meta.insert(key.into(), s.into());
                }
            }
            let author = b["contributors"]
                .as_array()
                .and_then(|list| list.iter().take(30).find(|p| p["contribution"] == "Author"))
                .map(|p| {
                    ["first_name", "middle_name", "last_name"]
                        .iter()
                        .filter_map(|k| text(&p[*k]))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty());
            (
                "Open Textbook Library",
                "open_textbook",
                url.to_string(),
                author,
                None,
            )
        }
        REFERENCE => {
            let work = ol_key(b, "/works/OL", 'W')?;
            meta.insert("work_key".into(), work.into());
            if let Some(year) = b["first_publish_year"]
                .as_u64()
                .filter(|y| (1000..=9999).contains(y))
            {
                meta.insert("first_publish_year".into(), year.into());
            }
            let mut key = work;
            let mut date = None;
            // Keep the selected edition together. Work-level ISBNs can describe other editions.
            if let Some(ed) = b.pointer("/editions/docs/0") {
                key = ol_key(ed, "/books/OL", 'M')?;
                meta.insert("edition_key".into(), key.into());
                title = text(&ed["title"]).unwrap_or(title);
                date = text(&ed["publish_date"]);
                for (out, k) in [
                    ("edition", "edition_name"),
                    ("isbn", "isbn"),
                    ("publisher", "publisher"),
                ] {
                    if let Some(s) = field(out, &ed[k]) {
                        meta.insert(out.into(), s.into());
                    }
                }
            }
            (
                "Open Library",
                "reference_book",
                format!("https://openlibrary.org{key}"),
                text(&b["author_name"]),
                date,
            )
        }
        PUBLIC_DOMAIN => {
            if b["copyright"].as_bool() != Some(false) || b["media_type"] != "Text" {
                return None;
            }
            let id = b["id"].as_u64().filter(|n| *n > 0)?;
            meta.insert("gutenberg_id".into(), id.into());
            meta.insert("copyright".into(), false.into());
            meta.insert("jurisdiction".into(), "US".into());
            (
                "Gutendex (Project Gutenberg)",
                "ebook_public_domain",
                format!("https://www.gutenberg.org/ebooks/{id}"),
                text(&b["authors"][0]["name"]),
                None,
            )
        }
        _ => return None,
    };
    meta.insert("catalog".into(), catalog.into());
    let note = if source == PUBLIC_DOMAIN {
        "US public-domain catalog signal only. Check the edition and local rights."
    } else {
        "Catalog metadata only. Check access and reuse terms."
    };
    Some(SearchHit {
        title,
        url,
        snippet: format!("{catalog}. {note}"),
        source: source.into(),
        category: category.into(),
        published_at,
        author,
        score: 0.0,
        decisions: BTreeMap::new(),
        meta,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body(final_url: String, data: Value) -> Result<FetchedBody> {
        Ok(FetchedBody {
            final_url,
            status: 200,
            content_type: "application/json".into(),
            bytes: data.to_string().into_bytes(),
        })
    }

    #[tokio::test]
    async fn catalog_license_is_not_a_public_domain_claim() {
        let mut b = json!({"id":10,"title":"Calculus","url":"https://open.umn.edu/opentextbooks/textbooks/calculus",
            "edition_statement":"Third Edition","copyright_year":1991,"isbn13":"9780961408824",
            "contributors":[{"contribution":"Author","first_name":"Gilbert","last_name":"Strang"}],
            "license":"Attribution-NonCommercial-ShareAlike","publishers":[{"name":"Wellesley-Cambridge Press"}]});
        let hits = search(TEXTBOOKS, "calculus & art", 1, async |u| {
            assert!(u.ends_with("q=calculus+%26+art"));
            body(u, json!({"data":[b,b]}))
        })
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].author.as_deref(), Some("Gilbert Strang"));
        assert_eq!(hits[0].meta["edition"], "Third Edition");
        assert_eq!(hits[0].meta["copyright_year"], 1991);
        assert!(book(PUBLIC_DOMAIN, &b).is_none());
        b["url"] = "https://open.umn.edu.example.org/opentextbooks/textbooks/calculus".into();
        assert!(book(TEXTBOOKS, &b).is_none());
    }

    #[test]
    fn reference_keeps_edition_fields_together() {
        let mut b = json!({"key":"/works/OL30954828W","title":"Dictionary","first_publish_year":1999,
            "isbn":["unrelated"],"editions":{"docs":[{"key":"/books/OL42523521M","title":"Little Oxford English Dictionary",
            "publisher":["Oxford"],"publish_date":["Dec 02, 2015"],"isbn":["","unrelated","9780195684491","9780195684490"]}]}});
        let h = book(REFERENCE, &b).unwrap();
        assert_eq!(h.url, "https://openlibrary.org/books/OL42523521M");
        assert_eq!(h.meta["isbn"], "9780195684490");
        assert_eq!(h.published_at.as_deref(), Some("Dec 02, 2015"));
        b["editions"]["docs"][0]["key"] = "/books/OL1M/../evil".into();
        assert!(book(REFERENCE, &b).is_none());
        b["editions"] = Value::Null;
        assert!(!book(REFERENCE, &b).unwrap().meta.contains_key("isbn"));
    }

    #[tokio::test]
    async fn only_explicit_false_for_matching_gutenberg_texts() {
        assert!(
            search(PUBLIC_DOMAIN, "austen", 3, async |u| body(
                u,
                json!({"results":[null,{},{"id":1342,"copyright":false,"media_type":"Text"}]})
            ))
            .await
            .is_err()
        );
        let mut b = json!({"id":1342,"title":"Pride and Prejudice","media_type":"Text"});
        assert!(book(PUBLIC_DOMAIN, &b).is_none());
        for flag in [json!(true), json!("false"), json!(0), Value::Null] {
            b["copyright"] = flag;
            assert!(book(PUBLIC_DOMAIN, &b).is_none());
        }
        b["copyright"] = false.into();
        b["media_type"] = "Sound".into();
        assert!(book(PUBLIC_DOMAIN, &b).is_none());
        b["media_type"] = "Text".into();
        assert!(
            search(REFERENCE, "art", 1, async |u| body(
                u,
                json!({"docs":[{"key":"bad","title":"Art"}]})
            ))
            .await
            .is_err()
        );
        let hits = search(PUBLIC_DOMAIN, "id:1342", 1, async |u| body(u, b.clone()))
            .await
            .unwrap();
        assert_eq!(hits[0].meta["jurisdiction"], "US");
        assert!(
            search(PUBLIC_DOMAIN, "id:1", 1, async |u| body(u, b))
                .await
                .is_err()
        );
        assert!(
            search(PUBLIC_DOMAIN, "austen", 1, async |_| body(
                "https://gutendex.com.bad/".into(),
                json!({"results":[]})
            ))
            .await
            .is_err()
        );
        assert!(
            search(REFERENCE, "art", 1, async |u| body(
                u,
                json!({"docs":false})
            ))
            .await
            .is_err()
        );
    }
}

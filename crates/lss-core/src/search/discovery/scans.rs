//! Search the transcription attached to a scan, then cite that exact revision.
use super::{SearchHit, Url, Value, clean, hit, json};
use regex::RegexBuilder;
use std::collections::HashSet;

pub(crate) const SOURCE: &str = "builtin:scans";

// Page namespace IDs differ by edition. Never interpolate an arbitrary host.
fn terms(query: &str) -> Option<(&str, u64, String)> {
    let (lang, phrase) = query.trim().split_once(' ')?;
    let ns = match lang {
        "pl" => 100,
        "de" | "es" => 102,
        "en" | "fr" | "la" | "nl" | "ru" | "sv" | "zh" => 104,
        "pt" => 106,
        "it" => 108,
        _ => return None,
    };
    let phrase = phrase.trim();
    (phrase.chars().count() <= 120
        && phrase.chars().any(char::is_alphanumeric)
        && phrase
            .chars()
            .all(|c| c.is_alphanumeric() || " .-'’".contains(c)))
    .then(|| {
        (
            lang,
            ns,
            phrase.split_whitespace().collect::<Vec<_>>().join(" "),
        )
    })
}

pub(super) fn request(query: &str) -> Option<String> {
    let (lang, ns, phrase) = terms(query)?;
    let mut url = Url::parse(&format!("https://{lang}.wikisource.org/w/api.php")).ok()?;
    url.query_pairs_mut().extend_pairs([
        ("action", "query"),
        ("format", "json"),
        ("formatversion", "2"),
        ("generator", "search"),
        ("gsrnamespace", &ns.to_string()),
        // Otherwise a book named after the subject can fill every slot,
        // even when none of those pages mention it.
        ("gsrsearch", &format!("insource:\"{phrase}\"")),
        ("gsrlimit", "10"),
        ("gsrsort", "last_edit_desc"),
        ("gsrinfo", "totalhits"),
        ("prop", "revisions"),
        ("rvprop", "ids|content"),
        ("rvslots", "main"),
    ]);
    Some(url.into())
}

// Require the match in the supplied body, never the file name or running header.
// Work in characters around UTF-8 byte offsets so compact excerpts retain it.
fn excerpt(raw: &str, pattern: &regex::Regex) -> Option<String> {
    if raw.len() > 256 * 1024 {
        return None;
    }
    // Strip HTML comments before interpreting structural tags. Leave a
    // marker so text on opposite sides cannot form a new literal match.
    static COMMENTS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?s)<!--.*?(?:-->|\z)").unwrap());
    let raw = COMMENTS.replace_all(raw, "…");
    static BOUNDARY: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)</?noinclude\s*>").unwrap());
    let mut tags = BOUNDARY.find_iter(&raw);
    let header = tags.next()?;
    let end = tags.next()?;
    if header.start() != 0 || header.as_str().starts_with("</") || !end.as_str().starts_with("</") {
        return None;
    }
    let body = &raw[end.end()..tags.next().map_or(raw.len(), |t| t.start())];
    let text = body.split_whitespace().collect::<Vec<_>>().join(" ");
    // A template argument or link target can name someone the printed
    // text never mentions. Ignore bracketed spans, including nested ones.
    let mut closing = Vec::new();
    let mut cursor = 0;
    let found = pattern.find_iter(&text).find(|m| {
        while cursor < m.start() {
            let rest = &text.as_bytes()[cursor..];
            if let Some(&end) = closing.last()
                && rest[0] == end
            {
                closing.pop();
            } else if closing.last() == Some(&b'>') {
                if matches!(rest[0], b'\'' | b'"') {
                    closing.push(rest[0]);
                }
            } else if matches!(closing.last(), Some(b'\'' | b'"')) {
                // Quoted attribute values may include angle brackets.
            } else {
                match rest[0] {
                    b'[' => closing.push(b']'),
                    b'{' => closing.push(b'}'),
                    b'<' => closing.push(b'>'),
                    _ => {}
                }
            }
            cursor += 1;
        }
        cursor == m.start() && closing.is_empty()
    })?;
    let start = text[..found.start()]
        .char_indices()
        .rev()
        .nth(49)
        .map_or(0, |(i, _)| i);
    let snippet = clean(&text[start..], 235);
    pattern.is_match(&snippet).then_some(snippet)
}

fn page(row: &Value, lang: &str, ns: u64, pattern: &regex::Regex) -> Option<(u64, u64, SearchHit)> {
    let positive = |value: &Value| value.as_u64().filter(|v| *v > 0);
    let id = positive(&row["pageid"])?;
    let index = positive(&row["index"])?;
    let title = row["title"].as_str()?.trim();
    if row["ns"].as_u64()? != ns || title.is_empty() || title.chars().count() > 400 {
        return None;
    }
    let revision = &row["revisions"][0];
    let old = positive(&revision["revid"])?;
    let slot = &revision["slots"]["main"];
    if slot["contentmodel"] != "proofread-page" || slot["contentformat"] != "text/x-wiki" {
        return None;
    }
    let snippet = excerpt(slot["content"].as_str()?, pattern)?;
    let url = format!("https://{lang}.wikisource.org/w/index.php?oldid={old}");
    let mut lead = hit(SOURCE, "scan_transcription", title, url, &snippet)?;
    lead.meta.insert("language".into(), json!(lang));
    Some((index, id, lead))
}

pub(super) fn parse(query: &str, data: &Value) -> Option<Vec<SearchHit>> {
    let (lang, ns, phrase) = terms(query)?;
    let result = &data["query"];
    let total = result["searchinfo"]["totalhits"].as_u64()?;
    if total == 0 && result.get("pages").is_none() {
        return Some(vec![]);
    }
    let pages = result["pages"].as_array()?;
    if pages.len() > 10
        || pages.len() as u64 > total
        || (total == 0) != pages.is_empty()
        || pages.iter().any(|p| !p.is_object())
    {
        return None;
    }
    let pattern = RegexBuilder::new(&regex::escape(&phrase))
        .case_insensitive(true)
        .build()
        .ok()?;
    let mut rows: Vec<_> = pages
        .iter()
        .filter_map(|row| page(row, lang, ns, &pattern))
        .collect();
    rows.sort_by_key(|r| r.0);
    let mut seen = HashSet::new();
    let mut links = HashSet::new();
    Some(
        rows.into_iter()
            .filter_map(|(_, id, h)| {
                if seen.contains(&id) || !links.insert(h.url.clone()) {
                    return None;
                }
                seen.insert(id);
                Some(h)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;

    fn fixture(id: u64, index: u64, body: &str) -> Value {
        json!({"pageid":id,"ns":104,"title":"Page:Book.djvu/123","index":index,
            "fullurl":"https://example.org/bad",
            "revisions":[{"revid":id+10,"slots":{"main":{"contentmodel":"proofread-page",
                "contentformat":"text/x-wiki","content":format!("<noinclude>Fake Title</noinclude>{body}<noinclude>Foot</noinclude>")}}}]})
    }
    fn answer(rows: Vec<Value>) -> Value {
        json!({"query":{"searchinfo":{"totalhits":rows.len()},"pages":rows}})
    }

    #[tokio::test]
    async fn page_rank_and_revision_precede_limit() {
        let q = "en St. John's";
        let src = [SOURCE.to_string()];
        assert!(plan(&src, q).unwrap());
        for bad in [
            "en",
            "en ...",
            "en x|other",
            "en bad\"",
            "xx Paris",
            "en.org Bad",
            "en.ja a",
            "en A&B",
        ] {
            assert!(plan(&src, bad).is_err());
        }
        assert!(plan(&src, &format!("fr {}", "é".repeat(121))).is_err());
        assert!(plan(&[SOURCE.into(), "archive".into()], q).is_err());
        assert!(plan(&["builtin:scans:other".into()], q).is_err());
        let long = format!("{}ST.\n JOHN'S 1276", "海".repeat(900));
        let mut same_page = fixture(1, 2, "St. John's");
        same_page["revisions"][0]["revid"] = json!(80);
        let mut same_revision = fixture(9, 3, "St. John's");
        same_revision["revisions"][0]["revid"] = json!(11);
        let data = answer(vec![
            fixture(2, 4, "St. John's"),
            same_page,
            same_revision,
            fixture(1, 1, &long),
            fixture(3, 3, "StX John's"),
            fixture(4, 5, "St. John's"),
        ]);
        let hits = search(SOURCE, q, 2, async |url| {
            let u = Url::parse(&url).unwrap();
            assert_eq!(u.scheme(), "https");
            assert_eq!(u.host_str(), Some("en.wikisource.org"));
            assert_eq!(u.path(), "/w/api.php");
            let args: std::collections::HashMap<_, _> = u.query_pairs().collect();
            assert_eq!(args["gsrsearch"], "insource:\"St. John's\"");
            assert_eq!(args["gsrnamespace"], "104");
            assert_eq!(args.len(), 12);
            for (key, value) in [
                ("action", "query"),
                ("format", "json"),
                ("formatversion", "2"),
                ("generator", "search"),
                ("gsrinfo", "totalhits"),
                ("prop", "revisions"),
                ("rvprop", "ids|content"),
                ("rvslots", "main"),
            ] {
                assert_eq!(args[key], value);
            }
            assert_eq!(args["gsrlimit"], "10");
            assert_eq!(args["gsrsort"], "last_edit_desc");
            Ok(FetchedBody {
                final_url: url,
                status: 200,
                content_type: "application/json".into(),
                bytes: serde_json::to_vec(&data).unwrap(),
            })
        })
        .await
        .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].url,
            "https://en.wikisource.org/w/index.php?oldid=11"
        );
        assert!(hits[0].snippet.contains("ST. JOHN'S 1276"));
        assert!(hits[1].url.ends_with("oldid=12"));
    }

    #[test]
    fn ignore_commented_delimiters_before_matching_the_body() {
        let pattern = regex::Regex::new("Dante").unwrap();
        let header = "<noinclude><!-- </noinclude> -->Dante</noinclude>";
        let footer = "<noinclude>Foot</noinclude>";
        assert!(excerpt(&format!("{header}Other text{footer}"), &pattern).is_none());
        let found = excerpt(
            &format!("{header}Other <!-- <noinclude> --> by Dante{footer}"),
            &pattern,
        )
        .unwrap();
        assert!(found.ends_with("by Dante"));
        assert!(!found.contains("<!--"));
    }

    #[test]
    fn normalize_the_same_phrase_in_request_and_match() {
        let q = "en William   of Malmesbury";
        assert_eq!(request(q), request("en William of Malmesbury"));
        let data = answer(vec![fixture(1, 1, "William of\nMalmesbury")]);
        assert_eq!(parse(q, &data).unwrap().len(), 1);
    }

    #[test]
    fn exclude_mixed_case_footers_and_quoted_attributes() {
        let pattern = regex::Regex::new("Dante").unwrap();
        let raw = r#"<NoInclude >Dante</NOINCLUDE ><span title="A > Dante">Other text</span>"#;
        assert!(excerpt(&format!("{raw}<NOINCLUDE >Dante</NOINCLUDE>"), &pattern).is_none());
        assert!(
            excerpt(&format!("{raw} {} by Dante", "x".repeat(300)), &pattern)
                .unwrap()
                .ends_with("by Dante")
        );
    }

    #[tokio::test]
    async fn distinguish_empty_provider_error_and_broken_response() {
        async fn result(body: Value) -> super::super::Result<Vec<SearchHit>> {
            search(SOURCE, "en example", 1, async |url| {
                Ok(FetchedBody {
                    final_url: url,
                    status: 200,
                    content_type: "application/json".into(),
                    bytes: serde_json::to_vec(&body).unwrap(),
                })
            })
            .await
        }
        let error = result(json!({"error":{"code":"ignored sentinel"}}))
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("sentinel"));
        assert!(matches!(error, super::super::LssError::Upstream { .. }));
        assert!(matches!(
            result(json!({})).await,
            Err(super::super::LssError::Parse { .. })
        ));
        assert!(result(answer(vec![])).await.unwrap().is_empty());
    }

    #[test]
    fn skip_hidden_names_but_keep_a_later_body_match() {
        let markup = "{{author|{{name|Dante Alighieri}}|Dante}} [[Dante Alighieri|Dante]] <!-- a > Dante Alighieri --> <ref name='Dante Alighieri'>";
        let pattern = regex::Regex::new("Dante Alighieri").unwrap();
        let raw = format!("<noinclude>header</noinclude>{markup}");
        assert!(excerpt(&raw, &pattern).is_none());
        let text = format!("{raw} {} Rime di Dante Alighieri.", "x".repeat(400));
        assert!(
            excerpt(&text, &pattern)
                .unwrap()
                .ends_with("Rime di Dante Alighieri.")
        );
    }

    #[test]
    fn preserve_historical_spelling_in_the_quote() {
        let result = parse(
            "pt Vasco da Gama",
            &answer(vec![{
                let mut page = fixture(1, 1, "mandou Vaſco da Gama");
                page["ns"] = json!(106);
                page
            }]),
        )
        .unwrap();
        assert_eq!(result[0].snippet, "mandou Vaſco da Gama");
    }

    #[test]
    fn match_only_transcribed_pages() {
        for (edition, id) in [
            ("en", 104),
            ("fr", 104),
            ("la", 104),
            ("ru", 104),
            ("nl", 104),
            ("sv", 104),
            ("zh", 104),
            ("de", 102),
            ("es", 102),
            ("it", 108),
            ("pt", 106),
            ("pl", 100),
        ] {
            assert_eq!(terms(&format!("{edition} X")).unwrap().1, id);
        }
        let mut row = fixture(1, 1, "諸葛亮");
        let data = answer(vec![row.clone()]);
        assert_eq!(parse("zh 諸葛亮", &data).unwrap()[0].meta["language"], "zh");
        for miss in ["en Fake Title", "en Foot", "en Book", "it 諸葛亮"] {
            assert!(parse(miss, &data).unwrap().is_empty());
        }
        row["revisions"][0]["slots"]["main"]["content"] = Value::Null;
        assert!(parse("zh 諸葛亮", &answer(vec![row])).unwrap().is_empty());
        let q = "fr Paris";
        assert!(
            parse(q, &json!({"query":{"searchinfo":{"totalhits":0}}}))
                .unwrap()
                .is_empty()
        );
        for bad in [
            json!({}),
            json!({"query":{"searchinfo":{"totalhits":1}}}),
            answer(vec![Value::Null]),
            answer(vec![json!({}); 11]),
        ] {
            assert!(parse(q, &bad).is_none());
        }
    }
}

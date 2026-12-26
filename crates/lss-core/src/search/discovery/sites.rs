//! Resolve public title candidates to Wikidata website statements. A statement is a lead.
use super::{SearchHit, Url, Value, clean, hit, json};
use crate::security::validate_url_syntax;

pub(super) const PREFIX: &str = "builtin:sites:";

pub(super) fn valid(lang: &str, query: &str) -> bool {
    super::super::editions::LANGS
        .split_whitespace()
        .any(|l| l == lang)
        && !query.contains(['|', '#'])
        && !query.contains(char::is_control)
        && clean(query, 512) == query
}

fn titles(query: &str) -> Vec<String> {
    let query = query.replace('_', " ");
    let words: Vec<_> = query.split_whitespace().collect();
    let mut out = vec![words.join(" ")];
    // A single capitalized word at the start of a sentence is too weak.
    let named = |s: &str| s.starts_with(char::is_uppercase);
    let mut add = |span: &[&str]| {
        let first = span[0];
        let acronym = first.len() >= 2 && first.bytes().all(|b| b.is_ascii_uppercase());
        if (span.len() == 1 && acronym)
            || (span.len() > 1
                && named(first)
                && named(span[span.len() - 1])
                && span.iter().all(|w| {
                    named(w) || matches!(*w, "of" | "de" | "the" | "and" | "for" | "del" | "la")
                }))
        {
            let title = span.join(" ");
            if out.len() < 6 && !out.contains(&title) {
                out.push(title);
            }
        }
    };
    if !words.is_empty() {
        add(&words[..1]);
    }
    for n in (1..words.len()).rev() {
        add(&words[..n]);
        add(&words[words.len() - n..]);
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.chars().count()));
    out
}

pub(super) const ENGLISH_NOUNS: &str =
    "Museum Gallery University Bank Library Institute Archives Agency Ministry Observatory";

// "Museo" and "del" occur in both Spanish and Italian. Do not guess a
// language from either. Require a named word beyond the institution type.
pub(super) fn museum(words: &[&str]) -> Option<(&'static str, bool)> {
    let [noun, second, ..] = words else {
        return None;
    };
    let latin = |c: char| matches!(c, 'A'..='Z' | 'a'..='z' | 'À'..='Ö' | 'Ø'..='ö' | 'ø'..='ÿ' | 'Œ' | 'œ' | 'Ÿ');
    if words.len() > 12 || !words.iter().all(|w| w.chars().all(latin)) {
        return None;
    }
    const FR: &str = "de du des la le les";
    const IT: &str = "di del della delle dei degli";
    const ES: &str = "de del la las los";
    let has = |list: &str, word: &str| {
        list.split_ascii_whitespace()
            .any(|c| c.eq_ignore_ascii_case(word))
    };
    let (lang, national, connectors) = match *noun {
        "Musée" => ("fr", "national", FR),
        "Galleria" => ("it", "nazionale", IT),
        "Galería" => ("es", "nacional", ES),
        "Museo" if has("nacional de", second) => ("es", "nacional", ES),
        "Museo" if has("nazionale di della delle dei degli", second) => ("it", "nazionale", IT),
        _ => return None,
    };
    let shorten = second.eq_ignore_ascii_case(national);
    let rest = &words[1 + usize::from(shorten)..];
    if has(connectors, rest.last()?) {
        return None;
    }
    for word in rest {
        let lower = word.to_lowercase();
        if has(connectors, &lower) {
            continue;
        }
        if !word.starts_with(char::is_uppercase)
            || [
                FR,
                IT,
                ES,
                ENGLISH_NOUNS,
                "of for the or and not national nacional nazionale museo musée galería galleria",
                // Title casing does not turn search intent into a proper name.
                "en ligne línea online ouvert abierto aperto maintenant ahora oggi",
                "horaires horarios orari billets entradas biglietti near me tickets",
            ]
            .iter()
            .any(|list| has(list, &lower))
        {
            return None;
        }
    }
    Some((lang, shorten))
}

// Reserve a place for one candidate. Its title alone is never evidence.
fn candidates(lang: &str, query: &str) -> (Vec<String>, Option<usize>) {
    let mut names = titles(query);
    let mut words: Vec<_> = query.split_whitespace().collect();
    if museum(&words) != Some((lang, true)) {
        return (names, None);
    }
    words.remove(1);
    let alt = words.join(" ");
    names.retain(|s| s != &alt);
    names.insert(1, alt);
    names.truncate(6);
    (names, Some(1))
}

fn matching_name(claims: &Value, lang: &str, query: &str) -> Option<&'static str> {
    ["P1448", "P1705"].into_iter().find(|&property| {
        claims[property].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                let snak = &row["mainsnak"];
                let value = &snak["datavalue"];
                row["type"] == "statement"
                    && matches!(row["rank"].as_str(), Some("normal" | "preferred"))
                    && row.get("qualifiers").is_none()
                    && snak["property"] == property
                    && snak["snaktype"] == "value"
                    && snak["datatype"] == "monolingualtext"
                    && value["type"] == "monolingualtext"
                    && value["value"]["language"] == lang
                    && value["value"]["text"] == query
            })
        })
    })
}

pub(super) fn request(lang: &str, query: &str) -> String {
    let mut url = Url::parse("https://www.wikidata.org/w/api.php").unwrap();
    let site = format!("{lang}wiki");
    url.query_pairs_mut().extend_pairs([
        ("action", "wbgetentities"),
        ("format", "json"),
        ("sites", &site),
        ("titles", &candidates(lang, query).0.join("|")),
        ("props", "claims|sitelinks"),
        ("sitefilter", &site),
    ]);
    url.into()
}

fn website(statement: &Value) -> Option<(u8, String)> {
    let rank = match statement["rank"].as_str()? {
        "preferred" => 0,
        "normal" => 1,
        _ => return None,
    };
    let snak = &statement["mainsnak"];
    if snak["snaktype"] != "value"
        || snak["property"] != "P856"
        || snak["datatype"] != "url"
        || snak["datavalue"]["type"] != "string"
        || statement
            .get("qualifiers")
            .is_some_and(|q| !q.is_object() || q.get("P582").is_some())
    {
        return None;
    }
    let raw = snak["datavalue"]["value"].as_str()?;
    if !raw.starts_with("https://")
        || raw.starts_with("https:///")
        || raw.len() > 2048
        || raw.contains('\\')
        || raw[8..].split('/').next()?.contains('@')
        || raw.contains(char::is_whitespace)
        || clean(raw, 2048) != raw
    {
        return None;
    }
    let url = validate_url_syntax(raw, false).ok()?;
    let domain = url.domain()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !domain.contains('.')
        || domain.len() > 253
        || domain.split('.').any(|s| {
            s.is_empty()
                || s.len() > 63
                || s.starts_with('-')
                || s.ends_with('-')
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || matches!(
            domain.rsplit('.').next()?,
            "onion" | "test" | "invalid" | "home" | "arpa" | "alt" | "lan" | "example"
        )
        || url.query().is_some()
        || url.fragment().is_some()
        || url.as_str().len() > 2048
    {
        return None;
    }
    Some((rank, url.into()))
}

pub(super) fn parse(source: &str, lang: &str, query: &str, data: &Value) -> Option<Vec<SearchHit>> {
    if data["success"] != 1 || data.get("warnings").is_some() {
        return None;
    }
    let (requested, alt) = candidates(lang, query);
    let site = format!("{lang}wiki");
    let entities = data["entities"].as_object()?;
    if entities.is_empty() || entities.len() > requested.len() {
        return None;
    }
    let mut rows = vec![];
    for (id, entity) in entities {
        if let Some(marker) = entity.get("missing") {
            if marker != "" || id.parse::<i64>().ok()? >= 0 {
                return None;
            }
            continue;
        }
        let digits = id.strip_prefix('Q')?;
        if digits.is_empty()
            || digits.len() > 20
            || digits.starts_with('0')
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || entity["id"] != *id
            || entity["type"] != "item"
        {
            return None;
        }
        let link = &entity["sitelinks"][&site];
        let title = link["title"].as_str()?;
        if link["site"] != site || clean(title, 512) != title {
            return None;
        }
        let key = title
            .replace('_', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let Some(pos) = requested.iter().position(|name| name.to_lowercase() == key) else {
            continue;
        };
        let claims = entity.get("claims")?;
        if !claims.is_object() && !claims.as_array().is_some_and(Vec::is_empty) {
            return None;
        }
        let proof = if alt == Some(pos) {
            let Some(property) = matching_name(claims, lang, query) else {
                continue;
            };
            Some(property)
        } else {
            None
        };
        let Some(sites) = claims.get("P856") else {
            continue;
        };
        let sites = sites.as_array()?;
        for entry in sites {
            let snak = &entry["mainsnak"];
            if !matches!(
                entry["rank"].as_str()?,
                "preferred" | "normal" | "deprecated"
            ) || snak["property"] != "P856"
                || !matches!(
                    snak["snaktype"].as_str()?,
                    "value" | "somevalue" | "novalue"
                )
                || (snak["snaktype"] == "value"
                    && (snak["datatype"] != "url"
                        || snak["datavalue"]["type"] != "string"
                        || !snak["datavalue"]["value"].is_string()))
                || entry.get("qualifiers").is_some_and(|q| !q.is_object())
            {
                return None;
            }
        }
        let Some((_, url)) = sites
            .iter()
            .filter_map(website)
            .min_by_key(|(rank, _)| *rank)
        else {
            continue;
        };
        let record = format!("https://www.wikidata.org/wiki/{id}#P856");
        let kind = if proof.is_some() {
            "Recorded name"
        } else if pos == 0 {
            "Full title"
        } else {
            "Partial title"
        };
        let mut row = hit(
            source,
            "listed_site",
            title,
            url,
            &format!(
                "{kind} match. Wikidata {id} lists this site. Listings can be stale. Verify the site and its owner."
            ),
        )?;
        row.meta.insert("record_url".into(), json!(record));
        if let Some(property) = proof {
            row.meta.insert(
                "name_record_url".into(),
                json!(format!("https://www.wikidata.org/wiki/{id}#{property}")),
            );
        }
        row.meta
            .insert("partial".into(), json!(pos != 0 && proof.is_none()));
        rows.push((pos, row));
    }
    rows.sort_by_key(|(pos, _)| *pos);
    Some(rows.into_iter().map(|(_, h)| h).collect())
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;
    const SOURCE: &str = "builtin:sites:en";

    fn claim(url: &str) -> Value {
        json!({"rank":"normal","mainsnak":{"snaktype":"value","datatype":"url","property":"P856","datavalue":{"type":"string","value":url}}})
    }

    fn fixture() -> Value {
        json!({"success":1,"entities":{"Q1":{"id":"Q1","type":"item","sitelinks":{"enwiki":{"site":"enwiki","title":"World Bank"}},
            "claims":{"P856":[claim("https://www.worldbank.org/")]}}}})
    }

    fn name(property: &str, title: &str, lang: &str) -> Value {
        json!({"type":"statement","rank":"normal","mainsnak":{
            "property":property,"snaktype":"value","datatype":"monolingualtext",
            "datavalue":{"type":"monolingualtext","value":{"text":title,"language":lang}}
        }})
    }

    #[test]
    fn alternate_reserves_one_of_six_title_slots() {
        let generic = "Musée National En Ligne";
        assert_eq!(candidates("fr", generic), (titles(generic), None));
        let q = "Museo Nacional Arte Azul Costa Norte";
        assert_eq!(titles(q).len(), 6);
        assert_eq!(
            candidates("es", q).0,
            [
                q,
                "Museo Arte Azul Costa Norte",
                "Museo Nacional Arte Azul Costa",
                "Nacional Arte Azul Costa Norte",
                "Museo Nacional Arte Azul",
                "Arte Azul Costa Norte",
            ]
        );
    }

    #[test]
    fn shorter_titles_need_current_same_item_evidence_in_the_right_language() {
        for (lang, full, short) in [
            ("es", "Museo Nacional del Puerto", "Museo del Puerto"),
            ("fr", "Musée national du Rivage", "Musée du Rivage"),
            (
                "it",
                "Galleria Nazionale degli Artisti",
                "Galleria degli Artisti",
            ),
        ] {
            let source = format!("{PREFIX}{lang}");
            let wiki = format!("{lang}wiki");
            let mut data = json!({"success":1,"entities":{"Q2":{
                "id":"Q2","type":"item","sitelinks":{(wiki.clone()):{"site":wiki,"title":short}},
                "claims":{"P856":[claim("https://museum.org/")]}
            }}});
            let read = |d: &Value| parse(&source, lang, full, d).unwrap();
            assert!(read(&data).is_empty());
            for prop in ["P1448", "P1705"] {
                let good = name(prop, full, lang);
                for (path, bad) in [
                    ("/type", json!("invalid")),
                    ("/rank", json!("deprecated")),
                    ("/mainsnak/property", json!("P999")),
                    ("/mainsnak/snaktype", json!("novalue")),
                    ("/mainsnak/datatype", json!("string")),
                    ("/mainsnak/datavalue/type", json!("string")),
                    ("/mainsnak/datavalue/value/language", json!("en")),
                    ("/mainsnak/datavalue/value/text", json!(short)),
                ] {
                    let mut altered = good.clone();
                    *altered.pointer_mut(path).unwrap() = bad;
                    data["entities"]["Q2"]["claims"][prop] = json!([altered]);
                    assert!(read(&data).is_empty(), "{path}");
                }
                let mut past = good.clone();
                past["qualifiers"] = json!({"P582":[]});
                data["entities"]["Q2"]["claims"][prop] = json!([past]);
                assert!(read(&data).is_empty());
                data["entities"]["Q2"]["claims"][prop] = json!([good]);
                let rows = read(&data);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].title, short);
                assert_eq!(rows[0].meta["partial"], false);
                assert_eq!(
                    rows[0].meta["name_record_url"],
                    format!("https://www.wikidata.org/wiki/Q2#{prop}")
                );
                assert_eq!(
                    rows[0].meta["record_url"],
                    "https://www.wikidata.org/wiki/Q2#P856"
                );
                data["entities"]["Q2"]["claims"][prop] = json!([]);
            }
            let claims = &mut data["entities"]["Q2"]["claims"];
            claims["P1448"] = json!([name("P1448", full, lang)]);
            claims["P1705"] = json!([name("P1705", full, lang)]);
            assert_eq!(read(&data).len(), 1);
            data["entities"]["Q2"]["claims"]["P856"] = json!([claim("https://127.0.0.1/")]);
            assert!(read(&data).is_empty());
        }
        let (names, alt) = candidates("es", "Museo Nacional de Arte Moderno del Norte");
        assert_eq!(names.len(), 6);
        assert_eq!(names[alt.unwrap()], "Museo de Arte Moderno del Norte");
        assert!(candidates("en", "Museo Nacional del Puerto").1.is_none());
    }

    #[test]
    fn include_two_letter_acronyms_and_long_institutions() {
        let names = titles("UN Earth Science Data Archive");
        assert_eq!(names.len(), 6);
        assert!(names.contains(&"UN".into()));
        assert!(titles("EU climate data").contains(&"EU".into()));
        assert_eq!(titles("A new idea"), ["A new idea"]);
        let name = "National Museum of African American History and Culture";
        assert!(titles(&format!("{name} hours")).contains(&name.into()));
        assert!(website(&claim("https://www.example.org/@museum")).is_some());
        assert!(website(&claim("https://a@www.example.org/")).is_none());
        assert!(
            parse(
                SOURCE,
                "en",
                "UN",
                &json!({"success":1,"entities":{"Q1":{"missing":false}}})
            )
            .is_none()
        );
    }

    #[test]
    fn preserve_acronym_and_distinct_records_sharing_a_site() {
        let names = titles("NASA Earth Science Data Archive");
        assert_eq!(names.len(), 6);
        assert_eq!(names.last().unwrap(), "NASA");
        let mut data = fixture();
        let mut group = data["entities"]["Q1"].clone();
        group["sitelinks"]["enwiki"]["title"] = json!("World Bank Group");
        group["id"] = json!("Q2");
        data["entities"]["Q2"] = group;
        data["entities"]["Q1"]["sitelinks"]["enwiki"]["title"] = json!("World__Bank");
        let rows = parse(SOURCE, "en", "World  Bank_Group", &data).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].url, rows[1].url);
        assert_eq!(rows[0].meta["partial"], false);
        assert_ne!(rows[0].meta["record_url"], rows[1].meta["record_url"]);
        data["entities"]["Q1"]["claims"]["P856"] = json!([null]);
        assert!(parse(SOURCE, "en", "World Bank Group", &data).is_none());
    }

    #[tokio::test]
    async fn one_public_request_returns_partial_lead_with_evidence() {
        let q = "World Bank population data";
        assert!(plan(&[SOURCE.into()], q).unwrap());
        let mut error = fixture();
        error["error"] = json!({"code":"failed"});
        assert!(
            super::super::parse(SOURCE, q, chrono::Utc::now(), error.to_string().as_bytes())
                .is_none()
        );
        let rows = search(SOURCE, q, 1, async |url| {
            let parsed = Url::parse(&url).unwrap();
            assert_eq!(
                parsed.origin().ascii_serialization(),
                "https://www.wikidata.org"
            );
            assert_eq!(parsed.path(), "/w/api.php");
            let params: std::collections::HashMap<_, _> = parsed.query_pairs().collect();
            assert_eq!(params["titles"], "World Bank population data|World Bank");
            assert_eq!(params["sites"], "enwiki");
            Ok(FetchedBody {
                final_url: url,
                status: 200,
                content_type: "application/json".into(),
                bytes: fixture().to_string().into_bytes(),
            })
        })
        .await
        .unwrap();
        assert_eq!(
            rows[0].meta["record_url"],
            "https://www.wikidata.org/wiki/Q1#P856"
        );
        assert_eq!(rows[0].meta["partial"], true);
        assert_eq!(rows[0].url, "https://www.worldbank.org/");
        assert!(!plan(&["builtin:frontier".into()], q).unwrap());
        assert!(plan(&[SOURCE.into(), "github".into()], q).is_err());
        assert!(plan(&["builtin:sites:zz".into()], q).is_err());
        for bad in ["NASA|ESA", "NASA#history", "NASA\nESA"] {
            assert!(plan(&[SOURCE.into()], bad).is_err());
        }
        assert_eq!(titles("Apple pie recipes"), ["Apple pie recipes"]);
        assert!(titles("NASA ocean data").contains(&"NASA".into()));
        assert_eq!(titles("AA BB CC DD EE FF GG HH").len(), 6);
    }

    #[test]
    fn site_statement_requires_a_matching_item_and_current_rank() {
        let mut data = fixture();
        let mut best = claim("https://preferred.org/");
        best["rank"] = json!("preferred");
        let mut old = best.clone();
        old["qualifiers"] = json!({"P582":[{}]});
        let mut deprecated = claim("https://old.org/");
        deprecated["rank"] = json!("deprecated");
        assert!(website(&old).is_none() && website(&deprecated).is_none());
        data["entities"]["Q1"]["claims"]["P856"]
            .as_array_mut()
            .unwrap()
            .push(best);
        let lookup = |v: &Value| parse(SOURCE, "en", "World_Bank", v);
        let rows = lookup(&data).unwrap();
        assert_eq!(rows[0].url, "https://preferred.org/");
        assert_eq!(rows[0].meta["partial"], false);
        assert!(parse(SOURCE, "en", "Other", &data).unwrap().is_empty());
        assert!(
            lookup(&json!({"success":1,"entities":{"-1":{"missing":""}}}))
                .unwrap()
                .is_empty()
        );
        data["entities"]["Q1"]["id"] = json!("Q99");
        assert!(lookup(&data).is_none());
        assert!(lookup(&json!({"error":{"code":"failed"}})).is_none());
        for url in [
            "http://example.org",
            "https:example.org",
            "https://127.0.0.1",
            "https://host.local",
            "https://a..org",
            "https://user@host.org",
            "https://host.org/?key=x",
            "https://host.org/#x",
            "https://host.onion",
        ] {
            assert!(website(&claim(url)).is_none(), "{url}");
        }
    }
}

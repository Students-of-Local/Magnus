//! A fixed publisher URL. Only the parser receives search terms.
use super::{CustomSourceSpec, LssError, Result, SearchHit, sanitize_external_text};
use crate::search::{contains_term, web::strip_simple_html_tags};
use crate::security::validate_url_syntax;
use roxmltree::{Document, Node};
use url::Url;

pub(super) fn endpoint(spec: &CustomSourceSpec) -> Result<Url> {
    let invalid = || LssError::InvalidArgument {
        field: "feed".into(),
        message: "Use a fixed public HTTPS feed without query, fragment, headers or browser."
            .into(),
    };
    let raw = &spec.url_template;
    let url = validate_url_syntax(raw, false).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains(['{', '}', '\\'])
        || raw.contains(char::is_whitespace)
        || raw.contains(char::is_control)
        || raw.len() > 2048
        || spec.use_browser
        || !spec.headers.is_empty()
    {
        return Err(invalid());
    }
    Ok(url)
}

fn content(node: Node<'_, '_>, name: &str) -> Option<String> {
    let child = node
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == name)?;
    let raw = child
        .descendants()
        .filter(Node::is_text)
        .filter_map(|n| n.text())
        .collect::<Vec<_>>()
        .join(" ");
    let text = strip_simple_html_tags(&raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn article_link(item: Node<'_, '_>, atom: bool, base: &Url) -> Option<String> {
    item.children()
        .filter(|n| n.is_element() && n.tag_name().name() == "link")
        .find_map(|link| {
            let raw = if atom {
                if link.attribute("rel").unwrap_or("alternate") != "alternate" {
                    return None;
                }
                link.attribute("href")?
            } else {
                link.text()?
            }
            .trim();
            if raw.is_empty() || raw.contains(char::is_control) || raw.contains('\\') {
                return None;
            }
            let url = base.join(raw).ok()?;
            (url.origin() == base.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.as_str().len() <= 2048
                && sanitize_external_text(url.as_str(), 2048) == url.as_str())
            .then(|| url.to_string())
        })
}

pub(super) fn parse(
    spec: &CustomSourceSpec,
    base: &Url,
    xml: &str,
    query: &str,
    limit: usize,
) -> Option<Vec<SearchHit>> {
    let opts = roxmltree::ParsingOptions {
        nodes_limit: 150_000,
        ..Default::default()
    };
    let doc = Document::parse_with_options(xml, opts).ok()?;
    let root = doc.root_element();
    let atom = root.has_tag_name(("http://www.w3.org/2005/Atom", "feed"));
    let (parent, tag) = if atom {
        (root, "entry")
    } else if root.has_tag_name("rss") {
        (root.children().find(|n| n.has_tag_name("channel"))?, "item")
    } else {
        return None;
    };
    let folded = query.to_lowercase();
    let terms: Vec<_> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if terms.is_empty() || terms.len() > 32 {
        return None;
    }
    let mut hits = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in parent
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == tag)
    {
        let Some(title) = content(item, "title") else {
            continue;
        };
        let Some(url) = article_link(item, atom, base) else {
            continue;
        };
        let summary = if atom {
            content(item, "summary").or_else(|| content(item, "content"))
        } else {
            content(item, "description")
        }
        .unwrap_or_default();
        let hay = format!("{title} {summary}").to_lowercase();
        if !terms.iter().all(|t| contains_term(&hay, t)) || !seen.insert(url.clone()) {
            continue;
        }
        let date = if atom {
            content(item, "published").or_else(|| content(item, "updated"))
        } else {
            content(item, "pubDate")
        };
        let author = if atom {
            item.children()
                .find(|n| n.tag_name().name() == "author")
                .and_then(|n| content(n, "name"))
        } else {
            content(item, "creator").or_else(|| content(item, "author"))
        };
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("publisher_feed".into(), serde_json::json!(base.as_str()));
        hits.push(SearchHit {
            title: sanitize_external_text(&title, 320),
            url,
            snippet: sanitize_external_text(&summary, 600),
            source: spec.name.clone(),
            category: spec.category.clone(),
            published_at: date.map(|d| sanitize_external_text(&d, 80)),
            author: author.map(|a| sanitize_external_text(&a, 120)),
            score: 0.,
            decisions: Default::default(),
            meta,
        });
        if hits.len() == limit {
            break;
        }
    }
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec() -> CustomSourceSpec {
        serde_json::from_str(
            r#"{"name":"bulletin","kind":"feed","url_template":"https://example.org/feed.xml"}"#,
        )
        .unwrap()
    }
    #[test]
    fn publisher_receives_a_fixed_url() {
        let mut s = spec();
        for q in ["early candidate", "private query"] {
            assert_eq!(s.build_query_url(q), s.url_template);
        }
        for bad in [
            "http://example.org/",
            "https://example.org/path?topic=a",
            "https://example.org/{query}",
            "https://example.org/#article",
            "https://127.0.0.1/",
        ] {
            s.url_template = bad.into();
            assert!(endpoint(&s).is_err());
        }
        let mut s = spec();
        s.use_browser = true;
        assert!(endpoint(&s).is_err());
        s.use_browser = false;
        s.headers.insert("Accept".into(), "text/xml".into());
        assert!(endpoint(&s).is_err());
    }

    #[test]
    fn scan_before_limiting_and_keep_original_record() {
        let s = spec();
        let url = endpoint(&s).unwrap();
        let decoy = "<item><title>Repair in Spain</title><link>/wrong</link></item>".repeat(75);
        let xml = format!(
            "<rss><channel>{decoy}<item><title>Notes &amp; results</title><description><![CDATA[<b>Pain</b> journal]]></description><link>/original</link><pubDate>Mon, 21 Dec 2026 10:00:00 GMT</pubDate></item></channel></rss>"
        );
        let result = parse(&s, &url, &xml, "pain", 1).unwrap();
        assert_eq!(result[0].title, "Notes & results");
        assert_eq!(result[0].url, "https://example.org/original");
        assert_eq!(result[0].snippet, "Pain journal");
        assert!(result[0].published_at.is_some());
        for bad in [
            "//foreign.example/story",
            "javascript:alert(1)",
            "https://user@example.org/bad",
            "http://example.org/story",
        ] {
            assert!(
                parse(&s, &url, &xml.replace("/original", bad), "pain", 1)
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(parse(&s, &url, "<rss><channel>", "pain", 1).is_none());
        assert!(parse(&s, &url, "<html/>", "pain", 1).is_none());
    }

    #[test]
    fn atom_uses_article_instead_of_audio_or_self_link() {
        let s = spec();
        let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><title>東京の博物館</title><link rel="enclosure" href="/audio"/><link rel="alternate" href="/story"/><author><name>Editor</name></author><updated>2026-01-01</updated></entry></feed>"#;
        let hits = parse(&s, &endpoint(&s).unwrap(), xml, "博物館", 5).unwrap();
        assert_eq!(hits[0].url, "https://example.org/story");
        assert_eq!(hits[0].author.as_deref(), Some("Editor"));
    }
}

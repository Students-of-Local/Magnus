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

fn field(node: Node<'_, '_>, name: &str) -> bool {
    let ns = if name == "creator" {
        Some("http://purl.org/dc/elements/1.1/")
    } else {
        node.parent_element().and_then(|n| n.tag_name().namespace())
    };
    node.is_element() && node.tag_name().name() == name && node.tag_name().namespace() == ns
}

fn content(node: Node<'_, '_>, name: &str) -> Option<String> {
    let child = node.children().find(|n| field(*n, name))?;
    let atom = child.tag_name().namespace() == Some("http://www.w3.org/2005/Atom");
    let mut raw = String::new();
    // Keep text continuous across inline tags and separate blocks at both edges.
    let mut stack = vec![(child, false)];
    while let Some((n, closing)) = stack.pop() {
        if n.is_text() {
            raw.push_str(n.text()?);
        } else if n.is_element() {
            if matches!(
                n.tag_name().name(),
                "p" | "div"
                    | "br"
                    | "li"
                    | "tr"
                    | "td"
                    | "th"
                    | "section"
                    | "blockquote"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "pre"
                    | "hr"
            ) {
                raw.push(' ');
            }
            if !closing {
                stack.push((n, true));
                stack.extend(n.children().rev().map(|child| (child, false)));
            }
        }
    }
    if (atom && child.attribute("type") == Some("html")) || (!atom && name == "description") {
        raw = strip_simple_html_tags(&raw);
    }
    let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

fn article_link(item: Node<'_, '_>, atom: bool, base: &Url) -> Option<String> {
    item.children()
        .filter(|n| field(*n, "link"))
        .find_map(|link| {
            let rss_url: String;
            let raw = if atom {
                if link.attribute("rel").unwrap_or("alternate") != "alternate" {
                    return None;
                }
                link.attribute("href")?
            } else {
                if link.children().any(|n| n.is_element()) {
                    return None;
                }
                rss_url = link
                    .children()
                    .filter(Node::is_text)
                    .filter_map(|n| n.text())
                    .collect();
                &rss_url
            }
            .trim();
            if raw.is_empty() || raw.contains(char::is_control) || raw.contains('\\') {
                return None;
            }
            let mut context = base.clone();
            for part in link.ancestors().collect::<Vec<_>>().into_iter().rev() {
                if let Some(value) =
                    part.attribute(("http://www.w3.org/XML/1998/namespace", "base"))
                {
                    context = context.join(value).ok()?;
                }
            }
            let url = context.join(raw).ok()?;
            (url.scheme() == "https"
                && url.origin() == base.origin()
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
    } else if root.has_tag_name("rss") && root.tag_name().namespace().is_none() {
        (root.children().find(|n| field(*n, "channel"))?, "item")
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
    if limit == 0 {
        return Some(vec![]);
    }
    let author_name = |node: Node<'_, '_>| {
        node.children()
            .find(|n| field(*n, "author"))
            .and_then(|n| content(n, "name"))
    };
    let feed_author = atom.then(|| author_name(root)).flatten();
    let mut hits = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in parent.children().filter(|n| field(*n, tag)) {
        let Some(url) = article_link(item, atom, base) else {
            continue;
        };
        let summary = if atom {
            content(item, "summary")
        } else {
            content(item, "description")
        }
        .unwrap_or_default();
        let title = match content(item, "title") {
            Some(title) => title,
            None if !atom && !summary.is_empty() => sanitize_external_text(&summary, 120),
            None => continue,
        };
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
            author_name(item)
                .or_else(|| {
                    item.children()
                        .find(|n| field(*n, "source"))
                        .and_then(author_name)
                })
                .or_else(|| feed_author.clone())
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
            "blob:https://example.org/id",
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
    fn article_text_namespace_and_base() {
        let s = spec();
        let url = endpoint(&s).unwrap();
        let rss = r#"<rss xmlns:media="urn:media"><channel><item><media:title>wrong</media:title><description>Rare lunar report</description><link>/news</link></item></channel></rss>"#;
        assert_eq!(
            parse(&s, &url, rss, "lunar", 1).unwrap()[0].title,
            "Rare lunar report"
        );
        assert!(parse(&s, &url, rss, "wrong", 1).unwrap().is_empty());
        assert!(parse(&s, &url, rss, "lunar", 0).unwrap().is_empty());
        let atom = r#"<feed xmlns="http://www.w3.org/2005/Atom" xml:base="https://example.org/news/"><author><name>Desk</name></author><entry xml:base="today/"><title type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml">Micro<em>soft</em> update</div></title><content>lunar</content><link href="story"/></entry></feed>"#;
        let hits = parse(&s, &url, atom, "Microsoft", 1).unwrap();
        assert_eq!(hits[0].url, "https://example.org/news/today/story");
        assert_eq!(hits[0].author.as_deref(), Some("Desk"));
        assert!(parse(&s, &url, atom, "lunar", 1).unwrap().is_empty());
        assert!(
            parse(
                &s,
                &url,
                &atom.replace("today/", "https://other.org/"),
                "Microsoft",
                1
            )
            .unwrap()
            .is_empty()
        );
    }

    #[test]
    fn atom_plain_text_blocks_and_author_precedence() {
        let s = spec();
        let base = endpoint(&s).unwrap();
        let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><author><name>News Desk</name></author>
            <entry><title type="text">Using &lt;video&gt; elements</title><link href="one"/>
                <source><author><name>Jane Smith</name></author></source>
                <summary type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml"><p>Rare lunar</p><p>observation<br/>today</p></div></summary></entry>
            <entry><title>Another &lt;video&gt;</title><link href="two"/><author><name>Direct</name></author>
                <source><author><name>Wrong</name></author></source></entry>
            <entry><title type="html">Using &lt;video&gt;media&lt;/video&gt;</title><link href="three"/></entry></feed>"#;
        let find = |q, n| parse(&s, &base, xml, q, n).unwrap();
        let hits = find("video", 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].author.as_deref(), Some("Jane Smith"));
        assert_eq!(hits[1].author.as_deref(), Some("Direct"));
        assert_eq!(find("video", 1).len(), 1);
        assert_eq!(
            find("lunar observation today", 5)[0].snippet,
            "Rare lunar observation today"
        );
        assert!(find("lunar absent", 5).is_empty());
        let rss = "<rss><channel><item><title>Report</title><link>/news/<!-- gap -->today</link></item></channel></rss>";
        assert_eq!(
            parse(&s, &base, rss, "report", 1).unwrap()[0].url,
            "https://example.org/news/today"
        );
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

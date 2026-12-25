//! Search one public category page locally or inspect one listing's advertised terms.
use super::{SearchHit, clean, hit, json};
use scraper::{ElementRef, Html, Selector};
pub(crate) const SOURCE: &str = "builtin:suppliers";
const HOST: &str = "https://apps.shopify.com";
const LIST: &str =
    "https://apps.shopify.com/categories/finding-products-sourcing-options-dropshipping";
const NOTICE: &str =
    "Listing only. Check product, shipping, tax and destination charges separately.";

fn handle(s: &str) -> bool {
    !matches!(
        s,
        "search"
            | "categories"
            | "collections"
            | "partners"
            | "login"
            | "signup"
            | "admin"
            | "account"
            | "accounts"
            | "checkout"
            | "cart"
            | "install"
            | "auth"
            | "api"
            | "reviews"
            | "developers"
            | "help"
    ) && (1..=100).contains(&s.len())
        && s.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
pub(super) fn request(q: &str) -> Option<String> {
    if let Some(slug) = q.strip_prefix("fees ") {
        return handle(slug).then(|| format!("{HOST}/{slug}"));
    }
    (q != "fees"
        && q.len() <= 120
        && q.chars().any(char::is_alphanumeric)
        && q.chars().all(|c| c.is_alphanumeric() || c == ' '))
    .then(|| LIST.into())
}
fn select(s: &str) -> Selector {
    Selector::parse(s).expect("static CSS")
}
fn unique<'a>(node: ElementRef<'a>, s: &str) -> Option<ElementRef<'a>> {
    let selector = select(s);
    let mut matches = node.select(&selector);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}
// Keep inline price digits adjacent. Use block boundaries to separate plan clauses.
fn text(n: ElementRef<'_>, skip: &[ElementRef<'_>]) -> Option<String> {
    fn visit(
        n: ElementRef<'_>,
        skip: &[ElementRef<'_>],
        depth: u8,
        out: &mut String,
    ) -> Option<()> {
        let tag = n.value().name();
        // Removed prices and terms must not be read as current offers.
        if matches!(
            tag,
            "style" | "script" | "template" | "noscript" | "del" | "s" | "strike"
        ) || skip.contains(&n)
        {
            return Some(());
        }
        let block = matches!(
            tag,
            "p" | "li"
                | "ul"
                | "div"
                | "br"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "section"
                | "tr"
                | "td"
                | "th"
                | "dd"
                | "dt"
        );
        if block {
            out.push(' ');
        }
        for child in n.children() {
            if let Some(t) = child.value().as_text() {
                out.push_str(t);
            } else if let Some(el) = ElementRef::wrap(child) {
                visit(el, skip, depth.checked_sub(1)?, out)?;
            }
        }
        if block {
            out.push(' ');
        }
        Some(())
    }
    let mut out = String::new();
    visit(n, skip, 64, &mut out)?;
    Some(out.split_whitespace().collect::<Vec<_>>().join(" "))
}
fn field(n: ElementRef<'_>, max: usize) -> Option<String> {
    let s = text(n, &[])?;
    let value = clean(&s, max);
    (!value.is_empty() && s.chars().count() <= max).then_some(value)
}

fn plans(root: ElementRef<'_>, url: &str, slug: &str) -> Option<Vec<SearchHit>> {
    let name = field(unique(root, "h1")?, 140)?;
    let section = unique(root, "[data-controller=pricing-component]")?;
    let mut hits = Vec::new();
    let cards = section
        .select(&select(".app-details-pricing-plan-card"))
        .take(13)
        .collect::<Vec<_>>();
    if cards.is_empty() || cards.len() > 12 {
        return None;
    }
    for &card in &cards {
        // Keep shared clauses and this tier's wrapper. Drop the sibling branch
        // leading to each other tier, including terms outside its card.
        let path = card
            .ancestors()
            .take(65)
            .filter_map(ElementRef::wrap)
            .collect::<Vec<_>>();
        if !path.contains(&section) {
            return None;
        }
        let mut skip = vec![card];
        for &other in &cards {
            if other == card {
                continue;
            }
            if path.contains(&other) {
                return None;
            }
            let sibling = other
                .ancestors()
                .take(65)
                .filter_map(ElementRef::wrap)
                .take_while(|a| !path.contains(a))
                .last()
                .unwrap_or(other);
            skip.push(sibling);
        }
        let notes = text(section, &skip)?;
        if notes.chars().count() > 500 {
            return None;
        }
        let plan = field(unique(card, "[data-test-id=name]")?, 100)?;
        let price = field(unique(card, "h3.app-details-pricing-format-group")?, 140)?;
        if !price.bytes().any(|b| b.is_ascii_digit())
            && !matches!(
                price.to_ascii_lowercase().as_str(),
                "free" | "free to install" | "free plan available"
            )
        {
            return None;
        }
        let terms = field(card, 1200)?;
        let mut lead = hit(
            SOURCE,
            "advertised_plan",
            &format!("{name} | {plan}"),
            url.into(),
            &format!("{price}. {NOTICE}"),
        )?;
        lead.meta.insert("handle".into(), json!(slug));
        lead.meta.insert("advertised_price".into(), json!(price));
        lead.meta.insert("plan_terms".into(), json!(terms));
        lead.meta
            .insert("pricing_notes".into(), json!(clean(&notes, 500)));
        hits.push(lead);
    }
    Some(hits)
}

pub(super) fn parse(q: &str, bytes: &[u8]) -> Option<Vec<SearchHit>> {
    let body = std::str::from_utf8(bytes).ok()?;
    if !body.trim_end().ends_with("</html>") {
        return None;
    }
    let doc = Html::parse_document(body);
    let root = doc.root_element();
    let expected = request(q)?;
    if unique(root, "link[rel=canonical]")?.attr("href")? != expected {
        return None;
    }
    if let Some(slug) = q.strip_prefix("fees ") {
        return plans(root, &expected, slug);
    }
    let mut seen = std::collections::HashSet::new();
    let mut hits = Vec::new();
    let words = q.to_lowercase();
    let mut valid = false;
    // Only the first category grid contains the full listings. Later recommendation
    // grids and editorial callouts use the same card markup without descriptions.
    let cards = select("[data-controller=app-card]");
    let first = root.select(&cards).next()?;
    let grid = first.parent()?;
    for card in grid
        .children()
        .filter_map(ElementRef::wrap)
        .filter(|n| n.attr("data-controller") == Some("app-card"))
        .take(80)
    {
        let Some(id) = card
            .attr("data-app-card-handle-value")
            .filter(|id| handle(id))
        else {
            continue;
        };
        let name = card.attr("data-app-card-name-value")?;
        if name.trim().is_empty() || name.chars().count() > 400 {
            return None;
        }
        let summary = field(card.select(&select("bdi")).next()?, 260)?;
        let url = format!("{HOST}/{id}");
        if card
            .attr("data-app-card-app-link-value")?
            .split('?')
            .next()?
            != url
        {
            return None;
        }
        valid = true;
        let label = format!("{name} {summary}").to_lowercase();
        if words != "browse"
            && !words
                .split_whitespace()
                .all(|w| label.split(|c: char| !c.is_alphanumeric()).any(|v| v == w))
        {
            continue;
        }
        if !seen.insert(id) {
            continue;
        }
        let mut lead = hit(
            SOURCE,
            "supplier_lead",
            name,
            url,
            &format!("{summary} | First category page. {NOTICE}"),
        )?;
        lead.meta.insert("handle".into(), json!(id));
        hits.push(lead);
    }
    if !valid {
        return None;
    }
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, search};
    use super::*;
    fn page(url: &str, body: &str) -> String {
        format!(
            r#"<html><head><link rel="canonical" href="{url}"></head><body>{body}</body></html>"#
        )
    }
    #[tokio::test]
    async fn local_filter_no_tracking_or_redirect() {
        let card = |id: &str, desc: &str| {
            format!(
                r#"<div data-controller="app-card" data-app-card-handle-value="{id}" data-app-card-name-value="Vendor" data-app-card-app-link-value="{HOST}/{id}?tracking=yes"><bdi>{desc}</bdi></div>"#
            )
        };
        let html = page(
            LIST,
            &format!(
                "{}{}{}",
                card("other", "printer"),
                card("../bad", "print"),
                card("good", "Print on demand")
            ),
        );
        assert!(parse("missing", html.as_bytes()).unwrap().is_empty());
        assert!(
            parse(
                "print",
                html.replace("<bdi>Print on demand</bdi>", "").as_bytes()
            )
            .is_none()
        );
        let grouped = page(
            LIST,
            &format!(
                "<section>{}</section><aside>{}</aside>",
                card("good", "Print on demand"),
                card("other", "")
            ),
        );
        assert_eq!(parse("print", grouped.as_bytes()).unwrap().len(), 1);
        let wrong = html.replace("/good?tracking", "/wrong?tracking");
        assert!(parse("print", wrong.as_bytes()).is_none());
        assert!(parse("browse", page(LIST, &card("search", "test")).as_bytes()).is_none());
        let hits = search(SOURCE, "print", 1, async |url| {
            assert_eq!(url, LIST);
            Ok(FetchedBody {
                final_url: url,
                status: 200,
                content_type: "text/html".into(),
                bytes: html.into_bytes(),
            })
        })
        .await
        .unwrap();
        assert_eq!(hits[0].url, "https://apps.shopify.com/good");
        assert!(
            search(SOURCE, "browse", 5, async |url| Ok(FetchedBody {
                final_url: url,
                status: 302,
                content_type: "text/html".into(),
                bytes: page(LIST, &card("good", "shirt")).into_bytes()
            }))
            .await
            .is_err()
        );
        for bad in [
            "fees",
            "fees @a",
            "fees a?b",
            "fees a/b",
            "fees ..",
            "fees -foo",
            "fees search",
            "fees categories",
            "fees login",
            "fees checkout",
        ] {
            assert!(request(bad).is_none())
        }
    }
    #[test]
    fn tier_conditions_and_current_charges() {
        let wrap = |tier: &str, price: &str, note: &str| {
            format!(
                r#"<div><div class="app-details-pricing-plan-card"><p data-test-id="name">{tier}</p><h3 class="app-details-pricing-format-group">{price}</h3></div><p>{note}</p></div>"#
            )
        };
        let read = |price: &str| {
            parse("fees shirts",page("https://apps.shopify.com/shirts",&format!(
          "<h1>Shirts</h1><section data-controller=pricing-component><p>USD</p>{}{}</section>",
          wrap("Base",price,"Requires annual prepayment"),wrap("Plus","Free","Cancel monthly")
        )).as_bytes())
        };
        for price in [
            "<del>$29/month</del> <ins>$19/month</ins>",
            "<s>$29</s>$19/month",
        ] {
            let result = read(price).unwrap();
            assert_eq!(
                result[0].meta["pricing_notes"],
                "USD Requires annual prepayment"
            );
            assert_eq!(result[1].meta["pricing_notes"], "USD Cancel monthly");
            assert_eq!(result[0].meta["advertised_price"], "$19/month");
            let terms = result[0].meta["plan_terms"].as_str().unwrap();
            assert!(terms.contains("$19/month") && !terms.contains("$29"));
        }
        for bad in [
            "Loading...",
            "Unavailable",
            "<del>$29</del>",
            "<s>$19</s> / month",
        ] {
            assert!(read(bad).is_none());
        }
    }

    #[test]
    fn discounts_and_extra_costs_stay_with_their_tier() {
        let card = |name: &str, price: &str, terms: &str| {
            format!(
                r#"<div class="app-details-pricing-plan-card"><p data-test-id="name">{name}</p><h3 class="app-details-pricing-format-group">{price}</h3><p>{terms}</p></div>"#
            )
        };
        let html = page(
            "https://apps.shopify.com/shirts",
            &format!(
                "<h1>Shirts</h1><div data-controller=pricing-component><p>USD only</p><p>14-day free trial, then $29/month unless canceled.</p><div>Requires annual prepayment of $96</div>{}{}</div>",
                card("Base", "Free to install", "Shipping extra"),
                card(
                    "Plus",
                    "$1<span>9</span>.99 / month",
                    "Up to 20% off on 50+"
                )
            ),
        );
        let hits = parse("fees shirts", html.as_bytes()).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(
            hits[0].meta["plan_terms"]
                .as_str()
                .unwrap()
                .contains("Shipping extra")
        );
        assert_eq!(hits[1].meta["advertised_price"], "$19.99 / month");
        assert_eq!(
            hits[1].meta["pricing_notes"],
            "USD only 14-day free trial, then $29/month unless canceled. Requires annual prepayment of $96"
        );
        assert!(
            hits[1].meta["plan_terms"]
                .as_str()
                .unwrap()
                .contains("Up to 20% off on 50+")
        );
        assert!(parse("fees other", html.as_bytes()).is_none());
        assert!(parse("fees shirts", html.trim_end_matches("</html>").as_bytes()).is_none());
        assert!(
            parse(
                "fees shirts",
                html.replace("pricing-component", "removed").as_bytes()
            )
            .is_none()
        );
    }
}

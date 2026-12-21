//! One SRD 69 page. Names find candidates. Only a verified CAS record yields measurements.
use super::{SearchHit, Url, clean, hit, json};
use scraper::{ElementRef, Html, Selector};
use std::sync::LazyLock;
use tokio::{
    sync::Mutex,
    time::{Duration, Instant},
};

pub(in crate::search) const SOURCE: &str = "builtin:nist";
const ENDPOINT: &str = "https://webbook.nist.gov/cgi/cbook.cgi";

// Count the interval from completion, even when the transport fails or is cancelled.
static NEXT: Mutex<Option<Instant>> = Mutex::const_new(None);
pub(super) struct Slot(tokio::sync::MutexGuard<'static, Option<Instant>>);
impl Drop for Slot {
    fn drop(&mut self) {
        *self.0 = Some(Instant::now() + Duration::from_secs(5));
    }
}
pub(super) async fn reserve() -> Slot {
    let guard = NEXT.lock().await;
    if let Some(at) = *guard {
        tokio::time::sleep_until(at).await;
    }
    Slot(guard)
}

fn registry(id: &str) -> Option<String> {
    if !(5..=10).contains(&id.len())
        || id.starts_with('0')
        || !id.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let (rest, check) = id.split_at(id.len() - 1);
    let sum: usize = rest
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| (i + 1) * usize::from(b - b'0'))
        .sum();
    let (first, second) = rest.split_at(rest.len() - 2);
    (sum % 10 == check.parse::<usize>().ok()?).then(|| format!("{first}-{second}-{check}"))
}

fn record(id: &str) -> String {
    format!("{ENDPOINT}?ID=C{id}&Mask=4")
}

fn quantity(word: &str) -> Option<&'static str> {
    match word {
        "triple" => Some("Ttriple"),
        "boil" => Some("Tboil"),
        "fusion" => Some("Tfus"),
        "critical" => Some("Tc"),
        _ => None,
    }
}

fn numeric(first: &str) -> bool {
    first.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

pub(super) fn request(q: &str) -> Option<String> {
    let mut parts = q.split_whitespace();
    let first = parts.next()?;
    if numeric(first) {
        let id = first.replace('-', "");
        if registry(&id)? != first {
            return None;
        }
        quantity(parts.next()?)?;
        return (q.len() <= 128 && parts.all(|w| w.bytes().all(|b| b.is_ascii_alphanumeric())))
            .then(|| record(&id));
    }
    // Numeric locants are part of names. Reserve temperature selectors for CAS lookups.
    static NAME: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:\((?:[0-9]*[RSEZ],?)+\)-)?(?:[0-9]{1,2}(?:,[0-9]{1,2})*-)?[A-Za-z]")
            .unwrap()
    });
    if q.len() > 80
        || !NAME.is_match(q)
        || q.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| quantity(w).is_some())
        || !q
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" (),-".contains(&c))
    {
        return None;
    }
    let mut url = Url::parse(ENDPOINT).ok()?;
    url.query_pairs_mut()
        .append_pair("Name", q)
        .append_pair("Mask", "4");
    Some(url.into())
}

fn text(el: ElementRef<'_>) -> String {
    let mut raw = String::new();
    for node in el.descendants() {
        match node.value() {
            scraper::Node::Text(s) => raw.push_str(s),
            scraper::Node::Element(e) if e.name() == "br" => raw.push(' '),
            _ => {}
        }
    }
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn visible(el: ElementRef<'_>) -> bool {
    el.ancestors()
        .filter_map(ElementRef::wrap)
        .chain(std::iter::once(el))
        .all(|e| {
            ["hidden", "aria-hidden", "style", "inert"]
                .iter()
                .all(|a| e.attr(a).is_none())
        })
}

fn identity(el: ElementRef<'_>) -> Option<()> {
    if !visible(el) {
        return None;
    }
    for e in el.select(&Selector::parse("*").unwrap()) {
        match e.value().name() {
            "img" if el.parent().and_then(ElementRef::wrap)?.value().name() == "ol" => continue,
            "a" | "strong" | "br" | "sub" | "i" if visible(e) => {}
            _ => return None,
        }
    }
    Some(())
}

pub(super) fn accepts(body: &super::FetchedBody, url: &str) -> bool {
    body.status == 200
        && body.final_url == url
        && body
            .content_type
            .split(';')
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("text/html"))
}

fn candidate(name: &str, cas: &str) -> Option<SearchHit> {
    let id = cas.replace('-', "");
    if registry(&id)? != cas || name.is_empty() || name.len() > 220 {
        return None;
    }
    hit(
        SOURCE,
        "reference",
        name,
        record(&id),
        &format!(
            "CAS {cas}. Check species, then search this number with triple, boil, fusion or critical."
        ),
    )
}

pub(super) fn parse(query: &str, body: &[u8], limit: usize) -> Option<Vec<SearchHit>> {
    if body.len() > 1_000_000 {
        return None;
    }
    let raw = std::str::from_utf8(body).ok()?;
    let doc = Html::parse_document(raw);
    let sel = |s| Selector::parse(s).unwrap();
    let mut parts = query.split_whitespace();
    let first = parts.next()?;
    let measurement = numeric(first);
    let mut hits = Vec::new();
    let selector = sel("h1#Top");
    let mut headings = doc.select(&selector);
    let Some(top) = headings.next() else {
        if measurement
            || !doc
                .select(&sel("h1"))
                .any(|el| text(el) == "Search Results")
        {
            return None;
        }
        for item in doc.select(&sel("ol > li")) {
            identity(item)?;
            let link = item.select(&sel("a")).next()?;
            let label = text(item);
            let name = text(link);
            let formula = label
                .strip_prefix(&name)?
                .trim()
                .strip_prefix('(')?
                .strip_suffix(')')?;
            if name.is_empty() || formula.trim().is_empty() {
                return None;
            }
            let href = link.attr("href")?;
            let id = href
                .strip_prefix("/cgi/cbook.cgi?ID=C")?
                .strip_suffix("&Units=SI&Mask=4")?;
            hits.push(candidate(&label, &registry(id)?)?);
        }
        let count = hits.len();
        hits.truncate(limit);
        for h in &mut hits {
            h.meta.insert("matching_rows".into(), json!(count));
        }
        return (!hits.is_empty()).then_some(hits);
    };
    if headings.next().is_some() {
        return None;
    }
    identity(top)?;
    let name = text(top);
    let mut ids = Vec::new();
    let mut formula = None;
    for item in doc.select(&sel("h1#Top + ul > li")) {
        let value = text(item);
        if let Some(id) = value.strip_prefix("CAS Registry Number: ") {
            identity(item)?;
            ids.push(id.to_owned());
        }
        if let Some(f) = value.strip_prefix("Formula: ") {
            identity(item)?;
            if formula.replace(f.to_owned()).is_some() {
                return None;
            }
        }
    }
    let [cas] = ids.as_slice() else { return None };
    let label = formula?;
    if name.is_empty() || label.is_empty() {
        return None;
    }
    let title = format!("{name} ({label})");
    let subject = candidate(&title, cas)?;
    if !measurement {
        return Some(vec![subject]);
    }
    if first != cas {
        return None;
    }
    // The HTML parser repairs broken markup. Never accept an unterminated table.
    let markup = raw.to_ascii_lowercase();
    if markup.matches("<table").count() != markup.matches("</table>").count()
        || doc
            .select(&sel("h1"))
            .skip_while(|h| *h != top)
            .nth(1)
            .is_some()
    {
        return None;
    }
    let term = quantity(parts.next()?)?;
    let filters = parts.collect::<Vec<_>>();
    let selector = sel("table.data[aria-label='One dimensional data']");
    let mut tables = doc.select(&selector).filter(|t| {
        t.prev_siblings()
            .filter_map(ElementRef::wrap)
            .find(|e| e.value().name() == "h2")
            .is_some_and(|e| {
                e.attr("id") == Some("Thermo-Phase")
                    && text(e) == "Phase change data"
                    && e.parent() == top.parent()
                    && visible(e)
            })
    });
    let table = tables.next()?;
    if tables.next().is_some() {
        return None;
    }
    static VALUE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[0-9]+(?:\.[0-9]*)?(?: ± [0-9]+(?:\.[0-9]*)?)?$").unwrap()
    });
    // Only accept the WebBook's simple cells. Never join hidden digits into a value.
    if !visible(table) {
        return None;
    }
    for e in table.select(&sel("*")) {
        if !matches!(
            e.value().name(),
            "thead" | "tbody" | "tr" | "th" | "td" | "a" | "sub" | "sup" | "br" | "em" | "i" | "b"
        ) || ["rowspan", "colspan", "hidden", "aria-hidden"]
            .iter()
            .any(|a| e.attr(a).is_some())
            || !matches!(
                e.attr("style"),
                None | Some("text-align: left;" | "text-align: right;" | "text-align: center;")
            )
            || !matches!(e.attr("class"), None | Some("cal" | "exp" | "right-nowrap"))
        {
            return None;
        }
    }
    let mut header = false;
    let mut matched = 0;
    for row in table.select(&sel("tr")) {
        let cells: Vec<_> = row.child_elements().collect();
        let fields = cells.iter().copied().map(text).collect::<Vec<_>>();
        if cells.iter().any(|e| e.value().name() == "th") {
            if !cells.iter().all(|e| e.value().name() == "th")
                || fields
                    != [
                        "Quantity",
                        "Value",
                        "Units",
                        "Method",
                        "Reference",
                        "Comment",
                    ]
            {
                return None;
            }
            header = true;
            continue;
        }
        if !header {
            return None;
        }
        let [symbol, value, unit, method, reference, comment] = fields.as_slice() else {
            return None;
        };
        if symbol != term {
            continue;
        }
        // Superscripts in unrelated pressure rows do not affect a temperature.
        if row.select(&sel("sup")).next().is_some()
            || cells[1].children().any(|n| !n.value().is_text())
            || !VALUE.is_match(value)
            || unit != "K"
            || reference.is_empty()
            || method.is_empty()
        {
            return None;
        }
        if !filters.iter().all(|word| {
            comment
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w.eq_ignore_ascii_case(word))
        }) {
            continue;
        }
        let snippet =
            format!("{symbol} = {value} {unit}. Method {method}. Reference {reference}. {comment}");
        if clean(snippet.trim(), 600) != snippet.trim() {
            return None;
        }
        let mut h = hit(
            SOURCE,
            "reference",
            &format!("{title}, CAS {cas}"),
            format!("{}#Thermo-Phase", subject.url),
            &snippet,
        )?;
        h.meta.insert("quantity".into(), json!(symbol));
        h.meta.insert("value".into(), json!(value));
        h.meta.insert("units".into(), json!(unit));
        if hits.len() < limit {
            hits.push(h);
        }
        matched += 1;
    }
    for h in &mut hits {
        h.meta.insert("matching_rows".into(), json!(matched));
    }
    header.then_some(hits)
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;

    const PAGE: &str = r#"<h1 id="Top">Example</h1><ul><li>Formula: D<sub>2</sub></li><li>CAS Registry Number: 7782-39-0</li></ul>
        <h2 id="Thermo-Phase">Phase change data</h2><p>Source</p><table class="data" aria-label="One dimensional data">
        <tr><th>Quantity<th>Value<th>Units<th>Method<th>Reference<th>Comment
        <tr><td>T<sub>triple</sub><td>20.000<td>K<td>A<td>First<td>normal
        <tr><td>P<sub>triple</sub><td>50<td>bar<td>C<td>Other<td>equilibrium
        <tr><td>T<sub>triple</sub><td>19.99 ± 0.01<td>K<td>B<td>Second<td>for equilibrium D2
        </table>"#;
    const EQ: &str = "7782-39-0 triple equilibrium";

    #[test]
    fn identify_before_reading_a_measurement() {
        for q in [
            "7782-39-1 triple",
            "7782390 triple",
            "7782-39-0 average",
            "7782-39-0 triple a=b",
            "a&Mask=0",
            "*",
        ] {
            assert!(plan(&[SOURCE.into()], q).is_err(), "{q}");
        }
        assert!(plan(&[SOURCE.into(), "web".into()], EQ).is_err());
        assert!(plan(&["builtin:nist2".into()], EQ).is_err());
        let names = r#"<h1>Search Results</h1><ol>
        <li><a href="/cgi/cbook.cgi?ID=C7782390&amp;Units=SI&amp;Mask=4">Example</a> (D<sub>2</sub>)
        <li><a href="/cgi/cbook.cgi?ID=C16873179&amp;Units=SI&amp;Mask=4">Example</a> (D)</ol>"#;
        assert!(parse("Example", names.replace(" (D)</ol>", "</ol>").as_bytes(), 5).is_none());
        let found = parse("Example", names.as_bytes(), 5).unwrap();
        assert_eq!(found[0].title, "Example (D2)");
        assert_eq!(found[1].title, "Example (D)");
        assert!(found[1].snippet.contains("16873-17-9"));
        assert!(parse(EQ, names.as_bytes(), 5).is_none());
        assert!(
            parse(
                "Example",
                names.replace("/cgi/", "//elsewhere/").as_bytes(),
                5
            )
            .is_none()
        );
        assert!(
            parse("Example", PAGE.as_bytes(), 5).unwrap()[0]
                .snippet
                .starts_with("CAS ")
        );
    }

    #[test]
    fn same_row_only_and_no_silent_truncation() {
        let rows = |q| parse(q, PAGE.as_bytes(), 1).unwrap();
        let all = rows("7782-39-0 triple");
        assert_eq!(all[0].meta["matching_rows"], 2);
        assert_eq!(all[0].meta["value"], "20.000");
        assert_eq!(
            rows(EQ)[0].snippet,
            "Ttriple = 19.99 ± 0.01 K. Method B. Reference Second. for equilibrium D2"
        );
        for q in [
            "7782-39-0 triple equi",
            "7782-39-0 triple normal equilibrium",
            "7782-39-0 fusion",
        ] {
            assert!(rows(q).is_empty());
        }
        for (from, to) in [
            ("7782-39-0", "7732-18-5"),
            ("Thermo-Phase", "Other"),
            ("Units", "Value"),
            ("K", "F"),
            ("19.99", "19X99"),
            ("Second", &"x".repeat(600)),
        ] {
            assert!(
                parse(EQ, PAGE.replace(from, to).as_bytes(), 1).is_none(),
                "{from}"
            );
        }
    }

    #[tokio::test]
    async fn concurrent_lookup_after_failure_keeps_the_gap_and_filters_local() {
        let started = Instant::now();
        let first = search(SOURCE, EQ, 1, async |url| {
            assert_eq!(url, record("7782390"));
            Err(super::super::LssError::Upstream {
                provider: SOURCE.into(),
                message: "offline".into(),
            })
        });
        let second = search(SOURCE, EQ, 1, async |url| {
            assert!(started.elapsed() >= Duration::from_secs(5));
            assert_eq!(url, record("7782390"));
            Ok(FetchedBody {
                final_url: url,
                status: 200,
                content_type: "text/html".into(),
                bytes: PAGE.as_bytes().into(),
            })
        });
        let (bad, good) = tokio::join!(biased;first,second);
        assert!(bad.is_err());
        assert_eq!(good.unwrap()[0].meta["value"], "19.99 ± 0.01");
    }

    #[test]
    fn locants_are_names_and_measurements_never_become_name_queries() {
        for q in [
            "deuterium triple equilibrium",
            "d2 TRIPLE",
            "water critical",
            "7732-18-6 boil",
            "normal, fusion",
        ] {
            assert!(request(q).is_none(), "{q}");
        }
        for q in ["1,2-dichloroethane", "2-propanol"] {
            assert!(request(q).unwrap().contains("?Name="));
            assert!(
                parse(q, PAGE.as_bytes(), 1).unwrap()[0]
                    .snippet
                    .starts_with("CAS ")
            );
        }
    }

    #[test]
    fn only_unambiguous_visible_records() {
        for (from, to) in [
            ("20.000", "2<span style='display:none'>9</span>0.000"),
            ("20.000", "20<br>000"),
            ("equilibrium", "<i aria-hidden='true'>equilibrium</i>"),
            (
                "normal",
                "<span style='display:none'>equilibrium</span>normal",
            ),
            ("Formula: D", "Formula: X</li><li>Formula: D"),
        ] {
            assert!(
                parse(EQ, PAGE.replace(from, to).as_bytes(), 1).is_none(),
                "{to}"
            );
        }
        let extra = format!("{PAGE}<table {}", PAGE.split_once("<table ").unwrap().1);
        assert!(parse(EQ, extra.as_bytes(), 1).is_none());
        let broken = PAGE.replace("equilibrium D2", "equilibrium<br>D2");
        assert_eq!(
            parse("7782-39-0 triple equilibrium D2", broken.as_bytes(), 1)
                .unwrap()
                .len(),
            1
        );
        let mut valid = PAGE.as_bytes().to_vec();
        valid.resize(1_000_000, b' ');
        assert_eq!(parse(EQ, &valid, 1).unwrap().len(), 1);
        valid.push(b' ');
        assert!(parse(EQ, &valid, 1).is_none());
    }
    #[test]
    fn identity_must_be_visible_and_own_the_phase_table() {
        let fake = PAGE.replace("7782-39-0", "<span hidden>16</span>7782-39-0");
        assert!(parse("167782-39-0 triple", fake.as_bytes(), 1).is_none());
        for page in [
            PAGE.replace("<li>CAS","<li hidden>CAS"),
            PAGE.replace("<ul>","<ul style='display:none'>"),
            PAGE.replace("Formula: D","Formula: <span hidden>O</span>D"),
            PAGE.replace("<h1 ","<h1 aria-hidden='true' "),
            PAGE.replace("<h2", "<h1>Water</h1><ul><li>Formula: H2O</li><li>CAS Registry Number: 7732-18-5</li></ul><h2"),
        ]{
            assert!(parse(EQ,page.as_bytes(),1).is_none(),"{page}");
        }
        let names = r#"<h1>Search Results</h1><ol hidden><li><a href="/cgi/cbook.cgi?ID=C7782390&amp;Units=SI&amp;Mask=4">Example</a> (D2)</li></ol>"#;
        assert!(parse("Example", names.as_bytes(), 1).is_none());
    }

    #[test]
    fn no_inferred_ends_or_lost_exponents() {
        for cut in [" D2\n", "<tr><td>P"] {
            assert!(
                parse(
                    "7782-39-0 triple",
                    PAGE.split_once(cut).unwrap().0.as_bytes(),
                    3
                )
                .is_none()
            );
        }
        let other = PAGE.replace("Other<td>equilibrium", "Other<td>10<sup>-7</sup> bar");
        assert_eq!(parse(EQ, other.as_bytes(), 1).unwrap().len(), 1);
        let pressure = PAGE.replace("equilibrium", "equilibrium at 10<sup>5</sup> Pa");
        for q in [EQ, "7782-39-0 triple 105"] {
            assert!(parse(q, pressure.as_bytes(), 1).is_none());
        }
    }

    #[test]
    fn stereochemical_names_keep_their_prefix() {
        for q in ["(R)-2-butanol", "(S)-2-butanol", "(2R,3S)-2,3-butanediol"] {
            assert_eq!(
                Url::parse(&request(q).unwrap())
                    .unwrap()
                    .query_pairs()
                    .next()
                    .unwrap()
                    .1,
                q
            );
        }
    }

    #[test]
    fn require_a_complete_successful_html_response() {
        let url = record("7782390");
        let mut b = FetchedBody {
            final_url: url.clone(),
            status: 200,
            content_type: "text/html".into(),
            bytes: vec![],
        };
        assert!(accepts(&b, &url));
        assert!(!accepts(&b, "https://other.org/"));
        b.status = 206;
        assert!(!accepts(&b, &url));
        b.status = 200;
        b.content_type = "text/plain".into();
        assert!(!accepts(&b, &url));
    }
}

//! Each search uses one bounded public catalog. Never follow a result to enrich it.
use super::*;
use scraper::{Element, ElementRef, Html, Selector};

const GRANTS: &str = "builtin:grants";
const SCHOLARSHIPS: &str = "builtin:scholarships";
const JOBS: &str = "builtin:jobs";
const COURSES: &str = "builtin:courses";
const MIT: &str = "https://ocw.mit.edu/courses/";

pub(in crate::search) fn selected(source: &str) -> bool {
    matches!(source, GRANTS | SCHOLARSHIPS | JOBS | COURSES)
}

fn slug(s: &str) -> bool {
    s.len() <= 200
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn board(query: &str) -> Option<(&str, &str)> {
    let (name, topic) = query.split_once('|')?;
    let (name, topic) = (name.trim(), topic.trim());
    (slug(name) && !topic.contains('|') && topic.chars().any(char::is_alphanumeric))
        .then_some((name, topic))
}

pub(super) fn request(source: &str, query: &str) -> Option<String> {
    if query.len() > 160
        || query.chars().any(char::is_control)
        || !query.chars().any(char::is_alphanumeric)
    {
        return None;
    }
    let (endpoint, key) = match source {
        GRANTS => ("https://simpler.grants.gov/search?status=posted", "query"),
        SCHOLARSHIPS => (
            "https://scholarshipamerica.org/students/browse-scholarships/?_scholarship_status=open",
            "_search_box",
        ),
        COURSES => return Some("https://ocw.mit.edu/sitemap.xml".into()),
        JOBS if query.contains('|') => {
            return Some(format!(
                "https://api.ashbyhq.com/posting-api/job-board/{}",
                board(query)?.0
            ));
        }
        JOBS => (
            "https://data.cityofnewyork.us/resource/kpav-sd4t.json?posting_type=External&%24order=posting_date+DESC&%24limit=50",
            if query.bytes().all(|c| c.is_ascii_digit()) {
                "job_id"
            } else {
                "$q"
            },
        ),
        _ => return None,
    };
    let mut url = Url::parse(endpoint).ok()?;
    url.query_pairs_mut().append_pair(key, query);
    Some(url.into())
}

fn terms(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn courses(query: &str, body: &str) -> Option<Vec<SearchHit>> {
    let doc = roxmltree::Document::parse(body).ok()?;
    let root = doc.root_element();
    if !root.has_tag_name("sitemapindex") {
        return None;
    }
    let words = terms(query);
    let mut hits = Vec::new();
    let mut recognized = false;
    for name in root
        .children()
        .filter(|n| n.has_tag_name("sitemap"))
        .flat_map(|n| n.children())
        .filter(|n| n.has_tag_name("loc"))
        .filter_map(|n| {
            n.text()?
                .trim()
                .strip_prefix(MIT)?
                .strip_suffix("/sitemap.xml")
        })
        .filter(|n| slug(n))
    {
        recognized = true;
        let title = terms(name);
        if words.iter().all(|w| title.contains(w)) {
            hits.push(hit(
                COURSES,
                "course",
                &title.join(" "),
                format!("{MIT}{name}/"),
                "MIT OpenCourseWare · Free course materials",
            )?);
        }
    }
    let phrase = words.join(" ");
    hits.sort_by_key(|h| (!h.title.contains(&phrase), h.title.len()));
    for h in &mut hits {
        if let Some((number, rest)) = h.title.split_once(' ')
            && number.bytes().all(|c| c.is_ascii_digit())
            && rest.starts_with(|c: char| c.is_ascii_digit())
        {
            h.title = format!("{number}.{rest}");
        }
    }
    recognized.then_some(hits)
}

fn text(node: ElementRef<'_>) -> String {
    node.text()
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("static selector")
}

fn first<'a>(row: ElementRef<'a>, css: &str) -> Option<ElementRef<'a>> {
    row.select(&selector(css)).next()
}

// Simpler streams cells outside their table row. Join by row and column, never DOM order.
fn grants(doc: &Html) -> Option<Vec<(SearchHit, String)>> {
    // A cell may also be a placeholder. Only use a matching static fragment.
    let mut fragments = std::collections::HashMap::new();
    for node in doc.select(&selector("div[hidden][id^='S:']")) {
        if fragments
            .insert(node.attr("id")?.strip_prefix("S:")?, node)
            .is_some()
        {
            return None;
        }
    }
    let amount = |cell: Option<ElementRef<'_>>| {
        let cell = cell?;
        let node = if let Some(slot) = first(cell, "template[id]") {
            *fragments.get(slot.attr("id")?.strip_prefix("P:")?)?
        } else {
            cell
        };
        let value = text(node);
        value.starts_with('$').then_some(value)
    };
    let mut rows = std::collections::BTreeMap::new();
    for node in doc.select(&selector("[data-testid^=responsive-data-]")) {
        let (row, col) = node
            .attr("data-testid")?
            .strip_prefix("responsive-data-")?
            .split_once('-')?;
        let cells = rows.entry(row.parse::<usize>().ok()?).or_insert([None; 6]);
        if cells
            .get_mut(col.parse::<usize>().ok()?)?
            .replace(node)
            .is_some()
        {
            return None;
        }
    }
    let mut hits = Vec::new();
    for [date, status, title, agency, min, max] in rows.into_values() {
        if text(status?) != "Open" {
            continue;
        }
        let link = first(title?, "a[href]")?;
        let path = link.attr("href")?;
        if !uuid(path.strip_prefix("/opportunity/")?) {
            continue;
        }
        let url = format!("https://simpler.grants.gov{path}");
        let mut h = hit(GRANTS, "grant", &text(link), url, &text(agency?))?;
        let range = match (amount(min), amount(max)) {
            (Some(lo), Some(hi)) => format!("{lo} to {hi}"),
            (Some(lo), None) => format!("Minimum {lo}"),
            (None, Some(hi)) => format!("Up to {hi}"),
            _ => "Not specified".into(),
        };
        h.meta.insert("amount".into(), json!(clean(&range, 96)));
        hits.push((h, text(date?)));
    }
    Some(hits)
}

fn scholarship(row: ElementRef<'_>) -> Option<(SearchHit, String)> {
    let link = first(row, "a.mgpb-listing-item__heading")?;
    let url = link.attr("href")?;
    if !slug(
        url.strip_prefix("https://scholarshipamerica.org/scholarship/")?
            .strip_suffix('/')?,
    ) {
        return None;
    }
    let date = first(row, ".chip strong + span")?;
    if text(first(row, ".chip strong")?) != "Deadline" {
        return None;
    }
    let field = |key: &str| {
        row.select(&selector("dt"))
            .find(|n| text(*n) == key)
            .and_then(|n| n.next_sibling_element())
            .filter(|n| n.value().name() == "dd")
            .map(text)
            .unwrap_or_default()
    };
    let mut h = hit(
        SCHOLARSHIPS,
        "scholarship",
        &text(link),
        url.into(),
        &field("Education Level"),
    )?;
    h.meta
        .insert("amount".into(), json!(clean(&field("Award Amount"), 96)));
    Some((h, text(date)))
}

fn awards(source: &str, body: &str) -> Option<Vec<(SearchHit, String)>> {
    let doc = Html::parse_document(body);
    let (hits, empty, marker) = if source == GRANTS {
        (grants(&doc)?, "h3", "0 Opportunities")
    } else {
        let cards = selector("article.mgpb-listing-item--scholarship");
        (
            doc.select(&cards).filter_map(scholarship).collect(),
            ".mgpb-listing__no-results-copy h2",
            "No Search Results",
        )
    };
    (!hits.is_empty() || doc.select(&selector(empty)).any(|n| text(n) == marker)).then_some(hits)
}

fn jobs(query: &str, body: &str) -> Option<Vec<(SearchHit, String)>> {
    let data: Value = serde_json::from_str(body).ok()?;
    let scope = board(query);
    let (rows, topic) = match scope {
        Some((_, q)) => (data["jobs"].as_array()?, q),
        None => (data.as_array()?, query),
    };
    let topic_lower = topic.to_lowercase();
    let pattern = regex::RegexBuilder::new(&regex::escape(topic))
        .case_insensitive(true)
        .build()
        .ok()?;
    let mut hits = vec![];
    for row in rows {
        let field = |key: &str| row[key].as_str().unwrap_or("").trim();
        let (url, title, employer, location, description, deadline) = if let Some((name, _)) = scope
        {
            if !row["isListed"].as_bool()? {
                continue;
            }
            let id = field("id");
            let url = format!("https://jobs.ashbyhq.com/{name}/{id}");
            if !uuid(id) || field("jobUrl") != url {
                continue;
            }
            (
                url,
                field("title"),
                name,
                field("location"),
                field("descriptionPlain"),
                "",
            )
        } else {
            if row["posting_type"].as_str()? != "External" {
                continue;
            }
            let id = field("job_id");
            if id.is_empty()
                || id.len() > 10
                || !id.bytes().all(|c| c.is_ascii_digit())
                || (query.bytes().all(|c| c.is_ascii_digit()) && query != id)
            {
                continue;
            }
            (
                format!("https://cityjobs.nyc.gov/job/{id}"),
                field("business_title"),
                field("agency"),
                field("work_location"),
                field("job_description"),
                match row.get("post_until") {
                    None | Some(Value::Null) => "",
                    Some(v) => v.as_str()?.trim(),
                },
            )
        };
        let qualifications = field("minimum_qual_requirements");
        let skills = field("preferred_skills");

        let evidence = if scope.is_some() {
            let haystack = format!("{title} {location} {description}").to_lowercase();
            if !topic_lower.split_whitespace().all(|w| haystack.contains(w)) {
                continue;
            }
            description
        } else {
            [description, skills, qualifications]
                .into_iter()
                .find(|s| pattern.is_match(s))
                .unwrap_or(description)
        };
        let start = pattern.find(evidence).map_or(0, |m| m.start());
        let start = evidence[..start]
            .char_indices()
            .rev()
            .nth(55)
            .map_or(0, |(i, _)| i);
        let mut excerpt = evidence[start..].split_whitespace();
        if start > 0 {
            excerpt.next();
        }
        let excerpt = excerpt.take(140).collect::<Vec<_>>().join(" ");
        let mut h = hit(JOBS, "job", title, url, &format!("{location} · {excerpt}"))?;
        h.author = Some(clean(employer, 100));
        if !qualifications.is_empty() {
            h.meta
                .insert("qualifications".into(), json!(clean(qualifications, 300)));
        }
        if scope.is_none() {
            let (lo, hi, unit) = (
                field("salary_range_from"),
                field("salary_range_to"),
                field("salary_frequency"),
            );
            if !lo.is_empty() && !hi.is_empty() && !unit.is_empty() {
                h.meta.insert(
                    "amount".into(),
                    json!(clean(&format!("${lo} to ${hi} {unit}"), 96)),
                );
            }
        }
        hits.push((h, deadline.to_owned()));
    }
    hits.sort_by_key(|(h, _)| (!pattern.is_match(&h.title), !pattern.is_match(&h.snippet)));
    Some(hits)
}

pub(super) fn parse(
    source: &str,
    query: &str,
    today: NaiveDate,
    body: &[u8],
) -> Option<Vec<SearchHit>> {
    let body = std::str::from_utf8(body).ok()?;
    let (rows, format) = match source {
        COURSES => return courses(query, body),
        GRANTS => (awards(source, body)?, "%b %e, %Y"),
        SCHOLARSHIPS => (awards(source, body)?, "%B %e, %Y"),
        JOBS => (jobs(query, body)?, "%d-%b-%Y"),
        _ => return None,
    };
    let mut hits = Vec::new();
    for (mut h, raw) in rows {
        let deadline = match raw.as_str() {
            "" | "--" | "TBD" => "unknown".into(),
            _ => {
                let date = NaiveDate::parse_from_str(&raw, format).ok()?;
                if date < today {
                    continue;
                }
                date.to_string()
            }
        };
        h.meta.insert("deadline".into(), json!(deadline));
        hits.push(h);
    }
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lookup(source: &str, q: &str, body: &str) -> Option<Vec<SearchHit>> {
        parse(source, q, "2027-01-01".parse().unwrap(), body.as_bytes())
    }
    #[test]
    fn scopes_and_encoding() {
        let q = "art &status=closed+#";
        for source in [GRANTS, SCHOLARSHIPS, JOBS] {
            let url = Url::parse(&request(source, q).unwrap()).unwrap();
            assert_eq!(url.query_pairs().last().unwrap().1, q);
            assert!(url.fragment().is_none());
        }
        for q in ["math", "18.06"] {
            assert_eq!(
                request(COURSES, q).unwrap(),
                "https://ocw.mit.edu/sitemap.xml"
            );
        }
        assert_eq!(
            request(JOBS, "demo | C++").unwrap(),
            "https://api.ashbyhq.com/posting-api/job-board/demo"
        );
        assert!(request(JOBS, "../other | test").is_none());
        assert!(super::super::plan(&[JOBS.into(), GRANTS.into()], "biology").is_err());
        for source in [GRANTS, SCHOLARSHIPS, JOBS, COURSES] {
            assert!(lookup(source, "x", "<html>unavailable</html>").is_none());
        }
    }
    #[test]
    fn grant_joins_streamed_award_by_row_and_checks_status() {
        let fields = [
            "Jan 1, 2027",
            "Open",
            r#"<a href="/opportunity/12345678-abcd-1234-abcd-0123456789ab">Study</a>"#,
            "Agency",
            "$50",
        ];
        let cells = fields
            .iter()
            .enumerate()
            .map(|(i, t)| format!("<td data-testid='responsive-data-2-{i}'>{t}</td>"))
            .collect::<String>();
        let page = format!(
            "<table><tr>{cells}</tr></table><div hidden><div data-testid='responsive-data-2-5'>$750</div></div>"
        );
        let hits = lookup(GRANTS, "study", &page).unwrap();
        assert_eq!(hits[0].meta["amount"], "$50 to $750");
        let nested = page.replace("$750", "<template id='P:a'></template>")
            + "<div hidden id='S:a'><p>$900</p></div>";
        assert_eq!(
            lookup(GRANTS, "study", &nested).unwrap()[0].meta["amount"],
            "$50 to $900"
        );
        assert_eq!(
            lookup(GRANTS, "study", &nested.replace("S:a", "S:b")).unwrap()[0].meta["amount"],
            "Minimum $50"
        );
        assert_eq!(hits[0].meta["deadline"], "2027-01-01");
        for bad in [
            page.replace("Open", "Closed"),
            page.replace("/opportunity/", "//evil/"),
        ] {
            assert!(lookup(GRANTS, "study", &bad).unwrap_or_default().is_empty());
        }
        assert!(
            lookup(GRANTS, "nothing", "<h3>0 Opportunities</h3>")
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn scholarship_checks_dates_and_links() {
        let empty = "<div class='mgpb-listing__no-results-copy'><h2>No Search Results</h2><p>Try again.</p></div>";
        assert!(lookup(SCHOLARSHIPS, "art", empty).unwrap().is_empty());
        assert!(lookup(SCHOLARSHIPS, "art", "<h2>No Search Results</h2>").is_none());
        let card = r#"<article class="mgpb-listing-item--scholarship"><div class="chip"><strong>Deadline</strong><span>January 31, 2027</span></div>
        <a class="mgpb-listing-item__heading" href="https://scholarshipamerica.org/scholarship/art/">Art</a>
        <dl><dt>Award Amount</dt><dd>$500</dd><dt>Education Level</dt><dd>College</dd></dl></article>"#;
        let hits = lookup(SCHOLARSHIPS, "art", card).unwrap();
        assert_eq!(hits[0].snippet, "College");
        assert_eq!(hits[0].meta["amount"], "$500");
        assert!(
            lookup(SCHOLARSHIPS, "art", &card.replace("2027", "2026"))
                .unwrap()
                .is_empty()
        );
        assert!(lookup(SCHOLARSHIPS, "art", &card.replace("art/", "..%2f/")).is_none());
    }
    #[test]
    fn jobs_surface_evidence_and_respect_visibility() {
        let row = json!({"posting_type":"External","business_title":"Data engineer","job_id":"42","minimum_qual_requirements":"College","job_description":format!("{}mapping tools","é ".repeat(400))});
        let mut other = row.clone();
        other["posting_type"] = json!("Internal");
        let hits = lookup(JOBS, "mapping", &json!([row, other]).to_string()).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("mapping"));
        assert_eq!(hits[0].meta["deadline"], "unknown");
        assert_eq!(hits[0].meta["qualifications"], "College");
        let id = "12345678-abcd-1234-abcd-0123456789ab";
        let body=json!({"jobs":[{"id":id,"isListed":true,"title":"Data engineer","descriptionPlain":"C++","jobUrl":format!("https://jobs.ashbyhq.com/demo/{id}")}]}).to_string();
        assert_eq!(lookup(JOBS, "demo | C++", &body).unwrap().len(), 1);
        for bad in [
            body.replace("true", "false"),
            body.replace("C++", "Scala"),
            body.replace("demo", "other"),
        ] {
            assert!(lookup(JOBS, "demo | C++", &bad).unwrap().is_empty());
        }
    }
    #[test]
    fn course_number_and_words() {
        let xml = format!(
            "<sitemapindex><sitemap><loc>{MIT}18-06-linear-algebra/sitemap.xml</loc></sitemap></sitemapindex>"
        );
        for q in ["18.06", "Algebra linear"] {
            assert_eq!(
                lookup(COURSES, q, &xml).unwrap()[0].url,
                format!("{MIT}18-06-linear-algebra/")
            );
        }
        assert!(lookup(COURSES, "linear biology", &xml).unwrap().is_empty());
        assert!(lookup(COURSES, "linear", &xml.replace("edu/", "edu.evil/")).is_none());
    }
}

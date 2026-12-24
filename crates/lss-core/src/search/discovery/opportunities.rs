//! Each search uses one bounded public catalog. Never follow a result to enrich it.
use super::*;
use scraper::{Element, ElementRef, Html, Selector};

mod services;

pub(in crate::search) const US_HELP: &str = "builtin:us_help";
const GRANTS: &str = "builtin:grants";
const SCHOLARSHIPS: &str = "builtin:scholarships";
const JOBS: &str = "builtin:jobs";
const COURSES: &str = "builtin:courses";
const MIT: &str = "https://ocw.mit.edu/courses/";

pub(in crate::search) fn selected(source: &str) -> bool {
    matches!(source, GRANTS | SCHOLARSHIPS | JOBS | COURSES | US_HELP)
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
        US_HELP => return Some("https://www.usa.gov/sitemap.xml".into()),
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
    let numbers: Vec<_> = query
        .split_whitespace()
        .map(terms)
        .filter(|parts| {
            parts.len() == 2
                && parts[0].bytes().all(|c| c.is_ascii_digit())
                && parts[1].starts_with(|c: char| c.is_ascii_digit())
        })
        .collect();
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
        if numbers.iter().all(|pair| title.starts_with(pair))
            && words.iter().all(|w| title.contains(w))
        {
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

type Listing = (SearchHit, Option<NaiveDate>);

fn date(raw: &str, format: &str) -> Option<Option<NaiveDate>> {
    match raw {
        "" | "--" | "TBD" => Some(None),
        _ => Some(Some(NaiveDate::parse_from_str(raw, format).ok()?)),
    }
}

fn award_date(node: Option<ElementRef<'_>>, format: &str) -> Option<Option<NaiveDate>> {
    let Some(node) = node else { return Some(None) };
    date(bounded_field(node)?.trim(), format)
}

fn bounded_field(node: ElementRef<'_>) -> Option<String> {
    let mut raw = String::new();
    for part in node.text() {
        if raw.len() + part.len() > 64 {
            return None;
        }
        raw.push_str(part);
    }
    Some(raw)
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
fn grants(doc: &Html) -> Option<Vec<Listing>> {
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
    let mut amount = |cell: Option<ElementRef<'_>>| {
        let cell = cell?;
        let node = if let Some(slot) = first(cell, "template[id]") {
            // Each slot can supply only one amount, even if many rows reference it.
            fragments.remove(slot.attr("id")?.strip_prefix("P:")?)?
        } else {
            cell
        };
        let raw = bounded_field(node)?;
        let value = raw.trim();
        value.starts_with('$').then(|| value.to_owned())
    };
    let mut rows = std::collections::BTreeMap::new();
    let fields = selector("[data-testid^=responsive-data-]");
    for node in doc.select(&fields) {
        if node.select(&fields).next().is_some() {
            return None;
        }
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
        hits.push((h, award_date(date, "%b %e, %Y")?));
    }
    Some(hits)
}

fn scholarship(row: ElementRef<'_>) -> Option<Listing> {
    let link = first(row, "a.mgpb-listing-item__heading")?;
    let url = link.attr("href")?;
    if !slug(
        url.strip_prefix("https://scholarshipamerica.org/scholarship/")?
            .strip_suffix('/')?,
    ) {
        return None;
    }
    let date = if let Some(chip) = first(row, ".chip") {
        if text(first(chip, "strong")?) != "Deadline" {
            return None;
        }
        Some(first(chip, "strong + span")?)
    } else {
        None
    };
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
    Some((h, award_date(date, "%B %e, %Y")?))
}

fn awards(source: &str, body: &str) -> Option<Vec<Listing>> {
    let doc = Html::parse_document(body);
    let (hits, empty, marker) = if source == GRANTS {
        (grants(&doc)?, "h3", "0 Opportunities")
    } else {
        let cards = selector("article.mgpb-listing-item--scholarship");
        let mut hits = Vec::new();
        for card in doc.select(&cards) {
            if card.select(&cards).next().is_some() {
                return None;
            }
            if let Some(hit) = scholarship(card) {
                hits.push(hit)
            }
        }
        (
            hits,
            ".mgpb-listing__no-results-copy h2",
            "No Search Results",
        )
    };
    (!hits.is_empty() || doc.select(&selector(empty)).any(|n| text(n) == marker)).then_some(hits)
}

fn jobs(query: &str, body: &str) -> Option<Vec<Listing>> {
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
            let id = row["job_id"].as_str()?;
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

        if scope.is_some() {
            let haystack = format!("{title} {location} {description}").to_lowercase();
            if !topic_lower.split_whitespace().all(|w| haystack.contains(w)) {
                continue;
            }
        }
        let excerpt = |value: &str, limit| {
            let pos = pattern.find(value).map_or(0, |m| m.start());
            let start = value[..pos]
                .char_indices()
                .rev()
                .nth(55)
                .map_or(0, |(i, _)| i);
            let start = if start == 0 {
                0
            } else {
                value[start..pos]
                    .find(char::is_whitespace)
                    .map_or(pos, |i| start + i)
            };
            clean(
                &value[start..]
                    .split_whitespace()
                    .take(140)
                    .collect::<Vec<_>>()
                    .join(" "),
                limit,
            )
        };
        let duties = excerpt(description, 500);
        let location = clean(location, 80);
        let mut h = hit(JOBS, "job", title, url, &format!("{location} · {duties}"))?;
        h.author = Some(clean(employer, 100));
        if !qualifications.is_empty() {
            h.meta
                .insert("qualifications".into(), json!(excerpt(qualifications, 300)));
        }
        if pattern.is_match(skills) {
            h.meta
                .insert("preferred_skills".into(), json!(excerpt(skills, 180)));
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
        hits.push((h, date(deadline, "%d-%b-%Y")?));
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
    let rows = match source {
        US_HELP => return services::search(query, body),
        COURSES => return courses(query, body),
        GRANTS | SCHOLARSHIPS => awards(source, body)?,
        JOBS => jobs(query, body)?,
        _ => return None,
    };
    let mut hits = Vec::new();
    for (mut h, due) in rows {
        let deadline = match due {
            Some(day) if day < today => continue,
            Some(day) => day.to_string(),
            None => "unknown".into(),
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
        for (source, key) in [
            (GRANTS, "status=posted"),
            (SCHOLARSHIPS, "_scholarship_status=open"),
            (JOBS, "posting_type=External"),
        ] {
            assert!(request(source, "science").unwrap().contains(key));
        }
        assert!(request(JOBS, "42").unwrap().ends_with("&job_id=42"));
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
        let extra = page
            .replace("data-2-", "data-3-")
            .replace("<td data-testid='responsive-data-3-0'>Jan 1, 2027</td>", "");
        let both = lookup(GRANTS, "study", &format!("{page}{extra}")).unwrap();
        assert_eq!(both[1].meta["deadline"], "unknown");
        let template = page.replace("$750", "<template id='P:b'></template>");
        let repeated = (0..40)
            .map(|n| template.replace("data-2-", &format!("data-{n}-")))
            .collect::<String>();
        let oversized = format!(
            "{repeated}<div hidden id='S:b'>$1{}</div>",
            " 123".repeat(20000)
        );
        let rows = lookup(GRANTS, "study", &oversized).unwrap();
        assert_eq!(rows.len(), 40);
        assert!(rows.iter().all(|row| row.meta["amount"] == "Minimum $50"));
        let reused = lookup(
            GRANTS,
            "study",
            &format!("{repeated}<div hidden id='S:b'>$750</div>"),
        )
        .unwrap();
        assert_eq!(
            reused
                .iter()
                .filter(|row| row.meta["amount"] == "$50 to $750")
                .count(),
            1
        );
        let nested_cell = page.replace(
            "Agency",
            "<div data-testid='responsive-data-9-4'>Agency</div>",
        );
        let valid = page
            .replace("data-2-", "data-9-")
            .replace("data-testid='responsive-data-9-4'", "");
        assert!(lookup(GRANTS, "study", &format!("{nested_cell}{valid}")).is_none());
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
    fn reject_nested_and_oversized_dates() {
        let cells = (0..80)
            .map(|n| format!("<div data-testid='responsive-data-{n}-0'>"))
            .collect::<String>();
        let page = format!(
            "<h3>0 Opportunities</h3>{cells}{}{}",
            "x".repeat(8000),
            "</div>".repeat(80)
        );
        assert!(lookup(GRANTS, "aid", &page).is_none());
        let page = "<article class='mgpb-listing-item--scholarship'><div class='chip'><strong>Deadline</strong><span>January 1, 2027</span></div><a class='mgpb-listing-item__heading' href='https://scholarshipamerica.org/scholarship/test/'>Test</a></article>";
        assert!(
            lookup(
                SCHOLARSHIPS,
                "art",
                &page.replace("January 1, 2027", &" ".repeat(6000))
            )
            .is_none()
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
        let undated = card.replace(
            r#"<div class="chip"><strong>Deadline</strong><span>January 31, 2027</span></div>"#,
            "",
        );
        let both = lookup(SCHOLARSHIPS, "art", &format!("{card}{undated}")).unwrap();
        assert_eq!(both[1].meta["deadline"], "unknown");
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
    fn job_details_survive_a_qualification_match() {
        let row=json!([{"posting_type":"External","business_title":"Inspector","job_id":"42","agency":"City","post_until":"01-JAN-2027","salary_range_from":"25","salary_range_to":"35","salary_frequency":"Hourly","job_description":"Inspect bridges","minimum_qual_requirements":"College","preferred_skills":"Surveying"}]).to_string();
        let h = &lookup(JOBS, "college", &row).unwrap()[0];
        assert!(h.snippet.contains("Inspect bridges"));
        let skills = &lookup(JOBS, "surveying", &row).unwrap()[0];
        assert_eq!(skills.meta["preferred_skills"], "Surveying");
        assert!(skills.snippet.contains("Inspect bridges"));
        assert_eq!(h.meta["qualifications"], "College");
        assert_eq!(h.meta["amount"], "$25 to $35 Hourly");
        assert_eq!(h.author.as_deref(), Some("City"));
        assert!(
            lookup(JOBS, "42", &row.replace("01-JAN-2027", "31-DEC-2026"))
                .unwrap()
                .is_empty()
        );
        assert!(lookup(JOBS, "43", &row).unwrap().is_empty());
        assert!(lookup(JOBS, "42", &row.replace(r#""42""#, "42")).is_none());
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
        let dated = xml.replace("algebra/", "algebra-spring-2010/");
        assert_eq!(lookup(COURSES, "18.06 2010", &dated).unwrap().len(), 1);
        for q in ["18.06", "Algebra linear"] {
            assert_eq!(
                lookup(COURSES, q, &xml).unwrap()[0].url,
                format!("{MIT}18-06-linear-algebra/")
            );
        }
        for q in ["linear biology", "18.18", "06.18", "18.18 linear"] {
            assert!(lookup(COURSES, q, &xml).unwrap().is_empty());
        }
        assert!(lookup(COURSES, "linear", &xml.replace("edu/", "edu.evil/")).is_none());
    }
}

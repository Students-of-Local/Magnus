//! Publisher catalogs. Fetch metadata from fixed origins and match names locally.
mod repository;
mod thread;
use super::{FetchedBody, LssError, NaiveDate, Result, SearchHit, Value, hit, json};
use scraper::{Html, Selector};

const STANDARDS: &str = "builtin:standards";
const MMPDS: &str = "https://www.mmpds.org/news/";
const NASA: &str = "https://standards.nasa.gov/all-standards";
const MIRROR: &str = "https://everyspec.com/FAA/FAA-General/DOT-FAA-AR-MMPDS-01-JAN2003_24102/";
const REPOS: [(&str, &str); 3] = [
    ("builtin:skills", "openai/skills"),
    ("builtin:tools", "modelcontextprotocol/servers"),
    ("builtin:workflows", "actions/starter-workflows"),
];

pub(in crate::search) fn selected(source: &str) -> bool {
    source.starts_with(repository::PRS)
        || source.starts_with(repository::TESTS)
        || source.starts_with(STANDARDS)
        || REPOS.iter().any(|(k, _)| source.starts_with(k))
}

fn reference(q: &str) -> Option<String> {
    let text = q.trim().to_ascii_lowercase();
    const ALIASES: &[&str] = &[
        "mmpds",
        "latest mmpds",
        "mmpds-01",
        "dot/faa/ar-mmpds-01",
        "dot-faa-ar-mmpds-01-jan2003",
        "mil-hdbk-5",
        "mil-hdbk-5j",
    ];
    if MIRROR.eq_ignore_ascii_case(&text) || ALIASES.contains(&text.as_str()) {
        return Some(MMPDS.into());
    }
    if let Some(n) = text.strip_prefix("rfc") {
        let n = n.trim_start();
        let valid = (1..=5).contains(&n.len())
            && !n.starts_with('0')
            && n.bytes().all(|c| c.is_ascii_digit());
        return valid.then(|| format!("https://www.rfc-editor.org/rfc/rfc{n}.json"));
    }
    (text == "nasa" || text.starts_with("nasa ") || text.starts_with("nasa-")).then(|| NASA.into())
}

pub(super) fn valid(source: &str, q: &str) -> bool {
    thread::query(source, q).is_some()
        || repository::query(source, q).is_some()
        || (source == STANDARDS && reference(q).is_some())
        || REPOS.iter().any(|(s, _)| source == *s) && !words(q).is_empty()
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn first<'a>(parent: scraper::ElementRef<'a>, css: &str) -> Option<scraper::ElementRef<'a>> {
    parent.select(&Selector::parse(css).unwrap()).next()
}

fn releases(html: &str) -> Option<Vec<SearchHit>> {
    let page = Html::parse_document(html);
    let mut hits = Vec::new();
    for item in page.select(&Selector::parse("li.featured-item").unwrap()) {
        let a = first(item, "h2 a")?;
        let label = a.text().collect::<String>();
        let Some(rest) = label.strip_prefix("MMPDS-") else {
            continue;
        };
        let year = rest.strip_suffix(" Released")?;
        let date = first(item, "small")?.text().collect::<String>();
        let date = NaiveDate::parse_from_str(date.trim(), "%m/%d/%Y").ok()?;
        let url = format!("https://www.mmpds.org/mmpds-{year}-released/");
        if date.format("%Y").to_string() != year || a.attr("href")? != url {
            return None;
        }
        let mut h = hit(
            STANDARDS,
            "standard",
            &label,
            url,
            "MMPDS program release notice. Newest listing first. Historical references may name a different edition. Confirm the edition required for your project.",
        )?;
        h.published_at = Some(date.to_string());
        hits.push(h);
    }
    hits.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    (!hits.is_empty()).then_some(hits)
}

fn rfc(url: &str, data: &Value) -> Option<Vec<SearchHit>> {
    let id = data["doc_id"].as_str()?;
    let key = id.to_ascii_lowercase();
    if format!("https://www.rfc-editor.org/rfc/{key}.json") != url {
        return None;
    }
    let refs = |key: &str| -> Option<String> {
        let mut ids = Vec::new();
        for v in data[key].as_array()? {
            let s = v.as_str()?;
            let n = s.strip_prefix("RFC")?;
            if !(1..=5).contains(&n.len()) || !n.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            ids.push(s);
        }
        if ids.is_empty() {
            ids.push("none listed");
        }
        Some(ids.join(", "))
    };
    let replaced = refs("obsoleted_by")?;
    let updates = refs("updated_by")?;
    let status = data["status"].as_str()?;
    let date = data["pub_date"].as_str()?;
    let summary =
        format!("RFC Editor. {status}. {date}. Obsoleted by {replaced}. Updated by {updates}.");
    // Never silently drop the tail of a notice or a successor list.
    if status.is_empty() || date.is_empty() || super::clean(&summary, 600) != summary {
        return None;
    }
    let mut h = hit(
        STANDARDS,
        "standard",
        &format!("{id} {}", data["title"].as_str()?),
        format!("https://www.rfc-editor.org/info/{key}/"),
        &summary,
    )?;
    h.meta.insert("status".into(), json!(status));
    h.meta.insert("obsoleted_by".into(), json!(replaced));
    h.meta.insert("updated_by".into(), json!(updates));
    Some(vec![h])
}

fn nasa_matches(id: &str, title: &str, query: &[String]) -> bool {
    let number = words(id);
    let title = words(title);
    // A structured identifier must match in order, within the number column.
    let mut terms = query.iter().skip(1).peekable();
    let mut fields = number.iter().skip(1);
    if terms
        .peek()
        .is_some_and(|s| matches!(s.as_str(), "std" | "hdbk" | "spec"))
    {
        if terms.next() != fields.next() {
            return false;
        }
    } else {
        fields.next();
    }
    while terms
        .peek()
        .is_some_and(|s| s.as_bytes()[0].is_ascii_digit())
    {
        if terms.next() != fields.next() {
            return false;
        }
    }
    terms.all(|s| number.contains(s) || (!s.as_bytes()[0].is_ascii_digit() && title.contains(s)))
}

fn nasa(html: &str, page: usize, query: &[String], hits: &mut Vec<SearchHit>) -> Option<usize> {
    let doc = Html::parse_document(html);
    let rows = Selector::parse("table.cols-8 tbody tr").unwrap();
    let cells = Selector::parse("td").unwrap();
    let mut seen = 0;
    for row in doc.select(&rows) {
        seen += 1;
        let [id, version, _, title, date, change, changed, reviewed]: [String; 8] = row
            .select(&cells)
            .map(|c| c.text().collect::<String>().trim().to_string())
            .collect::<Vec<_>>()
            .try_into()
            .ok()?;
        let path = first(row, "a")?.attr("href")?;
        let slug = path.strip_prefix("/standard/NASA/NASA-")?;
        let valid = |c: u8| c.is_ascii_uppercase() || c.is_ascii_digit() || b"-_".contains(&c);
        if slug.is_empty()
            || !slug.bytes().all(valid)
            || path != format!("/standard/NASA/{}", id.replace('.', ""))
            || title.is_empty()
            || version.is_empty()
            || version.len() > 64
            || !version.bytes().all(|c| c.is_ascii_graphic() || c == b' ')
            || id.len() > 80
            || change.len() > 32
        {
            return None;
        }
        let date = date.parse::<NaiveDate>().ok()?;
        for d in [&changed, &reviewed] {
            if !d.is_empty() {
                d.parse::<NaiveDate>().ok()?;
            }
        }
        if !nasa_matches(&id, &title, query) {
            continue;
        }
        let mut info = format!("NASA NTSS. Version {version}. Document {date}.");
        for (label, value) in [
            ("Change", &change),
            ("Changed", &changed),
            ("Revalidated", &reviewed),
        ] {
            if !value.is_empty() {
                info.push_str(&format!(" {label} {value}."));
            }
        }
        let mut h = hit(
            STANDARDS,
            "standard",
            &format!("{id} {title}"),
            format!("https://standards.nasa.gov{path}"),
            &info,
        )?;
        h.published_at = Some(date.to_string());
        h.meta.insert("version".into(), json!(version));
        hits.push(h);
    }
    if seen == 0 {
        return None;
    }
    // Accept only the site's sequential page numbers. Never follow a supplied origin.
    let mut next = false;
    let mut last = page;
    let controls =
        "a[aria-label='Next page'], a[rel~='next'], a.usa-pagination__next-page, a[href^='?page=']";
    for link in doc.select(&Selector::parse(controls).unwrap()) {
        let href = link.attr("href")?;
        let explicit = link.attr("aria-label") == Some("Next page")
            || link
                .attr("rel")
                .is_some_and(|r| r.split_whitespace().any(|v| v == "next"))
            || link.text().any(|t| t.trim().eq_ignore_ascii_case("next"));
        if explicit && href != format!("?page={}", page + 1) {
            return None;
        }
        if href.contains('&') && !explicit {
            continue;
        } // table sort links
        let n = href.strip_prefix("?page=")?.parse::<usize>().ok()?;
        if n > 3 || href != format!("?page={n}") {
            return None;
        }
        next |= n == page + 1;
        last = last.max(n);
    }
    (next || last == page).then_some(last)
}

fn sha(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        s.len() == 40
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

fn files(source: &str, repo: &str, commit: &str, tree: &Value, q: &str) -> Option<Vec<SearchHit>> {
    if tree["truncated"] != false {
        return None;
    }
    let query = words(q);
    let path_pattern = match source {
        "builtin:skills" => r"^skills/\.curated/([a-zA-Z0-9][a-zA-Z0-9_.-]{0,99})/SKILL\.md$",
        "builtin:tools" => r"^src/([a-zA-Z0-9][a-zA-Z0-9_.-]{0,99})/README\.md$",
        _ => {
            r"^(?:ci|automation|code-scanning|deployments|pages)/([a-zA-Z0-9][a-zA-Z0-9_.-]{0,99})\.yml$"
        }
    };
    let pattern = regex::Regex::new(path_pattern).unwrap();
    let mut found = Vec::new();
    let mut eligible = false;
    let mut paths = std::collections::HashSet::new();
    for item in tree["tree"].as_array()? {
        let path = item["path"].as_str()?;
        if path.is_empty() || !paths.insert(path) {
            return None;
        }
        let blob = sha(&item["sha"])?;
        match (item["mode"].as_str()?, item["type"].as_str()?) {
            ("100644", "blob") => (),
            ("100755" | "120000", "blob") | ("040000", "tree") | ("160000", "commit") => continue,
            _ => return None,
        }
        let Some(m) = pattern.captures(path) else {
            continue;
        };
        let name = &m[1];
        eligible = true;
        let terms = words(name);
        let haystack = format!("{repo}/{path}").to_ascii_lowercase();
        if !query.iter().all(|t| haystack.contains(t)) {
            continue;
        }
        let mut h = hit(
            source,
            "agent_resource",
            name,
            format!("https://github.com/{repo}/blob/{commit}/{path}"),
            &format!(
                "{repo} at {commit}. Inspect code, dependencies and permissions before use. Listing does not guarantee safety."
            ),
        )?;
        h.meta.insert("blob_sha".into(), json!(blob));
        let rank = (
            !name.eq_ignore_ascii_case(q.trim()),
            terms != query,
            !query.iter().all(|t| terms.contains(t)),
        );
        found.push((rank, h));
    }
    found.sort_by_key(|(rank, _)| *rank);
    eligible.then(|| found.into_iter().map(|(_, h)| h).collect())
}

pub(in crate::search) async fn search<F: Future<Output = Result<FetchedBody>>>(
    source: &str,
    q: &str,
    limit: usize,
    fetch: impl Fn(String) -> F,
) -> Result<Vec<SearchHit>> {
    let invalid = || LssError::Upstream {
        provider: source.into(),
        message: "Catalog unavailable or inconsistent.".into(),
    };
    let get = async |url: &str| {
        let b = fetch(url.into()).await.map_err(|_| invalid())?;
        if b.status != 200 || b.final_url != url || b.bytes.len() > 2_000_000 {
            return Err(invalid());
        }
        String::from_utf8(b.bytes).map_err(|_| invalid())
    };
    let data = async |url: &str| -> Result<Value> {
        serde_json::from_str(&get(url).await?).map_err(|_| invalid())
    };
    if let Some(selector) = thread::query(source, q) {
        let read = &data;
        return thread::search(selector, limit, |url| async move { read(&url).await }).await;
    }
    let repo_query = repository::query(source, q);
    if (source.starts_with(repository::PRS) || source.starts_with(repository::TESTS))
        && repo_query.is_none()
    {
        return Err(invalid());
    }
    let mut hits = if let Some((repo, words)) = repo_query
        && source == repository::PRS
    {
        repository::pulls(
            repo,
            &data(&repository::request(repo, words, limit)).await?,
            limit,
        )
    } else if let Some(repo) = repo_query
        .map(|(r, _)| r)
        .or_else(|| REPOS.iter().find(|(s, _)| source == *s).map(|(_, r)| *r))
    {
        let api = format!("https://api.github.com/repos/{repo}");
        let branch = if repo_query.is_some() {
            ""
        } else {
            "sha=main&"
        };
        let head = data(&format!("{api}/commits?{branch}per_page=1")).await?;
        if repo_query.is_some() && !head.as_array().is_some_and(|a| a.len() == 1) {
            return Err(invalid());
        }
        let commit = sha(&head[0]["sha"]).ok_or_else(invalid)?;
        let id = sha(&head[0]["commit"]["tree"]["sha"]).ok_or_else(invalid)?;
        let tree = data(&format!("{api}/git/trees/{id}?recursive=1")).await?;
        if tree["sha"] != id {
            return Err(invalid());
        }
        if let Some((_, terms)) = repo_query {
            repository::tests(repo, commit, &tree, terms)
        } else {
            files(source, repo, commit, &tree, q)
        }
    } else {
        let url = reference(q).ok_or_else(invalid)?;
        match url.as_str() {
            MMPDS => releases(&get(MMPDS).await?),
            NASA => {
                let mut hits = Vec::new();
                let query = words(q);
                let mut page = 0;
                let mut last =
                    nasa(&get(NASA).await?, page, &query, &mut hits).ok_or_else(invalid)?;
                while page < last {
                    page += 1;
                    let body = get(&format!("{NASA}?page={page}")).await?;
                    let advertised = nasa(&body, page, &query, &mut hits).ok_or_else(invalid)?;
                    last = last.max(advertised);
                }
                hits.sort_by(|a, b| b.published_at.cmp(&a.published_at));
                Some(hits)
            }
            _ => rfc(&url, &data(&url).await?),
        }
    }
    .ok_or_else(invalid)?;
    hits.truncate(limit);
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn body(final_url: String, html: String) -> Result<FetchedBody> {
        Ok(FetchedBody {
            status: 200,
            final_url,
            bytes: html.into_bytes(),
            content_type: "text/html".into(),
        })
    }

    #[tokio::test]
    async fn historical_alias_only_reads_release_notices() {
        let item = |y| {
            format!(
                r#"<li class="featured-item"><h2><a href="https://www.mmpds.org/mmpds-{y}-released/">MMPDS-{y} Released</a></h2><small>07/01/{y}</small></li>"#
            )
        };
        let result = search(STANDARDS, MIRROR, 1, |url| async move {
            assert_eq!(url, MMPDS);
            body(url, item(2024) + &item(2026))
        })
        .await
        .unwrap();
        assert_eq!(result[0].title, "MMPDS-2026 Released");
        assert!(releases(&item(2024).replace("www.mmpds.org", "invalid.example")).is_none());
        assert!(
            search(STANDARDS, "MMPDS-01", 1, |_| async {
                body(MIRROR.into(), item(2024))
            })
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn nasa_reads_beyond_first_page_and_checks_destinations() {
        let row = |n| {
            format!(
                r#"<table class="cols-8"><tr><td>NASA-STD-{n}</td><td>B</td><td><a href="/standard/NASA/NASA-STD-{n}">Record</a></td><td>Equipment</td><td>2025-01-01</td><td>1</td><td>2026-01-05</td><td></td></tr></table>"#
            )
        };
        let hits = search(STANDARDS, "NASA 8739", 1, |url| async move {
            let html = if url == NASA {
                row(5001) + r#"<a rel="next" href="?page=1">Next</a><a href="?page=2">3</a>"#
            } else if url == format!("{NASA}?page=1") {
                row(5002) // This page has no controls, but page 0 promised a third page.
            } else {
                assert_eq!(url, format!("{NASA}?page=2"));
                row(8739)
            };
            body(url, html)
        })
        .await
        .unwrap();
        assert_eq!(hits[0].title, "NASA-STD-8739 Equipment");
        assert!(hits[0].snippet.contains("2026-01-05"));
        for (link, expected) in [
            (
                r#"<a aria-label="Next page" href="?page=1">Next</a>"#,
                Some(1),
            ),
            (
                r#"<a rel="next" href="https://example.org/">Next</a>"#,
                None,
            ),
            (r#"<a href="?page=2">3</a>"#, None),
        ] {
            assert_eq!(nasa(&(row(5001) + link), 0, &[], &mut vec![]), expected);
        }
        assert!(
            nasa(
                &row(5001).replace(">B<", ">B\u{202e}<"),
                0,
                &[],
                &mut vec![]
            )
            .is_none()
        );
        for q in ["NASA-STD-8739.8", "NASA 8739.8"] {
            assert!(nasa_matches("NASA-STD-8739.8", "Equipment", &words(q)));
            assert!(!nasa_matches("NASA-STD-8739.1", "Equipment 8", &words(q)));
        }
        assert!(nasa(&row(5001).replace("/NASA/", "/fake/"), 0, &[], &mut vec![]).is_none());
    }

    #[test]
    fn rfc_identifies_direct_successors() {
        let d = json!({"doc_id":"RFC2616","status":"DRAFT STANDARD","title":"HTTP","pub_date":"June 1999","obsoleted_by":["RFC7230"],"updated_by":["RFC2817"]});
        let h = rfc(&reference("RFC 2616").unwrap(), &d).unwrap();
        assert_eq!(h[0].meta["obsoleted_by"], "RFC7230");
        assert!(rfc(&reference("RFC 9110").unwrap(), &d).is_none());
        assert!(reference("RFC 55?token=a").is_none());
        let mut long = d;
        long["updated_by"] = json!(vec!["RFC9110"; 100]);
        assert!(rfc(&reference("RFC2616").unwrap(), &long).is_none());
    }

    #[test]
    fn pinned_files_exclude_links_and_rank_exact_names() {
        let id = "a".repeat(40);
        let entry = |name: &str, mode: &str| json!({"type":"blob","mode":mode,"path":format!("src/{name}/README.md"),"sha":id});
        let mut data = json!({"truncated":false,"tree":[entry("gitx","100644"),entry("git-link","120000"),entry("git?","100644"),entry("git","100644")]});
        let (kind, repo) = REPOS[1];
        let matches = |t: &Value| files(kind, repo, &id, t, "git");
        let hits = matches(&data).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].url.ends_with(&format!("/{id}/src/git/README.md")));
        let mut duplicate = data.clone();
        duplicate["tree"][0]["path"] = duplicate["tree"][3]["path"].clone();
        duplicate["tree"][0]["sha"] = json!("b".repeat(40));
        assert!(matches(&duplicate).is_none());
        let mut malformed = data.clone();
        malformed["tree"][3]["mode"] = Value::Null;
        assert!(matches(&malformed).is_none());
        let names =
            json!({"truncated":false,"tree":[entry("git-ci","100644"),entry("git_ci","100644")]});
        assert_eq!(
            files(kind, repo, &id, &names, "GIT_CI").unwrap()[0].title,
            "git_ci"
        );
        data["truncated"] = json!(true);
        assert!(matches(&data).is_none());
    }
}

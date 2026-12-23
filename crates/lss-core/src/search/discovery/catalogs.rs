//! Publisher catalogs. Fetch metadata from fixed origins and match names locally.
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
    source.starts_with(STANDARDS) || REPOS.iter().any(|(k, _)| source.starts_with(k))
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
    (source == STANDARDS && reference(q).is_some())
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
            s.strip_prefix("RFC")?.parse::<u32>().ok()?;
            ids.push(s);
        }
        if ids.is_empty() {
            ids.push("none listed");
        }
        Some(ids.join(", "))
    };
    let replaced = refs("obsoleted_by")?;
    let updates = refs("updated_by")?;
    let summary = format!(
        "RFC Editor. Obsoleted by {replaced}. Updated by {updates}. {}. {}.",
        data["status"].as_str()?,
        data["pub_date"].as_str()?
    );
    let mut h = hit(
        STANDARDS,
        "standard",
        &format!("{id} {}", data["title"].as_str()?),
        format!("https://www.rfc-editor.org/info/{key}/"),
        &summary,
    )?;
    h.meta.insert("obsoleted_by".into(), json!(replaced));
    h.meta.insert("updated_by".into(), json!(updates));
    Some(vec![h])
}

fn nasa(html: &str, page: usize, query: &[String], hits: &mut Vec<SearchHit>) -> Option<bool> {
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
        {
            return None;
        }
        let fields = words(&format!("{id} {title}"));
        if !query.iter().all(|t| fields.contains(t)) {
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
        h.published_at = Some(date.parse::<NaiveDate>().ok()?.to_string());
        h.meta.insert("version".into(), json!(version));
        hits.push(h);
    }
    if seen == 0 {
        return None;
    }
    let next = first(doc.root_element(), "a[aria-label='Next page']");
    match next {
        Some(a) if page < 3 && a.attr("href")? == format!("?page={}", page + 1) => Some(true),
        Some(_) => None,
        None => Some(false),
    }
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
    for item in tree["tree"].as_array()? {
        if item["mode"] != "100644" || item["type"] != "blob" {
            continue;
        }
        let path = item["path"].as_str()?;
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
        h.meta.insert("blob_sha".into(), json!(sha(&item["sha"])?));
        found.push((terms != query, !query.iter().all(|t| terms.contains(t)), h));
    }
    found.sort_by_key(|(a, b, _)| (*a, *b));
    eligible.then(|| found.into_iter().map(|(_, _, h)| h).collect())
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
    let mut hits = if let Some((_, repo)) = REPOS.iter().find(|(s, _)| source == *s) {
        let api = format!("https://api.github.com/repos/{repo}");
        let head = data(&format!("{api}/commits?sha=main&per_page=1")).await?;
        let commit = sha(&head[0]["sha"]).ok_or_else(invalid)?;
        let id = sha(&head[0]["commit"]["tree"]["sha"]).ok_or_else(invalid)?;
        let tree = data(&format!("{api}/git/trees/{id}?recursive=1")).await?;
        if tree["sha"] != id {
            return Err(invalid());
        }
        files(source, repo, commit, &tree, q)
    } else {
        let url = reference(q).ok_or_else(invalid)?;
        match url.as_str() {
            MMPDS => releases(&get(MMPDS).await?),
            NASA => {
                let mut hits = Vec::new();
                let query = words(q);
                let mut page = 0;
                let mut body = get(NASA).await?;
                while nasa(&body, page, &query, &mut hits).ok_or_else(invalid)? {
                    page += 1;
                    body = get(&format!("{NASA}?page={page}")).await?;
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

    fn body(final_url: String, html: String) -> Result<FetchedBody> {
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
                row(5001) + r#"<a aria-label="Next page" href="?page=1">Next</a>"#
            } else {
                assert_eq!(url, format!("{NASA}?page=1"));
                row(8739)
            };
            body(url, html)
        })
        .await
        .unwrap();
        assert!(hits[0].snippet.contains("2026-01-05"));
        assert!(nasa(&row(5001).replace("/NASA/", "/fake/"), 0, &[], &mut vec![]).is_none());
    }

    #[test]
    fn rfc_identifies_direct_successors() {
        let d = json!({"doc_id":"RFC2616","status":"DRAFT STANDARD","title":"HTTP","pub_date":"June 1999","obsoleted_by":["RFC7230"],"updated_by":["RFC2817"]});
        let h = rfc(&reference("RFC 2616").unwrap(), &d).unwrap();
        assert_eq!(h[0].meta["obsoleted_by"], "RFC7230");
        assert!(rfc(&reference("RFC 9110").unwrap(), &d).is_none());
        assert!(reference("RFC 55?token=a").is_none());
    }

    #[test]
    fn pinned_files_exclude_links_and_rank_exact_names() {
        let id = "a".repeat(40);
        let entry = |name: &str, mode: &str| json!({"type":"blob","mode":mode,"path":format!("src/{name}/README.md"),"sha":id});
        let mut data = json!({"truncated":false,"tree":[entry("gitx","100644"),entry("git","120000"),entry("git?","100644"),entry("git","100644")]});
        let (kind, repo) = REPOS[1];
        let matches = |t: &Value| files(kind, repo, &id, t, "git");
        let hits = matches(&data).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].url.ends_with(&format!("/{id}/src/git/README.md")));
        data["truncated"] = json!(true);
        assert!(matches(&data).is_none());
    }
}

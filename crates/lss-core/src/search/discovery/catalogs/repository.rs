//! Public repository records only. Never follow links returned by the service.
use super::super::{Url, pinpoint::github_id};
use super::{SearchHit, Value, hit, json, sha};
use std::collections::HashSet;

pub(super) const PRS: &str = "builtin:prs";
pub(super) const TESTS: &str = "builtin:tests";

pub(super) fn query<'a>(source: &str, q: &'a str) -> Option<(&'a str, &'a str)> {
    let (repo, terms) = q
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((q.trim(), ""));
    let terms = terms.trim();
    (matches!(source, PRS | TESTS)
        && github_id(repo)
        && terms.len() <= 200
        && terms.split_whitespace().all(|s| {
            s.chars().any(char::is_alphanumeric)
                && s.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c))
                && !s.starts_with('-')
                && !matches!(s.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT")
        }))
    .then_some((repo, terms))
}

pub(super) fn request(repo: &str, terms: &str, limit: usize) -> String {
    let mut url = Url::parse("https://api.github.com/search/issues").unwrap();
    url.query_pairs_mut()
        .append_pair("q", format!("repo:{repo} is:pr {terms}").trim_end())
        .append_pair("sort", "updated")
        .append_pair("order", "desc")
        .append_pair("per_page", &limit.to_string());
    url.into()
}

pub(super) fn pulls(repo: &str, data: &Value, limit: usize) -> Option<Vec<SearchHit>> {
    let items = data["items"].as_array()?;
    let total = data["total_count"].as_u64()?;
    if data["incomplete_results"] != false || items.len() as u64 != total.min(limit as u64) {
        return None;
    }
    let mut seen = HashSet::new();
    items
        .iter()
        .map(|r| {
            let number = r["number"].as_u64()?;
            let url = format!("https://github.com/{repo}/pull/{number}");
            let pr = &r["pull_request"];
            if number == 0
                || !seen.insert(number)
                || !r["html_url"].as_str()?.eq_ignore_ascii_case(&url)
                || !pr["url"].as_str()?.eq_ignore_ascii_case(&format!(
                    "https://api.github.com/repos/{repo}/pulls/{number}"
                ))
                || !r["repository_url"]
                    .as_str()?
                    .eq_ignore_ascii_case(&format!("https://api.github.com/repos/{repo}"))
            {
                return None;
            }
            if !pr["html_url"].as_str()?.eq_ignore_ascii_case(&url) {
                return None;
            }
            let state = match (r["state"].as_str()?, pr.get("merged_at")?) {
                ("closed", Value::String(t)) if chrono::DateTime::parse_from_rfc3339(t).is_ok() => {
                    "merged"
                }
                (s @ ("open" | "closed"), Value::Null) => s,
                _ => return None,
            };
            let mut h = hit(
                PRS,
                "pull_request",
                r["title"].as_str()?,
                url,
                &format!(
                    "#{number} {state} in {repo}. {}",
                    r["body"].as_str().unwrap_or("")
                ),
            )?;
            h.meta.insert("state".into(), json!(state));
            h.meta.insert("number".into(), json!(number));
            Some(h)
        })
        .collect()
}

fn is_test(path: &str) -> bool {
    let raw = path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('.')
        .next()
        .unwrap_or("");
    let lower = path.to_ascii_lowercase();
    let path = &lower;
    let name = path.rsplit('/').next().unwrap_or("");
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "rs" | "go"
            | "py"
            | "ts"
            | "js"
            | "mjs"
            | "cjs"
            | "tsx"
            | "jsx"
            | "java"
            | "kt"
            | "cs"
            | "rb"
            | "cpp"
            | "c"
            | "php"
            | "swift"
            | "scala"
            | "exs"
            | "sh"
            | "dart"
            | "vue"
            | "lua"
    ) && (path
        .split('/')
        .any(|s| matches!(s, "test" | "tests" | "__tests__" | "spec" | "specs"))
        || stem.starts_with("test_")
        || ["_test", ".test", ".spec", "_spec", "-test"]
            .iter()
            .any(|s| stem.ends_with(s))
        || matches!(stem, "test" | "tests")
        || raw.ends_with("Test")
        || raw.ends_with("Tests")
        || raw.ends_with("Spec"))
}

pub(super) fn tests(repo: &str, commit: &str, data: &Value, terms: &str) -> Option<Vec<SearchHit>> {
    if data["truncated"] != false {
        return None;
    }
    let mut found = vec![];
    let rows = data["tree"].as_array()?;
    let paths: std::collections::HashMap<_, _> = rows
        .iter()
        .filter_map(|r| Some((r["path"].as_str()?, r["mode"].as_str()?)))
        .collect();
    if paths.len() != rows.len() {
        return None;
    }
    let q = terms.to_lowercase();
    for item in rows {
        let path = item["path"].as_str()?;
        let blob = sha(&item["sha"])?;
        if path.is_empty() || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
            return None;
        }
        if let Some((parent, _)) = path.rsplit_once('/')
            && paths.get(parent) != Some(&"040000")
        {
            return None;
        }
        match (item["mode"].as_str()?, item["type"].as_str()?) {
            ("100644" | "100755", "blob") => (),
            ("040000", "tree") | ("120000", "blob") | ("160000", "commit") => continue,
            _ => return None,
        }
        let lower = path.to_lowercase();
        if !is_test(path) || !q.split_whitespace().all(|w| lower.contains(w)) {
            continue;
        }
        if path.trim() != path
            || path.len() > 400
            || path.contains('\\')
            || super::super::clean(path, 400) != path
            || path.chars().any(char::is_control)
        {
            return None;
        }
        let mut url = Url::parse(&format!("https://github.com/{repo}/blob/{commit}")).ok()?;
        url.path_segments_mut().ok()?.extend(path.split('/'));
        let mut h = hit(
            TESTS,
            "test_file",
            path,
            url.into(),
            &format!(
                "{repo} at {commit}. Test path candidate only. No code was downloaded or run."
            ),
        )?;
        h.meta.insert("blob_sha".into(), json!(blob));
        let file = lower.rsplit('/').next()?;
        found.push((!q.split_whitespace().all(|w| file.contains(w)), h));
    }
    found.sort_by_key(|(rank, _)| *rank);
    Some(found.into_iter().map(|(_, h)| h).collect())
}

#[cfg(test)]
mod tests {
    use super::super::{search, tests::body};
    use super::*;

    #[tokio::test]
    async fn bounded_and_scoped() {
        for q in [
            "../repo",
            "a/..",
            "a/x%2Fb",
            "x/y is:issue",
            "w/x OR a",
            "a/b -label",
            "x/y (abc)",
            "x/y repo:c/d",
        ] {
            assert!(query(PRS, q).is_none());
            assert!(
                search(PRS, q, 1, |_| async { panic!("network") })
                    .await
                    .is_err()
            );
        }
        assert!(super::super::super::plan(&[PRS.into(), "web".into()], "a/b").is_err());
        assert!(query(TESTS, &format!("a/b  {}", "a".repeat(200))).is_some());
        assert!(query(TESTS, &format!("a/b  {}", "a".repeat(201))).is_none());
        let url = request("a/b", "東京", 3);
        assert_eq!(
            Url::parse(&url).unwrap().query_pairs().next().unwrap().1,
            "repo:a/b is:pr 東京"
        );
        assert_eq!(
            url,
            "https://api.github.com/search/issues?q=repo%3Aa%2Fb+is%3Apr+%E6%9D%B1%E4%BA%AC&sort=updated&order=desc&per_page=3"
        );
        let mut r = json!({"number":1,"title":"Fix test","state":"closed","repository_url":"https://api.github.com/repos/a/b",
            "html_url":"https://github.com/a/b/pull/1","pull_request":{"url":"https://api.github.com/repos/a/b/pulls/1","html_url":"https://github.com/a/b/pull/1","merged_at":"2025-01-02T00:00:00Z"}});
        let data =
            |v: Vec<Value>| json!({"items":v,"total_count":v.len(),"incomplete_results":false});
        assert!(pulls("a/b", &data(vec![]), 1).unwrap().is_empty());
        let mut doc = data(vec![r.clone()]);
        let hits = search(PRS, "a/b 東京", 3, |u| {
            assert_eq!(u, url);
            std::future::ready(body(u, doc.to_string()))
        })
        .await
        .unwrap();
        assert_eq!(hits[0].meta["state"], "merged");
        assert!(pulls("a/c", &doc, 1).is_none());
        let mut second = r.clone();
        second["number"] = json!(2);
        second["html_url"] = json!("https://github.com/a/b/pull/2");
        second["pull_request"]["html_url"] = second["html_url"].clone();
        second["pull_request"]["url"] = json!("https://api.github.com/repos/a/b/pulls/2");
        let records = data(vec![r.clone(), second]);
        assert_eq!(pulls("a/b", &records, 2).unwrap().len(), 2);
        for key in [
            "/repository_url",
            "/html_url",
            "/pull_request/html_url",
            "/pull_request/url",
        ] {
            let mut bad = records.clone();
            let field = bad["items"][1].pointer_mut(key).unwrap();
            *field = json!(field.as_str().unwrap().replace("a/b", "c/d"));
            assert!(pulls("a/b", &bad, 2).is_none());
        }
        doc["total_count"] = json!(10);
        assert!(pulls("a/b", &doc, 1).is_some());
        assert!(pulls("a/b", &doc, 2).is_none());
        doc["total_count"] = json!(0);
        assert!(pulls("a/b", &doc, 1).is_none());
        doc["total_count"] = json!(1);
        doc["incomplete_results"] = json!(true);
        assert!(pulls("a/b", &doc, 1).is_none());
        assert!(pulls("a/b", &data(vec![r.clone(), r.clone()]), 3).is_none());
        r["pull_request"] = Value::Null;
        assert!(pulls("a/b", &data(vec![r]), 1).is_none());
    }

    #[tokio::test]
    async fn reject_ambiguous_head_before_fetching_tree() {
        let h = json!({"sha":"a".repeat(40),"commit":{"tree":{"sha":"b".repeat(40)}}});
        for head in [json!([]), json!([h, h])] {
            assert!(
                search(TESTS, "a/b", 1, |url| {
                    assert!(url.ends_with("/commits?per_page=1"));
                    std::future::ready(body(url, head.to_string()))
                })
                .await
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn pinned_files() {
        let sha = "a".repeat(40);
        let id = "b".repeat(40);
        let item = |p: &str, m: &str| json!({"path":p,"type":"blob","mode":m,"sha":"c".repeat(40)});
        let dir =
            |path: &str| json!({"path":path,"type":"tree","mode":"040000","sha":"d".repeat(40)});
        for path in ["tests/paper.rs", "src/main.rs", "tests/unit/paper.rs"] {
            let invalid = json!({"sha":id,"truncated":false,"tree":[item(path,"100644")]});
            assert!(tests("a/b", &sha, &invalid, "paper").is_none(), "{path}");
        }
        let mut tree = json!({"sha":id,"truncated":false,"tree":[dir("tests"),item("tests/paper #1.rs","100755"),item("paper.rs","100644"),item("test_paper.py","120000")]});
        let fetch = |tree: Value| async move {
            let calls = std::cell::RefCell::new(vec![]);
            let result = search(TESTS, "a/b paper", 1, |url| {
                calls.borrow_mut().push(url.clone());
                let data = if url.contains("/commits?") {
                    json!([{"sha":"a".repeat(40),"commit":{"tree":{"sha":"b".repeat(40)}}}])
                } else {
                    tree.clone()
                };
                std::future::ready(body(url, data.to_string()))
            })
            .await;
            assert_eq!(
                calls.into_inner(),
                [
                    "https://api.github.com/repos/a/b/commits?per_page=1".into(),
                    format!(
                        "https://api.github.com/repos/a/b/git/trees/{}?recursive=1",
                        "b".repeat(40)
                    )
                ]
            );
            result
        };
        assert_eq!(
            fetch(tree.clone()).await.unwrap()[0].url,
            format!("https://github.com/a/b/blob/{sha}/tests/paper%20%231.rs")
        );
        assert!(tests("a/b", &sha, &tree, "absent").unwrap().is_empty());
        assert_eq!(tests("a/b", &sha, &tree, "").unwrap().len(), 1);
        let mut named = item("tests/paper_link.rs", "100644");
        named["sha"] = json!(id);
        let ordered = json!({"sha":id,"truncated":false,"tree":[dir("paper"),dir("paper/tests"),dir("tests"),item("paper/tests/link.rs","100644"),item("tests/paper.rs","100644"),named]});
        let hits = tests("a/b", &sha, &ordered, "paper link").unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].meta["blob_sha"], id);
        assert_eq!(hits[1].title, "paper/tests/link.rs");
        assert_eq!(fetch(ordered).await.unwrap().len(), 1);
        assert!(tests("a/b",&sha,&json!({"tree":[dir("tests"),named,item("tests/paper_link.rs","100644")],"truncated":false}),"").is_none());
        for parent in [
            item("tests", "120000"),
            item("tests/paper_link.rs", "100644"),
        ] {
            for rows in [[parent.clone(), named.clone()], [named.clone(), parent]] {
                assert!(tests("a/b", &sha, &json!({"tree":rows,"truncated":false}), "").is_none());
            }
        }
        tree["truncated"] = json!(true);
        assert!(fetch(tree.clone()).await.is_err());
        tree["truncated"] = json!(false);
        tree["sha"] = json!(sha);
        assert!(fetch(tree).await.is_err());
    }
}

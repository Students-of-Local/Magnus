//! Identify a license in the published list, never infer it for an artifact.
use super::{SearchHit, Value, hit, json};
pub(crate) const SOURCE: &str = "builtin:licenses";
pub(super) const URL: &str = "https://spdx.org/licenses/licenses.json";

pub(super) fn valid(q: &str) -> bool {
    q.len() <= 256
        && q.chars().any(char::is_alphanumeric)
        && !q.chars().any(char::is_control)
        && !q
            .split_whitespace()
            .any(|w| matches!(w, "OR" | "AND" | "WITH"))
}

fn id_ok(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.+".contains(&b))
}

pub(super) fn parse(q: &str, data: &Value) -> Option<Vec<SearchHit>> {
    let version = data["licenseListVersion"].as_str()?.trim();
    let entries = data["licenses"].as_array()?;
    if !id_ok(version) || entries.is_empty() || entries.len() > 5000 {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut hits = Vec::new();
    let mut exact = None;
    let words = q.to_lowercase();
    for row in entries {
        let id = row["licenseId"].as_str()?;
        let name = row["name"].as_str()?;
        let deprecated = row["isDeprecatedLicenseId"].as_bool()?;
        let url = format!("https://spdx.org/licenses/{id}.html");
        if !id_ok(id)
            || !seen.insert(id.to_ascii_lowercase())
            || row["reference"] != url
            || name.trim().is_empty()
        {
            return None;
        }
        let matched = id.eq_ignore_ascii_case(q);
        if !matched {
            let label = format!("{id} {name}").to_lowercase();
            let split = |c: char| !c.is_alphanumeric() && !".+".contains(c);
            if !words
                .split(split)
                .filter(|t| !t.is_empty())
                .all(|part| label.split(split).any(|word| word == part))
            {
                continue;
            }
        }
        let status = if deprecated {
            "Deprecated identifier"
        } else {
            "Listed identifier"
        };
        let mut lead = hit(
            SOURCE,
            "license_record",
            &format!("{id} | {name}"),
            url,
            &format!(
                "{status} in SPDX list {version}. Check the project's own license and notices."
            ),
        )?;
        lead.meta.insert("license_id".into(), json!(id));
        lead.meta.insert("deprecated".into(), json!(deprecated));
        lead.meta.insert("list_version".into(), json!(version));
        if matched {
            exact = Some(lead)
        } else {
            hits.push(lead)
        }
    }
    if let Some(single) = exact {
        return Some(vec![single]);
    }
    hits.sort_by_key(|h| {
        (
            h.meta["deprecated"].as_bool().unwrap_or(true),
            h.title.to_lowercase(),
        )
    });
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;
    fn list() -> Value {
        json!({"licenseListVersion":"3.29.0","licenses":[
            {"licenseId":"MIT-0","name":"MIT No Attribution","reference":"https://spdx.org/licenses/MIT-0.html","isDeprecatedLicenseId":false},
            {"licenseId":"MIT","name":"MIT License","reference":"https://spdx.org/licenses/MIT.html","isDeprecatedLicenseId":false},
            {"licenseId":"GPL-2.0","name":"GNU General Public License v2.0 only","reference":"https://spdx.org/licenses/GPL-2.0.html","isDeprecatedLicenseId":true}]})
    }
    #[test]
    fn exact_license_and_ambiguity() {
        let mut data = list();
        assert_eq!(parse("mit", &data).unwrap().len(), 1);
        assert_eq!(parse("mit", &data).unwrap()[0].meta["license_id"], "MIT");
        assert_eq!(parse("GPL-2.0", &data).unwrap()[0].meta["deprecated"], true);
        assert_eq!(
            parse("public license", &data).unwrap()[0].meta["license_id"],
            "GPL-2.0"
        );
        assert!(parse("Apache-2.0", &data).unwrap().is_empty());
        assert_eq!(parse("license", &data).unwrap().len(), 2);
        assert!(plan(&[SOURCE.into()], "MIT OR Apache-2.0").is_err());
        let copy = data["licenses"][1].clone();
        data["licenses"][0] = copy;
        assert!(parse("MIT", &data).is_none());
        data = list();
        data["licenses"][1]["reference"] = json!("https://spdx.org.example/MIT");
        assert!(parse("MIT", &data).is_none());
    }

    #[test]
    fn full_name_punctuation_is_searchable() {
        for name in [
            r#"BSD 3-Clause Clear License"#,
            r#"BSD 3-Clause "New" or "Revised" License"#,
            "Open License (v1.0)",
        ] {
            let mut data = list();
            data["licenses"][0]["name"] = json!(name);
            assert!(valid(name));
            assert_eq!(parse(name, &data).unwrap()[0].meta["license_id"], "MIT-0");
        }
    }

    #[tokio::test]
    async fn pinned_catalog_only() {
        for (location, status, size, ok) in [
            (URL, 200, 0, true),
            ("https://example.org", 200, 0, false),
            (URL, 302, 0, false),
            (URL, 200, 1_000_000, true),
            (URL, 200, 1_000_001, false),
        ] {
            let hits = search(SOURCE, "MIT", 1, async |url| {
                assert_eq!(url, URL);
                Ok(FetchedBody {
                    final_url: location.into(),
                    status,
                    content_type: "application/json".into(),
                    bytes: if size > 0 {
                        let mut bytes = list().to_string().into_bytes();
                        bytes.resize(size, b' ');
                        bytes
                    } else {
                        list().to_string().into_bytes()
                    },
                })
            })
            .await;
            assert_eq!(hits.is_ok(), ok);
            if let Ok(h) = hits {
                assert_eq!(h[0].url, "https://spdx.org/licenses/MIT.html")
            }
        }
    }
}

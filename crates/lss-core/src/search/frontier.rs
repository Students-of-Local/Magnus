//! Explicit cross-index discovery. Never expand the configured public presets here.
use super::{SearchHit, Url, is_stopword};
use crate::error::{LssError, Result};
use std::collections::HashSet;

pub(crate) fn selected(raw: &[String]) -> bool {
    raw.iter()
        .any(|s| s.trim().eq_ignore_ascii_case("builtin:frontier"))
}

fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

pub(super) fn plan(raw: &[String], query: &str) -> Result<Vec<String>> {
    if raw.len() != 1 || !query.chars().any(char::is_alphanumeric) {
        return Err(LssError::InvalidArgument {
            field: "sources".into(),
            message: "Use builtin:frontier alone with public search terms.".into(),
        });
    }
    let paper = super::archives::papers::lookup(query);
    if matches!(paper, Some((_, true))) {
        return Ok(vec!["arxiv".into()]);
    }
    let terms = words(query);
    let any = |words: &[&str]| words.iter().any(|word| terms.contains(*word));
    let pair = if any(&[
        "dataset",
        "datasets",
        "data",
        "statistics",
        "survey",
        "census",
    ]) {
        ["zenodo", "dataverse"]
    } else if any(&[
        "repository",
        "github",
        "repo",
        "software",
        "compiler",
        "typescript",
        "rust",
        "python",
        "implementation",
        "library",
        "sdk",
        "api",
        "code",
    ]) {
        ["github", "arxiv"]
    } else if any(&[
        "law",
        "statute",
        "court",
        "ordinance",
        "legislation",
        "bill",
        "records",
        "filing",
        "regulation",
        "congress",
    ]) {
        ["loc", "documentcloud"]
    } else if any(&[
        "book",
        "books",
        "edition",
        "author",
        "history",
        "historical",
        "maps",
        "map",
        "newspaper",
        "manuscript",
        "archives",
    ]) {
        ["loc", "openlibrary"]
    } else if any(&[
        "clinical",
        "medical",
        "health",
        "medicine",
        "biology",
        "trial",
        "review",
        "psychology",
    ]) {
        ["pmc", "openalex"]
    } else {
        ["openalex", "arxiv"]
    };
    let last = if paper.is_some() { "arxiv" } else { pair[1] };
    Ok(["ddg", "wikipedia", "hn", "archive", pair[0], last]
        .map(String::from)
        .into())
}

// Count distinct whole terms once. Within a coverage band, give each host
// one result before showing its next. Keep the original scores and provenance.
pub(super) fn order(query: &str, hits: &mut Vec<SearchHit>) {
    let paper = super::archives::papers::lookup(query);
    let mut terms = words(query);
    terms.retain(|w| {
        !is_stopword(w)
            && !matches!(
                w.as_str(),
                "a" | "an" | "of" | "to" | "in" | "on" | "is" | "or" | "by"
            )
    });
    if terms.is_empty() {
        terms = words(query);
    }
    let mut rows: Vec<_> = hits
        .drain(..)
        .filter_map(|hit| {
            let hay = format!("{} {}", hit.title, hit.snippet).to_lowercase();
            let count = if paper.is_some_and(|(id, _)| super::archives::papers::exact(&hit, id)) {
                terms.len() + 1
            } else {
                terms
                    .iter()
                    .filter(|term| super::contains_term(&hay, term))
                    .count()
            };
            // Word boundaries and Unicode composition differ between indexes.
            // Keep multilingual leads at the end if both sides need segmentation.
            if count == 0 && (query.is_ascii() || (hit.title.is_ascii() && hit.snippet.is_ascii()))
            {
                return None;
            }
            let host = Url::parse(&hit.url)
                .ok()
                .and_then(|u| {
                    u.host_str()
                        .map(|s| s.trim_start_matches("www.").to_owned())
                })
                .unwrap_or_default();
            // A matching host label is a relevance hint, never proof of ownership.
            let title = hit.title.to_lowercase();
            let named = host.split(['.', '-']).any(|label| {
                label.len() >= 3 && terms.contains(label) && super::contains_term(&title, label)
            });
            Some((count, host, hit, named))
        })
        .collect();
    rows.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.2.score.total_cmp(&a.2.score))
            .then_with(|| a.2.url.cmp(&b.2.url))
    });
    let mut counts = std::collections::HashMap::new();
    let mut ranked = Vec::with_capacity(rows.len());
    for (n, host, hit, _) in rows {
        let rank = counts.entry((n, host)).or_insert(0usize);
        ranked.push((std::cmp::Reverse(n), *rank, hit));
        *rank += 1;
    }
    ranked.sort_by_key(|(coverage, rank, _)| (*coverage, *rank));
    hits.extend(ranked.into_iter().map(|(_, _, h)| h));
}

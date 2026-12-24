//! Search past the first screen without letting one long page dominate the corpus.
use super::{
    inline_links, short_query_terms, split_evidence_passages, tokenize_terms, visible_prose,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

pub(super) const PAGE_CHARS: usize = 1 << 20;
const KEEP: usize = 60;

pub(super) fn bounded(text: &str) -> (&str, bool) {
    if text.len() > PAGE_CHARS
        && let Some((end, _)) = text.char_indices().nth(PAGE_CHARS)
    {
        (&text[..end], true)
    } else {
        (text, false)
    }
}

// A sentence can span an entire OCR page. Keep enough overlap for a measurement
// or a phrase crossing a boundary. Strip link targets before cutting through one.
fn windows(text: &str, mut emit: impl FnMut(&str)) {
    if text.len() <= 700 || text.chars().nth(700).is_none() {
        emit(text);
        return;
    }
    let plain = inline_links(text, 0);
    let mut rest = plain.as_ref();
    while let Some((end, _)) = rest.char_indices().nth(700) {
        let head = &rest[..end];
        let overlap = head.char_indices().rev().nth(127).unwrap().0;
        let cut = head
            .rfind(char::is_whitespace)
            .filter(|&i| i > overlap)
            .unwrap_or(end);
        emit(head[..cut].trim());
        // Keep the overlap on character boundaries, including unspaced scripts.
        let start = head[..overlap]
            .rfind(char::is_whitespace)
            .filter(|&i| i >= overlap / 2)
            .unwrap_or(overlap);
        rest = rest[start..].trim_start();
    }
    if !rest.is_empty() {
        emit(rest);
    }
}

pub(super) fn select(query: &str, markdown: &str) -> Vec<String> {
    let terms = tokenize_terms(query);
    let short = terms.is_empty();
    let wanted: HashSet<_> = if short {
        short_query_terms(query)
    } else {
        terms
    }
    .into_iter()
    .collect();
    let unspaced: Vec<_> = wanted.iter().filter(|q| super::unspaced(q)).collect();
    let mut best = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut position = 0;
    let mut readings_only = true;
    for block in markdown.split("\n\n") {
        for passage in split_evidence_passages(block) {
            // The splitter admits sub-45-byte readings only as a page fallback.
            if passage.len() < 45 {
                if !readings_only {
                    continue;
                }
            } else if readings_only {
                best.clear();
                seen.clear();
                readings_only = false;
            }
            windows(&passage, |piece| {
                let visible = visible_prose(piece);
                if visible.is_empty() || seen.contains(&visible) {
                    return;
                }
                let tokens = if short {
                    short_query_terms(&visible)
                } else {
                    tokenize_terms(&visible)
                };
                let mut hits: HashSet<&str> = tokens
                    .iter()
                    .filter_map(|t| wanted.get(t).map(String::as_str))
                    .collect();
                for term in &unspaced {
                    if visible.contains(term.as_str()) {
                        hits.insert(term.as_str());
                    }
                }
                let key = (Reverse(hits.len()), position);
                position += 1;
                if best.len() == KEEP {
                    if best.last_key_value().unwrap().0 < &key {
                        return;
                    }
                    let (_, (removed, _)) = best.pop_last().unwrap();
                    seen.remove(&removed);
                }
                seen.insert(visible.clone());
                best.insert(key, (visible, piece.to_owned()));
            });
        }
    }
    let mut ordered = best.into_iter().collect::<Vec<_>>();
    ordered.sort_unstable_by_key(|((_, index), _)| *index);
    ordered.into_iter().map(|(_, (_, s))| s).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_evidence_survives_duplicates_and_single_term_distractors() {
        let mut text = String::new();
        for i in 0..250 {
            let row = format!("The actuator has a brass sleeve. See the drawing on sheet {i}.\n\n");
            text.push_str(&row);
            text.push_str(&row);
        }
        text.push_str("The actuator shaft clearance should measure 42 microns on this assembly.");
        let keep = select("actuator shaft clearance", &text);
        assert_eq!(keep.len(), KEEP);
        assert_eq!(keep.iter().collect::<HashSet<_>>().len(), KEEP);
        assert!(keep[0].contains("sheet 0."));
        assert!(keep[58].contains("sheet 58."));
        assert!(keep[59].contains("42 microns"));
    }

    #[test]
    fn unicode_boundary_and_disclosure() {
        let mut s = "本".repeat(PAGE_CHARS);
        assert_eq!(bounded(&s), (s.as_str(), false));
        s.push('端');
        let (kept, capped) = bounded(&s);
        assert!(capped);
        assert_eq!(kept.chars().count(), PAGE_CHARS);
        assert!(!kept.contains('端'));
        let mut check = super::super::evidence::check(&[], 0, 0);
        assert!(!super::super::evidence::render("x", &[], &check).contains("extraction limit"));
        check.capped_pages = 1;
        assert!(super::super::evidence::render("x", &[], &check).contains("extraction limit"));
    }

    #[test]
    fn oversized_unicode_paragraph_keeps_late_text_and_ignores_link_destinations() {
        let text = format!(
            "{}海面気圧は1013 hPaです [reading](https://example.org/{}/silvertip)",
            "海岸".repeat(21000),
            "w".repeat(810)
        );
        let passages = select("気圧", &text);
        assert!(passages.iter().any(|p| p.contains("気圧は1013")));
        assert!(
            passages
                .iter()
                .all(|p| p.chars().count() <= 700 && !p.contains("silvertip"))
        );
    }
}

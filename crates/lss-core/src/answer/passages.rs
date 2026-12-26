//! One temporary index per page and tokenizer. Only visited terms contribute to scoring.
use super::{short_query_terms, tokenize_terms, unspaced, visible_prose, window};
use crate::security::sanitize_external_text;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

pub(crate) const HIGHLIGHT_CHARS: usize = 131_072;

#[derive(Default)]
struct Index {
    lengths: Vec<usize>,
    // Sorted (document, frequency) pairs. Posting count is document frequency.
    postings: HashMap<String, Vec<(usize, usize)>>,
}

impl Index {
    fn build(docs: &[impl AsRef<str>], short: bool) -> Self {
        #[cfg(test)]
        super::INDEX_BUILDS.set(super::INDEX_BUILDS.get() + 1);
        let mut index = Self::default();
        for (id, doc) in docs.iter().enumerate() {
            let mut length = 0;
            let mut record = |word: &str| {
                length += 1;
                let Some(rows) = index.postings.get_mut(word) else {
                    index.postings.insert(word.to_owned(), vec![(id, 1)]);
                    return;
                };
                match rows.last_mut() {
                    Some((last, count)) if *last == id => *count += 1,
                    _ => rows.push((id, 1)),
                }
            };
            if short {
                for word in short_query_terms(doc.as_ref()) {
                    record(&word);
                }
            } else {
                // Borrow the common terms instead of allocating a string per occurrence.
                super::ascii_terms(&doc.as_ref().to_ascii_lowercase()).for_each(record);
            }
            index.lengths.push(length);
        }
        index
    }

    fn rank(&self, docs: &[impl AsRef<str>], terms: &[String]) -> Vec<(usize, f64)> {
        let mut lengths = self.lengths.clone();
        let mut distinct = HashSet::new();
        let mut expanded = HashMap::new();
        for term in terms {
            if !distinct.insert(term) || !unspaced(term) {
                continue;
            }
            // Scripts without word boundaries also match inside a token. Keep
            // the extra token and its length local to this particular query.
            let mut rows = self.postings.get(term).cloned().unwrap_or_default();
            let mut exact = rows.iter().map(|r| r.0).peekable();
            let mut extra = Vec::new();
            for (id, doc) in docs.iter().enumerate() {
                if exact.next_if_eq(&id).is_none() && doc.as_ref().contains(term) {
                    extra.push((id, 1));
                    lengths[id] += 1;
                }
            }
            rows.extend(extra);
            expanded.insert(term, rows);
        }
        let n = docs.len() as f64;
        let avg_dl = (lengths.iter().sum::<usize>() as f64 / n).max(1.0);
        let total = distinct.len() as f64;
        let mut scores = vec![(0.0, 0usize); docs.len()];
        let (k1, b) = (1.5, 0.75);
        for term in terms {
            let Some(rows) = expanded.get(term).or_else(|| self.postings.get(term)) else {
                continue;
            };
            let df = rows.len() as f64;
            let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.1);
            let first = distinct.remove(term);
            for &(id, count) in rows {
                let tf = count as f64;
                let dl = lengths[id] as f64;
                scores[id].0 += idf * ((tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg_dl)));
                scores[id].1 += usize::from(first);
            }
        }
        let mut ranked: Vec<_> = scores
            .into_iter()
            .enumerate()
            .filter(|(_, (_, matched))| *matched > 0)
            .map(|(id, (score, matched))| (id, score * (1.0 + 1.25 * (matched as f64 / total))))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked
    }
}

#[derive(Default)]
pub(crate) struct Passages<T = String> {
    docs: Vec<T>,
    standard: OnceCell<Index>,
    short: OnceCell<Index>,
}

impl<T: AsRef<str>> Passages<T> {
    pub(super) fn rank(&self, query: &str) -> Vec<(usize, f64)> {
        let mut terms = tokenize_terms(query);
        let short = terms.is_empty();
        if short {
            terms = short_query_terms(query);
        }
        if terms.is_empty() || self.docs.is_empty() {
            return Vec::new();
        }
        let slot = if short { &self.short } else { &self.standard };
        slot.get_or_init(|| Index::build(&self.docs, short))
            .rank(&self.docs, &terms)
    }
}

pub(super) fn rank_passages_bm25(query: &str, docs: &[&str]) -> Vec<(usize, f64)> {
    Passages {
        docs: docs.to_vec(),
        ..Default::default()
    }
    .rank(query)
}

impl Passages {
    pub(crate) fn new(markdown: &str) -> Self {
        // A link can join words on either side. At the raw input cap only
        // trust spacing or a script that supports matching inside a word.
        let (text, _) = window::bounded(markdown, HIGHLIGHT_CHARS, |c| {
            c.is_whitespace() || unspaced(c.encode_utf8(&mut [0; 4]))
        });
        let mut docs = Vec::new();
        let mut seen = HashSet::new();
        for p in super::split_passages(text, true) {
            // Plain paragraphs already have their line breaks joined by the splitter.
            let plain =
                if p.is_ascii() && !p.contains(['*', '_', '[', '\t', '\r']) && !p.contains("  ") {
                    p
                } else {
                    visible_prose(&p)
                };
            let plain = sanitize_external_text(&plain, plain.len());
            let gap = |c: char| {
                window::gap(c) || (c.is_ascii_punctuation() && !matches!(c, '.' | '+' | '#'))
            };
            window::windows(&plain, 420, gap, |piece| {
                if !piece.is_empty() && seen.insert(piece.to_owned()) {
                    docs.push(piece.to_owned());
                }
            });
        }
        Self {
            docs,
            ..Default::default()
        }
    }

    pub(crate) fn highlights(&self, query: &str, limit: usize) -> Vec<String> {
        self.rank(query)
            .into_iter()
            .take(limit.clamp(1, 5))
            .map(|(i, _)| self.docs[i].clone())
            .collect()
    }
}

#[test]
fn reuse_keeps_term_frequency_coverage_and_order_in_both_modes() {
    for (a, b) in [("shaft", "bolt"), ("AI", "VR")] {
        let page = Passages {
            docs: vec![format!("{a} {a}"), format!("{b} {b}"), format!("{a} {b}")],
            ..Default::default()
        };
        assert!(page.standard.get().is_none() && page.short.get().is_none());
        let hits = page.rank(&format!("{a} {a} {b}"));
        assert_eq!(hits.len(), 3);
        let idf = (4.0_f64 / 2.5).ln();
        for ((id, score), (expected, weight)) in hits.into_iter().zip([
            (2, 3.0 * 2.25),
            (0, 2.0 * 5.0 / 3.5 * 1.625),
            (1, 5.0 / 3.5 * 1.625),
        ]) {
            assert_eq!(id, expected);
            assert!((score - weight * idf).abs() < 1e-12);
        }
    }
}

//! A title match chooses between relevant passages. It never creates a match or verifies a claim.
use super::{CandidatePassage, Origin};
use regex::Regex;
use std::sync::LazyLock;

pub(super) struct RequestedTitle {
    words: String,
    quoted: bool,
}

fn unquote(text: &str) -> Option<&str> {
    [
        ('"', '"'),
        ('“', '”'),
        ('\'', '\''),
        ('‘', '’'),
        ('«', '»'),
        ('「', '」'),
    ]
    .into_iter()
    .find_map(|(open, close)| Some(text.strip_prefix(open)?.strip_suffix(close)?.trim()))
}

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn abstract_id(url: &str) -> Option<&str> {
    static RECORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}|[a-zA-Z][a-zA-Z.-]{0,48}/[0-9]{2}(?:0[1-9]|1[0-2])[0-9]{3})(?:v[1-9][0-9]{0,8})?$").unwrap()
    });
    let id = url.strip_prefix("https://arxiv.org/abs/")?;
    RECORD.is_match(id).then_some(id)
}

impl RequestedTitle {
    pub(super) fn new(query: &str) -> Option<Self> {
        let query = query.trim();
        let quoted = unquote(query);
        let text = quoted.unwrap_or(query);
        let words = text
            .split_whitespace()
            .filter(|w| w.contains(char::is_alphanumeric));
        (words.take(3).count() == 3).then(|| Self {
            words: normalize(text),
            quoted: quoted.is_some(),
        })
    }

    pub(super) fn matches(&self, title: &str, url: &str) -> bool {
        let id = abstract_id(url);
        if !self.quoted && id.is_none() {
            return false;
        }
        let title = normalize(title);
        let title = unquote(&title).unwrap_or(&title);
        if title == self.words {
            return true;
        }
        // Search indexes sometimes include a publisher suffix. Only strip a record
        // prefix that agrees with this URL, including any explicit version.
        let Some(id) = id else {
            return false;
        };
        let Some(rest) = title.strip_prefix(&format!("[{}] ", id.to_ascii_lowercase())) else {
            return false;
        };
        let same = |s: &str| unquote(s).unwrap_or(s) == self.words;
        same(rest) || rest.strip_suffix(" - arxiv.org").is_some_and(same)
    }

    pub(super) fn prefer(&self, pool: &[CandidatePassage], ranked: &mut [(usize, f64)]) {
        if let Some(i) = ranked.iter().position(|&(idx, _)| {
            let row = &pool[idx];
            row.origin == Origin::Page && self.matches(&row.title, &row.url)
        }) {
            ranked[..=i].rotate_right(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://arxiv.org/abs/1706.03762";
    const TITLE: &str = "Attention Is All You Need";

    #[test]
    fn unquoted_title_requires_a_matching_abstract_record() {
        let q = RequestedTitle::new("ATTENTION  is all you need").unwrap();
        assert!(q.matches("[1706.03762] Attention Is All You Need - arXiv.org", URL));
        assert!(q.matches(TITLE, URL));
        assert!(q.matches("[1706.03762] “Attention Is All You Need” - arXiv.org", URL));
        assert!(q.matches(
            "[math.GT/0309136] Attention Is All You Need",
            "https://arxiv.org/abs/math.GT/0309136"
        ));
        assert!(!q.matches(TITLE, "https://arxiv.org/abs/abc/9913999"));
        assert!(!q.matches("[1706.03762v2] Attention Is All You Need", URL));
        assert!(!q.matches("[2501.06425] Attention Is All You Need", URL));
        assert!(!q.matches("Tensor Product Attention Is All You Need", URL));
        assert!(!q.matches("Attention is not all you need", URL));
        for url in [
            "https://arxiv.org.example/abs/1706.03762",
            "https://arxiv.org/pdf/1706.03762",
            "https://arxiv.org/abs/other",
        ] {
            assert!(!q.matches(TITLE, url));
        }
    }

    #[test]
    fn paired_quotes_surround_the_work_or_the_record() {
        let page = "https://publisher.example/book";
        for query in ["'Reader’s Guide to Maps'", "‘Reader’s Guide to Maps’"] {
            let q = RequestedTitle::new(query).unwrap();
            assert!(q.matches("Reader’s Guide to Maps", page));
            assert!(q.matches(query, page));
            assert!(!q.matches("Readers Guide to Maps", page));
            assert!(!q.matches("'Reader’s Guide to Maps", page));
        }
        assert!(
            !RequestedTitle::new("‘History of Maps")
                .unwrap()
                .matches("History of Maps", page)
        );
        let q = RequestedTitle::new(TITLE).unwrap();
        assert!(q.matches(
            "“ [1706.03762] Attention Is All You Need - arXiv.org ”",
            URL
        ));
        assert!(q.matches("[1706.03762] ‘Attention Is All You Need’ - arXiv.org", URL));
    }

    #[test]
    fn prefer_cyrillic_title_regardless_of_capitalization() {
        let hits = [
            hit("b", "основы машинного обучения сегодня", 0.9),
            hit("a", "ОСНОВЫ МАШИННОГО ОБУЧЕНИЯ", 0.5),
        ];
        let q = "\"Основы машинного обучения\"";
        assert_eq!(
            super::super::select_answer_urls(q, &hits, 1),
            ["https://a.example"]
        );
        assert_eq!(
            super::super::select_answer_urls(q, &hits, 2),
            ["https://b.example", "https://a.example"]
        );
    }

    fn hit(site: &str, title: &str, score: f64) -> crate::types::SearchHit {
        crate::types::SearchHit {
            title: title.into(),
            url: format!("https://{site}.example"),
            snippet: String::new(),
            source: "index".into(),
            category: "web".into(),
            author: None,
            published_at: None,
            score,
            decisions: Default::default(),
            meta: Default::default(),
        }
    }

    #[test]
    fn duplicate_labels_cannot_change_read_order_for_tied_passages() {
        let hits = [
            hit("a", "Notes on Attention Is All You Need", 0.9),
            hit("b", "Tensor Product Attention Is All You Need", 0.8),
            hit("a", TITLE, 0.7),
        ];
        let q = format!("\"{TITLE}\"");
        assert_eq!(
            super::super::select_answer_urls(&q, &hits, 2),
            ["https://a.example", "https://b.example"]
        );
    }

    #[test]
    fn quotes_keep_distinct_symbols_and_versions() {
        let q = RequestedTitle::new("“C++  для начинающих 2”").unwrap();
        let url = "https://publisher.example/book";
        assert!(q.matches("C++ для Начинающих 2", url));
        assert!(q.matches("\"C++ для начинающих 2\"", url));
        assert!(!q.matches("“C++ для начинающих 2", url));
        assert!(!q.matches("C для начинающих 2", url));
        assert!(!q.matches("C++ для начинающих 3", url));
        assert!(RequestedTitle::new("\"Two words\"").is_none());
        assert!(RequestedTitle::new("... + -").is_none());
    }

    #[test]
    fn prefer_only_one_direct_read_at_the_final_url_without_rescoring() {
        let q = RequestedTitle::new(TITLE).unwrap();
        let record = |origin, url: &str| CandidatePassage {
            origin,
            title: format!("[1706.03762] {TITLE}"),
            url: url.into(),
            source: String::new(),
            text: String::new(),
            warnings: vec![],
        };
        let mut pool = [
            record(Origin::Page, "https://arxiv.org/abs/2501.06425"),
            record(Origin::Archive, URL),
            record(Origin::SearchSnippet, URL),
            record(Origin::Page, "https://redirect.example/abs/1706.03762"),
            record(Origin::Page, URL),
            record(Origin::Page, URL),
        ];
        pool[0].title = format!("Tensor Product {TITLE}");
        let mut ranking = [(0, 9.), (1, 8.), (2, 7.), (3, 6.), (4, 5.), (5, 4.)];
        let before = ranking;
        q.prefer(&pool, &mut ranking[..4]);
        assert_eq!(ranking, before);
        q.prefer(&pool, &mut ranking);
        assert_eq!(
            ranking,
            [(4, 5.), (0, 9.), (1, 8.), (2, 7.), (3, 6.), (5, 4.)]
        );
    }
}

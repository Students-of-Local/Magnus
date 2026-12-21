//! Resolve an API name from a fixed publisher index, without sending the query.
use super::{SearchHit, hit};
use flate2::{Decompress, FlushDecompress, Status};
use std::cmp::Reverse;
use std::collections::HashSet;

pub(super) const SOURCE: &str = "builtin:docs";
const ROOTS: [(&str, &str); 4] = [
    ("Python", "https://docs.python.org/3/"),
    ("NumPy", "https://numpy.org/doc/stable/"),
    ("SciPy", "https://docs.scipy.org/doc/scipy/"),
    ("pandas", "https://pandas.pydata.org/docs/"),
];

fn identifier(name: &str) -> bool {
    name.len() <= 240
        && name.split('.').all(|s| {
            !s.is_empty()
                && !s.as_bytes()[0].is_ascii_digit()
                && s.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
        })
}

// Only normalize query tokens. Inventory entries still require plain identifiers.
pub(super) fn query_name(word: &str) -> Option<&str> {
    let name = word.strip_suffix("()").unwrap_or(word);
    identifier(name).then_some(name)
}

pub(super) fn project(query: &str) -> Option<(&'static str, &'static str)> {
    let mut words = query.split_whitespace();
    let name = words.next()?;
    query_name(words.next()?)?;
    ROOTS
        .into_iter()
        .find(|(p, _)| p.eq_ignore_ascii_case(name))
}

fn inventory(project: &str, bytes: &[u8]) -> Option<(String, String)> {
    if bytes.len() > 2_000_000 {
        return None;
    }
    let mut lines = bytes.splitn(5, |&b| b == b'\n');
    if lines.next()? != b"# Sphinx inventory version 2"
        || lines.next()? != format!("# Project: {project}").as_bytes()
    {
        return None;
    }
    let v = std::str::from_utf8(lines.next()?)
        .ok()?
        .strip_prefix("# Version: ")?;
    if v.is_empty()
        || v.len() > 64
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        || lines.next()? != b"# The remainder of this file is compressed using zlib."
    {
        return None;
    }
    let input = lines.next()?;
    let mut z = Decompress::new(true);
    let mut output = vec![0; 4_000_001];
    if z.decompress(input, &mut output, FlushDecompress::Finish)
        .ok()?
        != Status::StreamEnd
        || z.total_in() != input.len() as u64
        || z.total_out() > 4_000_000
    {
        return None;
    }
    output.truncate(z.total_out() as usize);
    Some((v.to_string(), String::from_utf8(output).ok()?))
}

fn entry(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.splitn(5, ' ');
    let name = parts.next()?;
    let kind = parts.next()?.strip_prefix("py:")?;
    if !matches!(
        kind,
        "function"
            | "data"
            | "class"
            | "exception"
            | "method"
            | "classmethod"
            | "staticmethod"
            | "attribute"
            | "property"
            | "type"
    ) || !identifier(name)
    {
        return None;
    }
    parts.next()?.parse::<i32>().ok()?;
    let (page, anchor) = parts.next()?.split_once('#')?;
    parts.next()?;
    if !(anchor == "$" || anchor == name)
        || !page.ends_with(".html")
        || page.len() > 512
        || page.split('/').any(|p| {
            p.is_empty()
                || p.starts_with('.')
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return None;
    }
    Some((name, page))
}

pub(super) fn parse(query: &str, bytes: &[u8], limit: usize) -> Option<Vec<SearchHit>> {
    let (project, root) = project(query)?;
    let (version, text) = inventory(project, bytes)?;
    // Each prefix is a complete candidate, including a dotted scope
    // followed by a spaced method name. Stop at the first prose delimiter.
    let mut prefixes = Vec::new();
    let mut key = String::new();
    let mut words = query.split_whitespace().skip(1).peekable();
    let explicit = words.peek()?.contains('.');
    while let Some(word) = words.next() {
        let call = word.strip_suffix("()");
        let name = call.unwrap_or(word);
        if !identifier(name) {
            if call.is_some() {
                prefixes.clear();
            }
            break;
        }
        if !key.is_empty() {
            key.push('.');
        }
        key.push_str(name);
        if key.len() > 240 {
            if call.is_some() || words.any(|w| w.ends_with("()")) {
                prefixes.clear();
            }
            break;
        }
        if call.is_some() {
            // Try the full reference first, even with mixed spaces and dots.
            // Its immediate parent is not a match for a missing method. Earlier
            // complete references can still precede prose such as "versus f()".
            prefixes.pop();
            prefixes.push(key);
            break;
        }
        prefixes.push(key.clone());
    }
    let mut candidates = Vec::new();
    let mut valid = false;
    for (i, line) in text.lines().enumerate() {
        if i >= 50_000 || line.len() > 2048 || line.split_whitespace().take(5).count() < 5 {
            return None;
        }
        let Some((name, page)) = entry(line) else {
            continue;
        };
        valid = true;
        let relative = name
            .split_once('.')
            .filter(|(p, _)| p.eq_ignore_ascii_case(project))
            .map_or(name, |(_, s)| s);
        let Some((matched, exact)) = prefixes.iter().enumerate().rev().find_map(|(i, term)| {
            for candidate in [name, relative] {
                if candidate.eq_ignore_ascii_case(term) {
                    return Some((i, candidate == term));
                }
            }
            if !explicit
                && let Some(start) = relative.len().checked_sub(term.len())
                && relative[..start].ends_with('.')
                && relative[start..].eq_ignore_ascii_case(term)
            {
                let tail = &relative[start..];
                return Some((i, tail == term));
            }
            None
        }) else {
            continue;
        };
        candidates.push((
            Reverse(matched),
            Reverse(exact),
            name.matches('.').count(),
            name,
            page,
        ));
    }
    if !valid {
        return None;
    }
    candidates.sort_unstable();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for (_, _, _, name, page) in candidates {
        if rows.len() >= limit {
            break;
        }
        if !seen.insert((page, name)) {
            continue;
        }
        let note = format!(
            "{project} {version} documentation index. Check the linked definition before citing."
        );
        rows.push(hit(
            SOURCE,
            "api_symbol",
            name,
            format!("{root}{page}#{name}"),
            &note,
        )?);
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::super::{FetchedBody, plan, search};
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn fixture(body: &str) -> Vec<u8> {
        let mut bytes=b"# Sphinx inventory version 2\n# Project: Python\n# Version: 3.15\n# The remainder of this file is compressed using zlib.\n".to_vec();
        let mut z = ZlibEncoder::new(&mut bytes, Compression::fast());
        z.write_all(body.as_bytes()).unwrap();
        z.finish().unwrap();
        bytes
    }

    const ROW: &str = "asyncio.wait_for py:function 1 library/task.html#$ -\n";

    #[tokio::test]
    async fn sends_only_the_index_url_and_ranks_before_limiting() {
        let q = "Python asyncio wait_for timeout";
        let src = [SOURCE.into()];
        assert!(plan(&src, q).unwrap());
        for bad in ["Python", "Python ..", "Other wait", "Python a..b"] {
            assert!(plan(&src, bad).is_err());
        }
        assert!(plan(&[SOURCE.into(), "github".into()], q).is_err());
        assert!(plan(&["builtin:docs:extra".into()], q).is_err());
        assert!(!plan(&["builtin:frontier".into()], q).unwrap());
        let rows = search(SOURCE, q, 1, async |url| {
            assert_eq!(url, "https://docs.python.org/3/objects.inv");
            Ok(FetchedBody {
                final_url: url,
                status: 200,
                content_type: "application/octet-stream".into(),
                bytes: fixture(&format!(
                    "asyncio.timeout py:function 1 library/time.html#$ -\n{ROW}"
                )),
            })
        })
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].url,
            "https://docs.python.org/3/library/task.html#asyncio.wait_for"
        );
        assert!(rows[0].snippet.contains("3.15"));
    }

    #[test]
    fn empty_call_ends_a_query_name_without_changing_the_index_grammar() {
        let data = fixture(&format!(
            "{ROW}asyncio.wait_for.timeout py:method 1 other.html#$ -\npathlib.Path py:class 1 path.html#$ -\npathlib.Path.glob py:method 1 path.html#$ -\n"
        ));
        for query in [
            "Python asyncio.wait_for()",
            "Python asyncio wait_for() timeout",
            "Python asyncio.wait_for() timeout",
            "Python asyncio.wait_for versus asyncio.timeout()",
            "Python asyncio.wait_for versus timeout()",
        ] {
            let hits = parse(query, &data, 5).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(
                hits[0].url,
                "https://docs.python.org/3/library/task.html#asyncio.wait_for"
            );
        }
        let mixed = parse("Python pathlib Path.glob()", &data, 1).unwrap();
        assert_eq!(mixed[0].title, "pathlib.Path.glob");
        let spaced = parse("Python Path glob() patterns", &data, 1).unwrap();
        assert_eq!(spaced[0].title, "pathlib.Path.glob");
        assert!(parse("Python Path.glob()", &data, 1).unwrap().is_empty());
        for query in ["Python asyncio.none()", "Python pathlib.Path absent()"] {
            assert!(parse(query, &data, 5).unwrap().is_empty());
        }
        for bad in ["()", "a(b)", "a()()", "a().b", "a..b()", "a( )", "a()#x"] {
            assert!(project(&format!("Python {bad}")).is_none());
        }
        assert!(entry("asyncio.wait_for() py:function 1 task.html#$ -").is_none());
    }

    #[test]
    fn overlong_calls_keep_the_inventory_checks_without_matching_a_parent() {
        let parent = "pathlib.Path";
        let suffix = "a".repeat(240 - parent.len() - 1);
        let rows =
            format!("{parent} py:class 1 a.html#$ -\n{parent}.{suffix} py:method 1 b.html#$ -\n");
        let valid = fixture(&rows);
        let malformed = fixture(&format!("{rows}bad row\n"));
        let overflow = format!("Python {parent} {suffix}a missing()");
        assert!(parse(&overflow, &valid, 5).unwrap().is_empty());
        assert!(parse(&overflow, &malformed, 5).is_none());
        for tail in [suffix.clone(), format!("{suffix}a"), "a".repeat(241)] {
            let query = format!("Python {parent} {tail}()");
            assert!(parse(&query, &malformed, 5).is_none());
            let hits = parse(&query, &valid, 5).unwrap();
            assert_eq!(hits.len(), usize::from(tail == suffix));
            if tail == suffix {
                assert_eq!(hits[0].title, format!("{parent}.{suffix}"));
            }
        }
    }

    #[test]
    fn require_real_scopes_and_safe_unique_sections() {
        let data = fixture(&format!(
            "{ROW}{ROW}asyncio.WAIT_FOR py:method 1 lib.html#asyncio.WAIT_FOR -\n"
        ));
        for name in ["asyncio.wait_for", "asyncio.WAIT_FOR"] {
            let rows = parse(&format!("Python {name}"), &data, 5).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].title, name);
        }
        for miss in [
            "Python wait",
            "Python missing.wait_for",
            "Python missing wait_for",
        ] {
            assert!(parse(miss, &data, 5).unwrap().is_empty());
        }
        for link in [
            "../a.html#$",
            "//x.org/a.html#$",
            "https://evil.org/a.html#$",
            "a.html#other",
            "%2e.html#$",
            "a.html?x#$",
            "a.html#x#y",
        ] {
            assert!(entry(&format!("x py:class 1 {link} -")).is_none());
        }
        assert!(entry("a py:module 1 lib.html#$ -").is_none());
    }

    #[test]
    fn rank_the_longest_complete_qualification_first() {
        let data = fixture(
            "datetime.time py:class 1 a.html#$ -\ntime.time py:function 1 b.html#$ -\npathlib.Path py:class 1 c.html#$ -\npathlib.Path.glob py:method 1 d.html#$ -\nx py:unknown 1 e.html#$ -\n",
        );
        for (query, expected) in [
            ("Python time time", "time.time"),
            ("Python pathlib.Path glob patterns", "pathlib.Path.glob"),
        ] {
            assert_eq!(parse(query, &data, 1).unwrap()[0].title, expected);
        }
        assert!(parse("Python x", &data, 1).unwrap().is_empty());
        assert!(parse("Python wait_for", &fixture(&format!("{ROW}broken")), 1).is_none());
    }

    #[test]
    fn require_a_complete_bounded_inventory() {
        let data = fixture(ROW);
        let bad = |b: &[u8]| assert!(parse("Python wait_for", b, 1).is_none());
        bad(&data[..data.len() - 1]);
        bad(&[data.as_slice(), b"x"].concat());
        bad(&fixture("garbage"));
        bad(&fixture(&"x".repeat(4_000_001)));
        bad(&fixture(&format!("{ROW}{}", "x".repeat(2049))));
        bad(&fixture(&format!("{ROW}{}", "\n".repeat(50_000))));
        bad(&vec![0; 2_000_001]);
        assert!(parse("NumPy wait_for", &data, 1).is_none());
    }
}

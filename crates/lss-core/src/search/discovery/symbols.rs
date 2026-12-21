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

pub(super) fn project(query: &str) -> Option<(&'static str, &'static str)> {
    let mut words = query.split_whitespace();
    let name = words.next()?;
    if !identifier(words.next()?) {
        return None;
    }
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
    if kind == "module" || kind.is_empty() || !identifier(name) {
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
    let terms: Vec<_> = query.split_whitespace().skip(1).collect();
    let explicit = terms[0].contains('.');
    let mut candidates = Vec::new();
    let mut valid = false;
    for (i, line) in text.lines().enumerate() {
        if i >= 50_000 || line.len() > 2048 {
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
        let leaf = name.rsplit('.').next()?;
        // A qualified identifier is a constraint. In a spaced name, the
        // leading scope must match and earlier symbols beat context words.
        let (matched, exact) = if explicit {
            if ![name, relative]
                .iter()
                .any(|s| s.eq_ignore_ascii_case(terms[0]))
            {
                continue;
            }
            (1, terms[0] == name || terms[0] == relative)
        } else {
            let Some(position) = terms.iter().position(|t| t.eq_ignore_ascii_case(leaf)) else {
                continue;
            };
            let mut parts = relative.rsplit('.');
            let mut matched = 1;
            parts.next();
            for (term, part) in terms[..position].iter().rev().zip(parts) {
                if !term.eq_ignore_ascii_case(part) {
                    break;
                }
                matched += 1;
            }
            if matched != position + 1 {
                continue;
            }
            (matched, terms[position] == leaf)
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

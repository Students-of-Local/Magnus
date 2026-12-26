//! Live name search. Only the caller's trusted local tree may be searched.
use crate::{LssError, Result, UNTRUSTED_DATA_NOTICE};
use icu_normalizer::ComposingNormalizer;
use serde::Serialize;
use std::collections::BinaryHeap;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread;

const MAX_DEPTH: usize = 64;
type Job = (PathBuf, usize);
type Rank = (u8, usize, String);

#[derive(Serialize)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct Report {
    safety_notice: &'static str,
    scanned: usize,
    matched: usize,
    partial: bool,
    truncated: bool,
    paths: Vec<String>,
}

struct Plan<'a> {
    root: &'a Path,
    queries: Vec<Query<'a>>,
    limit: usize,
}

struct Query<'a> {
    phrase: &'a str,
    terms: Vec<&'a str>,
}

#[derive(Default)]
struct Scan {
    scanned: usize,
    partial: bool,
    results: Vec<Ranked>,
}

#[derive(Default)]
struct Ranked {
    matched: usize,
    best: BinaryHeap<Rank>,
}

fn displayable(s: &str) -> bool {
    if s.is_ascii() {
        return !s.bytes().any(|c| c.is_ascii_control());
    }
    !s.chars().any(|c| {
        c.is_control()
            || matches!(c,
        '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' |
        '\u{2060}'..='\u{206f}' | '\u{feff}')
    })
}

fn directory(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false; // Reparse point, including directory junctions.
        }
    }
    meta.is_dir()
}

fn fold(s: &str) -> String {
    // Use standard-library expanding mappings (ß, ligatures), preserving
    // dotless i. Per-character conversion avoids context-sensitive final sigma.
    let mut out = String::with_capacity(s.len());
    append_folded(&mut out, s);
    out
}

fn append_folded(out: &mut String, s: &str) {
    if s.is_ascii() {
        let start = out.len();
        out.push_str(s);
        out[start..].make_ascii_lowercase();
        return;
    }
    // Normalize only the comparison key. Paths in results are still the original bytes.
    for c in ComposingNormalizer::new_nfc().normalize(s).chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
            continue;
        }
        for lower in c.to_lowercase() {
            if lower == 'ı' {
                out.push(lower);
            } else {
                out.extend(lower.to_uppercase().flat_map(char::to_lowercase));
            }
        }
    }
}

// Reject network and device paths before attempting any file operation.
// Windows accepts both separators and mixtures of them in UNC paths.
#[cfg(windows)]
fn network_path(root: &Path) -> bool {
    matches!(
        root.as_os_str().as_encoded_bytes(),
        [b'/' | b'\\', b'/' | b'\\', ..]
    )
}

impl Ranked {
    fn consider(&mut self, q: &Query, limit: usize, path: &str, folded: &str, base: &str) {
        if !q.terms.iter().all(|s| folded.contains(s)) {
            return;
        }
        self.matched += 1;
        let tier = if base == q.phrase {
            0
        } else if base.starts_with(q.phrase) {
            1
        } else if q.terms.iter().all(|s| base.contains(s)) {
            2
        } else {
            3
        };
        if self.best.len() == limit {
            let (t, len, p) = self.best.peek().unwrap();
            if (tier, path.len(), path) >= (*t, *len, p.as_str()) {
                return;
            }
            self.best.pop();
        }
        self.best.push((tier, path.len(), path.into()));
    }
}

// Count directory reads on the calling thread in the serial traversal test.
#[cfg(test)]
thread_local! { static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

impl Scan {
    fn new(plan: &Plan) -> Self {
        Self {
            results: plan.queries.iter().map(|_| Ranked::default()).collect(),
            ..Self::default()
        }
    }

    fn checked_name<'a>(&mut self, raw: &'a OsStr) -> Option<&'a str> {
        let name = raw.to_str().filter(|s| displayable(s));
        if name.is_none() {
            self.partial = true;
        }
        name
    }

    fn visit(
        &mut self,
        plan: &Plan,
        rel: &mut PathBuf,
        depth: usize,
        send: Option<&mpsc::SyncSender<Job>>,
    ) {
        #[cfg(test)]
        READS.set(READS.get() + 1);
        let Ok(entries) = fs::read_dir(plan.root.join(&*rel)) else {
            self.partial = true;
            return;
        };
        // Fold the shared directory prefix once, even when it expands in UTF-8.
        let mut folded = fold(rel.to_str().unwrap());
        if !folded.is_empty() {
            folded.push(std::path::MAIN_SEPARATOR);
        }
        let start = folded.len();
        let mut first = true;
        for entry in entries {
            let Ok(entry) = entry else {
                self.partial = true;
                continue;
            };
            let name = entry.file_name();
            let Some(name) = self.checked_name(&name) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                self.partial = true;
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            rel.push(name);
            if kind.is_file() {
                self.scanned += 1;
                folded.truncate(start);
                append_folded(&mut folded, name);
                let path = rel.to_str().unwrap();
                for (query, result) in plan.queries.iter().zip(&mut self.results) {
                    result.consider(query, plan.limit, path, &folded, &folded[start..]);
                }
            } else if kind.is_dir() {
                #[cfg(windows)]
                match entry.metadata() {
                    Ok(m) if directory(&m) => (),
                    result => {
                        self.partial |= result.is_err();
                        rel.pop();
                        continue;
                    }
                }
                // Keep one branch here so a single wrapper directory still fans out.
                if depth >= MAX_DEPTH {
                    self.partial = true;
                } else if first
                    || !send.is_some_and(|tx| tx.try_send((rel.clone(), depth + 1)).is_ok())
                {
                    self.visit(plan, rel, depth + 1, send);
                }
                first = false;
            }
            rel.pop();
        }
    }
}

fn workers() -> usize {
    thread::available_parallelism()
        .map_or(1, usize::from)
        .min(12)
}

pub fn search(root: &Path, query: &str, limit: usize) -> Result<Report> {
    Ok(with_workers(root, &[query], limit, workers())?.remove(0))
}

pub fn batch(root: &Path, input: impl Read, limit: usize) -> Result<Vec<Report>> {
    const MAX_INPUT: usize = 32 * 1024;
    let invalid =
        || LssError::Config("expected a JSON array of 1..16 queries within 32 KiB".into());
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > MAX_INPUT {
        return Err(invalid());
    }
    let terms: Vec<String> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if !(1..=16).contains(&terms.len()) {
        return Err(invalid());
    }
    let queries: Vec<_> = terms.iter().map(String::as_str).collect();
    with_workers(root, &queries, limit, workers())
}

fn with_workers(
    root: &Path,
    queries: &[&str],
    limit: usize,
    workers: usize,
) -> Result<Vec<Report>> {
    #[cfg(windows)]
    if network_path(root) {
        return Err(LssError::Config("expected a local directory path".into()));
    }
    if !(1..=100).contains(&limit) || queries.iter().any(|q| q.len() > 256 || q.trim().is_empty()) {
        return Err(LssError::Config(
            "expected 1..256 query bytes and limit 1..100".into(),
        ));
    }
    // Strip a trailing slash or /. before checking the final component.
    let root: PathBuf = root.components().collect();
    if !root.symlink_metadata().is_ok_and(|m| directory(&m)) {
        return Err(LssError::Config(
            "expected a local directory, excluding links".into(),
        ));
    }
    let phrases: Vec<_> = queries.iter().map(|q| fold(q.trim())).collect();
    let plan = &Plan {
        root: &root,
        queries: phrases
            .iter()
            .map(|phrase| Query {
                phrase,
                terms: phrase.split_whitespace().collect(),
            })
            .collect(),
        limit,
    };
    let (tx, rx) = mpsc::sync_channel::<Job>(workers * 4);
    let rx = Mutex::new(rx);
    let mut total = Scan::new(plan);
    thread::scope(|scope| {
        let pool: Vec<_> = (1..workers)
            .map_while(|_| {
                thread::Builder::new()
                    .spawn_scoped(scope, || {
                        let mut scan = Scan::new(plan);
                        loop {
                            let job = rx.lock().unwrap().recv();
                            let Ok((mut path, depth)) = job else {
                                return scan;
                            };
                            scan.visit(plan, &mut path, depth, None);
                        }
                    })
                    .ok()
            })
            .collect();
        total.visit(
            plan,
            &mut PathBuf::new(),
            0,
            (!pool.is_empty()).then_some(&tx),
        );
        drop(tx);
        for handle in pool {
            let part = handle.join().unwrap();
            total.scanned += part.scanned;
            total.partial |= part.partial;
            for (out, mut local) in total.results.iter_mut().zip(part.results) {
                out.matched += local.matched;
                out.best.append(&mut local.best);
                while out.best.len() > limit {
                    out.best.pop();
                }
            }
        }
    });
    Ok(total
        .results
        .into_iter()
        .map(|r| Report {
            safety_notice: UNTRUSTED_DATA_NOTICE,
            scanned: total.scanned,
            matched: r.matched,
            partial: total.partial,
            truncated: r.matched > limit,
            paths: r.best.into_sorted_vec().into_iter().map(|r| r.2).collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(id: &str, check: impl FnOnce(&Path)) {
        let root = std::env::temp_dir().join(format!("lss-files-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Remove(root.clone());
        check(&root);
    }

    #[test]
    fn matching_uses_canonical_spelling_without_stripping_marks() {
        for (left, right) in [
            ("CAFÉ", "Cafe\u{301}"),
            ("ガラス", "カ\u{3099}ラス"),
            ("한글", "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af}"),
            ("ḍ\u{307}", "d\u{307}\u{323}"),
            ("Straße Å", "STRASSE A\u{30a}"),
        ] {
            assert_eq!(fold(left), fold(right));
        }
        assert!(!fold("cafe\u{301}").contains("cafe"));
        assert_ne!(fold("İ"), fold("I"));
        assert_ne!(fold("ı"), fold("I"));
    }

    #[test]
    fn equivalent_queries_rank_original_entries_in_one_walk() {
        fixture("unicode", |root| {
            for file in [
                "long-re\u{301}pertoire/cafe\u{301}.pdf",
                "b/Café.pdf",
                "Café.pdf.bak",
                "cafe.pdf",
            ] {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "").unwrap();
            }
            let queries = ["CAFÉ.pdf", "cafe\u{301}.pdf", "répertoire café", "cafe.pdf"];
            READS.set(0);
            let serial = with_workers(root, &queries, 2, 1).unwrap();
            assert_eq!(READS.get(), 3);
            assert_eq!(serial, with_workers(root, &queries, 2, 4).unwrap());
            let input = serde_json::to_vec(&queries).unwrap();
            assert_eq!(serial, batch(root, input.as_slice(), 2).unwrap());
            assert_eq!(serial[0], serial[1]);
            assert_eq!(serial[0], search(root, queries[0], 2).unwrap());
            assert_eq!((serial[0].scanned, serial[0].matched), (4, 3));
            assert!(serial[0].truncated);
            assert!(!serial[0].partial);
            assert_eq!(serial[3].paths, ["cafe.pdf"]);
            // Compare with the names the filesystem actually returned.
            let mut exact = Vec::new();
            for entry in fs::read_dir(root).unwrap() {
                let dir = entry.unwrap().path();
                if dir.is_dir() {
                    let path = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
                    exact.push(
                        path.strip_prefix(root)
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_owned(),
                    );
                }
            }
            exact.sort_by_key(String::len);
            assert_eq!(serial[0].paths, exact);
            assert_eq!(serial[2].paths, exact[1..]);
        });
    }

    #[test]
    fn batch_shares_one_walk_and_keeps_independent_rankings() {
        fixture("many", |root| {
            for file in [
                "Straße/ﬁle.txt",
                "Straße/deep/file.txt",
                "Straße/file.txt.bak",
                "b/file.txt",
                "c/file.txt",
                "file.txt",
                "d/ς",
                ".skip/file.txt",
            ] {
                let path = root.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "miss").unwrap();
            }
            let segment = format!("strasse{}file", std::path::MAIN_SEPARATOR);
            let queries = ["file.txt", &segment, "Σ", "miss", "deep FILE", "file.txt"];
            READS.set(0);
            let serial = with_workers(root, &queries, 2, 1).unwrap();
            assert_eq!(READS.get(), 6);
            assert_eq!(serial[0].matched, 6);
            assert_eq!(serial[0].paths[0], "file.txt");
            assert!(serial[0].truncated);
            assert_eq!(serial[1].matched, 2);
            assert_eq!(serial[2].matched, 1);
            assert_eq!(serial[3].matched, 0);
            assert_eq!(serial[4].matched, 1);
            assert_eq!(serial[5], serial[0]);
            assert_eq!(serial, with_workers(root, &queries, 2, 4).unwrap());
            let input = serde_json::to_vec(&queries).unwrap();
            assert_eq!(serial, batch(root, &input[..], 2).unwrap());
            for (q, report) in queries.iter().zip(serial) {
                assert_eq!(report, search(root, q, 2).unwrap());
            }
        });
    }

    #[test]
    fn batch_bounds_input_before_walking_without_echoing_it() {
        fixture("bounds", |root| {
            let mut full = serde_json::to_vec(&["sentinel"; 16]).unwrap();
            full.resize(32768, b' ');
            READS.set(0);
            assert_eq!(batch(root, &full[..], 100).unwrap().len(), 16);
            assert_eq!(READS.get(), 1);
            full.extend_from_slice(&[b' '; 100]);
            let mut remaining = &full[..];
            assert!(batch(root, &mut remaining, 1).is_err());
            assert_eq!(remaining.len(), 99);
            for bytes in [
                b"[]".to_vec(),
                b"[1]".to_vec(),
                b"[\xFF]".to_vec(),
                br#"["sentinel", "  "]"#.to_vec(),
                br#"["sentinel"] []"#.to_vec(),
                serde_json::to_vec(&["sentinel"; 17]).unwrap(),
                serde_json::to_vec(&["sentinel", &"é".repeat(129)]).unwrap(),
            ] {
                let err = batch(root, &bytes[..], 10).unwrap_err();
                assert!(!err.to_string().contains("sentinel"));
            }
            assert!(batch(root, &full[..32768], 0).is_err());
            assert_eq!(READS.get(), 1);
        });
    }

    #[test]
    fn ranks_live_relative_paths_and_limits_across_directories() {
        fixture("rank", |root| {
            for file in [
                "old/Blue Moon",
                "a/Blue Moon.txt",
                "b/Moon Blue",
                "Blue/Moon",
                ".secret/Blue Moon",
                "a/.Blue Moon",
                "b/Ångström東京",
                "c/Blue Moon.txt",
            ] {
                let p = root.join(file);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, "never search contents").unwrap();
            }
            let r = search(root, "blue moon", 3).unwrap();
            assert_eq!(
                (r.scanned, r.matched, r.truncated, r.partial),
                (6, 5, true, false)
            );
            assert_eq!(
                r.paths,
                ["old/Blue Moon", "a/Blue Moon.txt", "c/Blue Moon.txt"]
                    .map(|p| p.replace('/', std::path::MAIN_SEPARATOR_STR))
            );
            assert_eq!(search(root, "ÅNGSTRÖM東京", 1).unwrap().matched, 1);
            assert_eq!(search(root, "contents", 1).unwrap().matched, 0);
            fs::rename(root.join("old/Blue Moon"), root.join("revised")).unwrap();
            let r = search(root, "blue moon", 10).unwrap();
            assert_eq!((r.matched, r.truncated, r.partial), (4, false, false));
            assert!(r.paths[2].ends_with("Moon Blue"));
            assert_eq!(search(root, "revised", 1).unwrap().matched, 1);
            for (q, n) in [(" ", 1), ("x", 0), ("x", 101), (&"a".repeat(257), 1)] {
                assert!(search(root, q, n).is_err());
            }
            assert!(search(&root.join("revised"), "x", 1).is_err());
        });
    }

    #[test]
    #[cfg(windows)]
    fn reject_unc_before_filesystem_access() {
        for path in [
            r"\\server\share",
            r"\\?\UNC\server\share",
            r"//server/share",
            r"/\server\share",
        ] {
            assert!(network_path(Path::new(path)));
            assert!(search(Path::new(path), "file", 1).is_err());
        }
        assert!(!network_path(Path::new(r"C:\records")));
    }

    #[test]
    fn expansion_matches_in_both_directions_and_preserves_exact_rank() {
        fixture("fold", |root| {
            for file in ["Straße.txt", "STRASSE.txt.bak", "ﬁle.txt"] {
                fs::write(root.join(file), "").unwrap();
            }
            for q in ["STRASSE.txt", "Straße.txt", "STRAẞE.TXT"] {
                assert_eq!(
                    search(root, q, 3).unwrap().paths,
                    ["Straße.txt", "STRASSE.txt.bak"]
                );
            }
            assert_eq!(search(root, "file", 1).unwrap().paths, ["ﬁle.txt"]);
            #[cfg(unix)]
            assert_eq!(
                search(Path::new(&format!("/{}", root.display())), "STRASSE", 1)
                    .unwrap()
                    .paths,
                ["Straße.txt"]
            );
        });
    }

    #[test]
    fn sigma_variants_rank_equally_with_or_without_workers() {
        fixture("greek", |root| {
            for file in ["a/ΟΣ", "b/οσ.pdf", "c/ος.pdf"] {
                let p = root.join(file);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, "").unwrap();
            }
            for q in ["ΟΣ", "οσ", "ος"] {
                let r = with_workers(root, &[q], 3, 1).unwrap().remove(0);
                assert_eq!(r.matched, 3);
                assert!(r.paths[0].ends_with("ΟΣ"));
                assert_eq!(r.paths, with_workers(root, &[q], 3, 4).unwrap()[0].paths);
            }
        });
    }

    #[test]
    fn depth_is_reported_separately_from_truncation() {
        fixture("depth", |root| {
            fs::create_dir_all(root.join("a/".repeat(MAX_DEPTH + 1))).unwrap();
            for name in ["file1", "file2"] {
                fs::write(root.join(name), "").unwrap();
            }
            for n in [1, 2] {
                let r = search(root, "file", n).unwrap();
                assert!(r.partial);
                assert_eq!(r.truncated, n == 1);
                let reports = batch(root, &br#"["file","missing"]"#[..], n).unwrap();
                assert_eq!(reports[0], r);
                assert!(reports[1].partial);
                assert!(!reports[1].truncated);
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn invalid_utf8_marks_the_scan_partial_without_lossy_conversion() {
        use std::os::unix::ffi::OsStrExt;
        // Some filesystems reject the byte sequence before read_dir can see it.
        let mut scan = Scan::default();
        let raw = OsStr::from_bytes(b"file\xff");
        assert_eq!(scan.checked_name(raw), None);
        assert_eq!(scan.checked_name(OsStr::new("file")), Some("file"));
        assert!(scan.partial);
        #[cfg(target_os = "linux")]
        fixture("raw", |root| {
            fs::write(root.join(raw), "").unwrap();
            let r = search(root, "file", 1).unwrap();
            assert!(r.partial);
            assert_eq!((r.scanned, r.matched), (0, 0));
        });
    }

    #[cfg(unix)]
    #[test]
    fn refuses_root_links_skips_inner_links_and_reports_unsafe_names() {
        use std::os::unix::fs::symlink;
        fixture("links", |root| {
            let link = root.join("link");
            symlink(root, &link).unwrap();
            assert!(search(&link.join(""), "file", 1).is_err());
            fs::write(root.join("file"), "").unwrap();
            symlink(root.join("file"), root.join("file-link")).unwrap();
            assert_eq!(search(root, "file", 10).unwrap().paths, ["file"]);
            for name in ["file\n", "file\u{202e}"] {
                fs::write(root.join(name), "").unwrap();
            }
            let r = search(root, "file", 10).unwrap();
            assert!(r.partial);
            assert_eq!((r.scanned, r.matched), (1, 1));
            assert_eq!(r.paths, ["file"]);
        });
    }
}

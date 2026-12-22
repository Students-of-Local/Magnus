//! Live name search. Only the caller's trusted local tree may be searched.
use crate::{LssError, Result, UNTRUSTED_DATA_NOTICE};
use serde::Serialize;
use std::collections::BinaryHeap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};
use std::thread;

const MAX_DEPTH: usize = 64;
type Job = (PathBuf, usize);
type Rank = (u8, usize, String);

#[derive(Serialize)]
pub struct Report {
    safety_notice: &'static str,
    scanned: usize,
    matched: usize,
    partial: bool,
    truncated: bool,
    paths: Vec<String>,
}

struct Query<'a> {
    root: &'a Path,
    phrase: &'a str,
    terms: Vec<&'a str>,
    limit: usize,
}

#[derive(Default)]
struct Scan {
    scanned: usize,
    matched: usize,
    partial: bool,
    best: BinaryHeap<Rank>,
    folded: String,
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
    for c in s.chars().flat_map(char::to_lowercase) {
        if c == 'ı' {
            out.push(c);
        } else {
            out.extend(c.to_uppercase().flat_map(char::to_lowercase));
        }
    }
    out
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

impl Scan {
    fn checked_name<'a>(&mut self, raw: &'a OsStr) -> Option<&'a str> {
        let name = raw.to_str().filter(|s| displayable(s));
        if name.is_none() {
            self.partial = true;
        }
        name
    }

    fn consider(&mut self, q: &Query, path: &str, name: &str) {
        self.scanned += 1;
        self.folded.clear();
        if path.is_ascii() {
            self.folded.push_str(path);
            self.folded.make_ascii_lowercase();
        } else {
            self.folded = fold(path);
        }
        let folded = self.folded.as_str();
        if !q.terms.iter().all(|s| folded.contains(s)) {
            return;
        }
        self.matched += 1;
        let base = if folded.is_ascii() && path.is_ascii() {
            &folded[path.len() - name.len()..]
        } else {
            folded.rsplit(std::path::MAIN_SEPARATOR).next().unwrap()
        };
        let tier = if base == q.phrase {
            0
        } else if base.starts_with(q.phrase) {
            1
        } else if q.terms.iter().all(|s| base.contains(s)) {
            2
        } else {
            3
        };
        if self.best.len() == q.limit {
            let (t, len, p) = self.best.peek().unwrap();
            if (tier, path.len(), path) >= (*t, *len, p.as_str()) {
                return;
            }
            self.best.pop();
        }
        self.best.push((tier, path.len(), path.into()));
    }

    fn visit(
        &mut self,
        q: &Query,
        rel: &mut PathBuf,
        depth: usize,
        send: Option<&mpsc::SyncSender<Job>>,
    ) {
        let Ok(entries) = fs::read_dir(q.root.join(&*rel)) else {
            self.partial = true;
            return;
        };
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
                self.consider(q, rel.to_str().unwrap(), name);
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
                    self.visit(q, rel, depth + 1, send);
                }
                first = false;
            }
            rel.pop();
        }
    }
}

pub fn search(root: &Path, query: &str, limit: usize) -> Result<Report> {
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(12);
    with_workers(root, query, limit, workers)
}

fn with_workers(root: &Path, query: &str, limit: usize, workers: usize) -> Result<Report> {
    #[cfg(windows)]
    if network_path(root) {
        return Err(LssError::Config("expected a local directory path".into()));
    }
    if !(1..=100).contains(&limit) || query.len() > 256 || query.trim().is_empty() {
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
    let phrase = fold(query.trim());
    let q = &Query {
        root: &root,
        phrase: &phrase,
        terms: phrase.split_whitespace().collect(),
        limit,
    };
    let (tx, rx) = mpsc::sync_channel::<Job>(workers * 4);
    let rx = Mutex::new(rx);
    let mut total = Scan::default();
    thread::scope(|scope| {
        let pool: Vec<_> = (1..workers)
            .map_while(|_| {
                thread::Builder::new()
                    .spawn_scoped(scope, || {
                        let mut scan = Scan::default();
                        loop {
                            let job = rx.lock().unwrap().recv();
                            let Ok((mut path, depth)) = job else {
                                return scan;
                            };
                            scan.visit(q, &mut path, depth, None);
                        }
                    })
                    .ok()
            })
            .collect();
        total.visit(q, &mut PathBuf::new(), 0, (!pool.is_empty()).then_some(&tx));
        drop(tx);
        for handle in pool {
            let mut part = handle.join().unwrap();
            total.scanned += part.scanned;
            total.matched += part.matched;
            total.partial |= part.partial;
            total.best.append(&mut part.best);
        }
    });
    Ok(Report {
        safety_notice: UNTRUSTED_DATA_NOTICE,
        scanned: total.scanned,
        matched: total.matched,
        partial: total.partial,
        truncated: total.matched > limit,
        paths: total
            .best
            .into_sorted_vec()
            .into_iter()
            .take(limit)
            .map(|r| r.2)
            .collect(),
    })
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
                let r = with_workers(root, q, 3, 1).unwrap();
                assert_eq!(r.matched, 3);
                assert!(r.paths[0].ends_with("ΟΣ"));
                assert_eq!(r.paths, with_workers(root, q, 3, 4).unwrap().paths);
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

use crate::error::{LssError, Result};
use crate::search::web::strip_simple_html_tags;
use crate::security::sanitize_external_text;
use serde::Serialize;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct Hit {
    pub path: PathBuf,
    pub kind: &'static str,
    pub source: PathBuf,
    pub evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

fn kind(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "heic" | "avif" => Some("image"),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" => Some("video"),
        "wav" | "mp3" | "m4a" | "aac" | "ogg" | "flac" | "opus" => Some("audio"),
        _ => None,
    }
}

fn timestamp(input: &str) -> Option<u64> {
    let (clock, millis) = input.split_once(['.', ','])?;
    let parts: Vec<_> = clock.split(':').collect();
    let number = |s: &str, width| {
        (s.len() == width && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let (h, m, s) = match parts.as_slice() {
        [h, m, s] if (2..=6).contains(&h.len()) => (number(h, h.len())?, m, s),
        [m, s] => (0, m, s),
        _ => return None,
    };
    let (m, s) = (number(m, 2)?, number(s, 2)?);
    let ms = number(millis, 3)?;
    (m < 60 && s < 60).then_some(((h * 60 + m) * 60 + s) * 1000 + ms)
}

fn cue(block: &str) -> Option<(u64, u64, String)> {
    let mut lines = block.trim().lines();
    let first = lines.next()?;
    if matches!(
        first.split_whitespace().next()?,
        "NOTE" | "STYLE" | "REGION" | "WEBVTT"
    ) {
        return None;
    }
    let timing = if first.contains("-->") {
        first
    } else {
        lines.next()?
    };
    let (a, b) = timing.split_once("-->")?;
    let start = timestamp(a.trim())?;
    let mut fields = b.split_whitespace();
    let end = timestamp(fields.next()?)?;
    if b.contains("-->") || !fields.all(|f| matches!(f.split_once(':'),Some(("align"|"line"|"position"|"size"|"vertical"|"region", v)) if !v.is_empty())) {
        return None;
    }
    let text = lines.collect::<Vec<_>>().join("\n");
    if start >= end || text.contains("-->") {
        return None;
    }
    Some((start, end, strip_simple_html_tags(&text)))
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

fn sidecar(path: &Path, image: bool, unique: bool) -> Option<(PathBuf, String)> {
    let mut candidates = if image {
        vec![path.with_added_extension("txt")]
    } else {
        vec![
            path.with_added_extension("vtt"),
            path.with_added_extension("srt"),
        ]
    };
    if !image && unique {
        candidates.extend([path.with_extension("vtt"), path.with_extension("srt")]);
    }
    let source = candidates.into_iter().find(|p| regular(p))?;
    let mut raw = String::new();
    const MAX: u64 = 512 * 1024;
    let n = File::open(&source)
        .ok()?
        .take(MAX + 1)
        .read_to_string(&mut raw)
        .ok()?;
    (n <= MAX as usize).then_some((source, raw))
}

pub fn find(query: &str, paths: &[PathBuf], limit: usize) -> Result<Vec<Hit>> {
    let invalid = |message: &str| LssError::InvalidArgument {
        field: "media find".into(),
        message: message.into(),
    };
    if !(1..=64).contains(&paths.len())
        || !(1..=25).contains(&limit)
        || query.len() > 512
        || words(query).next().is_none()
    {
        return Err(invalid(
            "expected search terms (up to 512 bytes), 1 to 64 paths and limit 1 to 25",
        ));
    }
    let mut files = vec![];
    for path in paths {
        let safe = path
            .to_str()
            .is_some_and(|s| sanitize_external_text(s, 4096) == s);
        let Some(kind) = kind(path).filter(|_| safe && regular(path)) else {
            return Err(invalid(
                "expected regular local image, video or audio files",
            ));
        };
        let id = path
            .canonicalize()
            .map_err(|_| invalid("cannot resolve local file"))?;
        if !files.iter().any(|(_, _, p)| p == &id) {
            files.push((path, kind, id));
        }
    }
    let lower = query.to_lowercase();
    let terms: Vec<_> = words(&lower).collect();
    let mut timed = vec![];
    let mut assets = vec![];
    for &(path, kind, ref id) in &files {
        let hit = |source: &Path, text: &str, start_ms, end_ms| {
            let evidence = sanitize_external_text(text, 1024).trim().to_owned();
            let folded = evidence.to_lowercase();
            let tokens: std::collections::HashSet<_> = words(&folded).collect();
            terms.iter().all(|t| tokens.contains(t)).then(|| Hit {
                path: path.clone(),
                kind,
                source: source.to_owned(),
                evidence,
                start_ms,
                end_ms,
            })
        };
        let stem = id.with_extension("");
        let unique = !files
            .iter()
            .any(|(_, _, p)| p != id && (p == &stem || p.with_extension("") == stem));
        let mut found = false;
        if let Some((source, raw)) = sidecar(path, kind == "image", unique) {
            if kind == "image" {
                if let Some(item) = hit(&source, &raw, None, None) {
                    assets.push(item);
                    found = true;
                }
            } else {
                for (a, b, text) in raw.replace("\r\n", "\n").split("\n\n").filter_map(cue) {
                    if let Some(item) = hit(&source, &text, Some(a), Some(b))
                        && !timed.iter().any(|h: &Hit| {
                            h.path == *path && h.start_ms == Some(a) && h.end_ms == Some(b)
                        })
                    {
                        timed.push(item);
                        found = true;
                        if timed.len() == limit {
                            break;
                        }
                    }
                }
            }
        }
        if !found
            && let Some(name) = path.file_stem().and_then(|s| s.to_str())
            && let Some(item) = hit(path, name, None, None)
        {
            assets.push(item);
        }
        if timed.len() == limit {
            break;
        }
    }
    timed.extend(assets);
    timed.truncate(limit);
    Ok(timed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_times_and_ambiguous_or_oversized_sidecars() {
        for bad in [
            "00:01.0",
            "00:60.001",
            "01:02:03.1999",
            "999999999999999999:00:01.010",
        ] {
            assert_eq!(timestamp(bad), None);
        }
        let dir = tempfile::tempdir().unwrap();
        let paths = ["a.mp4", "a.wav"].map(|s| dir.path().join(s));
        for p in &paths {
            fs::write(p, b"").unwrap();
        }
        let sub = dir.path().join("a.vtt");
        let cue = "01:02:03.111 --> 01:02:04.001\nchoir";
        fs::write(&sub, cue).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sub, paths[0].with_added_extension("vtt")).unwrap();
        fs::write(
            paths[1].with_added_extension("srt"),
            format!("{cue}{}", " ".repeat(524288)),
        )
        .unwrap();
        assert!(find("choir", &paths, 8).unwrap().is_empty());
        assert_eq!(
            find("choir", &paths[..1], 8).unwrap()[0].start_ms,
            Some(3723111)
        );
    }
}

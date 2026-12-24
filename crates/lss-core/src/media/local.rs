mod omni;
mod podcast;
pub use omni::{VideoWindow, rank, video_window};
mod sound;
mod visual;
pub use visual::{Start, similar, similar_from};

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub d1_probability: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pts_us: Option<i64>,
}

impl Hit {
    fn measured(path: &Path, kind: &'static str, evidence: &str) -> Self {
        Self {
            path: path.to_owned(),
            kind,
            source: path.to_owned(),
            evidence: evidence.into(),
            start_ms: None,
            end_ms: None,
            similarity: None,
            d1_probability: None,
            frame: None,
            pts_us: None,
        }
    }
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
        if s.len() != width || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<u64>().ok()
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

pub(crate) fn cue(block: &str) -> Option<(u64, u64, String)> {
    let mut lines = block.trim().lines();
    let first = lines.next()?;
    if matches!(
        first.split_whitespace().next()?,
        "NOTE" | "STYLE" | "REGION" | "WEBVTT"
    ) {
        return None;
    }
    let timing = match first.contains("-->") {
        true => first,
        false => lines.next()?,
    };
    let (a, b) = timing.split_once("-->")?;
    let start = timestamp(a.trim())?;
    let mut fields = b.split_whitespace();
    let end = timestamp(fields.next()?)?;
    let setting = |field: &str| {
        matches!(
            field.split_once(':'),
            Some(("align" | "line" | "position" | "size" | "vertical" | "region", value)) if !value.is_empty()
        )
    };
    if b.contains("-->") || !fields.all(setting) {
        return None;
    }
    let text = lines.collect::<Vec<_>>().join("\n");
    if start >= end || text.contains("-->") {
        return None;
    }
    Some((start, end, strip_simple_html_tags(&text)))
}

pub(crate) fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

fn identity(path: &Path) -> Option<impl Eq + std::hash::Hash + use<>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = path.symlink_metadata().ok()?;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle, RawHandle};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandleEx(
                h: RawHandle,
                class: i32,
                buf: *mut u64,
                len: u32,
            ) -> i32;
        }
        const FILE_ID_INFO: i32 = 18;
        let file = File::open(path).ok()?;
        let mut id = [0u64; 3];
        // SAFETY: the live handle and aligned buffer cover the volume serial and 128-bit file ID.
        let ok = unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), FILE_ID_INFO, id.as_mut_ptr(), 24)
        };
        (ok != 0).then_some(id)
    }
    #[cfg(not(any(unix, windows)))]
    path.canonicalize().ok()
}

fn sidecar(path: &Path, image: bool, unique: impl Fn(&Path) -> bool) -> Option<(PathBuf, String)> {
    let mut candidates = vec![];
    if image {
        candidates.push(path.with_added_extension("txt"));
    } else {
        for ext in ["vtt", "srt"] {
            candidates.push(path.with_added_extension(ext));
            let fallback = path.with_extension(ext);
            if unique(&fallback) {
                candidates.push(fallback);
            }
        }
    }
    let read = |source: PathBuf| {
        const MAX: u64 = 512 * 1024;
        let mut raw = String::new();
        let mut file = File::open(&source).ok()?.take(MAX + 1);
        let n = file.read_to_string(&mut raw).ok()?;
        (n <= MAX as usize).then_some((source, raw))
    };
    candidates.into_iter().filter(|p| regular(p)).find_map(read)
}

fn invalid(message: &str) -> LssError {
    LssError::InvalidArgument {
        field: "media find".into(),
        message: message.into(),
    }
}

fn checked_kind(path: &Path) -> Result<&'static str> {
    let safe = path
        .to_str()
        .is_some_and(|s| sanitize_external_text(s, 4096) == s);
    kind(path)
        .filter(|_| safe && regular(path))
        .ok_or_else(|| invalid("expected regular local image, video or audio files"))
}

pub fn find(query: &str, paths: &[PathBuf], limit: usize) -> Result<Vec<Hit>> {
    text_matches(query, paths, limit).map(|(hits, _)| hits)
}

fn text_matches(query: &str, paths: &[PathBuf], limit: usize) -> Result<(Vec<Hit>, usize)> {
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
    let mut seen = std::collections::HashSet::new();
    let mut owners = std::collections::HashMap::new();
    for path in paths {
        let kind = checked_kind(path)?;
        let id = identity(path).ok_or_else(|| invalid("cannot resolve local file"))?;
        if !seen.insert(id) {
            continue;
        }
        files.push((path, kind));
        for ext in ["vtt", "srt"] {
            for p in [path.with_extension(ext), path.with_added_extension(ext)] {
                if let Some(id) = identity(&p) {
                    *owners.entry(id).or_insert(0) += 1;
                }
            }
        }
    }
    let podcast_query: Vec<_> = words(query).map(str::to_lowercase).collect();
    let podcast_terms: Vec<_> = podcast_query.iter().map(String::as_str).collect();
    let lower = query.to_lowercase();
    let terms: Vec<_> = words(&lower).collect();
    let mut timed = vec![];
    let mut assets = vec![];
    for (path, kind) in files {
        let transcript = path.with_added_extension("transcript.json");
        let hit = |source: &Path, text: &str, start_ms, end_ms| {
            let evidence = sanitize_external_text(text, 1024).trim().to_owned();
            let valid = if source == transcript {
                let tokens: std::collections::HashSet<_> =
                    words(&evidence).map(str::to_lowercase).collect();
                podcast_query.iter().all(|t| tokens.contains(t))
            } else {
                let folded = evidence.to_lowercase();
                let tokens: std::collections::HashSet<_> = words(&folded).collect();
                terms.iter().all(|t| tokens.contains(t))
            };
            valid.then(|| Hit {
                path: path.clone(),
                kind,
                source: source.to_owned(),
                evidence,
                start_ms,
                end_ms,
                similarity: None,
                d1_probability: None,
                frame: None,
                pts_us: None,
            })
        };
        let unique = |p: &Path| identity(p).is_some_and(|id| owners.get(&id) == Some(&1));
        let mut found = false;
        if kind != "image"
            && let Some(matches) = podcast::search(&transcript, &podcast_terms, limit - timed.len())
        {
            for (a, b, text) in matches {
                if let Some(mut item) = hit(&transcript, &text, Some(a), Some(b)) {
                    item.evidence = format!("Supplied segment times (ms) | {}", item.evidence);
                    timed.push(item);
                    found = true;
                }
            }
        } else if let Some((source, raw)) = sidecar(path, kind == "image", unique) {
            if kind == "image" {
                if let Some(item) = hit(&source, &raw, None, None) {
                    assets.push(item);
                    found = true;
                }
            } else {
                for matched in super::matching_captions(&raw, query, 1024, false, usize::MAX) {
                    let (a, b, text) = (matched.start_ms, matched.end_ms, matched.text);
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
    Ok((timed, seen.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_spoken_audio_across_srt_cues() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("take.wav");
        fs::write(&track, b"").unwrap();
        fs::write(
            track.with_extension("srt"),
            "1\n00:00:01,120 --> 00:00:02,300\nocean\n\n2\n00:00:02,340 --> 00:00:03,700\nspray",
        )
        .unwrap();
        let hits = find("ocean spray", &[track], 1).unwrap();
        assert_eq!((hits[0].start_ms, hits[0].end_ms), (Some(1120), Some(3700)));
        assert_eq!(hits[0].evidence, "ocean spray");
        let path = dir.path().join("take.wav");
        fs::write(
            path.with_extension("srt"),
            "00:00.000 --> 00:01.000\nspray ocean\n\n00:01.000 --> 00:02.000\nspray",
        )
        .unwrap();
        let hits = find("ocean spray", &[path], 1).unwrap();
        assert_eq!((hits[0].start_ms, hits[0].end_ms), (Some(0), Some(2000)));
    }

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
        let large = format!("{cue}{}", " ".repeat(524288));
        fs::write(paths[1].with_added_extension("srt"), large).unwrap();
        assert!(find("choir", &paths, 8).unwrap().is_empty());
        assert_eq!(
            find("choir", &paths[..1], 8).unwrap()[0].start_ms,
            Some(3723111)
        );
    }
}

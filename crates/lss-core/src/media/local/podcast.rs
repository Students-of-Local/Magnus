//! Podcasting 2.0 JSON. Report only timings supplied by the transcript.
use super::{File, Path, Read, regular, sanitize_external_text, words};
use serde::Deserialize;
use std::collections::VecDeque;

#[derive(Deserialize)]
struct Transcript {
    version: String,
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Segment {
    start_time: Option<f64>,
    end_time: Option<f64>,
    speaker: Option<String>,
    body: Option<String>,
}

fn stamp(seconds: f64) -> Option<u64> {
    (0.0..=3_600_000.0)
        .contains(&seconds)
        .then(|| (seconds * 1000.).round() as u64)
}

impl Segment {
    fn timed(&self) -> Option<(&str, f64, f64)> {
        let (a, b, text) = (
            self.start_time?,
            self.end_time?,
            self.body.as_deref()?.trim(),
        );
        (stamp(a)? < stamp(b)?
            && b - a <= 30.0
            && text.len() <= 4096
            && words(text).next().is_some()
            && sanitize_external_text(text, 1024) == text)
            .then_some((text, a, b))
    }
}

fn matches(rows: &[Segment], terms: &[&str], limit: usize) -> Vec<(u64, u64, String)> {
    // Prefix lengths let a partial phrase fall back without rescanning words.
    let mut prefix = vec![0; terms.len()];
    for i in 1..terms.len() {
        let mut j = prefix[i - 1];
        while j != 0 && terms[i] != terms[j] {
            j = prefix[j - 1];
        }
        prefix[i] = j + usize::from(terms[i] == terms[j]);
    }
    let mut matched = 0;
    let mut recent = VecDeque::with_capacity(terms.len());
    let mut found = Vec::new();
    let mut previous = None;
    for (i, row) in rows.iter().enumerate() {
        let Some((body, start, end)) = row.timed() else {
            matched = 0;
            continue;
        };
        if previous.is_some_and(|prev| start < prev || start > prev + 1.0) {
            matched = 0;
        }
        previous = Some(end);
        for word in words(&body.to_lowercase()) {
            if recent.len() == terms.len() {
                recent.pop_front();
            }
            recent.push_back(i);
            while matched != 0 && word != terms[matched] {
                matched = prefix[matched - 1];
            }
            matched += usize::from(word == terms[matched]);
            if matched < terms.len() {
                continue;
            }
            matched = prefix[matched - 1];
            let first = recent[0];
            if i - first >= 64 {
                continue;
            }
            let span = &rows[first..=i];
            let from = span[0].start_time.unwrap();
            let mut speakers = span
                .iter()
                .filter_map(|r| r.speaker.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if end > from + 30. || speakers.next().is_some_and(|s| speakers.any(|t| t != s)) {
                continue;
            }
            let text = span
                .iter()
                .map(|r| r.body.as_deref().unwrap().trim())
                .collect::<Vec<_>>()
                .join(" ");
            let a = stamp(from).unwrap();
            let b = stamp(end).unwrap();
            if text.chars().count() <= 1024
                && found.last().is_none_or(|(x, y, _)| (*x, *y) != (a, b))
            {
                found.push((a, b, text));
                if found.len() == limit {
                    return found;
                }
            }
        }
    }
    found
}

pub(super) fn search(path: &Path, terms: &[&str], limit: usize) -> Option<Vec<(u64, u64, String)>> {
    const MAX: u64 = 8 * 1024 * 1024;
    if !regular(path) || terms.is_empty() {
        return None;
    }
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX {
        return None;
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
        return None;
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
        let mut info = [0u64; 3];
        // SAFETY: FileStandardInfo is a 24-byte aligned structure. NumberOfLinks starts at offset 16.
        let ok =
            unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), 1, info.as_mut_ptr(), 24) };
        if ok == 0 || info[2] as u32 != 1 {
            return None;
        }
    }
    let mut raw = Vec::new();
    file.take(MAX + 1).read_to_end(&mut raw).ok()?;
    if raw.len() > MAX as usize {
        return None;
    }
    let transcript: Transcript = serde_json::from_slice(&raw).ok()?;
    if transcript.version != "1.0.0" || !transcript.segments.iter().any(|s| s.timed().is_some()) {
        return None;
    }
    Some(matches(&transcript.segments, terms, limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplied_boundaries_and_breaks() {
        let seg = |start, end, text: &str, who: Option<&str>| Segment {
            start_time: Some(start),
            end_time: end,
            speaker: who.map(str::to_owned),
            body: Some(text.into()),
        };
        let repeat = seg(0., Some(1.), "go go go now", None);
        assert_eq!(matches(&[repeat], &["go", "go", "now"], 1).len(), 1);
        let a = || seg(1.1126, Some(2.), "The blue", Some("Ann"));
        let b = || seg(2., Some(2.5), "moon", None);
        let c = |start, who| seg(start, Some(4.001), "rises now", who);
        let query = |s: &[Segment]| matches(s, &["blue", "moon", "rises"], 2);
        assert_eq!(
            query(&[a(), b(), c(3.5, None)])[0],
            (1113, 4001, "The blue moon rises now".into())
        );
        assert_eq!(
            query(&[seg(1., Some(8.), "The blue moon rises now", None)])[0].1,
            8000
        );
        for end in [
            c(2.4999, None),
            c(3.5001, None),
            c(2.5, Some("Bob")),
            seg(2.5, None, "rises", None),
            seg(2.5, Some(2.5001), "rises", None),
            seg(2.5, Some(3.), "risesx", None),
        ] {
            assert!(query(&[a(), b(), end]).is_empty());
        }
        assert!(query(&[a(), seg(2., None, "missing", None), b(), c(3., None)]).is_empty());
    }

    #[test]
    fn explicit_pairing_and_subtitle_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("sample.wav");
        let sub = track.with_added_extension("transcript.json");
        let side = track.with_added_extension("vtt");
        let seek = |q| super::super::find(q, std::slice::from_ref(&track), 1).unwrap();
        std::fs::write(&track, b"").unwrap();
        std::fs::write(side, "00:01.000 --> 00:02.000\nother").unwrap();
        std::fs::write(
            &sub,
            r#"{"version":"1.0.0","segments":[{"startTime":0.101,"endTime":0.4,"body":"topic"}]}"#,
        )
        .unwrap();
        assert_eq!(seek("topic")[0].start_ms, Some(101));
        assert!(seek("other").is_empty());
        let extra = dir.path().join("alias");
        std::fs::hard_link(&sub, &extra).unwrap();
        assert!(seek("topic").is_empty());
        std::fs::remove_file(&extra).unwrap();
        std::fs::write(&sub, "{").unwrap();
        assert_eq!(seek("other").len(), 1);
    }
}

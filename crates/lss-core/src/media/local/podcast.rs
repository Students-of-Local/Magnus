//! Podcasting 2.0 JSON. Report only timings supplied by the transcript.
use super::{File, Path, Read, regular, sanitize_external_text, words};
use serde::Deserialize;
use std::collections::VecDeque;

#[derive(Deserialize)]
struct Transcript<'a> {
    version: String,
    #[serde(borrow)]
    segments: Vec<&'a serde_json::value::RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Segment {
    #[serde(default, deserialize_with = "seconds")]
    start_time: Option<u128>,
    #[serde(default, deserialize_with = "seconds")]
    end_time: Option<u128>,
    speaker: Option<String>,
    body: Option<String>,
}

// Parse decimal seconds before any binary floating-point conversion.
const SECOND: u128 = 1_000_000_000_000_000_000;
fn seconds<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u128>, D::Error> {
    let raw = <&serde_json::value::RawValue>::deserialize(d)?;
    Ok(decimal(raw.get()))
}

fn decimal(raw: &str) -> Option<u128> {
    let (s, exp) = raw.split_once(['e', 'E']).unwrap_or((raw, "0"));
    let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
    let fraction = fraction.trim_end_matches('0');
    let power = 18i32
        .checked_add(exp.parse().ok()?)?
        .checked_sub(fraction.len() as i32)?;
    let value = format!("{whole}{fraction}").parse::<u128>().ok()?;
    let ticks = value.checked_mul(10u128.checked_pow(power.try_into().ok()?)?)?;
    (ticks <= 3_600_000 * SECOND).then_some(ticks)
}

fn stamp(ticks: u128) -> u64 {
    const MS: u128 = SECOND / 1000;
    ((ticks + MS / 2) / MS) as u64
}

impl Segment {
    fn timed(&self) -> Option<(&str, u128, u128)> {
        let (a, b, text) = (
            self.start_time?,
            self.end_time?,
            self.body.as_deref()?.trim(),
        );
        (a < b && !text.is_empty()).then_some((text, a, b))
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
        if stamp(start) >= stamp(end)
            || end - start > 30 * SECOND
            || body.len() > 4096
            || words(body).next().is_none()
            || sanitize_external_text(body, 1024) != body
        {
            matched = 0;
            continue;
        }
        if previous.is_some_and(|prev| start < prev || start > prev + SECOND) {
            matched = 0;
        }
        previous = Some(end);
        for word in words(body).map(str::to_lowercase) {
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
            if end > from + 30 * SECOND || speakers.next().is_some_and(|s| speakers.any(|t| t != s))
            {
                continue;
            }
            let text = span
                .iter()
                .map(|r| r.body.as_deref().unwrap().trim())
                .collect::<Vec<_>>()
                .join(" ");
            let a = stamp(from);
            let b = stamp(end);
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
    // Serde also accepts positional arrays for structs. Only objects are transcripts.
    if raw.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let transcript: Transcript<'_> = serde_json::from_slice(&raw).ok()?;
    if transcript.version != "1.0.0" {
        return None;
    }
    let mut rows = Vec::new();
    for item in transcript.segments {
        if !item.get().starts_with('{') {
            return None;
        }
        rows.push(serde_json::from_str::<Segment>(item.get()).ok()?);
    }
    rows.iter()
        .any(|s| s.timed().is_some())
        .then(|| matches(&rows, terms, limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplied_boundaries_and_breaks() {
        let seg = |start: f64, end: Option<f64>, text: &str, who: Option<&str>| Segment {
            start_time: decimal(&format!("{start}")),
            end_time: end.and_then(|v: f64| decimal(&v.to_string())),
            speaker: who.map(str::to_owned),
            body: Some(text.into()),
        };
        for (t, want) in [
            ("0.500499999999999999", 500),
            ("0.5005", 501),
            ("0.5005000000000000000", 501),
            ("5.005e-1", 501),
            ("0.500500000000000001", 501),
        ] {
            assert_eq!(stamp(decimal(t).unwrap()), want);
        }
        for (next, count) in [(1.57, 1), (1.570001, 0)] {
            let rows = [
                seg(0., Some(0.57), "blue", None),
                seg(next, Some(2.), "moon", None),
            ];
            assert_eq!(matches(&rows, &["blue", "moon"], 1).len(), count);
        }
        for n in [64, 65] {
            let rows: Vec<_> = (0..n)
                .map(|i| seg(i as f64 / 10., Some((i + 1) as f64 / 10.), "go", None))
                .collect();
            assert_eq!(
                matches(&rows, &vec!["go"; n], 1).len(),
                usize::from(n == 64)
            );
        }
        assert!(
            matches(
                &[
                    seg(0., Some(16.), "go", None),
                    seg(16., Some(31.), "on", None)
                ],
                &["go", "on"],
                1
            )
            .is_empty()
        );
        assert!(
            matches(
                &[
                    seg(0., Some(1.), &format!("{} go", "a".repeat(1020)), None),
                    seg(1., Some(2.), "on", None)
                ],
                &["go", "on"],
                1
            )
            .is_empty()
        );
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
        assert!(
            seek("topic")[0]
                .evidence
                .starts_with("Supplied segment times")
        );
        assert!(seek("supplied").is_empty());
        assert!(seek("other").is_empty());
        let extra = dir.path().join("alias");
        std::fs::hard_link(&sub, &extra).unwrap();
        assert!(seek("topic").is_empty());
        std::fs::remove_file(&extra).unwrap();
        std::fs::write(
            &sub,
            r#"{"version":"1.0.0","segments":[{"startTime":0,"endTime":31,"body":"other"}]}"#,
        )
        .unwrap();
        assert!(seek("other").is_empty());
        std::fs::write(&sub, r#"{"version":"1.0.0","segments":[{"startTime":0.5005,"endTime":8,"body":"The blue moon rose."}]}"#).unwrap();
        let sentence = &seek("blue moon")[0];
        assert_eq!(sentence.start_ms, Some(501));
        assert_eq!(
            sentence.evidence,
            "Supplied segment times (ms) | The blue moon rose."
        );
        std::fs::write(&sub, "{").unwrap();
        assert_eq!(seek("other").len(), 1);
    }

    #[test]
    fn malformed_shapes_and_unicode_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("sample.wav");
        let sub = track.with_added_extension("transcript.json");
        let side = track.with_added_extension("vtt");
        let seek = |q| super::super::find(q, std::slice::from_ref(&track), 1).unwrap();
        std::fs::write(&track, b"").unwrap();
        std::fs::write(side, "00:01.000 --> 00:02.000\nother").unwrap();
        std::fs::write(
            &sub,
            r#"{"version":"1.0.0","segments":[{"startTime":0,"endTime":1,"body":"İstanbul"},{"startTime":1,"endTime":2,"body":"talks"}]}"#,
        )
        .unwrap();
        assert_eq!(seek("İstanbul talks")[0].end_ms, Some(2000));
        assert!(seek("stanbul talks").is_empty());
        assert!(seek("stanbul").is_empty());
        assert!(seek("i").is_empty());
        for bad in [
            r#"{"version":"1.0.0","segments":[[0,1,null,"blue moon"]]}"#,
            r#"["1.0.0",[{"startTime":0,"endTime":1,"body":"blue moon"}]]"#,
            r#"{"version":"1.0.0","segments":[{"startTime":0,"endTime":1,"body":"blue moon"},[1,2,null,"other"]]}"#,
        ] {
            std::fs::write(&sub, bad).unwrap();
            assert!(seek("blue moon").is_empty());
            assert_eq!(seek("other")[0].source, track.with_added_extension("vtt"));
        }
    }
}

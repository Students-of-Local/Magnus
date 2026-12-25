use super::{
    Hit, invalid, kind, text_matches,
    visual::{self, FRAMES, PIXELS, decode},
};
use crate::{config::Config, error::Result, liquid::DecisionQuestion};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, RequestBuilder, Url, redirect};
use serde_json::{Value, json};
use std::{fs::File, io::Seek};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

async fn read(request: RequestBuilder) -> Option<Value> {
    let mut response = request.send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 65536 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

async fn probe(base: &str) -> Option<(Client, Url, Value)> {
    let mut url = Url::parse(base).ok()?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !match url.host()? {
            url::Host::Ipv4(ip) => ip.is_loopback(),
            url::Host::Ipv6(ip) => ip.is_loopback(),
            _ => false,
        }
    {
        return None;
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    url.set_path("/v1/models");
    let info = read(client.get(url.clone())).await?;
    let [model] = info["data"].as_array()?.as_slice() else {
        return None;
    };
    let id = model["id"].as_str()?.to_ascii_lowercase();
    let name = id.strip_prefix("liquidai/").unwrap_or(&id);
    let suffix = name.strip_prefix("d1-omni-2b")?;
    let arch = &model["architecture"];
    if !matches!(
        suffix,
        "" | "-gguf"
            | "-gguf:q8_0"
            | "-gguf:bf16"
            | "-gguf:f16"
            | "-q8_0.gguf"
            | "-bf16.gguf"
            | "-f16.gguf"
    ) || !arch["output_modalities"]
        .as_array()?
        .iter()
        .any(|x| x == "decisions")
    {
        return None;
    }
    url.set_path("/v1/systemone");
    Some((client, url, arch["input_modalities"].clone()))
}

fn wav(pcm: &[u8]) -> Vec<u8> {
    let n = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend(b"RIFF");
    out.extend((36 + n).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // mono
    out.extend(16000u32.to_le_bytes());
    out.extend(32000u32.to_le_bytes());
    out.extend(2u16.to_le_bytes()); // bytes per frame
    out.extend(16u16.to_le_bytes()); // bits per sample
    out.extend(b"data");
    out.extend(n.to_le_bytes());
    out.extend(pcm);
    out
}

async fn samples(
    bin: &str,
    path: &Path,
    kind: &'static str,
    until: Instant,
) -> Option<Vec<(Hit, Vec<u8>)>> {
    let mut out = vec![];
    let hit = || Hit::measured(path, kind, "d1-Omni-2B sampled relevance");
    if kind == "audio" {
        let filter = "aresample=16000,atrim=end_sample=96001";
        let args = [
            "-map", "0:a:0", "-af", filter, "-ac", "1", "-ar", "16000", "-f", "s16le",
        ];
        let (data, _) = decode(bin, path, &args, 192002, until).await?;
        // Leave part of even a short recording out. Mono PCM uses 32 bytes per ms.
        let window = 64000.min(data.len() / 64 * 32);
        if window < 8000 {
            return None;
        }
        for (i, chunk) in data.chunks_exact(window).take(3).enumerate() {
            if (i + 1) * window >= data.len() {
                break;
            }
            let start = (i * window / 32) as u64;
            out.push((
                Hit {
                    start_ms: Some(start),
                    end_ms: Some(start + (window / 32) as u64),
                    ..hit()
                },
                wav(chunk),
            ));
        }
    } else {
        // Decode frame 1 solely to prove at least one frame stays out of the request.
        // Measure the first sampling gap from frame 0 even though we decoded frame 1.
        let filter = "select='lt(n,2)+gt(scene,0.20)+gte(t-if(eq(selected_n,2),start_t,prev_selected_t),2)',scale=384:384:force_original_aspect_ratio=decrease";
        let count = if kind == "image" { "1" } else { "4" };
        out = pictures(bin, path, kind, until, filter, count, None).await?;
        if kind == "video" {
            if out.get(1)?.0.frame != Some(1) {
                return None;
            }
            out.remove(1);
        }
    }
    Some(out)
}

pub async fn rank(
    query: &str,
    paths: &[PathBuf],
    limit: usize,
    cfg: &Config,
) -> Result<(Vec<Hit>, Vec<String>)> {
    let (text, distinct) = text_matches(query, paths, limit)?;
    let Some((client, url, inputs)) = probe(&cfg.liquid.base_url).await else {
        return Ok((
            text,
            vec!["Local d1-Omni decisions unavailable. Searched text only.".into()],
        ));
    };
    let until = Instant::now() + Duration::from_secs(15);
    let mut candidates = vec![];
    let mut seen = std::collections::HashSet::new();
    let mut unsupported = 0;
    let mut unscanned = paths.len().saturating_sub(8);
    for (index, path) in paths.iter().take(8).enumerate() {
        let Some((kind, id)) = kind(path).zip(super::identity(path)) else {
            continue;
        };
        let mode = if kind == "audio" { "audio" } else { "image" };
        if seen.contains(&id) {
            continue;
        }
        if !inputs
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == mode))
        {
            unsupported += 1;
            continue;
        }
        if Instant::now() >= until {
            unscanned = paths.len() - index;
            break;
        }
        if let Some(items) = samples(&cfg.media.ffmpeg_bin, path, kind, until).await {
            seen.insert(id);
            for (round, item) in items.into_iter().enumerate() {
                candidates.push((round, item));
            }
        }
    }
    candidates.sort_by_key(|(round, _)| *round);
    let mut scored = vec![];
    let available = candidates.len();
    let mut files = std::collections::HashSet::new();
    let (mut sent, mut count) = (0, 0);
    for (_, (mut hit, data)) in candidates.into_iter().take(8) {
        if data.len() > cfg.liquid.max_media_bytes || Instant::now() >= until {
            continue;
        }
        sent += 1;
        if let Some(p) = score(&client, &url, query, hit.kind, &data, until).await {
            count += 1;
            files.insert(hit.path.clone());
            if p >= 0.7 {
                hit.d1_probability = Some(p);
                scored.push(hit);
            }
        }
    }
    scored.sort_by(|a, b| b.d1_probability.partial_cmp(&a.d1_probability).unwrap());
    let failed = sent - count;
    let skipped = available - sent;
    if count < available || files.len() < distinct {
        scored.truncate(limit.saturating_sub(text.len()));
    }
    scored.extend(text);
    scored.truncate(limit);
    Ok((
        scored,
        vec![format!(
            "d1-Omni scored {count} samples from {} of {distinct} files. {} duplicate paths, {unsupported} unsupported paths, {unscanned} outside budget, {failed} failed decisions, {skipped} skipped samples. Times identify samples only.",
            files.len(),
            paths.len() - distinct
        )],
    ))
}

async fn pictures(
    bin: &str,
    path: &Path,
    kind: &'static str,
    until: Instant,
    filter: &str,
    count: &str,
    file: Option<&File>,
) -> Option<Vec<(Hit, Vec<u8>)>> {
    let mut out = Vec::new();
    let args = [
        "-map",
        "0:V:0",
        "-vf",
        filter,
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000000",
        "-threads",
        "1",
        "-stats_mux_pre",
        "pipe:2",
        "-stats_mux_pre_fmt",
        "{ni} {pts} {tb} {size}",
        "-frames:v",
        count,
        "-c:v",
        "mjpeg",
        "-f",
        "image2pipe",
    ];
    let cap = if file.is_some() { 2 * 1048576 } else { 1048576 };
    let (data, log) = visual::decode_file(bin, path, file, &args, cap, until, false).await?;
    let mut bytes = &data[..];
    for line in log.lines() {
        let mut fields = line.split_whitespace();
        let frame = fields.next()?.parse().ok()?;
        let pts = fields.next()?.parse().ok()?;
        if fields.next()? != "1/1000000" {
            return None;
        }
        let (jpeg, tail) = bytes.split_at_checked(fields.next()?.parse().ok()?)?;
        bytes = tail;
        let video = kind == "video";
        out.push((
            Hit {
                frame: video.then_some(frame),
                pts_us: video.then_some(pts),
                ..Hit::measured(path, kind, "d1-Omni-2B sampled relevance")
            },
            jpeg.to_vec(),
        ));
    }
    if !bytes.is_empty() {
        return None;
    }

    Some(out)
}

async fn score(
    client: &Client,
    url: &Url,
    query: &str,
    kind: &str,
    data: &[u8],
    until: Instant,
) -> Option<f64> {
    let (field, mime) = if kind == "audio" {
        ("files", "audio/wav")
    } else {
        ("images", "image/jpeg")
    };
    let body = json!({"state":null,(field):[format!("data:{mime};base64,{}",STANDARD.encode(data))],
            "questions":{"match":DecisionQuestion::noul(format!("Does this sample match the description: {query}?"))}});
    let raw = timeout_at(until, read(client.post(url.clone()).json(&body)))
        .await
        .ok()??;
    let answer = &raw["answers"]["match"];
    answer["noul"]
        .as_f64()
        .filter(|_| answer["type"] == "noul")
        .filter(|p| (0.0..=1.0).contains(p))
}

#[derive(serde::Serialize)]
pub struct VideoWindow {
    start_frame: usize,
    inspected_frames: usize,
    selected_frames: Vec<usize>,
    scored_frames: Vec<usize>,
    next_frame: Option<usize>,
}

fn contrast(a: &[u8; PIXELS], b: &[u8; PIXELS]) -> u32 {
    let mut peak = 0;
    let mut total = 0;
    for (x, y) in a.iter().zip(b) {
        let delta = u32::from(x.abs_diff(*y));
        peak = peak.max(delta);
        total += delta;
    }
    total + 96 * peak
}

// Reserve half the budget for changes, including a small moving region.
// Fill the remaining slots by splitting the widest uncovered gaps.
fn select(grids: &[[u8; PIXELS]], start: usize) -> Vec<usize> {
    let eligible = |&i: &usize| start + i != 1;
    let radius = (grids.len() / 64).max(1);
    let mut changes = Vec::new();
    for (i, pair) in grids.windows(2).enumerate() {
        let delta = contrast(&pair[0], &pair[1]);
        if delta > 0 {
            changes.push((std::cmp::Reverse(delta), i + 1));
        }
    }
    changes.sort_unstable();
    let mut chosen: Vec<usize> = Vec::new();
    let distance = |i: usize, chosen: &[usize]| {
        chosen
            .iter()
            .map(|c| c.abs_diff(i))
            .min()
            .unwrap_or(usize::MAX)
    };
    for (_, i) in changes {
        // The strongest edge may be the return to the background. Prefer
        // the side that stands out from frames just outside this interval.
        let left = &grids[(i - 1).saturating_sub(radius)];
        let right = &grids[(i + radius).min(grids.len() - 1)];
        let side = [i - 1, i]
            .into_iter()
            .filter(eligible)
            .max_by_key(|&k| contrast(left, &grids[k]) + contrast(right, &grids[k]));
        if let Some(frame) = side
            && distance(frame, &chosen) > radius
        {
            chosen.push(frame);
            if chosen.len() == 4 {
                break;
            }
        }
    }
    // A one-frame event at a window boundary may have only a falling edge.
    let mut range = (0..grids.len()).filter(eligible);
    for i in [range.next(), range.next_back()].into_iter().flatten() {
        if !chosen.contains(&i) {
            chosen.push(i);
        }
    }
    while chosen.len() < 8 {
        let Some(i) = (0..grids.len())
            .filter(eligible)
            .max_by_key(|&i| (distance(i, &chosen), std::cmp::Reverse(i)))
        else {
            break;
        };
        if distance(i, &chosen) == 0 {
            break;
        }
        chosen.push(i);
    }
    chosen.sort_unstable();
    chosen.into_iter().map(|i| i + start).collect()
}

fn continuation(start: usize, count: usize) -> Option<usize> {
    (count > FRAMES && start + FRAMES <= i32::MAX as usize).then_some(start + FRAMES)
}

fn aligned(images: &[(Hit, Vec<u8>)], selected: &[usize], start: usize, times: &[i64]) -> bool {
    images.len() == selected.len()
        && images.iter().zip(selected).all(|((hit, _), &frame)| {
            hit.frame == Some(frame) && hit.pts_us == Some(times[frame - start])
        })
}

struct VideoInput {
    file: File,
    before: std::fs::Metadata,
}

impl VideoInput {
    fn open(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, open};
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
            File::from(open(path, flags, Mode::empty()).ok()?)
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            // Open the reparse point itself and deny write and delete sharing.
            let f = File::options()
                .read(true)
                .share_mode(1)
                .custom_flags(0x00200000)
                .open(path)
                .ok()?;
            if f.metadata().ok()?.file_attributes() & 0x400 != 0 {
                return None;
            }
            f
        };
        #[cfg(not(any(unix, windows)))]
        let file = File::open(path).ok()?;
        let before = file.metadata().ok()?;
        before.is_file().then_some(Self { file, before })
    }

    fn unchanged(&self, path: &Path) -> Option<()> {
        let now = path.symlink_metadata().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (now.dev(), now.ino()) != (self.before.dev(), self.before.ino()) {
                return None;
            }
        }
        (now.is_file()
            && now.len() == self.before.len()
            && now.modified().ok()? == self.before.modified().ok()?)
        .then_some(())
    }
}

async fn inspect_video(
    bin: &str,
    path: &Path,
    mut input: VideoInput,
    start: usize,
    until: Instant,
) -> Option<(VideoWindow, Vec<(Hit, Vec<u8>)>)> {
    input.unchanged(path)?;
    let (grids, times) = visual::grids(
        bin,
        path,
        Some(&input.file),
        FRAMES + 1,
        start as u32,
        until,
    )
    .await?;
    let n = times.len().min(FRAMES);
    if start == 0 && n < 2 {
        return None;
    }
    let selected = select(&grids.as_chunks::<PIXELS>().0[..n], start);
    if selected.is_empty() {
        return None;
    }
    let terms = selected
        .iter()
        .map(|i| format!("eq(n,{i})"))
        .collect::<Vec<_>>()
        .join("+");
    let filter = format!("select='{terms}',scale=384:384:force_original_aspect_ratio=decrease");
    input.file.rewind().ok()?;
    let images = pictures(
        bin,
        path,
        "video",
        until,
        &filter,
        &selected.len().to_string(),
        Some(&input.file),
    )
    .await?;
    input.unchanged(path)?;
    if !aligned(&images, &selected, start, &times) {
        return None;
    }
    Some((
        VideoWindow {
            start_frame: start,
            inspected_frames: n,
            selected_frames: selected,
            scored_frames: vec![],
            next_frame: continuation(start, times.len()),
        },
        images,
    ))
}

pub async fn video_window(
    query: &str,
    paths: &[PathBuf],
    limit: usize,
    cfg: &Config,
    start: u32,
) -> Result<(Vec<Hit>, Vec<String>, VideoWindow)> {
    let [path] = paths else {
        return Err(invalid("a video window requires exactly one video"));
    };
    if start > i32::MAX as u32
        || super::checked_kind(path)? != "video"
        || !(1..=25).contains(&limit)
        || query.len() > 512
        || super::words(query).next().is_none()
    {
        return Err(invalid(
            "expected a local video, search terms up to 512 bytes, limit 1 to 25 and start frame through 2147483647",
        ));
    }
    let input =
        VideoInput::open(path).ok_or_else(|| invalid("Cannot open a regular local video"))?;
    let (client, url, _) = probe(&cfg.liquid.base_url)
        .await
        .filter(|(_, _, m)| m.as_array().is_some_and(|a| a.iter().any(|v| v == "image")))
        .ok_or_else(|| {
            invalid("Local d1-Omni image decisions unavailable for this video window")
        })?;
    let until = Instant::now() + Duration::from_secs(15);
    let (mut window, images) = inspect_video(
        &cfg.media.ffmpeg_bin,
        path,
        input,
        start as usize,
        until,
    )
    .await
    .ok_or_else(|| {
        invalid(
            "No eligible video samples. Check the start frame, decoder, timeline and time budget",
        )
    })?;
    let mut hits = vec![];
    for (i, (mut hit, jpeg)) in images.into_iter().enumerate() {
        if jpeg.len() <= cfg.liquid.max_media_bytes
            && Instant::now() < until
            && let Some(p) = score(&client, &url, query, "video", &jpeg, until).await
        {
            window.scored_frames.push(window.selected_frames[i]);
            if p >= 0.7 {
                hit.d1_probability = Some(p);
                hits.push(hit);
            }
        }
    }
    hits.sort_by(|a, b| b.d1_probability.partial_cmp(&a.d1_probability).unwrap());
    hits.truncate(limit);
    let mut warnings = vec![
        "Visual samples only. Brief events can be missed. Times identify individual frames.".into(),
    ];
    if window.scored_frames.len() != window.selected_frames.len() {
        warnings.push("Some selected frames could not be scored. Check scored_frames before relying on results.".into());
    }
    if window.next_frame.is_some() {
        warnings.push("More frames follow. Repeat with next_frame as the start frame.".into());
    } else if window.start_frame + FRAMES > i32::MAX as usize && window.inspected_frames == FRAMES {
        warnings.push("The next window would exceed the supported offset.".into());
    }
    Ok((hits, warnings, window))
}

#[test]
fn video_offsets_and_change_selection() {
    let mut grids = vec![[0; PIXELS]; FRAMES];
    grids[1].fill(255);
    grids[1649][218] = 240;
    let picked = select(&grids, 0);
    assert!(picked.contains(&1649) && !picked.contains(&1));
    assert_eq!(picked.len(), 8);
    assert!(select(&grids[..1], 1).is_empty());
    assert_eq!(select(&grids[..1], 1800), [1800]);
    let later = select(&grids, 1800);
    assert_eq!((later[0], later[7]), (1800, 3599));
    let mut hit = Hit::measured(Path::new("video.mkv"), "video", "sample");
    hit.frame = Some(1801);
    hit.pts_us = Some(500_000);
    let images = [(hit, vec![])];
    assert!(aligned(&images, &[1801], 1800, &[0, 500_000]));
    assert!(!aligned(&images, &[1801], 1800, &[0, 499_999]));
    assert!(!aligned(&images, &[1800], 1800, &[500_000]));
    assert!(!aligned(&[], &[1800], 1800, &[500_000]));
    grids[1].fill(0);
    grids[1648][218] = 200;
    grids[1649][218] = 255;
    let pulse = select(&grids, 0);
    assert!(pulse.contains(&1648) || pulse.contains(&1649), "{pulse:?}");
    assert_eq!(pulse.len(), 8);
    assert!(!pulse.contains(&1));
    let max = i32::MAX as usize;
    assert_eq!(continuation(max - FRAMES, FRAMES + 1), Some(max));
    assert_eq!(continuation(max - FRAMES + 1, FRAMES + 1), None);
    assert_eq!(continuation(6, FRAMES), None);
}

#[cfg(all(test, unix))]
#[test]
fn video_input_rejects_links_fifos_and_file_swaps() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::{fs, os::unix::fs::symlink};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.mkv");
    let link = dir.path().join("link.mkv");
    let pipe = dir.path().join("pipe.mkv");
    fs::write(&path, b"abc").unwrap();
    symlink(&path, &link).unwrap();
    mkfifoat(CWD, &pipe, Mode::RUSR | Mode::WUSR).unwrap();
    assert!(VideoInput::open(&link).is_none());
    assert!(VideoInput::open(&pipe).is_none());
    let input = VideoInput::open(&path).unwrap();
    assert!(input.unchanged(&path).is_some());
    fs::rename(&path, dir.path().join("old.mkv")).unwrap();
    fs::write(&path, b"def").unwrap();
    assert!(input.unchanged(&path).is_none());
}

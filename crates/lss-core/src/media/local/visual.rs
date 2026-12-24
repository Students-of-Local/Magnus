use super::{Hit, checked_kind, invalid};
use crate::error::Result;
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    time::{Instant, timeout_at},
};

pub(super) const PIXELS: usize = 16 * 16 * 3;
pub(super) const FRAMES: usize = 1800;

/// Pass only an open, seekable local descriptor. No filename expansion, URL or playlist input.
pub(super) async fn decode(
    bin: &str,
    path: &Path,
    args: &[&str],
    bytes: usize,
    deadline: Instant,
) -> Option<(Vec<u8>, String)> {
    decode_window(bin, path, args, bytes, deadline, false).await
}

pub(super) async fn decode_window(
    bin: &str,
    path: &Path,
    args: &[&str],
    bytes: usize,
    deadline: Instant,
    shifted: bool,
) -> Option<(Vec<u8>, String)> {
    decode_file(bin, path, None, args, bytes, deadline, shifted).await
}

pub(super) async fn decode_file(
    bin: &str,
    path: &Path,
    source: Option<&File>,
    args: &[&str],
    bytes: usize,
    deadline: Instant,
    shifted: bool,
) -> Option<(Vec<u8>, String)> {
    // Never interpret a renamed movie as an untimed photograph or vice versa.
    let formats = match super::kind(path)? {
        "image" => "png_pipe,jpeg_pipe,mjpeg,webp_pipe,gif",
        "video" => "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi",
        "audio" => "wav,mp3,flac,ogg,aac,mov,mp4,m4a,3gp,3g2,mj2",
        _ => return None,
    };
    // Focused video windows keep the source timeline across both passes.
    let file = match source {
        Some(input) => input.try_clone().ok()?,
        None => File::open(path).ok()?,
    };
    let mut child = Command::new(bin)
        .env_remove("FFREPORT")
        .args([
            "-v",
            "quiet",
            "-nostdin",
            "-xerror",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-protocol_whitelist",
            "fd",
            "-format_whitelist",
            formats,
        ])
        // A format change must not reset trim's decoded frame or sample counter.
        .args(source.map(|_| "-copyts"))
        .args(if shifted || source.is_some() {
            &["-reinit_filter", "0"][..]
        } else {
            &[]
        })
        .args(["-i", "fd:"])
        .args(args)
        .arg("pipe:1")
        .stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?.take(bytes as u64 + 1);
    let mut log = child.stderr.take()?.take(131073);
    let mut data = Vec::new();
    let mut timings = String::new();
    timeout_at(deadline, async {
        let (a, b) =
            tokio::try_join!(out.read_to_end(&mut data), log.read_to_string(&mut timings)).ok()?;
        if a == 0 || a > bytes || b > 131072 || !child.wait().await.ok()?.success() {
            return None;
        }
        Some((data, timings))
    })
    .await
    .ok()?
}

async fn frames(
    bin: &str,
    path: &Path,
    count: usize,
    skip: u32,
    until: Instant,
) -> Option<(Vec<u8>, Vec<i64>)> {
    grids(bin, path, None, count, skip, until).await
}

pub(super) async fn grids(
    bin: &str,
    path: &Path,
    source: Option<&File>,
    count: usize,
    skip: u32,
    until: Instant,
) -> Option<(Vec<u8>, Vec<i64>)> {
    let scale = if source.is_some() {
        // Downsample before expanding HD frames to packed RGB. The reference
        // matcher below keeps its original color conversion for stills.
        "scale=16:16:flags=area,format=rgb24"
    } else {
        "format=rgb24,scale=16:16:flags=area,format=rgb24"
    };
    // trim keeps the original PTS, including gaps in variable-rate recordings.
    let filter = if skip == 0 {
        scale.into()
    } else {
        format!("trim=start_frame={skip},{scale}")
    };
    let (data, log) = decode_file(
        bin,
        path,
        source,
        &[
            "-map",
            "0:V:0",
            "-vf",
            &filter,
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1:1000000",
            "-threads",
            "1",
            "-stats_mux_pre",
            "pipe:2",
            "-stats_mux_pre_fmt",
            "{n} {pts} {tb}",
            "-frames:v",
            &count.to_string(),
            "-f",
            "rawvideo",
        ],
        PIXELS * count,
        until,
        skip != 0,
    )
    .await?;
    let mut pts = vec![];
    for line in log.lines() {
        let mut fields = line.split_whitespace();
        if fields.next()?.parse::<usize>().ok()? != pts.len() {
            return None;
        }
        pts.push(fields.next()?.parse().ok()?);
        if fields.next()? != "1/1000000" {
            return None;
        }
    }
    (pts.len() * PIXELS == data.len()).then_some((data, pts))
}

fn similarity(reference: &[u8], frame: &[u8]) -> f64 {
    let squared: f64 = reference
        .iter()
        .zip(frame)
        .map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2))
        .sum();
    1.0 - (squared / PIXELS as f64).sqrt() / 255.
}

#[derive(Clone, Copy)]
pub enum Start {
    Frame(u32),
    Millisecond(u32),
}

pub async fn similar(
    query: &Path,
    paths: &[PathBuf],
    limit: usize,
    bin: &str,
) -> Result<(Vec<Hit>, Vec<String>)> {
    similar_from(query, paths, limit, bin, None).await
}

pub async fn similar_from(
    query: &Path,
    paths: &[PathBuf],
    limit: usize,
    bin: &str,
    start: Option<Start>,
) -> Result<(Vec<Hit>, Vec<String>)> {
    if !(1..=64).contains(&paths.len())
        || !(1..=25).contains(&limit)
        || checked_kind(query)? == "video"
    {
        return Err(invalid(
            "expected a still or audio excerpt, 1 to 64 files and limit 1 to 25",
        ));
    }
    let kinds = paths
        .iter()
        .map(|p| checked_kind(p))
        .collect::<Result<Vec<_>>>()?;
    let until = Instant::now() + Duration::from_secs(12);
    let skip = match (super::kind(query), start) {
        (_, Some(Start::Frame(n) | Start::Millisecond(n))) if n > i32::MAX as u32 => {
            return Err(invalid("offset exceeds 2147483647"));
        }
        (Some("audio"), offset) => {
            let ms = match offset {
                Some(Start::Frame(_)) => return Err(invalid("audio expects --start-ms")),
                Some(Start::Millisecond(ms)) => Some(ms),
                None => None,
            };
            return super::sound::search(query, paths, kinds, limit, bin, until, ms).await;
        }
        (_, Some(Start::Millisecond(_))) => return Err(invalid("still expects --start-frame")),
        (_, Some(Start::Frame(n))) => n,
        (_, None) => 0,
    };
    let (reference, _) = frames(bin, query, 1, 0, until).await.ok_or_else(|| {
        invalid(
            "cannot decode reference. Check the file and ffmpeg with fd and stats_mux_pre support",
        )
    })?;
    let mut hits = vec![];
    let mut warnings = vec![];
    let mut seen = std::collections::HashSet::new();
    for (i, (path, kind)) in paths.iter().zip(kinds).enumerate() {
        if Instant::now() >= until {
            warnings.push("Search stopped at the time limit".into());
            break;
        }
        let id = super::identity(path).ok_or_else(|| invalid("cannot resolve local file"))?;
        if seen.contains(&id) {
            continue;
        }
        if kind == "audio" {
            warnings.push(format!("Input {i} has no searchable image"));
            continue;
        }
        let video = kind == "video";
        if start.is_some() && !video {
            warnings.push(format!("Input {i} is not a video"));
            continue;
        }
        let Some((data, pts)) =
            frames(bin, path, if video { FRAMES + 1 } else { 1 }, skip, until).await
        else {
            warnings.push(format!("Input {i} could not be decoded within budget"));
            continue;
        };
        seen.insert(id);
        if pts.len() > FRAMES {
            warnings.push(format!("Input {i} limited to {FRAMES} frames"));
        }
        let mut best = 0.;
        let mut index = 0;
        for (n, frame) in data.as_chunks::<PIXELS>().0.iter().take(FRAMES).enumerate() {
            let score = similarity(&reference, frame);
            if score > best {
                best = score;
                index = n;
            }
        }
        if best >= 0.94 {
            hits.push(Hit {
                similarity: Some(best),
                frame: video.then_some(skip as usize + index),
                pts_us: video.then_some(pts[index]),
                ..Hit::measured(path, kind, "16x16 RGB similarity to reference")
            });
        }
    }
    hits.sort_by(|a, b| b.similarity.partial_cmp(&a.similarity).unwrap());
    hits.truncate(limit);
    Ok((hits, warnings))
}

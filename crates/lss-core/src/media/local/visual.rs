use super::{Hit, Region, checked_kind, invalid};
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

const PIXELS: usize = 16 * 16 * 3;
const FRAMES: usize = 1800;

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
    // Never interpret a renamed movie as an untimed photograph or vice versa.
    let formats = match super::kind(path)? {
        "image" => "png_pipe,jpeg_pipe,mjpeg,webp_pipe,gif",
        "video" => "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi",
        "audio" => "wav,mp3,flac,ogg,aac,mov,mp4,m4a,3gp,3g2,mj2",
        _ => return None,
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
        .args(if shifted {
            &["-reinit_filter", "0"][..]
        } else {
            &[]
        })
        .args(["-i", "fd:"])
        .args(args)
        .arg("pipe:1")
        .stdin(File::open(path).ok()?)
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
    region: Option<Region>,
    until: Instant,
) -> Option<(Vec<u8>, Vec<i64>)> {
    // Keep source PTS through trim. Convert before cropping to allow odd pixel
    // boundaries on chroma-subsampled inputs. Downsample only the selected area.
    let mut filter = String::new();
    if skip != 0 {
        filter.push_str(&format!("trim=start_frame={skip},"));
    }
    filter.push_str("format=rgb24,");
    if let Some(region) = region {
        filter.push_str(&region.filter());
    }
    filter.push_str("scale=16:16:flags=area,format=rgb24");
    let (data, log) = decode_window(
        bin,
        path,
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
    similar_in(query, paths, limit, bin, start, None).await
}

/// The reference already contains the desired crop. Only crop candidate images.
pub async fn similar_in(
    query: &Path,
    paths: &[PathBuf],
    limit: usize,
    bin: &str,
    start: Option<Start>,
    region: Option<Region>,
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
    if region.is_some() && (super::kind(query) != Some("image") || kinds.contains(&"audio")) {
        return Err(invalid(
            "--region expects a still reference and image or video candidates",
        ));
    }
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
    let (reference, _) = frames(bin, query, 1, 0, None, until).await.ok_or_else(|| {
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
        let Some((data, pts)) = frames(
            bin,
            path,
            if video { FRAMES + 1 } else { 1 },
            skip,
            region,
            until,
        )
        .await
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
                region,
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

#[cfg(test)]
#[tokio::test]
async fn crop_matches_the_candidate_only_and_preserves_variable_timing() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let ff = || {
        let mut cmd = Command::new("ffmpeg");
        cmd.current_dir(dir.path())
            .env_remove("FFREPORT")
            .args(["-nostdin", "-v", "error"]);
        cmd
    };
    // The optional media backend needs a recent ffmpeg with fd input.
    if !ff().arg("-protocols").output().is_ok_and(|out| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|s| s.trim() == "fd")
    }) {
        eprintln!("region fixture needs ffmpeg with fd input");
        return;
    }
    let make = |args: &str| {
        assert!(
            ff().args(args.split_whitespace())
                .status()
                .unwrap()
                .success()
        )
    };
    make(
        r"-f lavfi -i color=black:s=96x64:r=10:d=1 -f lavfi -i anullsrc=d=2
           -vf drawbox=48:16:24:32:yellow:fill:enable=eq(n\,7),drawbox=72:16:24:32:cyan:fill:enable=eq(n\,7),setpts=PTS+3+5*gte(N\,7)
           -fps_mode passthrough -output_ts_offset 4 -c:v ffv1 cut.mkv",
    );
    make(r"-i cut.mkv -vf select=eq(n\,7) -frames:v 1 still.png");
    make("-i still.png -vf crop=48:32:48:16 crop.png");
    let crop = dir.path().join("crop.png");
    let paths = ["cut.mkv", "still.png"].map(|s| dir.path().join(s));
    let region = Some("0.5,0.25,0.5,0.5".parse().unwrap());
    let search = |start, area| similar_in(&crop, &paths, 2, "ffmpeg", start, area);
    let (whole, warnings) = search(None, None).await.unwrap();
    assert!(whole.is_empty() && warnings.is_empty());
    assert!(search(Some(Start::Millisecond(0)), region).await.is_err());
    let sound = dir.path().join("sound.wav");
    std::fs::write(&sound, []).unwrap();
    let err = similar_in(&sound, &paths, 2, "ffmpeg", None, region)
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("--region expects"));
    let (wrong, warnings) = search(None, Some("0,0,0.5,0.5".parse().unwrap()))
        .await
        .unwrap();
    assert!(wrong.is_empty() && warnings.is_empty(), "{warnings:?}");
    let (hits, warnings) = search(None, region).await.unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().all(|hit| hit.region.is_some()));
    let (window, _) = search(Some(Start::Frame(6)), region).await.unwrap();
    assert_eq!(window.len(), 1);
    // Audio starts at 4s, video at 4.3s. A gap adds 0.5s before frame 7.
    assert_eq!(
        (window[0].frame, window[0].pts_us),
        (Some(7), Some(1_500_000))
    );
}

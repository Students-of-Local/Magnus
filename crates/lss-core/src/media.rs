use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

use crate::config::MediaConfig;
use crate::error::{LssError, Result};
use crate::security::{safe_child_path, sanitize_external_text};
use crate::types::{MediaItem, MediaStream};

/// Search video/audio platforms via `yt-dlp` (YouTube, SoundCloud, Rumble, Odysee, Vimeo, etc.).
/// Pass `platform` like `"ytsearch"` (default), `"scsearch"`, or `"ytsearchdate"`.
pub async fn search_media(query: &str, limit: usize, cfg: &MediaConfig) -> Result<Vec<MediaItem>> {
    search_media_platform(query, "ytsearch", limit, cfg).await
}

pub async fn search_media_platform(
    query: &str,
    platform_prefix: &str,
    limit: usize,
    cfg: &MediaConfig,
) -> Result<Vec<MediaItem>> {
    let count = limit.clamp(1, 25);
    let prefix = match platform_prefix {
        "youtube" | "yt" | "ytsearch" => "ytsearch",
        "soundcloud" | "sc" | "scsearch" => "scsearch",
        "ytdate" | "ytsearchdate" => "ytsearchdate",
        other => other,
    };
    let target = format!("{prefix}{count}:{query}");

    let stdout = run_ytdlp(
        &cfg.ytdlp_bin,
        &[
            "--dump-json",
            "--flat-playlist",
            "--no-warnings",
            "--skip-download",
            &target,
        ],
        cfg.timeout_secs,
    )
    .await?;

    let mut items = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && let Some(item) = parse_ytdlp_json(&val)
        {
            items.push(item);
        }
    }
    Ok(items)
}

/// Inspect any supported video/audio URL (1000+ sites supported by yt-dlp: YouTube, X, Rumble,
/// Odysee, Vimeo, Twitch, TikTok, Internet Archive, podcasts) without downloading.
pub async fn inspect_media(url: &str, cfg: &MediaConfig) -> Result<MediaItem> {
    let stdout = run_ytdlp(
        &cfg.ytdlp_bin,
        &[
            "--dump-single-json",
            "--no-warnings",
            "--skip-download",
            "--no-playlist",
            url,
        ],
        cfg.timeout_secs,
    )
    .await?;

    let val: Value = serde_json::from_str(stdout.trim()).map_err(|e| LssError::Parse {
        source_name: "yt-dlp".to_string(),
        message: e.to_string(),
    })?;

    parse_ytdlp_json(&val).ok_or_else(|| LssError::Parse {
        source_name: "yt-dlp".to_string(),
        message: "yt-dlp output did not contain a valid media item".to_string(),
    })
}

/// Download a video or audio file into a sandboxed directory using yt-dlp.
pub async fn download_media(
    url: &str,
    out_dir: &Path,
    filename: Option<&str>,
    audio_only: bool,
    cfg: &MediaConfig,
) -> Result<PathBuf> {
    tokio::fs::create_dir_all(out_dir)
        .await
        .map_err(|e| LssError::Io {
            path: out_dir.display().to_string(),
            message: e.to_string(),
        })?;

    let output_template = if let Some(name) = filename {
        safe_child_path(out_dir, name)?.display().to_string()
    } else {
        out_dir.join("%(id)s.%(ext)s").display().to_string()
    };

    let mut args = vec![
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "--print".to_string(),
        "after_move:filepath".to_string(),
        "-o".to_string(),
        output_template,
    ];
    if audio_only {
        args.extend([
            "-x".to_string(),
            "--audio-format".to_string(),
            "wav".to_string(),
        ]);
    }
    args.push(url.to_string());

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let stdout = run_ytdlp(&cfg.ytdlp_bin, &arg_refs, cfg.timeout_secs.max(120)).await?;
    let last_line = stdout
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|s| PathBuf::from(s.trim()))
        .ok_or_else(|| LssError::Upstream {
            provider: "yt-dlp".to_string(),
            message: "download finished but yt-dlp did not print an output filepath".to_string(),
        })?;
    Ok(last_line)
}

/// Extract a lightweight JPEG frame or short 16kHz WAV audio snippet via `ffmpeg`
/// so Liquid `d1-Omni-2B` can inspect media cleanly within its batch budget.
pub async fn extract_keyframe(
    input_video: &Path,
    out_jpg: &Path,
    timestamp_secs: u64,
    cfg: &MediaConfig,
) -> Result<PathBuf> {
    let ts = timestamp_secs.to_string();
    let in_str = input_video.display().to_string();
    let out_str = out_jpg.display().to_string();
    run_ffmpeg(
        &cfg.ffmpeg_bin,
        &[
            "-y",
            "-ss",
            &ts,
            "-i",
            &in_str,
            "-frames:v",
            "1",
            "-vf",
            "scale='min(1024,iw)':-1",
            &out_str,
        ],
        cfg.timeout_secs,
    )
    .await?;
    Ok(out_jpg.to_path_buf())
}

pub async fn extract_audio_clip(
    input_media: &Path,
    out_wav: &Path,
    start_secs: u64,
    duration_secs: u64,
    cfg: &MediaConfig,
) -> Result<PathBuf> {
    let ss = start_secs.to_string();
    let dur = duration_secs.clamp(1, 120).to_string();
    let in_str = input_media.display().to_string();
    let out_str = out_wav.display().to_string();
    run_ffmpeg(
        &cfg.ffmpeg_bin,
        &[
            "-y", "-ss", &ss, "-t", &dur, "-i", &in_str, "-vn", "-ac", "1", "-ar", "16000",
            &out_str,
        ],
        cfg.timeout_secs,
    )
    .await?;
    Ok(out_wav.to_path_buf())
}

async fn run_ytdlp(bin: &str, args: &[&str], timeout_secs: u64) -> Result<String> {
    let child = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| LssError::ToolMissing {
            tool: bin.to_string(),
            hint: format!(
                "install yt-dlp (e.g. `pipx install yt-dlp` or `brew install yt-dlp`): {e}"
            ),
        })?;

    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs.max(10)),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| LssError::Upstream {
        provider: "yt-dlp".to_string(),
        message: format!("yt-dlp timed out after {timeout_secs}s"),
    })?
    .map_err(|e| LssError::Upstream {
        provider: "yt-dlp".to_string(),
        message: e.to_string(),
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(LssError::Upstream {
            provider: "yt-dlp".to_string(),
            message: format!("exited {}: {}", output.status, stderr.trim()),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn run_ffmpeg(bin: &str, args: &[&str], timeout_secs: u64) -> Result<()> {
    let child = Command::new(bin)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| LssError::ToolMissing {
            tool: bin.to_string(),
            hint: format!("install ffmpeg (required for video frames/audio slices): {e}"),
        })?;

    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs.max(10)),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| LssError::Upstream {
        provider: "ffmpeg".to_string(),
        message: format!("ffmpeg timed out after {timeout_secs}s"),
    })?
    .map_err(|e| LssError::Upstream {
        provider: "ffmpeg".to_string(),
        message: e.to_string(),
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(LssError::Upstream {
            provider: "ffmpeg".to_string(),
            message: format!("exited {}: {}", output.status, stderr.trim()),
        });
    }
    Ok(())
}

pub fn parse_ytdlp_json(val: &Value) -> Option<MediaItem> {
    let id = val.get("id").and_then(|v| v.as_str())?.to_string();
    let title_clean = sanitize_external_text(
        val.get("title").and_then(|v| v.as_str()).unwrap_or(&id),
        260,
    );
    let url = val
        .get("webpage_url")
        .or_else(|| val.get("url"))
        .and_then(|v| v.as_str())
        .map(|s| {
            if s.starts_with("http://") || s.starts_with("https://") {
                s.to_string()
            } else {
                format!("https://www.youtube.com/watch?v={s}")
            }
        })
        .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={id}"));

    let extractor = val
        .get("ie_key")
        .or_else(|| val.get("extractor"))
        .and_then(|v| v.as_str())
        .unwrap_or("generic")
        .to_string();

    let mut direct_streams = Vec::new();
    if let Some(formats) = val.get("formats").and_then(|v| v.as_array()) {
        for f in formats.iter().rev().take(8) {
            let Some(fid) = f.get("format_id").and_then(|v| v.as_str()) else {
                continue;
            };
            direct_streams.push(MediaStream {
                format_id: fid.to_string(),
                ext: f
                    .get("ext")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                resolution: f
                    .get("resolution")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                vcodec: f.get("vcodec").and_then(|v| v.as_str()).map(String::from),
                acodec: f.get("acodec").and_then(|v| v.as_str()).map(String::from),
                url: f.get("url").and_then(|v| v.as_str()).map(String::from),
                filesize: f
                    .get("filesize")
                    .or_else(|| f.get("filesize_approx"))
                    .and_then(|v| v.as_u64()),
            });
        }
    }

    let mut subtitle_langs = Vec::new();
    if let Some(subs) = val.get("subtitles").and_then(|v| v.as_object()) {
        subtitle_langs.extend(subs.keys().take(10).cloned());
    }

    Some(MediaItem {
        id,
        title: title_clean,
        url,
        extractor,
        uploader: val
            .get("uploader")
            .or_else(|| val.get("channel"))
            .and_then(|v| v.as_str())
            .map(|s| sanitize_external_text(s, 140)),
        duration_secs: val.get("duration").and_then(|v| v.as_f64()),
        view_count: val.get("view_count").and_then(|v| v.as_u64()),
        thumbnail: val
            .get("thumbnail")
            .and_then(|v| v.as_str())
            .map(String::from),
        upload_date: val
            .get("upload_date")
            .and_then(|v| v.as_str())
            .map(String::from),
        description: val
            .get("description")
            .and_then(|v| v.as_str())
            .map(|s| sanitize_external_text(s, 800)),
        direct_streams,
        subtitle_langs,
    })
}

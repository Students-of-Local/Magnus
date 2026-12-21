pub mod local;

use reqwest::Client;
use scraper::{Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;

use crate::config::MediaConfig;
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::search::web::search_ddg;
use crate::security::{UNTRUSTED_DATA_NOTICE, safe_child_path, sanitize_external_text};
use crate::types::{
    MediaChapter, MediaItem, MediaStream, MediaTranscript, SearchHit, TranscriptCue,
};

/// Search video/audio platforms via `yt-dlp` (YouTube, SoundCloud, Rumble, Odysee, Vimeo, etc.).
pub async fn search_media(query: &str, limit: usize, cfg: &MediaConfig) -> Result<Vec<MediaItem>> {
    search_media_platform(query, "ytsearch", limit, None, cfg).await
}

pub async fn search_media_platform(
    query: &str,
    platform_prefix: &str,
    limit: usize,
    proxy: Option<&str>,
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

    let mut args = vec![
        "--dump-json".to_string(),
        "--flat-playlist".to_string(),
        "--no-warnings".to_string(),
        "--skip-download".to_string(),
    ];
    if let Some(p) = proxy {
        args.push("--proxy".to_string());
        args.push(p.to_string());
    }
    args.push(target);

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let stdout = run_ytdlp(&cfg.ytdlp_bin, &arg_refs, cfg.timeout_secs).await?;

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

/// Inspect any supported video/audio URL (1,000+ sites via yt-dlp: YouTube, Twitch, Rumble,
/// Odysee, X, Vimeo, TikTok, Internet Archive, podcasts) including streams, chapters, subtitles, and tags.
pub async fn inspect_media(url: &str, proxy: Option<&str>, cfg: &MediaConfig) -> Result<MediaItem> {
    let mut args = vec![
        "--dump-single-json".to_string(),
        "--no-warnings".to_string(),
        "--skip-download".to_string(),
        "--no-playlist".to_string(),
    ];
    if let Some(p) = proxy {
        args.push("--proxy".to_string());
        args.push(p.to_string());
    }
    args.push("--".to_string());
    args.push(url.trim().to_string());

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let stdout = run_ytdlp(&cfg.ytdlp_bin, &arg_refs, cfg.timeout_secs).await?;

    let val: Value = serde_json::from_str(stdout.trim()).map_err(|e| LssError::Parse {
        source_name: "yt-dlp".to_string(),
        message: e.to_string(),
    })?;

    parse_ytdlp_json(&val).ok_or_else(|| LssError::Parse {
        source_name: "yt-dlp".to_string(),
        message: "yt-dlp output did not contain a valid media item".to_string(),
    })
}

/// Extract clean, deduplicated text transcript and timestamped cues from subtitles via `yt-dlp`.
pub async fn fetch_transcript(
    url: &str,
    lang: &str,
    proxy: Option<&str>,
    cfg: &MediaConfig,
) -> Result<MediaTranscript> {
    fetch_transcript_with_query(url, lang, None, proxy, cfg).await
}

/// Extract clean transcript plus timestamped cues, applying an optional cue query before the cue cap.
pub async fn fetch_transcript_with_query(
    url: &str,
    lang: &str,
    query: Option<&str>,
    proxy: Option<&str>,
    cfg: &MediaConfig,
) -> Result<MediaTranscript> {
    validate_media_url(url)?;
    let started = Instant::now();
    let sub_lang = if lang.trim().is_empty() {
        "en"
    } else {
        lang.trim()
    };
    let tmp_dir = std::env::temp_dir().join(format!(
        "lss-subs-{}-{}",
        std::process::id(),
        started.elapsed().as_nanos()
    ));
    tokio::fs::create_dir_all(&tmp_dir)
        .await
        .map_err(|e| LssError::Io {
            path: tmp_dir.display().to_string(),
            message: e.to_string(),
        })?;

    let out_tmpl = tmp_dir.join("sub.%(ext)s").display().to_string();
    let mut args = vec![
        "--skip-download".to_string(),
        "--write-subs".to_string(),
        "--write-auto-subs".to_string(),
        "--sub-langs".to_string(),
        format!("{sub_lang}.*,{sub_lang}"),
        "--sub-format".to_string(),
        "vtt/srt/best".to_string(),
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "-o".to_string(),
        out_tmpl,
    ];
    if let Some(p) = proxy {
        args.push("--proxy".to_string());
        args.push(p.to_string());
    }
    args.push("--".to_string());
    args.push(url.trim().to_string());

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let run_res = run_ytdlp(&cfg.ytdlp_bin, &arg_refs, cfg.timeout_secs.max(45)).await;

    let mut found_vtt: Option<String> = None;
    if let Ok(mut entries) = tokio::fs::read_dir(&tmp_dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let p = entry.path();
            if p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| matches!(e, "vtt" | "srt"))
                && let Ok(raw) = tokio::fs::read_to_string(&p).await
            {
                found_vtt = Some(raw);
                break;
            }
        }
    }
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;

    if found_vtt.is_none()
        && let Err(e) = run_res
    {
        return Err(e);
    }

    let raw_vtt = found_vtt.ok_or_else(|| LssError::Parse {
        source_name: "yt-dlp-subtitles".to_string(),
        message: format!("no subtitles or auto-captions found for language '{sub_lang}' at {url}"),
    })?;

    let cleaned = parse_vtt_to_clean_text(&raw_vtt);
    let line_count = cleaned.lines().count();
    let cues = parse_vtt_cues_matching(&raw_vtt, query);

    Ok(MediaTranscript {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        url: url.to_string(),
        language: sub_lang.to_string(),
        text: sanitize_external_text(&cleaned, 64_000),
        line_count,
        cues,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

const MAX_TRANSCRIPT_CUES: usize = 2_000;

/// Parse WebVTT / SRT subtitles into deduplicated, sanitized timestamped cues (ms edit points),
/// capped at `MAX_TRANSCRIPT_CUES`.
pub fn parse_vtt_cues(raw: &str) -> Vec<TranscriptCue> {
    parse_vtt_cues_matching(raw, None)
}

/// Parse WebVTT / SRT subtitles, optionally filtering cues by query BEFORE applying the cue cap.
pub fn parse_vtt_cues_matching(raw: &str, query: Option<&str>) -> Vec<TranscriptCue> {
    matching_captions(
        raw,
        query.unwrap_or_default(),
        512,
        true,
        MAX_TRANSCRIPT_CUES,
    )
}

// Keep malformed, missing and truncated blocks from joining two unrelated phrases.
fn matching_captions(
    raw: &str,
    query: &str,
    max_chars: usize,
    dedup: bool,
    limit: usize,
) -> Vec<TranscriptCue> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let terms = caption_tokens(query);
    let mut hits = Vec::new();
    let mut unordered = Vec::new();
    let mut recent = Vec::with_capacity(3);
    let mut previous = String::new();
    for block in normalized.split("\n\n") {
        if block.trim().is_empty()
            || (block.split_whitespace().next() == Some("NOTE") && !block.contains("-->"))
        {
            continue;
        }
        let Some((start_ms, end_ms, body)) = local::cue(block) else {
            recent.clear();
            continue;
        };
        let body = if dedup {
            body.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            body
        };
        let text = sanitize_external_text(&body, max_chars);
        if text.is_empty() {
            recent.clear();
            continue;
        }
        // Suppress repeated single results, but retain their actual timing for phrases.
        let duplicate = dedup && previous == text;
        if dedup {
            previous.clone_from(&text);
        }
        let complete = text == body;
        if !complete {
            recent.clear();
        }
        if recent.len() == 3 {
            recent.remove(0);
        }
        recent.push(TranscriptCue {
            start_ms,
            end_ms,
            text,
        });
        if let Some((hit, exact)) = match_ending_here(&recent, &terms, max_chars)
            && (!duplicate || hit.start_ms != start_ms)
        {
            if exact {
                hits.push(hit);
            } else if unordered.len() < limit {
                unordered.push(hit);
            }
            if hits.len() == limit {
                break;
            }
        }
        if !complete {
            recent.clear();
        }
    }
    hits.extend(unordered.into_iter().take(limit - hits.len()));
    hits
}

// Case conversion can expand a letter into multiple code points.
fn caption_tokens(text: &str) -> Vec<String> {
    local::words(text).map(str::to_lowercase).collect()
}

/// Preserve the all-words rule within a cue. Across cues, match only a
/// contiguous phrase that uses words from both ends of the window.
fn match_ending_here(
    cues: &[TranscriptCue],
    terms: &[String],
    max_chars: usize,
) -> Option<(TranscriptCue, bool)> {
    let last = cues.last()?;
    let words = caption_tokens(&last.text);
    let single = terms.iter().all(|term| words.contains(term));
    if terms.len() < 2 || (single && words.windows(terms.len()).any(|part| part == terms)) {
        return single.then(|| (last.clone(), true));
    }
    for n in 2..=cues.len().min(3) {
        let span = &cues[cues.len() - n..];
        let first = &span[0];
        let next = &span[1];
        if first.end_ms > next.start_ms
            || next.start_ms - first.end_ms > 1000
            || last.end_ms.checked_sub(first.start_ms)? > 15000
        {
            break;
        }
        let text = span
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if text.chars().count() > max_chars {
            break;
        }
        let tokens = caption_tokens(&text);
        let left = local::words(&first.text).count();
        let right = tokens.len().saturating_sub(words.len());
        if tokens
            .windows(terms.len())
            .take(left)
            .enumerate()
            .any(|(i, part)| i + terms.len() > right && part == terms)
        {
            return Some((
                TranscriptCue {
                    start_ms: first.start_ms,
                    end_ms: last.end_ms,
                    text,
                },
                true,
            ));
        }
    }
    single.then(|| (last.clone(), false))
}

// Detached cues cannot prove adjacency. Only join while parsing the original blocks.
/// Filter timestamped transcript cues by whole-word Unicode case-folded token match.
pub fn filter_transcript_cues(cues: &[TranscriptCue], query: &str) -> Vec<TranscriptCue> {
    let query_tokens: Vec<String> = local::words(query).map(str::to_lowercase).collect();
    if query_tokens.is_empty() {
        return cues.to_vec();
    }
    cues.iter()
        .filter(|cue| {
            let cue_tokens: Vec<String> = local::words(&cue.text).map(str::to_lowercase).collect();
            query_tokens.iter().all(|qt| cue_tokens.contains(qt))
        })
        .cloned()
        .collect()
}

/// Reject empty or option-like media URLs before touching disk or transport.
pub fn validate_media_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(LssError::InvalidUrl {
            url: url.to_string(),
            reason: "media URL must be non-empty and cannot start with '-'".to_string(),
        });
    }
    Ok(())
}

/// Resolve the output template for a full or clipped download so distinct clip windows never collide.
pub fn resolve_download_template(
    out_dir: &Path,
    filename: Option<&str>,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
) -> Result<String> {
    if let Some(name) = filename {
        Ok(safe_child_path(out_dir, name)?.display().to_string())
    } else if let (Some(start), Some(end)) = (start_ms, end_ms) {
        Ok(out_dir
            .join(format!("%(id)s_{start}-{end}ms.%(ext)s"))
            .display()
            .to_string())
    } else {
        Ok(out_dir.join("%(id)s.%(ext)s").display().to_string())
    }
}

/// Format an optional `[start_ms, end_ms)` clip window as a `yt-dlp --download-sections` argument.
pub fn download_section_arg(start_ms: Option<u64>, end_ms: Option<u64>) -> Result<Option<String>> {
    match (start_ms, end_ms) {
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err(LssError::InvalidArgument {
            field: "start_ms/end_ms".to_string(),
            message: "both --start-ms and --end-ms are required for clipped downloads".to_string(),
        }),
        (Some(start), Some(end)) if end <= start => Err(LssError::InvalidArgument {
            field: "end_ms".to_string(),
            message: "end_ms must be greater than start_ms".to_string(),
        }),
        (Some(start), Some(end)) => Ok(Some(format!(
            "*{}.{:03}-{}.{:03}",
            start / 1000,
            start % 1000,
            end / 1000,
            end % 1000
        ))),
    }
}

/// Build validated `yt-dlp` argv for downloading a full or clipped media asset.
pub fn build_download_args(
    url: &str,
    output_template: &str,
    audio_only: bool,
    proxy: Option<&str>,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
) -> Result<Vec<String>> {
    validate_media_url(url)?;
    let section = download_section_arg(start_ms, end_ms)?;
    let mut args = vec![
        "--no-warnings".to_string(),
        "--no-playlist".to_string(),
        "--print".to_string(),
        "after_move:filepath".to_string(),
        "-o".to_string(),
        output_template.to_string(),
    ];
    if let Some(p) = proxy {
        args.push("--proxy".to_string());
        args.push(p.to_string());
    }
    if audio_only {
        args.extend([
            "-x".to_string(),
            "--audio-format".to_string(),
            "wav".to_string(),
        ]);
    }
    if let Some(sec) = section {
        args.push("--download-sections".to_string());
        args.push(sec);
        args.push("--force-keyframes-at-cuts".to_string());
    }
    args.push("--".to_string());
    args.push(url.trim().to_string());
    Ok(args)
}

/// Convert WebVTT / SRT subtitle cues into clean deduplicated spoken lines.
pub fn parse_vtt_to_clean_text(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed == "WEBVTT"
            || trimmed.starts_with("Kind:")
            || trimmed.starts_with("Language:")
            || trimmed.starts_with("NOTE")
            || trimmed.contains("-->")
            || trimmed.chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        let stripped = crate::search::web::strip_simple_html_tags(trimmed);
        let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        if lines.last().is_some_and(|prev| prev == &collapsed) {
            continue;
        }
        lines.push(collapsed);
    }
    lines.join("\n")
}

/// Download a video or audio file into a sandboxed directory using yt-dlp (with optional Tor/proxy).
pub async fn download_media(
    url: &str,
    out_dir: &Path,
    filename: Option<&str>,
    audio_only: bool,
    cfg: &MediaConfig,
) -> Result<PathBuf> {
    download_media_with_proxy(url, out_dir, filename, audio_only, None, cfg).await
}

pub async fn download_media_with_proxy(
    url: &str,
    out_dir: &Path,
    filename: Option<&str>,
    audio_only: bool,
    proxy: Option<&str>,
    cfg: &MediaConfig,
) -> Result<PathBuf> {
    download_media_clipped(url, out_dir, filename, audio_only, proxy, None, None, cfg).await
}

#[allow(clippy::too_many_arguments)]
pub async fn download_media_clipped(
    url: &str,
    out_dir: &Path,
    filename: Option<&str>,
    audio_only: bool,
    proxy: Option<&str>,
    start_ms: Option<u64>,
    end_ms: Option<u64>,
    cfg: &MediaConfig,
) -> Result<PathBuf> {
    // Validate URL and clip bounds before touching the filesystem or invoking yt-dlp.
    validate_media_url(url)?;
    download_section_arg(start_ms, end_ms)?;
    let output_template = resolve_download_template(out_dir, filename, start_ms, end_ms)?;
    let args = build_download_args(url, &output_template, audio_only, proxy, start_ms, end_ms)?;
    tokio::fs::create_dir_all(out_dir)
        .await
        .map_err(|e| LssError::Io {
            path: out_dir.display().to_string(),
            message: e.to_string(),
        })?;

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

/// Direct Rumble video search parser (fast Rust HTML, zero browser, with host-filtered fallback).
pub async fn search_rumble(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://rumble.com/search/video?q={}",
        urlencoding_component(query)
    );
    if let Ok(resp) = client.get(&url).send().await
        && resp.status().is_success()
        && let Ok(html) = resp.text().await
    {
        let parsed = parse_rumble_html(&html, limit);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    let raw = search_ddg(client, &format!("rumble.com {query}"), limit * 2).await?;
    let mut hits: Vec<SearchHit> = raw
        .into_iter()
        .filter(|h| h.url.to_ascii_lowercase().contains("rumble.com"))
        .take(limit)
        .collect();
    for h in &mut hits {
        h.source = "rumble_index".to_string();
        h.category = "video".to_string();
    }
    Ok(hits)
}

pub fn parse_rumble_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let doc = Html::parse_document(html);
    let card_sel = Selector::parse("li.video-listing-entry, div.videostream").unwrap();
    let link_sel =
        Selector::parse("a.video-item--a, a.videostream__link, a[href$='.html']").unwrap();
    let title_sel = Selector::parse("h3.video-item--title, h3.thumbnail__title, h3").unwrap();
    let author_sel = Selector::parse("address, span.channel__name").unwrap();
    let dur_sel =
        Selector::parse("span.video-item--duration, div.videostream__status--duration").unwrap();

    let mut hits = Vec::new();
    for card in doc.select(&card_sel) {
        if hits.len() >= limit {
            break;
        }
        let Some(a) = card.select(&link_sel).next() else {
            continue;
        };
        let href = a.value().attr("href").unwrap_or("");
        let full_url = if href.starts_with("http") {
            href.to_string()
        } else if href.starts_with('/') {
            format!("https://rumble.com{href}")
        } else {
            continue;
        };
        let title = card
            .select(&title_sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let title = sanitize_external_text(title.trim(), 240);
        if title.is_empty() {
            continue;
        }
        let author = card
            .select(&author_sel)
            .next()
            .map(|e| e.text().collect::<Vec<_>>().join(" ").trim().to_string())
            .filter(|s| !s.is_empty());
        let dur = card
            .select(&dur_sel)
            .next()
            .and_then(|e| {
                e.value()
                    .attr("data-value")
                    .map(String::from)
                    .or_else(|| Some(e.text().collect::<String>().trim().to_string()))
            })
            .filter(|s| !s.is_empty());
        let mut meta = BTreeMap::new();
        if let Some(d) = dur {
            meta.insert("duration".to_string(), Value::from(d));
        }
        hits.push(SearchHit {
            title,
            url: full_url,
            snippet: format!(
                "Rumble video{}",
                author
                    .as_deref()
                    .map(|a| format!(" by {a}"))
                    .unwrap_or_default()
            ),
            source: "rumble".to_string(),
            category: "video".to_string(),
            published_at: None,
            author,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// Direct Twitch GraphQL channel & VOD search (inspect/download any result via `yt-dlp`).
pub async fn search_twitch(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    // Public Twitch web client ID used by twitch.tv's unauthenticated search box.
    const TWITCH_WEB_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
    let escaped = query.replace('\\', "\\\\").replace('"', "\\\"");
    let gql = serde_json::json!({
        "query": format!(
            "query {{ searchFor(userQuery: \"{escaped}\", platform: \"web\") {{ channels {{ items {{ login displayName description }} }} videos {{ items {{ id title lengthSeconds viewCount creator {{ login displayName }} }} }} }} }}"
        )
    });

    if let Ok(resp) = client
        .post("https://gql.twitch.tv/gql")
        .header("Client-Id", TWITCH_WEB_CLIENT_ID)
        .header("Accept", "application/json")
        .json(&gql)
        .send()
        .await
        && resp.status().is_success()
        && let Ok(val) = resp.json::<Value>().await
    {
        let parsed = parse_twitch_gql(&val, limit);
        if !parsed.is_empty() {
            return Ok(parsed);
        }
    }

    let raw = search_ddg(client, &format!("twitch.tv {query}"), limit * 2).await?;
    let mut hits: Vec<SearchHit> = raw
        .into_iter()
        .filter(|h| h.url.to_ascii_lowercase().contains("twitch.tv"))
        .take(limit)
        .collect();
    for h in &mut hits {
        h.source = "twitch".to_string();
        h.category = if h.url.contains("/videos/") || h.url.contains("/clip/") {
            "video".to_string()
        } else {
            "livestream_channel".to_string()
        };
    }
    Ok(hits)
}

pub fn parse_twitch_gql(val: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(videos) = val
        .pointer("/data/searchFor/videos/items")
        .and_then(|v| v.as_array())
    {
        for v in videos {
            if hits.len() >= limit {
                break;
            }
            let Some(id) = v.get("id").and_then(|x| x.as_str()) else {
                continue;
            };
            let title = v.get("title").and_then(|x| x.as_str()).unwrap_or(id);
            let creator = v
                .pointer("/creator/login")
                .and_then(|x| x.as_str())
                .map(String::from);
            let mut meta = BTreeMap::new();
            if let Some(secs) = v.get("lengthSeconds").and_then(|x| x.as_u64()) {
                meta.insert("duration_secs".to_string(), Value::from(secs));
            }
            if let Some(views) = v.get("viewCount").and_then(|x| x.as_u64()) {
                meta.insert("view_count".to_string(), Value::from(views));
            }
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: format!("https://www.twitch.tv/videos/{id}"),
                snippet: format!(
                    "Twitch VOD{}",
                    creator
                        .as_deref()
                        .map(|c| format!(" by {c}"))
                        .unwrap_or_default()
                ),
                source: "twitch".to_string(),
                category: "video".to_string(),
                published_at: None,
                author: creator,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    if let Some(channels) = val
        .pointer("/data/searchFor/channels/items")
        .and_then(|v| v.as_array())
    {
        for ch in channels {
            if hits.len() >= limit {
                break;
            }
            let Some(login) = ch.get("login").and_then(|x| x.as_str()) else {
                continue;
            };
            let display = ch
                .get("displayName")
                .and_then(|x| x.as_str())
                .unwrap_or(login);
            let desc = ch
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("Twitch channel");
            hits.push(SearchHit {
                title: sanitize_external_text(display, 180),
                url: format!("https://www.twitch.tv/{login}"),
                snippet: sanitize_external_text(desc, 400),
                source: "twitch".to_string(),
                category: "livestream_channel".to_string(),
                published_at: None,
                author: Some(login.to_string()),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    hits
}

/// Odysee / LBRY Lighthouse public JSON search API (blazingly fast, zero key).
pub async fn search_odysee(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://lighthouse.odysee.tv/search?s={}&size={}&from=0&claimType=file&mediaType=video",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "odysee".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "odysee".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "odysee".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(arr) = val.as_array() {
        for item in arr.iter().take(limit) {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let claim_id = item.get("claimId").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() || claim_id.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                title: sanitize_external_text(&name.replace('-', " "), 240),
                url: format!("https://odysee.com/{name}:{claim_id}"),
                snippet: format!("Odysee video claim ({name})"),
                source: "odysee".to_string(),
                category: "video".to_string(),
                published_at: None,
                author: None,
                score: 0.0,
                decisions: BTreeMap::new(),
                meta: BTreeMap::new(),
            });
        }
    }
    Ok(hits)
}

/// Public podcast directory search (iTunes Search API) returning direct RSS feed URLs.
pub async fn search_podcasts(client: &Client, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
    let url = format!(
        "https://itunes.apple.com/search?media=podcast&term={}&limit={}",
        urlencoding_component(query),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "podcasts".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "podcasts".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "podcasts".to_string(),
        message: e.to_string(),
    })?;
    let mut hits = Vec::new();
    if let Some(results) = val.get("results").and_then(|v| v.as_array()) {
        for item in results.iter().take(limit) {
            let title = item
                .get("collectionName")
                .or_else(|| item.get("trackName"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let feed = item.get("feedUrl").and_then(|v| v.as_str());
            let page = item
                .get("collectionViewUrl")
                .and_then(|v| v.as_str())
                .or(feed)
                .unwrap_or("");
            if title.is_empty() || page.is_empty() {
                continue;
            }
            let mut meta = BTreeMap::new();
            if let Some(f) = feed {
                meta.insert("rss_feed_url".to_string(), Value::from(f));
            }
            if let Some(cnt) = item.get("trackCount").and_then(|v| v.as_u64()) {
                meta.insert("episode_count".to_string(), Value::from(cnt));
            }
            hits.push(SearchHit {
                title: sanitize_external_text(title, 240),
                url: feed.unwrap_or(page).to_string(),
                snippet: format!(
                    "Podcast by {} ({} episodes)",
                    item.get("artistName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown"),
                    item.get("trackCount").and_then(|v| v.as_u64()).unwrap_or(0)
                ),
                source: "podcasts".to_string(),
                category: "podcast".to_string(),
                published_at: item
                    .get("releaseDate")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                author: item
                    .get("artistName")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                score: 0.0,
                decisions: BTreeMap::new(),
                meta,
            });
        }
    }
    Ok(hits)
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
        subtitle_langs.extend(subs.keys().take(12).cloned());
    }
    let mut auto_caption_langs = Vec::new();
    if let Some(subs) = val.get("automatic_captions").and_then(|v| v.as_object()) {
        auto_caption_langs.extend(subs.keys().take(12).cloned());
    }

    let mut chapters = Vec::new();
    if let Some(arr) = val.get("chapters").and_then(|v| v.as_array()) {
        for c in arr.iter().take(40) {
            if let (Some(t), Some(s), Some(e)) = (
                c.get("title").and_then(|v| v.as_str()),
                c.get("start_time").and_then(|v| v.as_f64()),
                c.get("end_time").and_then(|v| v.as_f64()),
            ) {
                chapters.push(MediaChapter {
                    title: sanitize_external_text(t, 140),
                    start_time: s,
                    end_time: e,
                });
            }
        }
    }

    let mut tags = Vec::new();
    if let Some(arr) = val.get("tags").and_then(|v| v.as_array()) {
        for t in arr.iter().filter_map(|v| v.as_str()).take(15) {
            tags.push(sanitize_external_text(t, 60));
        }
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
        like_count: val.get("like_count").and_then(|v| v.as_u64()),
        is_live: val.get("is_live").and_then(|v| v.as_bool()),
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
        auto_caption_langs,
        chapters,
        tags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_and_deduplicates_vtt_captions() {
        let vtt = "WEBVTT\nKind: captions\nLanguage: en\n\n00:00:01.000 --> 00:00:03.000\n<c>Hello</c> world\n\n00:00:03.000 --> 00:00:05.000\nHello world\n\n00:00:05.000 --> 00:00:07.000\nRust is fast.\n";
        assert_eq!(parse_vtt_to_clean_text(vtt), "Hello world\nRust is fast.");
    }

    #[test]
    fn parses_timestamped_vtt_and_srt_cues_with_dedup_and_filtering() {
        let srt = "1\r\n00:00:01,250 --> 00:00:03,500\r\n<b>Seek first</b> the kingdom\r\n\r\n2\r\n00:00:03,500 --> 00:00:05,000\r\nSeek first the kingdom\r\n\r\n3\r\n00:01:02,000 --> 00:01:05,750\r\nÜber alle Dinge said again\r\n";
        let cues = parse_vtt_cues(srt);
        assert_eq!(
            cues,
            vec![
                TranscriptCue {
                    start_ms: 1_250,
                    end_ms: 3_500,
                    text: "Seek first the kingdom".to_string(),
                },
                TranscriptCue {
                    start_ms: 62_000,
                    end_ms: 65_750,
                    text: "Über alle Dinge said again".to_string(),
                },
            ]
        );
        let hits = filter_transcript_cues(&cues, "kingdom seek");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].start_ms, 1_250);
        // Whole-word matching: short tokens must not match substrings inside longer words.
        assert!(filter_transcript_cues(&cues, "king").is_empty());
        assert!(filter_transcript_cues(&cues, "AI").is_empty());
        // Unicode case folding matches non-ASCII terms.
        let unicode_hits = filter_transcript_cues(&cues, "über");
        assert_eq!(unicode_hits.len(), 1);
        assert_eq!(unicode_hits[0].start_ms, 62_000);
        assert_eq!(filter_transcript_cues(&cues, "   ").len(), 2);

        // WebVTT with headers, cue settings, and inline timestamp/class tags.
        let vtt = "WEBVTT\nKind: captions\nLanguage: en\n\n00:00:01.000 --> 00:00:03.250 align:start position:0%\n<00:00:01.200><c>Hello</c> world\n\n00:00:04.000 --> 00:00:06.000\nSecond cue\n";
        let vtt_cues = parse_vtt_cues(vtt);
        assert_eq!(vtt_cues.len(), 2);
        assert_eq!(vtt_cues[0].text, "Hello world");
        assert_eq!((vtt_cues[0].start_ms, vtt_cues[0].end_ms), (1_000, 3_250));
    }

    #[test]
    fn spoken_phrase_requires_adjacent_words_and_bounded_time() {
        let raw = "00:01.111 --> 00:03.000\nhear Über\n\n00:04.000 --> 00:05.000\nalle\n\n00:05.001 --> 00:16.111\nDinge now";
        let find = |v: &str| parse_vtt_cues_matching(v, Some("über alle dinge"));
        let hits = find(raw);
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].start_ms, hits[0].end_ms), (1111, 16111));
        for bad in [
            raw.replace("04.000", "04.001"),
            raw.replace("16.111", "16.112"),
            raw.replace("04.000", "00.020"),
            raw.replace("alle", "alle extra"),
            raw.replace("alle", "alle\n\nbroken"),
            raw.replace("Dinge", "Dingen"),
        ] {
            assert!(find(&bad).is_empty());
        }
        let four = "00:01.000 --> 00:02.000\na\n\n00:02.000 --> 00:03.000\nb\n\n00:03.000 --> 00:04.000\nc\n\n00:04.000 --> 00:05.000\nd";
        assert!(parse_vtt_cues_matching(four, Some("a b c d")).is_empty());
    }

    #[test]
    fn preserve_phrase_timing_across_repeats_and_extra_blank_lines() {
        let pair = "00:01.000 --> 00:02.000\nocean\n\n00:02.000 --> 00:03.000\nspray";
        for input in [
            format!("00:00.000 --> 00:01.000\nocean\n\n{pair}"),
            format!("{pair} from the ocean"),
            pair.replace("\n\n", "\n\n\n\n"),
        ] {
            let hits = parse_vtt_cues_matching(&input, Some("ocean spray"));
            assert_eq!(hits.len(), 1);
            assert_eq!((hits[0].start_ms, hits[0].end_ms), (1000, 3000));
        }
        let broken = pair.replace("\n\n", "\n\nbroken\n\n");
        assert!(filter_transcript_cues(&parse_vtt_cues(&broken), "ocean spray").is_empty());
        let city = pair.replace("ocean", "İstanbul");
        assert_eq!(
            matching_captions(&city, "İstanbul", 1024, false, 2).len(),
            1
        );
    }

    #[test]
    fn exact_spans_precede_unordered_hits_and_ignore_editor_notes() {
        let raw = "00:00.000 --> 00:01.000\nspray ocean\n\nNOTE editor comment\n\n00:01.000 --> 00:02.000\nspray";
        let hit = &matching_captions(raw, "ocean spray", 1024, false, 1)[0];
        assert_eq!((hit.start_ms, hit.end_ms), (0, 2000));
        let mut long = String::new();
        for i in 0..MAX_TRANSCRIPT_CUES {
            long.push_str(&format!("00:00.000 --> 00:01.000\nspray ocean {i}\n\n"));
        }
        long.push_str(raw);
        let result = parse_vtt_cues_matching(&long, Some("ocean spray"));
        assert_eq!(result.len(), MAX_TRANSCRIPT_CUES);
        assert_eq!(result[0].end_ms, 2000);
        let city = "00:00.000 --> 00:01.000\nİstanbul";
        for (q, count) in [("stanbul", 0), ("İstanbul", 1)] {
            assert_eq!(parse_vtt_cues_matching(city, Some(q)).len(), count);
            assert_eq!(
                filter_transcript_cues(&parse_vtt_cues(city), q).len(),
                count
            );
        }
    }

    #[test]
    fn filters_long_transcripts_before_enforcing_cue_cap() {
        let mut vtt = String::from("WEBVTT\n\n");
        for i in 0..2_005u64 {
            let start = i * 2;
            let end = start + 1;
            let h = start / 3600;
            let m = (start % 3600) / 60;
            let s = start % 60;
            let eh = end / 3600;
            let em = (end % 3600) / 60;
            let es = end % 60;
            let line = if i == 2_004 {
                "final golden needle".to_string()
            } else {
                format!("filler cue number {i}")
            };
            vtt.push_str(&format!(
                "{h:02}:{m:02}:{s:02}.000 --> {eh:02}:{em:02}:{es:02}.000\n{line}\n\n"
            ));
        }
        assert_eq!(parse_vtt_cues(&vtt).len(), MAX_TRANSCRIPT_CUES);
        let late_hits = parse_vtt_cues_matching(&vtt, Some("golden needle"));
        assert_eq!(late_hits.len(), 1);
        assert_eq!(late_hits[0].text, "final golden needle");
        let split = parse_vtt_cues_matching(&vtt, Some("2003 final golden"));
        assert_eq!((split[0].start_ms, split[0].end_ms), (4_006_000, 4_009_000));
    }

    #[test]
    fn validates_and_formats_clipped_download_args() {
        assert_eq!(download_section_arg(None, None).unwrap(), None);
        assert_eq!(
            download_section_arg(Some(1_250), Some(65_005)).unwrap(),
            Some("*1.250-65.005".to_string())
        );
        assert!(download_section_arg(Some(1_000), None).is_err());
        assert!(download_section_arg(None, Some(2_000)).is_err());
        assert!(download_section_arg(Some(2_000), Some(2_000)).is_err());
        assert!(download_section_arg(Some(3_000), Some(1_000)).is_err());

        // Distinct default templates prevent yt-dlp from skipping a second clip window on the same video ID.
        let out_dir = Path::new("/tmp/clips");
        let full_tmpl = resolve_download_template(out_dir, None, None, None).unwrap();
        let clip1_tmpl =
            resolve_download_template(out_dir, None, Some(5_000), Some(15_000)).unwrap();
        let clip2_tmpl =
            resolve_download_template(out_dir, None, Some(60_000), Some(70_000)).unwrap();
        assert_ne!(full_tmpl, clip1_tmpl);
        assert_ne!(clip1_tmpl, clip2_tmpl);
        assert!(clip1_tmpl.ends_with("%(id)s_5000-15000ms.%(ext)s"));

        // Unclipped downloads omit --download-sections and --force-keyframes-at-cuts.
        let unclipped = build_download_args(
            "https://example.com/watch?v=1",
            &full_tmpl,
            false,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(!unclipped.contains(&"--download-sections".to_string()));
        assert!(!unclipped.contains(&"--force-keyframes-at-cuts".to_string()));

        let args = build_download_args(
            "https://example.com/watch?v=1",
            &clip1_tmpl,
            true,
            None,
            Some(5_000),
            Some(12_500),
        )
        .unwrap();
        assert!(
            args.windows(2)
                .any(|w| w == ["--download-sections", "*5.000-12.500"])
        );
        assert!(args.contains(&"--force-keyframes-at-cuts".to_string()));
        assert!(
            args.windows(2)
                .any(|w| w == ["--", "https://example.com/watch?v=1"])
        );

        assert!(build_download_args("--exec=id", &full_tmpl, false, None, None, None).is_err());
        assert!(build_download_args("  --exec=id", &full_tmpl, false, None, None, None).is_err());
    }

    #[tokio::test]
    async fn invalid_url_fails_before_creating_out_dir() {
        let missing =
            std::env::temp_dir().join(format!("lss-invalid-url-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing);
        let cfg = MediaConfig::default();
        let err =
            download_media_clipped("--exec=id", &missing, None, false, None, None, None, &cfg)
                .await
                .unwrap_err();
        assert_eq!(err.code(), "invalid_url");
        assert!(!missing.exists());

        let tr_err =
            fetch_transcript_with_query("--batch-file=/etc/passwd", "en", Some("-20%"), None, &cfg)
                .await
                .unwrap_err();
        assert_eq!(tr_err.code(), "invalid_url");
    }
}

use super::{Hit, kind, text_matches, visual::decode};
use crate::{config::Config, error::Result, liquid::DecisionQuestion};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, RequestBuilder, Url, redirect};
use serde_json::{Value, json};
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
        let (data, log) = decode(bin, path, &args, 1048576, until).await?;
        let mut bytes = &data[..];
        for line in log.lines().take(4) {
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
                    ..hit()
                },
                jpeg.to_vec(),
            ));
        }
        if !bytes.is_empty() {
            return None;
        }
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
        let (field, mime) = if hit.kind == "audio" {
            ("files", "audio/wav")
        } else {
            ("images", "image/jpeg")
        };
        let body = json!({"state":null,(field):[format!("data:{mime};base64,{}",STANDARD.encode(data))],
            "questions":{"match":DecisionQuestion::noul(format!("Does this sample match the description: {query}?"))}});
        sent += 1;
        let Ok(Some(raw)) = timeout_at(until, read(client.post(url.clone()).json(&body))).await
        else {
            continue;
        };
        let answer = &raw["answers"]["match"];
        if let Some(p) = answer["noul"]
            .as_f64()
            .filter(|_| answer["type"] == "noul")
            .filter(|p| (0.0..=1.0).contains(p))
        {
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

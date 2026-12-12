use super::{Hit, invalid, visual::decode};
use crate::error::Result;
use std::path::{Path, PathBuf};
use tokio::time::Instant;

const HZ: usize = 48000;
const MAX: usize = 60 * HZ;

async fn pcm(bin: &str, path: &Path, samples: usize, until: Instant) -> Option<Vec<i16>> {
    let (bytes, _) = decode(
        bin,
        path,
        &[
            "-map",
            "0:a:0",
            "-af",
            &format!("aresample={HZ},atrim=end_sample={samples}"),
            "-ac",
            "1",
            "-ar",
            &HZ.to_string(),
            "-f",
            "s16le",
        ],
        samples * 2,
        until,
    )
    .await?;
    Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(i16::from_le_bytes)
            .collect(),
    )
}

// Pearson correlation ignores constant offsets and positive gain changes.
fn correlation(pairs: impl Iterator<Item = (i16, i16)>) -> f64 {
    let (mut x, mut y, mut xy, mut xx, mut yy, mut n) = (0., 0., 0., 0., 0., 0.);
    for (a, b) in pairs {
        let (a, b) = (f64::from(a), f64::from(b));
        x += a;
        y += b;
        xy += a * b;
        xx += a * a;
        yy += b * b;
        n += 1.;
    }
    let (vx, vy) = (xx - x * x / n, yy - y * y / n);
    if vx <= 0. || vy <= 0. {
        return 0.;
    }
    ((xy - x * y / n) / (vx * vy).sqrt()).min(1.)
}

fn locate(reference: &[i16], recording: &[i16], until: Instant) -> Result<Option<(usize, f64)>> {
    if recording.len() < reference.len() || recording.iter().all(|&x| x == recording[0]) {
        return Ok(None);
    }
    // Preserve the grid of 48 kHz editing sources. Include both extrema so
    // repeated peaks cannot hide quieter variations between them.
    let stride = reference.len().div_ceil(16);
    let mut probes = vec![0, reference.len() - 1];
    for (i, chunk) in reference.chunks(stride).enumerate() {
        let start = i * stride;
        let indices = chunk.iter().enumerate();
        probes.push(start + indices.clone().min_by_key(|&(_, x)| x).unwrap().0);
        probes.push(start + indices.max_by_key(|&(_, x)| x).unwrap().0);
        probes.push(start + chunk.len() / 2);
    }
    let mut choices: Vec<(f64, usize)> = Vec::with_capacity(33);
    for (offset, window) in recording.windows(reference.len()).enumerate() {
        if offset % 4096 == 0 && Instant::now() >= until {
            return Err(invalid("audio search exceeded time budget"));
        }
        let score = correlation(probes.iter().map(|&i| (reference[i], window[i])));
        if score >= 0.85 && (choices.len() < 32 || choices[31].0 < score) {
            let index = choices.partition_point(|&(s, _)| s >= score);
            choices.insert(index, (score, offset));
            choices.truncate(32);
        }
    }
    let mut best = None;
    for (_, offset) in choices {
        if Instant::now() >= until {
            return Err(invalid("audio search exceeded time budget"));
        }
        let score = correlation(
            reference
                .iter()
                .copied()
                .zip(recording[offset..].iter().copied()),
        );
        if score >= 0.95 && best.is_none_or(|(_, prev)| score > prev) {
            best = Some((offset, score));
        }
    }
    if Instant::now() >= until {
        return Err(invalid("audio search exceeded time budget"));
    }
    Ok(best)
}

pub(super) async fn search(
    query: &Path,
    paths: &[PathBuf],
    kinds: Vec<&'static str>,
    limit: usize,
    bin: &str,
    until: Instant,
) -> Result<(Vec<Hit>, Vec<String>)> {
    let reference = pcm(bin, query, 5 * HZ + 1, until)
        .await
        .ok_or_else(|| invalid("cannot decode audio reference. Check ffmpeg and input"))?;
    if !valid(&reference) {
        return Err(invalid(
            "expected a non-silent audio reference of 0.25 to 5 seconds",
        ));
    }
    let mut hits = vec![];
    let mut warnings = vec![];
    let mut seen = std::collections::HashSet::new();
    for (i, (path, kind)) in paths.iter().zip(kinds).enumerate() {
        let id = super::identity(path).ok_or_else(|| invalid("cannot resolve local file"))?;
        if seen.contains(&id) {
            continue;
        }
        if Instant::now() >= until {
            warnings.push("Search stopped at the time limit".into());
            break;
        }
        if kind != "audio" {
            warnings.push(format!("Input {i} is not an audio file"));
            continue;
        }
        let Some(samples) = pcm(bin, path, MAX + 1, until).await else {
            warnings.push(format!("Input {i} could not be decoded within budget"));
            continue;
        };
        seen.insert(id);
        if samples.len() > MAX {
            warnings.push(format!("Input {i} limited to 60 seconds"));
        }
        let Ok(found) = locate(&reference, &samples[..MAX.min(samples.len())], until) else {
            warnings.push("Search stopped at the time limit".into());
            break;
        };
        if let Some((offset, score)) = found {
            let ms = |n: usize| Some(((n * 1000 + HZ / 2) / HZ) as u64);
            hits.push(Hit {
                start_ms: ms(offset),
                end_ms: ms(offset + reference.len()),
                similarity: Some(score),
                ..Hit::measured(path, kind, "48 kHz mono waveform correlation")
            });
        }
    }
    hits.sort_by(|a, b| b.similarity.partial_cmp(&a.similarity).unwrap());
    hits.truncate(limit);
    Ok((hits, warnings))
}

fn valid(samples: &[i16]) -> bool {
    (HZ / 4..=5 * HZ).contains(&samples.len()) && samples.iter().any(|v| *v != samples[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_silence_and_gain() {
        let samples: Vec<i16> = (0..5 * HZ + 1).map(|i| ((i * 131) % 211) as i16).collect();
        for n in [HZ / 4 - 1, HZ / 4, 5 * HZ, 5 * HZ + 1] {
            assert_eq!(valid(&samples[..n]), n == HZ / 4 || n == 5 * HZ);
        }
        assert!(!valid(&[0; HZ / 4]));
        let mut recording = vec![0; 1234];
        recording.extend(samples[..2000].iter().map(|v| 2 * v));
        let until = Instant::now() + std::time::Duration::from_secs(5);
        assert_eq!(
            locate(&samples[..2000], &recording, until)
                .unwrap()
                .unwrap()
                .0,
            1234
        );
        assert!(
            locate(&samples[..2000], &[0; 2500], until)
                .unwrap()
                .is_none()
        );
    }
}

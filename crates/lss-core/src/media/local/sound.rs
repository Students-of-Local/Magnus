use super::{Hit, invalid, visual::decode_window};
use crate::error::Result;
use std::path::{Path, PathBuf};
use tokio::time::Instant;

const HZ: usize = 48000;
const MAX: usize = 60 * HZ;

type Frame = [i16; 2];

async fn pcm(
    bin: &str,
    path: &Path,
    samples: usize,
    start_ms: u32,
    until: Instant,
) -> Option<Vec<Frame>> {
    // Every millisecond is exactly 48 samples on the resampled timeline.
    let lo = u64::from(start_ms) * (HZ / 1000) as u64;
    let hi = lo + samples as u64;
    let (bytes, _) = decode_window(
        bin,
        path,
        &[
            "-map",
            "0:a:0",
            "-af",
            &format!("aresample={HZ},atrim=start_sample={lo}:end_sample={hi}"),
            "-ac",
            "2",
            "-ar",
            &HZ.to_string(),
            "-f",
            "s16le",
        ],
        samples * 4,
        until,
        start_ms != 0,
    )
    .await?;
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[a, b, c, d]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])])
            .collect(),
    )
}

type Complex = (f64, f64);

fn mul((a, b): Complex, (c, d): Complex) -> Complex {
    (a * c - b * d, a * d + b * c)
}

// In-place radix-2 transform. The caller folds inverse scaling into normalization.
fn fft(buf: &mut [Complex], sign: f64) {
    let bits = buf.len().ilog2();
    for i in 0..buf.len() {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            buf.swap(i, j);
        }
    }
    for stage in 1..=bits {
        let size = 1 << stage;
        let (s, c) = (sign * std::f64::consts::TAU / size as f64).sin_cos();
        for block in buf.chunks_exact_mut(size) {
            let (left, right) = block.split_at_mut(size / 2);
            let mut w = (1., 0.);
            for (a, b) in left.iter_mut().zip(right) {
                let t = mul(w, *b);
                *b = (a.0 - t.0, a.1 - t.1);
                *a = (a.0 + t.0, a.1 + t.1);
                w = mul(w, (c, s));
            }
        }
    }
}

fn locate(query: &[Frame], source: &[Frame], until: Instant) -> Result<Option<(usize, f64)>> {
    let m = query.len();
    if source.len() < m {
        return Ok(None);
    }
    // Overlap-save correlation gives a whole-waveform score at every offset.
    let n = m as f64;
    let size = (m * 2).next_power_of_two();
    let mean = |ch: usize| query.iter().map(|x| f64::from(x[ch])).sum::<f64>() / n;
    let (left, right) = (mean(0), mean(1));
    let inner = |(l, r): Complex, (x, y): Complex| l * x + r * y;
    // Packing channels as a complex pair and conjugating the query
    // sums the two channel correlations without cancelling opposite phases.
    let mut kernel = vec![(0., 0.); size];
    let mut energy = 0.;
    for (v, &x) in kernel.iter_mut().zip(query.iter().rev()) {
        *v = (f64::from(x[0]) - left, right - f64::from(x[1]));
        energy += inner(*v, *v);
    }
    fft(&mut kernel, 1.);
    let scale = size as f64 * energy.sqrt();
    let mut buf = vec![(0., 0.); size];
    let mut best = None;
    for start in (0..=source.len() - m).step_by(size - m) {
        if Instant::now() >= until {
            break;
        }
        let data = &source[start..source.len().min(start + size)];
        if data.iter().all(|&x| x == data[0]) {
            continue;
        }
        let at = |i: usize| (f64::from(data[i][0]), f64::from(data[i][1]));
        buf.fill((0., 0.));
        for (i, v) in buf[..data.len()].iter_mut().enumerate() {
            *v = at(i);
        }
        fft(&mut buf, 1.);
        for (v, &k) in buf.iter_mut().zip(&kernel) {
            *v = mul(*v, k);
        }
        fft(&mut buf, -1.);
        let (mut sum, mut squares, mut cross) = ((0., 0.), 0., 0.);
        let (mut prev, mut norm) = (0., 0.);
        for (i, &(dot, _)) in buf[..data.len()].iter().enumerate() {
            let x = at(i);
            let old = if i < m { (0., 0.) } else { at(i - m) };
            let prior_sum = sum;
            sum.0 += x.0 - old.0;
            sum.1 += x.1 - old.1;
            squares += inner(x, x) - inner(old, old);
            if i > 0 {
                cross += inner(x, at(i - 1));
            }
            if i + 1 < m {
                continue;
            }
            let next = (squares - inner(sum, sum) / n).max(0.).sqrt();
            let current = if next > 0. { dot / (scale * next) } else { 0. };
            let mut score = current;
            // Maximize correlation over linear blends of neighboring windows.
            // The projection lies between samples only when both weights are positive.
            if norm > 0. && next > 0. {
                let r: f64 = (cross - inner(prior_sum, sum) / n) / (norm * next);
                if r.abs() < 1. - 1e-10 && current > r * prev && prev > r * current {
                    score = ((prev * prev + current * current - 2. * r * prev * current)
                        / (1. - r * r))
                        .sqrt();
                }
            }
            if i >= m {
                cross -= inner(old, at(i - m + 1));
            }
            if score >= 0.95 && best.is_none_or(|(_, old)| score > old + 1e-9) {
                let index = start + i + 1 - m - usize::from(prev > current);
                best = Some((index, score.min(1.)));
            }
            (prev, norm) = (current, next);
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
    offset_ms: Option<u32>,
) -> Result<(Vec<Hit>, Vec<String>)> {
    let start_ms = offset_ms.unwrap_or_default();
    let reference = pcm(bin, query, 5 * HZ + 1, 0, until)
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
        let Some(samples) = pcm(bin, path, MAX + 1, start_ms, until).await else {
            warnings.push(format!("Input {i} could not be decoded within budget"));
            continue;
        };
        seen.insert(id);
        if offset_ms.is_some() && samples.len() < reference.len() {
            warnings.push(format!("Input {i} ends before the excerpt fits"));
            continue;
        }
        if samples.len() > MAX {
            warnings.push(format!("Input {i} limited to 60 seconds"));
        }
        let Ok(found) = locate(&reference, &samples[..MAX.min(samples.len())], until) else {
            warnings.push("Search stopped at the time limit".into());
            break;
        };
        if let Some((offset, score)) = found {
            let ms = |n: usize| Some(u64::from(start_ms) + ((n * 1000 + HZ / 2) / HZ) as u64);
            hits.push(Hit {
                start_ms: ms(offset),
                end_ms: ms(offset + reference.len()),
                similarity: Some(score),
                ..Hit::measured(path, kind, "48 kHz stereo waveform correlation")
            });
        }
    }
    hits.sort_by(|a, b| b.similarity.partial_cmp(&a.similarity).unwrap());
    hits.truncate(limit);
    Ok((hits, warnings))
}

fn valid(samples: &[Frame]) -> bool {
    (HZ / 4..=5 * HZ).contains(&samples.len()) && samples.iter().any(|v| *v != samples[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_silence_and_gain() {
        let samples: Vec<Frame> = (0..=5 * HZ).map(|i| [(i % 211) as i16; 2]).collect();
        for n in [HZ / 4 - 1, HZ / 4, 5 * HZ, 5 * HZ + 1] {
            assert_eq!(valid(&samples[..n]), n == HZ / 4 || n == 5 * HZ);
        }
        assert!(!valid(&[[0; 2]; HZ / 4]));
        let mut recording = vec![[0; 2]; 1234];
        recording.extend(samples[..2000].iter().map(|v| [2 * v[0]; 2]));
        let until = Instant::now() + std::time::Duration::from_secs(5);
        assert_eq!(
            locate(&samples[..2000], &recording, until)
                .unwrap()
                .unwrap()
                .0,
            1234
        );
        assert!(
            locate(&samples[..2000], &[[0; 2]; 2500], until)
                .unwrap()
                .is_none()
        );
    }
}

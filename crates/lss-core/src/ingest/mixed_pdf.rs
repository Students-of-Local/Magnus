//! A text layer on one page says nothing about the rest of the PDF.
use super::{MAX_TEXT_CHARS, structure_messy_text};
use crate::config::OcrConfig;
use crate::security::sanitize_external_text;
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::{Instant, timeout_at},
};

const PAGE_LIMIT: usize = 8;
pub(super) const BUDGET: Duration = Duration::from_secs(30);

pub(super) fn has_native_text(raw: &str) -> bool {
    // A short native cover must never send its scanned neighbors to a model.
    let text = raw.trim();
    !text.is_empty()
        && (text.len() >= 40 || raw.split_terminator('\x0c').any(|p| p.trim().is_empty()))
}

pub(super) fn fallback_config(mapped: Option<&str>, pure: &str, config: &OcrConfig) -> OcrConfig {
    if mapped.is_some_and(|s| s.contains('\x0c') && s.trim().is_empty()) && pure.trim().is_empty() {
        config.clone()
    } else {
        OcrConfig::default()
    }
}

fn native(mut raw: String) -> String {
    raw.retain(|c| c != '\x0c');
    structure_messy_text(&raw)
}

// One deadline covers rendering, recognition and both pipes. No temporary files,
// shell, model endpoint or per-page copy of the PDF. A dropped child is killed.
async fn pipe(cmd: &mut Command, input: &[u8], cap: usize) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let mut stdout = child.stdout.take()?.take(cap as u64 + 1);
    let mut output = Vec::new();
    let write = async move { stdin.write_all(input).await };
    let read = async {
        stdout.read_to_end(&mut output).await?;
        if output.len() > cap {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(())
    };
    let (_, _, status) = tokio::try_join!(write, read, child.wait()).ok()?;
    status.success().then_some(output)
}

pub(super) async fn read_page(pdf: &[u8], page: usize) -> Option<String> {
    let n = page.to_string();
    // PGM is one byte per pixel and avoids PNG compression in between tools.
    let pixels = pipe(
        Command::new("pdftoppm").args([
            "-singlefile",
            "-gray",
            "-scale-to",
            "2048",
            "-f",
            &n,
            "-l",
            &n,
            "-",
        ]),
        pdf,
        2048 * 2048 + 1024,
    )
    .await?;
    let text = pipe(
        crate::ocr::tesseract_command().env("OMP_THREAD_LIMIT", "1"),
        &pixels,
        128 * 1024,
    )
    .await?;
    String::from_utf8(text).ok()
}

pub(super) async fn recover<F: Future<Output = Option<String>>>(
    raw: String,
    budget: Duration,
    meta: &mut BTreeMap<String, Value>,
    read: impl Fn(usize) -> F,
) -> String {
    let pages = || {
        raw.split_terminator('\x0c')
            .enumerate()
            .map(|(i, p)| (i + 1, p.trim()))
    };
    let mut gaps = pages().filter_map(|(n, p)| p.is_empty().then_some(n));
    let selected: Vec<_> = gaps.by_ref().take(PAGE_LIMIT).collect();
    if selected.is_empty() {
        return native(raw);
    }
    let deadline = Instant::now() + budget;
    let mut tasks = stream::iter(selected.iter().copied())
        .map(|n| {
            let future = read(n);
            async move { (n, future.await) }
        })
        .buffer_unordered(2);
    let mut scans = BTreeMap::new();
    while Instant::now() < deadline
        && let Ok(Some((n, result))) = timeout_at(deadline, tasks.next()).await
    {
        if let Some(text) = result {
            let cleaned = sanitize_external_text(&text, 128 * 1024);
            if !cleaned.trim().is_empty() {
                scans.insert(n, cleaned);
            }
        }
    }
    drop(tasks);
    let mut output = String::new();
    if !scans.is_empty() {
        for (n, page) in pages() {
            let body = scans.get(&n).map_or(page, String::as_str);
            if body.is_empty() {
                continue;
            }
            output.push_str(&format!("## Page {n}\n\n"));
            output.push_str(&structure_messy_text(body));
            output.push_str("\n\n");
            // Never displace native text at the ingestion limit.
            if output.len() > MAX_TEXT_CHARS {
                scans.clear();
                break;
            }
        }
    }
    meta.insert(
        "pdf_ocr".into(),
        json!({
            "recovered_pages": scans.keys().collect::<Vec<_>>(),
            "unread_pages": selected.iter().filter(|n| !scans.contains_key(n)).collect::<Vec<_>>(),
            "skipped_pages": gaps.count(),
        }),
    );
    if scans.is_empty() {
        return native(raw);
    }
    meta.insert("pdf_engine".into(), "pdftotext+tesseract".into());
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[cfg(unix)]
    #[tokio::test]
    async fn oversize_output_failure_and_cancellation_are_bounded() {
        let mut cat = Command::new("cat");
        assert_eq!(pipe(&mut cat, b"pass", 4).await.unwrap(), b"pass");
        assert!(pipe(&mut cat, b"overrun", 4).await.is_none());
        assert!(pipe(&mut Command::new("false"), b"", 10).await.is_none());
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let mut slow = Command::new("sh");
        slow.args(["-c", r#"echo $$ > "$1"; exec sleep 60"#, "test"])
            .arg(&marker);
        let cancelled =
            tokio::time::timeout(Duration::from_millis(500), pipe(&mut slow, b"", 10)).await;
        assert!(cancelled.is_err());
        let pid = std::fs::read_to_string(marker).unwrap();
        tokio::time::timeout(Duration::from_secs(4), async {
            while Command::new("kill")
                .args(["-0", pid.trim()])
                .stderr(Stdio::null())
                .status()
                .await
                .unwrap()
                .success()
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("renderer still running");
    }

    #[test]
    fn only_confirmed_image_only_pages_may_use_the_configured_model() {
        let model = OcrConfig {
            base_url: Some("http://localhost:1".into()),
            ..Default::default()
        };
        for text in ["", &"x".repeat(39)] {
            assert!(fallback_config(None, text, &model).base_url.is_none());
        }
        assert!(
            fallback_config(Some("\x0c"), "x", &model)
                .base_url
                .is_none()
        );
        assert!(
            fallback_config(Some("x\x0c"), "", &model)
                .base_url
                .is_none()
        );
        assert_eq!(
            fallback_config(Some("\x0c\x0c"), "", &model).base_url,
            model.base_url
        );
    }

    #[test]
    fn even_short_mixed_documents_take_the_local_path() {
        assert!(!has_native_text(&"\n\x0c".repeat(60)));
        for len in [0, 1, 39, 40, 41] {
            let cover = "X".repeat(len);
            assert_eq!(has_native_text(&format!("{cover}\x0c")), len >= 40);
            assert_eq!(has_native_text(&format!("{cover}\x0c\x0c")), len > 0);
            assert_eq!(has_native_text(&format!("\x0c{cover}\x0c")), len > 0);
        }
    }

    #[tokio::test]
    async fn deadline_retains_completed_pages_and_drops_pending_work() {
        let mut meta = BTreeMap::new();
        let active = std::rc::Rc::new(());
        let input = "cover\x0c\x0c\x0c\x0c\x0c".to_owned();
        let search = recover(input, Duration::from_millis(50), &mut meta, |n| {
            assert!(n < 5, "queued page started after expiration");
            let guard = active.clone();
            async move {
                let _guard = guard;
                if n == 2 {
                    Some("ready".into())
                } else {
                    std::future::pending().await
                }
            }
        });
        let out = tokio::time::timeout(Duration::from_secs(3), search)
            .await
            .unwrap();
        assert!(out.contains("ready"));
        assert_eq!(std::rc::Rc::strong_count(&active), 1);
        assert_eq!(meta["pdf_ocr"]["unread_pages"], json!([3, 4, 5]));
    }

    #[tokio::test]
    async fn complete_text_needs_no_renderer_and_missing_tools_keep_native_text() {
        let mut meta = BTreeMap::new();
        let native =
            "A complete statement on the first page of this report.\n\n\x0cLast page.\n\x0c";
        let output = recover(native.to_owned(), BUDGET, &mut meta, |_| async {
            panic!("unexpected OCR")
        })
        .await;
        assert_eq!(
            output,
            "A complete statement on the first page of this report.\n\nLast page."
        );
        assert!(meta.is_empty());
        let mixed = format!("{native}\x0c");
        assert_eq!(
            recover(mixed, BUDGET, &mut meta, |_| async { None }).await,
            output
        );
        assert_eq!(meta["pdf_ocr"]["unread_pages"], json!([3]));
    }

    #[tokio::test]
    async fn preserve_physical_numbers_across_gaps_failures_and_the_budget() {
        let mut meta = BTreeMap::new();
        let raw = format!("{}{}tail", "native\n\x0c".repeat(9), "\x0c".repeat(10));
        let active = Cell::new(0);
        let peak = Cell::new(0);
        let out = recover(raw, BUDGET, &mut meta, |n| {
            assert!((10..=17).contains(&n));
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            let active = &active;
            async move {
                if n == 10 {
                    tokio::task::yield_now().await;
                }
                active.set(active.get() - 1);
                match n {
                    10 => Some("first scan".into()),
                    11 => Some("\u{200b} \n".into()),
                    12 => None,
                    _ => Some(format!("result {n}")),
                }
            }
        })
        .await;
        assert_eq!(peak.get(), 2);
        assert!(out.contains("## Page 10\n\nfirst scan\n\n## Page 13\n\nresult 13"));
        assert!(out.contains("## Page 20\n\ntail"));
        assert_eq!(
            meta["pdf_ocr"],
            json!({"recovered_pages":[10,13,14,15,16,17],"unread_pages":[11,12],"skipped_pages":2})
        );
    }

    #[tokio::test]
    async fn native_tail_wins_when_the_scan_would_exceed_the_text_limit() {
        let mut meta = BTreeMap::new();
        let raw = format!("\x0c{} findable tail\x0c", "a".repeat(MAX_TEXT_CHARS - 24));
        let out = recover(raw, BUDGET, &mut meta, |_| async {
            Some("large supplement".into())
        })
        .await;
        assert!(out.ends_with("findable tail"));
        assert_eq!(meta["pdf_ocr"]["recovered_pages"], json!([]));
        assert_eq!(meta["pdf_ocr"]["unread_pages"], json!([1]));
    }

    #[test]
    fn wrapped_words_are_searchable_without_rewriting_quoted_evidence() {
        let mut chunks = super::super::chunk_markdown(
            "## Noise\n\nwell-known\n\n## Page 5\n\nof some impor-\ntance or detail",
            400,
            0,
        );
        super::super::bm25_rank_chunks("importance", &mut chunks);
        assert_eq!(chunks[0].score, 0.0);
        super::super::rank_chunks("importance", &mut chunks, true);
        assert!(chunks[0].score > 0.0 && chunks[0].text.contains("impor-\ntance"));
        super::super::rank_chunks("tance", &mut chunks, true);
        assert!(chunks[0].score > 0.0);
        super::super::rank_chunks("wellknown", &mut chunks, true);
        assert_eq!(chunks[0].score, 0.0);
    }
}

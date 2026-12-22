//! Account-free YouTube discovery. Only a bounded metadata playlist is read.
use crate::error::{LssError, Result};
use crate::security::sanitize_external_text;
use crate::types::SearchHit;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    process::Stdio,
};
use tokio::{io::AsyncReadExt, process::Command};

const CANDIDATES: usize = 30;
pub(super) const FAST: &str = "builtin:youtube-fast";
const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn route(key: &str, custom: bool) -> bool {
    matches!(key, "builtin:youtube" | FAST) || (key == "youtube" && !custom)
}

pub(super) fn registered(custom: &[super::custom_sources::CustomSourceSpec]) -> bool {
    custom.iter().any(|s| {
        s.name.eq_ignore_ascii_case("youtube")
            || (s.enabled && s.presets.iter().any(|p| p.eq_ignore_ascii_case("youtube")))
    })
}

pub(crate) fn selected(raw: &[String]) -> bool {
    raw.iter().any(|s| {
        let key = s.trim().to_ascii_lowercase();
        route(
            &key,
            key == "youtube" && registered(&super::custom_sources::load_custom_sources()),
        )
    })
}

// A Thai tone mark belongs to its word. Splitting ข่าว at ่ would
// let the single consonant ข admit an unrelated video about ขนม.
fn separator(c: char) -> bool {
    !c.is_alphanumeric()
        && !matches!(c, '\u{e31}' | '\u{e34}'..='\u{e3a}' | '\u{e47}'..='\u{e4e}' | '\u{3099}'..='\u{309a}')
}

pub(super) fn topical(s: &str) -> HashSet<&str> {
    let words = s
        .split(separator)
        .filter(|s| s.chars().any(char::is_alphanumeric))
        .collect::<HashSet<_>>();
    let content = words
        .iter()
        .copied()
        .filter(|w| {
            !super::is_stopword(w)
                && !matches!(
                    *w,
                    "how"
                        | "to"
                        | "a"
                        | "an"
                        | "in"
                        | "of"
                        | "is"
                        | "what"
                        | "i"
                        | "on"
                        | "do"
                        | "can"
                        | "or"
                        | "by"
                )
        })
        .collect::<HashSet<_>>();
    if content.is_empty() { words } else { content }
}

fn bad() -> LssError {
    LssError::InvalidArgument{field:"youtube".into(),message:"Use topic | creator=Display Name | min=60 | max=900. Times are inclusive seconds. Optional channel=UC… requires the exact channel ID.".into()}
}
fn failed() -> LssError {
    LssError::Upstream {
        provider: "youtube".into(),
        message: "No valid metadata response from yt-dlp. Check availability and version.".into(),
    }
}
fn id(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

#[derive(Default)]
struct Request<'a> {
    topic: &'a str,
    candidates: usize,
    creator: Option<&'a str>,
    channel: Option<&'a str>,
    min: Option<u32>,
    max: Option<u32>,
}
impl<'a> Request<'a> {
    fn parse(q: &'a str) -> Result<Self> {
        let mut parts = q.split('|').map(str::trim);
        let topic = parts.next().ok_or_else(bad)?;
        if topic.is_empty() || q.len() > 800 || q.chars().any(char::is_control) {
            return Err(bad());
        }
        let mut req = Self {
            topic,
            candidates: CANDIDATES,
            ..Self::default()
        };
        for item in parts {
            let (k, v) = item.split_once('=').ok_or_else(bad)?;
            let v = v.trim();
            match k.trim() {
                "creator" if !v.is_empty() && v.len() <= 140 && req.creator.is_none() => {
                    req.creator = Some(v)
                }
                "channel" if v.starts_with("UC") && id(v, 24) && req.channel.is_none() => {
                    req.channel = Some(v)
                }
                "min" if req.min.is_none() => req.min = Some(v.parse().map_err(|_| bad())?),
                "max" if req.max.is_none() => req.max = Some(v.parse().map_err(|_| bad())?),
                _ => return Err(bad()),
            }
        }
        if matches!((req.min,req.max),(Some(a),Some(b)) if a>b) {
            return Err(bad());
        }
        Ok(req)
    }

    fn for_search(q: &'a str, fast: bool, limit: usize) -> Result<Self> {
        let mut req = Self::parse(q)?;
        // Narrow searches need the whole pool before applying local filters.
        if fast && limit <= 5 && !q.contains('|') {
            req.candidates = 12;
        }
        Ok(req)
    }

    fn playlist(&self, raw: &[u8]) -> Result<Vec<SearchHit>> {
        let data: Value = serde_json::from_slice(raw).map_err(|_| failed())?;
        let rows = data["entries"].as_array().ok_or_else(failed)?;
        if rows.len() > self.candidates {
            return Err(failed());
        }
        let mut hits = vec![];
        let mut seen = HashSet::new();
        let mut valid = false;
        let topic = self.topic.to_lowercase();
        let words = topical(&topic);
        // Keep the single pass for delimited words. Only terms with a
        // script-specific open boundary can also match inside a longer run.
        let embedded: Vec<_> = words
            .iter()
            .copied()
            .filter(|word| {
                word.starts_with(super::unsegmented) || word.ends_with(super::unsegmented)
            })
            .collect();
        for row in rows {
            if row["ie_key"] != "Youtube" {
                continue;
            }
            let Some(video) = row["id"].as_str().filter(|s| id(s, 11)) else {
                continue;
            };
            let Some(title) = row["title"]
                .as_str()
                .map(|s| sanitize_external_text(s.trim(), 260))
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            valid = true;
            let channel = row["channel_id"]
                .as_str()
                .filter(|s| s.starts_with("UC") && id(s, 24));
            let name = row["channel"].as_str().or_else(|| row["uploader"].as_str());
            let seconds = row["duration"].as_f64().filter(|v| *v >= 0.);
            let snippet = sanitize_external_text(row["description"].as_str().unwrap_or(""), 8000);
            if !words.is_empty() {
                let description = format!("{title} {snippet}").to_lowercase();
                if !description.split(separator).any(|w| words.contains(w))
                    && !embedded
                        .iter()
                        .any(|word| super::contains_term(&description, word))
                {
                    continue;
                }
            }
            if self.channel.is_some_and(|v| Some(v) != channel)
                || self
                    .creator
                    .is_some_and(|v| name.is_none_or(|n| n.to_lowercase() != v.to_lowercase()))
                || self
                    .min
                    .is_some_and(|m| !seconds.is_some_and(|s| s >= m as f64))
                || self
                    .max
                    .is_some_and(|m| !seconds.is_some_and(|s| s <= m as f64))
                || !seen.insert(video)
            {
                continue;
            }
            let mut meta = BTreeMap::from([("video_id".into(), video.into())]);
            if let Some(c) = channel {
                meta.insert("channel_id".into(), c.into());
            }
            if let Some(d) = seconds {
                meta.insert("duration_secs".into(), d.into());
            }
            if let Some(n) = row["view_count"].as_u64() {
                meta.insert("view_count".into(), n.into());
            }
            hits.push(SearchHit {
                title,
                url: format!("https://www.youtube.com/watch?v={video}"),
                snippet: snippet.chars().take(320).collect(),
                source: "youtube".into(),
                category: "media".into(),
                author: name.map(|s| sanitize_external_text(s, 140)),
                published_at: None,
                meta,
                score: 0.,
                decisions: BTreeMap::new(),
            });
        }
        if !rows.is_empty() && !valid {
            return Err(failed());
        }
        Ok(hits)
    }
}

fn command(bin: &str, req: &Request) -> Command {
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    for key in ["PATH", "SYSTEMROOT", "WINDIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-remote-components",
            "--flat-playlist",
            "--dump-single-json",
            "--skip-download",
            "--no-warnings",
            "--",
        ])
        .arg(
            format!(
                "ytsearch{}:{} {}",
                req.candidates,
                req.topic,
                req.creator.unwrap_or("")
            )
            .trim_end(),
        );
    cmd
}

// A launcher can fork a helper which inherits stdout. Keep the group alive
// only for this read, including when the caller drops the search future.
#[cfg(unix)]
struct Workers(i32);

#[cfg(unix)]
impl Drop for Workers {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        if self.0 > 1 {
            // SAFETY: process_group(0) gave our child its own group, led by its PID.
            unsafe {
                kill(-self.0, 9);
            }
        }
    }
}

#[cfg(windows)]
struct Workers(isize);

#[cfg(windows)]
impl Workers {
    fn attach(child: &tokio::process::Child) -> Result<Self> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateJobObjectW(attributes: usize, name: usize) -> isize;
            fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        }
        let process = child.raw_handle().ok_or_else(failed)?;
        // SAFETY: the child owns this live process handle. We own the anonymous job.
        let job = Self(unsafe { CreateJobObjectW(0, 0) });
        if job.0 == 0 || unsafe { AssignProcessToJobObject(job.0, process as isize) } == 0 {
            return Err(failed());
        }
        Ok(job)
    }
}

#[cfg(windows)]
impl Drop for Workers {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn TerminateJobObject(job: isize, code: u32) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }
        if self.0 != 0 {
            // SAFETY: this job contains only our launch and its descendants.
            unsafe {
                TerminateJobObject(self.0, 1);
                CloseHandle(self.0);
            }
        }
    }
}

pub(super) async fn search(
    q: &str,
    bin: &str,
    restricted: bool,
    fast: bool,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    if restricted {
        return Err(LssError::InvalidArgument {
            field: "youtube".into(),
            message: "This metadata subprocess cannot use private, Tor or proxy routing.".into(),
        });
    }
    let req = Request::for_search(q, fast, limit)?;
    let mut child = command(bin, &req)
        .spawn()
        .map_err(|_| LssError::ToolMissing {
            tool: "yt-dlp".into(),
            hint: "A working local yt-dlp executable is required.".into(),
        })?;
    #[cfg(unix)]
    let mut workers = Workers(child.id().ok_or_else(failed)? as i32);
    #[cfg(windows)]
    let _workers = Workers::attach(&child)?;
    let mut bytes = vec![];
    child
        .stdout
        .take()
        .ok_or_else(failed)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| failed())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(failed());
    }
    let status = child.wait().await.map_err(|_| failed())?;
    #[cfg(unix)]
    {
        workers.0 = 0;
    }
    if !status.success() {
        return Err(failed());
    }
    req.playlist(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creator_duration_and_identity_are_checked_before_dedup() {
        let item = serde_json::json!({"ie_key":"Youtube","id":"a1_bc-De123","title":"Lesson","channel":"A B","duration":60,"url":"https://wrong.invalid","channel_id":"UC1234567890123456789012"});
        let mut rows = vec![];
        for (key, value) in [
            ("ie_key", "YoutubeTab"),
            ("id", "../bad"),
            ("channel", "A B C"),
            ("channel_id", "other"),
            ("duration", "unknown"),
        ] {
            let mut row = item.clone();
            row["id"] = format!("baditem{:04}", rows.len()).into();
            row[key] = value.into();
            rows.push(row)
        }
        let mut unrelated = item.clone();
        unrelated["title"] = "other topic".into();
        unrelated["id"] = "abcdefghijk".into();
        rows.extend([unrelated, item.clone(), item]);
        let req = Request::parse(
            "lesson | min=60 | creator=a b | max=60 | channel=UC1234567890123456789012",
        )
        .unwrap();
        let hits = req
            .playlist(serde_json::json!({"entries":rows}).to_string().as_bytes())
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://www.youtube.com/watch?v=a1_bc-De123");
        assert_eq!(hits[0].meta["duration_secs"], 60.);
    }

    #[test]
    fn alias_configuration_and_metadata_boundaries() {
        assert!(
            route("youtube", false) && !route("youtube", true) && route("builtin:youtube", true)
        );
        for q in [
            "",
            "x | max=-1",
            "x | min=2 | max=1",
            "x | creator=",
            "x | min=2 | min=1",
            "x | unknown=y",
        ] {
            assert!(Request::parse(q).is_err());
        }
        let request = Request::parse("a topic | creator=A B").unwrap();
        let cmd = command("yt-dlp", &request);
        assert!(cmd.get_kill_on_drop());
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert!(args.contains(&"--ignore-config") && args.contains(&"--no-plugin-dirs"));
        assert_eq!(args.last(), Some(&"ytsearch30:a topic A B"));
        assert!(request.playlist(br#"{"entries":[]}"#).unwrap().is_empty());
        for invalid in [
            r#"{"entries":[null]}"#.into(),
            "{}".into(),
            serde_json::json!({"entries":vec![0;CANDIDATES+1]}).to_string(),
        ] {
            assert!(request.playlist(invalid.as_bytes()).is_err());
        }
    }

    #[tokio::test]
    async fn no_launch_when_restricted() {
        assert!(matches!(
            search("topic", "nonexistent-ytdlp", true, false, 5).await,
            Err(LssError::InvalidArgument { .. })
        ));
        assert!(matches!(
            search("topic", "nonexistent-ytdlp", false, false, 5).await,
            Err(LssError::ToolMissing { .. })
        ));
    }

    #[tokio::test]
    async fn blocked_transport_cannot_read_normal_results_or_launch_tools() {
        for source in ["builtin:youtube", FAST] {
            for (private_mode, use_proxy, use_tor) in [
                (true, false, false),
                (false, true, false),
                (false, false, true),
            ] {
                let opts = super::super::SearchOptions {
                    sources: vec![source.into()],
                    private_mode,
                    use_proxy,
                    use_tor,
                    ..Default::default()
                };
                let err = super::super::meta_search(
                    "query",
                    &crate::config::Config::default(),
                    None,
                    &opts,
                )
                .await
                .unwrap_err();
                assert!(matches!(err,LssError::InvalidArgument{ref field,..} if field=="youtube"));
            }
        }
    }

    #[tokio::test]
    async fn caller_mistakes_do_not_disable_fast_video_search() {
        use crate::search::{SearchOptions, meta_search};
        let mut cfg = crate::config::Config::default();
        let tmp = tempfile::tempdir().unwrap();
        cfg.media.ytdlp_bin = tmp.path().join("not-installed").to_string_lossy().into();
        let opts = SearchOptions {
            no_cache: true,
            sources: vec![FAST.into()],
            limit: 5,
            ..Default::default()
        };
        for query in ["topic | min=x", "topic | max=-1", "topic | creator="] {
            let response = meta_search(query, &cfg, None, &opts).await.unwrap();
            assert!(!response.diagnostics[0].ok);
        }
        let response = meta_search("topic", &cfg, None, &opts).await.unwrap();
        let error = response.diagnostics[0].error.as_deref().unwrap();
        assert!(error.contains("yt-dlp"), "{error}");
    }

    #[test]
    fn fast_is_separate_and_preserves_filtered_candidate_pools() {
        assert!(selected(&[FAST.into()]));
        let cfg = crate::config::Config::default();
        assert_eq!(
            super::super::expand_sources(&[FAST.into(), "youtube".into()], &cfg),
            [FAST, "builtin:youtube"]
        );
        for (q, fast, limit, n) in [
            ("topic", true, 5, 12),
            ("topic", false, 5, 30),
            ("topic", true, 6, 30),
            ("topic | min=60", true, 1, 30),
            ("topic | max=60", true, 1, 30),
            ("topic | creator=Teacher", true, 5, 30),
            ("topic | channel=UC1234567890123456789012", true, 5, 30),
        ] {
            let req = Request::for_search(q, fast, limit).unwrap();
            let cmd = command("yt-dlp", &req);
            let arg = cmd.as_std().get_args().last().unwrap().to_str().unwrap();
            assert!(arg.starts_with(&format!("ytsearch{n}:topic")));
            let row = serde_json::json!({"ie_key":"Youtube","id":"Abcdefghijk","title":"topic"});
            let mut body = serde_json::json!({"entries":vec![row.clone();n]});
            assert!(req.playlist(body.to_string().as_bytes()).is_ok());
            body["entries"].as_array_mut().unwrap().push(row);
            assert!(req.playlist(body.to_string().as_bytes()).is_err());
        }
    }

    #[test]
    fn video_terms_keep_unsegmented_matches_and_latin_boundaries() {
        for (query, title, expected) in [
            ("量子力学", "第六章量子力学基础", true),
            ("図書館", "国立図書館の使い方", true),
            ("หนังสือ", "วิธีค้นหาหนังสือเก่า", true),
            ("ข่าว", "สำนักข่าวไทย", true),
            ("ข่าว", "ขนม", false),
            ("Rust入門", "Rust入門講座", true),
            ("Rust入門", "Trust入門講座", false),
            ("入門Rust", "講座入門Rusty", false),
            ("入門Rust", "講座入門Rust", true),
            ("rust", "Trust the process", false),
            ("how to", "How to bake bread", true),
        ] {
            let body = serde_json::json!({"entries":[{
                "ie_key":"Youtube", "id":"abcdefghijk", "title":title, "channel":query
            }]});
            let hits = Request::parse(query)
                .unwrap()
                .playlist(body.to_string().as_bytes())
                .unwrap();
            assert_eq!(!hits.is_empty(), expected, "{query} / {title}");
        }
    }

    #[test]
    fn video_terms_ignore_filler_repetition_and_filter_syntax() {
        let rows = serde_json::json!({"entries":[
            {"ie_key":"Youtube","id":"item0000001","title":"Fourier transforms and delta functions","channel":"MIT OpenCourseWare","duration":300},
            {"ie_key":"Youtube","id":"item0000002","title":"Dirac in conversation","channel":"MIT OpenCourseWare","duration":300},
            {"ie_key":"Youtube","id":"item0000003","title":"Delta | min=60","channel":"Smith","duration":300}
        ]});
        for q in [
            "Dirac delta function in momentum space MIT",
            "Dirac Dirac delta MIT | min=60",
        ] {
            let hits = Request::parse(q)
                .unwrap()
                .playlist(rows.to_string().as_bytes())
                .unwrap();
            let ranked = super::super::fuse_rrf_for_query(q, vec![hits], false);
            assert_eq!(ranked[0].meta["video_id"], "item0000001", "{q}");
        }
    }

    #[test]
    fn video_terms_reward_the_named_creator_only_on_topic() {
        let rows = serde_json::json!({"entries":[
            {"ie_key":"Youtube","id":"item0000001","title":"Gardening tips","duration":200,"channel":"MIT"},
            {"ie_key":"Youtube","id":"item0000002","title":"Delta functions","duration":200,"channel":"Smith"},
            {"ie_key":"Youtube","id":"item0000003","title":"Delta functions","duration":200,"channel":"MIT"}
        ]});
        let q = "MIT MIT delta momentum | min=0";
        let hits = Request::parse(q)
            .unwrap()
            .playlist(rows.to_string().as_bytes())
            .unwrap();
        assert_eq!(hits.len(), 2);
        let mut web = hits.clone();
        for hit in &mut web {
            hit.source = "web".into();
            hit.author = None;
            hit.meta.clear();
            hit.snippet = "momentum".into();
        }
        let mut merged = None;
        for lists in [
            vec![hits.clone()],
            vec![hits.clone(), web.clone()],
            vec![web, hits],
        ] {
            let ranked = super::super::fuse_rrf_for_query(q, lists, false);
            assert_eq!(ranked.len(), 2);
            assert_eq!(ranked[0].author.as_deref(), Some("MIT"));
            if ranked[0].source.contains('+') {
                assert_eq!(ranked[0].snippet, "momentum");
                let scores: Vec<_> = ranked.iter().map(|h| (h.url.clone(), h.score)).collect();
                assert_eq!(*merged.get_or_insert_with(|| scores.clone()), scores);
            }
        }
    }

    #[test]
    fn video_terms_exclude_watch_url_parameters() {
        let rows: Vec<_> = (0..6)
            .map(|i| {
                serde_json::json!({
                    "ie_key":"Youtube", "id":format!("sample{i:05}"),
                    "title": if i==5 {"Programming in V"} else {"Programming basics"}
                })
            })
            .collect();
        let q = "V programming";
        let hits = Request::parse(q)
            .unwrap()
            .playlist(serde_json::json!({"entries":rows}).to_string().as_bytes())
            .unwrap();
        let ranked = super::super::fuse_rrf_for_query(q, vec![hits], false);
        assert_eq!(ranked[0].title, "Programming in V");
    }

    #[test]
    fn creator_alone_does_not_make_a_topic_match() {
        let rows = serde_json::json!({"entries":[
            {"ie_key":"Youtube","id":"Abcdefghijk","channel":"Workshop","title":"How to bake bread"},
            {"ie_key":"Youtube","id":"abcdefghijk","channel":"Workshop","title":"How to solder"},
            {"ie_key":"Youtube","id":"abcdefghijL","channel":"Workshop","title":"solderless boards"}
        ]});
        let hits = Request::parse("how to solder | creator=Workshop")
            .unwrap()
            .playlist(rows.to_string().as_bytes())
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "How to solder");
    }

    #[test]
    fn named_sources_and_preset_subscriptions_keep_their_custom_route() {
        for (name, presets) in [("youtube", vec![]), ("lecture", vec!["youtube"])] {
            let spec=serde_json::from_value(serde_json::json!({"name":name,"presets":presets,"url_template":"https://example.org"})).unwrap();
            assert!(!route("youtube", registered(&[spec])));
        }
        assert!(selected(&["BUILTIN:youtube".into()]));
    }

    #[test]
    fn filters_cannot_replace_the_topic() {
        let rows = br#"{"entries":[{"ie_key":"Youtube","id":"aaaaaaaaaaa","title":"60 min workout","duration":600},{"ie_key":"Youtube","id":"bbbbbbbbbbb","title":"CAN bus","channel":"Workshop"}]}"#;
        for q in ["rust", "rust | min=60"] {
            assert!(
                Request::parse(q)
                    .unwrap()
                    .playlist(rows)
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            Request::parse("CAN | creator=Workshop")
                .unwrap()
                .playlist(rows)
                .unwrap()
                .len(),
            1
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_stops_the_launchers_worker() {
        use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fixture");
        fs::write(
            &bin,
            r#"#!/bin/sh
(sleep 1; echo leak > "$0.leak") &
echo ready > "$0.ready"
wait
"#,
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(500),
                search("topic", bin.to_str().unwrap(), false, false, 5)
            )
            .await
            .is_err()
        );
        assert!(bin.with_extension("ready").exists());
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!bin.with_extension("leak").exists());
    }
}

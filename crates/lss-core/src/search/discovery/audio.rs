//! Metadata only. Never use a supplied stream, homepage or playback URL.
use super::{DateTime, Duration, SearchHit, Url, Utc, Value, clean, hit, json};
use std::{collections::HashSet, sync::LazyLock};
use tokio::{sync::Mutex, time::Instant};

pub(super) const MUSIC: &str = "builtin:music";
const RADIO: &str = "builtin:radio";

pub(in crate::search) fn selected(source: &str) -> bool {
    source.starts_with(MUSIC) || source.starts_with(RADIO)
}

static NEXT: Mutex<Option<Instant>> = Mutex::const_new(None);
pub(super) struct Slot(tokio::sync::MutexGuard<'static, Option<Instant>>);
impl Drop for Slot {
    fn drop(&mut self) {
        *self.0 = Some(Instant::now() + std::time::Duration::from_secs(1));
    }
}

pub(super) async fn reserve() -> Slot {
    let guard = NEXT.lock().await;
    if let Some(deadline) = *guard {
        tokio::time::sleep_until(deadline).await;
    }
    Slot(guard)
}

fn parts(query: &str) -> Option<(&str, Option<&str>)> {
    let mut fields = query.split('|').map(str::trim);
    let term = fields.next()?;
    let filter = fields.next();
    (fields.next().is_none() && !term.is_empty() && filter != Some("")).then_some((term, filter))
}

fn radio_term(term: &str) -> (&'static str, &str) {
    match term.split_once(':') {
        Some((key, value)) if key.eq_ignore_ascii_case("tag") => ("tag", value.trim()),
        _ => ("name", term),
    }
}

pub(super) fn request(source: &str, query: &str) -> Option<String> {
    let (term, filter) = parts(query)?;
    let mut url = match source {
        MUSIC => Url::parse("https://musicbrainz.org/ws/2/recording").ok()?,
        RADIO => Url::parse("https://de1.api.radio-browser.info/json/stations/search").ok()?,
        _ => return None,
    };
    if source == MUSIC {
        let phrase = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let mut q = format!("recording:\"{}\"", phrase(term));
        if let Some(artist) = filter {
            q.push_str(&format!(" AND artist:\"{}\"", phrase(artist)));
        }
        url.query_pairs_mut().extend_pairs([
            ("query", q.as_str()),
            ("fmt", "json"),
            ("limit", "10"),
        ]);
    } else {
        let (key, value) = radio_term(term);
        if !value.chars().any(char::is_alphanumeric) {
            return None;
        }
        url.query_pairs_mut().extend_pairs([
            (key, value),
            ("hidebroken", "true"),
            ("limit", "20"),
            ("order", "clickcount"),
            ("reverse", "true"),
        ]);
        if let Some(cc) = filter {
            if !country(cc) {
                return None;
            }
            url.query_pairs_mut()
                .append_pair("countrycode", &cc.to_ascii_uppercase());
        }
    }
    Some(url.into())
}

fn country(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|c| c.is_ascii_alphabetic())
}

fn text(v: &Value) -> Option<String> {
    let value = clean(v.as_str()?.trim(), usize::MAX);
    static PRIVATE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)[:][/\\]|[/\\]{2}|www\.|\S+@\S+|[?&][^\s=]+\s*=|bearer\s|(?:cookie|auth(?:orization)?|pass(?:word|wd)?|api[_-]?key|token|secret|signature|session(?:[_-]?(?:id|key|token))?|sid|credential|access[_-]?(?:token|key))\s*[:=]|(?:^|[\s,;])[a-z][a-z0-9_-]{1,63}=[^\s,;]+",
        )
        .unwrap()
    });
    (!value.is_empty() && !PRIVATE.is_match(&value)).then_some(value)
}

pub(super) fn parse(
    source: &str,
    query: &str,
    now: DateTime<Utc>,
    data: &Value,
) -> Option<Vec<SearchHit>> {
    static ID: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$").unwrap()
    });
    let music = source == MUSIC;
    let (term, filter) = parts(query)?;
    let rows = if music {
        let rows = data["recordings"].as_array()?;
        let count = data["count"].as_u64()?;
        if count < rows.len() as u64 || (count == 0) != rows.is_empty() {
            return None;
        }
        rows
    } else {
        data.as_array()?
    };
    if rows.len() > if music { 10 } else { 20 } {
        return None;
    }
    let mut seen = HashSet::new();
    let mut hits = Vec::new();
    let mut valid = rows.is_empty();
    let needle = term.to_lowercase();
    for row in rows {
        let Some(id) = row[if music { "id" } else { "stationuuid" }]
            .as_str()
            .map(str::to_ascii_lowercase)
            .filter(|id| ID.is_match(id))
        else {
            continue;
        };
        let Some(title) = text(&row[if music { "title" } else { "name" }]) else {
            continue;
        };
        let mut h = if music {
            let Some(credits) = row["artist-credit"].as_array() else {
                continue;
            };
            let artists: Vec<_> = credits
                .iter()
                .filter_map(|v| text(&v["name"]).or_else(|| text(&v["artist"]["name"])))
                .collect();
            if artists.is_empty() {
                continue;
            }
            valid = true;
            if filter.is_some_and(|artist| {
                !artists
                    .iter()
                    .any(|s| s.to_lowercase() == artist.to_lowercase())
            }) {
                continue;
            }
            let mut h = hit(
                source,
                "music",
                &title,
                format!("https://musicbrainz.org/recording/{id}"),
                "MusicBrainz recording credit",
            )?;
            h.author = Some(clean(&artists.join(", "), 400));
            if let Some(ms) = row["length"].as_u64().filter(|n| *n > 0) {
                h.meta.insert("duration_ms".into(), json!(ms));
            }
            h
        } else {
            let Some(cc) = row["countrycode"].as_str().filter(|v| country(v)) else {
                continue;
            };
            let Some(status @ (0 | 1)) = row["lastcheckok"].as_u64() else {
                continue;
            };
            let Some(checked) = row["lastcheckoktime_iso8601"]
                .as_str()
                .and_then(|v| v.parse::<DateTime<Utc>>().ok())
            else {
                continue;
            };
            valid = true;
            let tags = text(&row["tags"]).unwrap_or_default();
            let matches = if let ("tag", tag) = radio_term(&needle) {
                tags.split(',')
                    .any(|item| item.trim().to_lowercase() == tag)
            } else {
                title.to_lowercase().contains(&needle)
            };
            if !matches
                || status != 1
                || checked > now
                || checked < now - Duration::days(7)
                || filter.is_some_and(|s| !s.eq_ignore_ascii_case(cc))
            {
                continue;
            }
            let mut h = hit(
                source,
                "radio",
                &title,
                format!("https://www.radio-browser.info/history/{id}"),
                &format!("Directory listing. Audio unverified. {tags}"),
            )?;
            h.meta
                .insert("country".into(), json!(cc.to_ascii_uppercase()));
            h.meta.insert("checked_at".into(), json!(checked));
            if let Some(codec) = text(&row["codec"]).filter(|c| {
                c.len() <= 16 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+')
            }) {
                h.meta.insert("codec".into(), json!(codec));
            }
            h
        };
        if seen.insert(id) {
            h.score = if music && title.to_lowercase() == needle {
                1.
            } else {
                0.
            };
            hits.push(h);
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    valid.then_some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::discovery::{plan, search};
    const ID: &str = "da5d2d0b-91a4-451b-a1ed-7880e501f34e";

    #[test]
    fn audio_is_explicit_and_escapes_phrases() {
        assert!(plan(&[MUSIC.into(), "ddg".into()], "Music").is_err());
        for q in ["tag:", "KEXP | USA", "| us", "abc|us|ca", "abc|"] {
            assert!(plan(&[RADIO.into()], q).is_err());
        }
        let url = Url::parse(&request(MUSIC, "Blue \"sky\" & rain | Jazz").unwrap()).unwrap();
        assert_eq!(
            url.query_pairs().next().unwrap().1,
            r#"recording:"Blue \"sky\" & rain" AND artist:"Jazz""#
        );
        assert!(
            request(RADIO, "tag:scanner | us")
                .unwrap()
                .contains("countrycode=US")
        );
    }

    #[test]
    fn only_return_matching_credits_and_directory_records() {
        let now = "2026-12-21T12:00:00Z".parse().unwrap();
        let row = json!({"id":ID,"title":"Blue","artist-credit":[{"name":"Jazz"}],"length":12345});
        assert!(
            parse(MUSIC, "Blue", now, &json!({"count":0,"recordings":[]}))
                .unwrap()
                .is_empty()
        );
        assert!(parse(RADIO, "Blue", now, &json!([])).unwrap().is_empty());
        assert!(parse(RADIO, "Blue", now, &json!([{}])).is_none());
        assert_eq!(text(&json!("Why? E=mc²")).unwrap(), "Why? E=mc²");
        for unsafe_text in [
            "Play //invalid.example/media",
            "token=abc",
            "https://example.org",
            "A?key=1",
        ] {
            assert!(text(&json!(unsafe_text)).is_none());
        }
        let mut other = row.clone();
        other["title"] = json!("Blue Moon");
        other["id"] = json!("9d6d9530-ce29-45f5-af50-8f052716544e");
        let data = json!({"count":3,"recordings":[other,row,row]});
        let hits = parse(MUSIC, "blue | jazz", now, &data).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].url,
            format!("https://musicbrainz.org/recording/{ID}")
        );
        assert_eq!(hits[0].meta["duration_ms"], 12345);
        assert!(hits[0].published_at.is_none());
        assert!(parse(MUSIC, "Blue | Other", now, &data).unwrap().is_empty());
        assert!(parse(MUSIC, "Blue", now, &json!({"count":3,"recordings":[]})).is_none());
        let station = json!({"name":"KEXP","stationuuid":ID,"countrycode":"US","codec":"MP3",
            "lastcheckok":1,"tags":"public,scanner","lastcheckoktime_iso8601":"2026-12-20T00:00:00Z",
            "url":"https://invalid.example/?token=secret","homepage":"https://invalid.example/"});
        let mut tagged = station.clone();
        tagged["tags"] = json!(format!("{} , scAnneR , jazz", "other,".repeat(80)));
        tagged["lastcheckoktime_iso8601"] = json!("2026-12-14T12:00:00Z");
        assert!(
            request(RADIO, "TAG:scanner")
                .unwrap()
                .contains("tag=scanner")
        );
        assert_eq!(
            parse(RADIO, "TAG:scanner", now, &json!([tagged]))
                .unwrap()
                .len(),
            1
        );
        assert!(
            parse(RADIO, "tag:scan", now, &json!([tagged]))
                .unwrap()
                .is_empty()
        );
        tagged["lastcheckoktime_iso8601"] = json!("2026-12-14T11:59:59Z");
        assert!(
            parse(RADIO, "tag:scanner", now, &json!([tagged]))
                .unwrap()
                .is_empty()
        );
        let stations = json!([station, station]);
        for q in ["tag:scanner | us", "kexp"] {
            let hits = parse(RADIO, q, now, &stations).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(
                hits[0].url,
                format!("https://www.radio-browser.info/history/{ID}")
            );
            assert!(!json!(hits).to_string().contains("invalid.example"));
        }
        for q in ["kexp | ca", "tag:sport", "xyz"] {
            assert!(parse(RADIO, q, now, &stations).unwrap().is_empty());
        }
        for (key, value) in [
            ("stationuuid", json!("../")),
            ("name", json!("KEXP https://invalid.example")),
            ("lastcheckok", json!(0)),
            ("lastcheckoktime_iso8601", json!("bad")),
            ("lastcheckoktime_iso8601", json!("2026-12-01T00:00:00Z")),
            ("lastcheckoktime_iso8601", json!("2026-12-22T00:00:00Z")),
        ] {
            let mut bad = station.clone();
            bad[key] = value;
            assert!(
                parse(RADIO, "kexp", now, &json!([bad]))
                    .unwrap_or_default()
                    .is_empty()
            );
        }
    }

    #[test]
    fn display_fields_exclude_access_parameters_and_skip_malformed_records() {
        let now = Utc::now();
        for field in [
            "public,scanner,sessionid=abc123",
            "Cookie: sessionid=example",
            "auth=example",
            "X-Auth-Token: example",
            "session_key:value",
            "sid=example",
            "access_key=example",
        ] {
            assert!(text(&json!(field)).is_none());
        }
        let row = json!({"id":ID,"title":"What? E=mc²","artist-credit":[{"name":"Jazz"}]});
        let bad = json!({"id":ID,"title":"Invalid"});
        assert!(parse(MUSIC, "What?", now, &json!({"count":1,"recordings":[bad]})).is_none());
        assert_eq!(
            parse(
                MUSIC,
                "What?",
                now,
                &json!({"count":2,"recordings":[bad,row]})
            )
            .unwrap()
            .len(),
            1
        );
        let station = json!({"stationuuid":ID,"name":"KEXP","tags":"public,Cookie: sid=example","countrycode":"us","lastcheckok":1,"lastcheckoktime_iso8601":now});
        let hits = parse(RADIO, "KEXP", now, &json!([station])).unwrap();
        assert_eq!(hits[0].meta["country"], "US");
        assert!(!hits[0].snippet.contains("example"));
        for n in [10, 11] {
            assert_eq!(
                parse(
                    MUSIC,
                    "What?",
                    now,
                    &json!({"count":n,"recordings":vec![row.clone();n]})
                )
                .is_some(),
                n == 10
            );
        }
        for n in [20, 21] {
            assert_eq!(
                parse(RADIO, "KEXP", now, &json!(vec![station.clone(); n])).is_some(),
                n == 20
            );
        }
    }

    #[tokio::test]
    async fn cancelled_and_failed_requests_release_paced_slots() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let active = tokio::spawn(search(MUSIC, "Blue", 1, async move |url| {
            tx.send(url).unwrap();
            std::future::pending().await
        }));
        assert!(
            rx.await
                .unwrap()
                .starts_with("https://musicbrainz.org/ws/2/recording?")
        );
        let start = Instant::now();
        active.abort();
        assert!(active.await.unwrap_err().is_cancelled());
        let failed = search(MUSIC, "Blue", 1, async |url| {
            assert!(start.elapsed() >= std::time::Duration::from_secs(1));
            Ok(super::super::FetchedBody {
                status: 503,
                final_url: url,
                bytes: vec![],
                content_type: String::new(),
            })
        });
        let result = failed.await;
        assert!(result.is_err());
        let until = NEXT.lock().await.unwrap();
        assert!(until > Instant::now());
    }
}

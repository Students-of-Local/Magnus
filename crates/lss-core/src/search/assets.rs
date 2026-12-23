use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeMap;
use url::Url;

use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::security::{sanitize_external_text, strip_tracking_params};
use crate::types::SearchHit;

fn clean_asset_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    Url::parse(trimmed)
        .map(|u| strip_tracking_params(&u).to_string())
        .unwrap_or_else(|_| trimmed.to_string())
}

pub fn sanitize_archive_query(query: &str) -> String {
    let stripped: String = query
        .chars()
        .map(|ch| match ch {
            '+' | '-' | '&' | '|' | '!' | '(' | ')' | '{' | '}' | '[' | ']' | '^' | '"' | '~'
            | '*' | '?' | ':' | '\\' | '/' => ' ',
            _ => ch,
        })
        .collect();
    stripped
        .split_whitespace()
        .map(|tok| match tok {
            "AND" | "OR" | "NOT" | "TO" => tok.to_ascii_lowercase(),
            _ => tok.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn archive_license_label(license_url: &str) -> Option<String> {
    let parsed = Url::parse(license_url.trim()).ok()?;
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("creativecommons.org")
        && !host.eq_ignore_ascii_case("www.creativecommons.org")
    {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    let version = |idx: usize| -> Option<&str> {
        segs.get(idx).copied().filter(|v| {
            !v.is_empty()
                && v.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        })
    };
    match segs.as_slice() {
        ["publicdomain", "zero", ..] => Some(match version(2) {
            Some(ver) => format!("CC0 {ver}"),
            None => "CC0".to_string(),
        }),
        ["publicdomain", "mark", ..] => Some(match version(2) {
            Some(ver) => format!("Public Domain Mark {ver}"),
            None => "Public Domain Mark".to_string(),
        }),
        ["licenses", code, ..]
            if !code.is_empty() && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') =>
        {
            let upper = code.to_ascii_uppercase();
            Some(match version(2) {
                Some(ver) => format!("CC {upper} {ver}"),
                None => format!("CC {upper}"),
            })
        }
        _ => None,
    }
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Search Wikimedia Commons (CC0 / Public Domain / CC-BY images, video, audio, SVGs) with license and creator metadata.
pub async fn search_wikimedia_commons(
    client: &Client,
    query: &str,
    limit: usize,
    media_filter: Option<&str>,
) -> Result<Vec<SearchHit>> {
    let gsr = match media_filter {
        Some("video") => format!("{query} filetype:video"),
        Some("audio") => format!("{query} filetype:audio"),
        Some("image") => format!("{query} filetype:bitmap|drawing"),
        _ => query.to_string(),
    };
    let url = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&generator=search&gsrnamespace=6&gsrsearch={}&gsrlimit={}&prop=imageinfo&iiprop=url|mime|size|extmetadata&format=json",
        urlencoding_component(&gsr),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "wikimedia".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "wikimedia".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "wikimedia".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_wikimedia_json(&val, media_filter, limit))
}

pub fn parse_wikimedia_json(
    val: &Value,
    media_filter: Option<&str>,
    limit: usize,
) -> Vec<SearchHit> {
    let Some(pages) = val
        .get("query")
        .and_then(|q| q.get("pages"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut ordered: Vec<&Value> = pages.values().collect();
    ordered.sort_by_key(|p| p.get("index").and_then(Value::as_u64).unwrap_or(u64::MAX));

    let source_name = match media_filter {
        Some("video") => "wikimedia_video",
        Some("audio") => "wikimedia_audio",
        _ => "wikimedia",
    };

    let mut hits = Vec::new();
    for page in ordered {
        if hits.len() >= limit {
            break;
        }
        let Some(ii) = page
            .get("imageinfo")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        else {
            continue;
        };
        let asset_url = clean_asset_url(ii.get("url").and_then(Value::as_str).unwrap_or(""));
        let desc_url = clean_asset_url(
            ii.get("descriptionurl")
                .and_then(Value::as_str)
                .unwrap_or(&asset_url),
        );
        if asset_url.is_empty() && desc_url.is_empty() {
            continue;
        }
        let raw_title = page
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Wikimedia Commons file")
            .trim_start_matches("File:");
        let title = sanitize_external_text(raw_title, 220);

        let ext = ii.get("extmetadata");
        let ext_val = |key: &str| -> Option<String> {
            ext.and_then(|m| m.get(key))
                .and_then(|k| k.get("value"))
                .and_then(Value::as_str)
                .map(strip_html_tags)
                .map(|s| sanitize_external_text(&s, 260))
                .filter(|s| !s.is_empty())
        };
        let license = ext_val("LicenseShortName");
        let license_url = ext_val("LicenseUrl");
        let artist = ext_val("Artist");
        let description = ext_val("ImageDescription").unwrap_or_default();
        let mime = ii
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let mut meta = BTreeMap::new();
        if !asset_url.is_empty() {
            meta.insert("asset_url".to_string(), Value::from(asset_url));
        }
        if !mime.is_empty() {
            meta.insert("mime".to_string(), Value::from(mime.as_str()));
        }
        if let Some(w) = ii.get("width").and_then(Value::as_u64) {
            meta.insert("width".to_string(), Value::from(w));
        }
        if let Some(h) = ii.get("height").and_then(Value::as_u64) {
            meta.insert("height".to_string(), Value::from(h));
        }
        if let Some(dur) = ii.get("duration").and_then(Value::as_f64)
            && dur > 0.0
        {
            meta.insert("duration_secs".to_string(), Value::from(dur));
        }
        if let Some(ref lic) = license {
            meta.insert("license".to_string(), Value::from(lic.as_str()));
        }
        if let Some(ref lu) = license_url {
            meta.insert("license_url".to_string(), Value::from(lu.as_str()));
        }

        let mut snippet_parts = Vec::new();
        if let Some(ref lic) = license {
            snippet_parts.push(format!("License: {lic}"));
        }
        if !mime.is_empty() {
            snippet_parts.push(mime);
        }
        if !description.is_empty() {
            snippet_parts.push(description);
        }
        let snippet = sanitize_external_text(&snippet_parts.join(" | "), 420);

        hits.push(SearchHit {
            title,
            url: desc_url.to_string(),
            snippet,
            source: source_name.to_string(),
            category: "creative_asset".to_string(),
            published_at: ext_val("DateTimeOriginal"),
            author: artist,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// Search Openverse (zero-key Creative Commons / Public Domain images and audio).
pub async fn search_openverse(
    client: &Client,
    query: &str,
    limit: usize,
    kind: &str,
) -> Result<Vec<SearchHit>> {
    let endpoint = match kind {
        "audio" => "audio",
        _ => "images",
    };
    let url = format!(
        "https://api.openverse.org/v1/{endpoint}/?q={}&page_size={}",
        urlencoding_component(query),
        limit.clamp(1, 20)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "openverse".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "openverse".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "openverse".to_string(),
        message: e.to_string(),
    })?;
    Ok(parse_openverse_json(&val, endpoint, limit))
}

pub fn parse_openverse_json(val: &Value, endpoint: &str, limit: usize) -> Vec<SearchHit> {
    let Some(results) = val.get("results").and_then(Value::as_array) else {
        return Vec::new();
    };
    let source_name = if endpoint == "audio" {
        "openverse_audio"
    } else {
        "openverse"
    };
    let mut hits = Vec::new();
    for item in results {
        if hits.len() >= limit {
            break;
        }
        let asset_url = clean_asset_url(item.get("url").and_then(Value::as_str).unwrap_or(""));
        let landing = clean_asset_url(
            item.get("foreign_landing_url")
                .and_then(Value::as_str)
                .unwrap_or(&asset_url),
        );
        if asset_url.is_empty() && landing.is_empty() {
            continue;
        }
        let title = sanitize_external_text(
            item.get("title")
                .and_then(Value::as_str)
                .unwrap_or("Openverse asset"),
            220,
        );
        let creator = item
            .get("creator")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 120))
            .filter(|s| !s.is_empty());
        let license = item
            .get("license")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        let lic_ver = item
            .get("license_version")
            .and_then(Value::as_str)
            .unwrap_or("");
        let full_license = if !license.is_empty() && !lic_ver.is_empty() {
            format!("{license} {lic_ver}")
        } else {
            license
        };
        let lic_url = item
            .get("license_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let provider = item.get("source").and_then(Value::as_str).unwrap_or("");

        let mut meta = BTreeMap::new();
        meta.insert("media_type".to_string(), Value::from(endpoint));
        if !asset_url.is_empty() {
            meta.insert("asset_url".to_string(), Value::from(asset_url));
        }
        if !full_license.is_empty() {
            meta.insert("license".to_string(), Value::from(full_license.as_str()));
        }
        if !lic_url.is_empty() {
            meta.insert("license_url".to_string(), Value::from(lic_url));
        }
        if !provider.is_empty() {
            meta.insert("provider".to_string(), Value::from(provider));
        }
        if let Some(w) = item.get("width").and_then(Value::as_u64) {
            meta.insert("width".to_string(), Value::from(w));
        }
        if let Some(h) = item.get("height").and_then(Value::as_u64) {
            meta.insert("height".to_string(), Value::from(h));
        }
        if let Some(dur) = item.get("duration").and_then(Value::as_u64) {
            meta.insert("duration_ms".to_string(), Value::from(dur));
        }

        let mut parts = Vec::new();
        if !full_license.is_empty() {
            parts.push(format!("License: {full_license}"));
        }
        if !provider.is_empty() {
            parts.push(format!("Source: {provider}"));
        }
        if let Some(ref c) = creator {
            parts.push(format!("By: {c}"));
        }
        let snippet = sanitize_external_text(&parts.join(" | "), 420);

        hits.push(SearchHit {
            title,
            url: landing.to_string(),
            snippet,
            source: source_name.to_string(),
            category: "creative_asset".to_string(),
            published_at: None,
            author: creator,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

/// Search Internet Archive specifically for open-licensed video (`movies`) or audio (`audio`) clips.
pub async fn search_archive_media(
    client: &Client,
    query: &str,
    limit: usize,
    mediatype: &str,
) -> Result<Vec<SearchHit>> {
    let mt = if mediatype == "audio" {
        "audio"
    } else {
        "movies"
    };
    let clean_query = sanitize_archive_query(query);
    if clean_query.is_empty() {
        return Ok(Vec::new());
    }
    let scoped_q = format!("({clean_query}) AND mediatype:{mt}");
    let url = format!(
        "https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=description&fl[]=mediatype&fl[]=date&fl[]=creator&fl[]=licenseurl&fl[]=format&rows={}&page=1&output=json",
        urlencoding_component(&scoped_q),
        limit.clamp(1, 25)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "archive.org".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "archive.org".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "archive.org".to_string(),
        message: e.to_string(),
    })?;
    if let Some(err) = val.get("error") {
        let msg = err
            .get("msg")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("archive.org search error");
        return Err(LssError::Upstream {
            provider: "archive.org".to_string(),
            message: sanitize_external_text(msg, 240),
        });
    }
    Ok(parse_archive_media_json(&val, mt, limit))
}

pub fn parse_archive_media_json(val: &Value, mt: &str, limit: usize) -> Vec<SearchHit> {
    let Some(docs) = val
        .get("response")
        .and_then(|r| r.get("docs"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let source_name = if mt == "audio" {
        "archive_audio"
    } else {
        "archive_video"
    };
    let mut hits = Vec::new();
    for doc in docs {
        if hits.len() >= limit {
            break;
        }
        let Some(id) = doc.get("identifier").and_then(Value::as_str) else {
            continue;
        };
        let title =
            sanitize_external_text(doc.get("title").and_then(Value::as_str).unwrap_or(id), 220);
        let desc = match doc.get("description") {
            Some(Value::String(s)) => sanitize_external_text(&strip_html_tags(s), 360),
            Some(Value::Array(arr)) => arr
                .first()
                .and_then(Value::as_str)
                .map(|s| sanitize_external_text(&strip_html_tags(s), 360))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let creator = match doc.get("creator") {
            Some(Value::String(s)) => Some(sanitize_external_text(s, 120)),
            Some(Value::Array(arr)) => arr
                .first()
                .and_then(Value::as_str)
                .map(|s| sanitize_external_text(s, 120)),
            _ => None,
        };
        let license_url = doc
            .get("licenseurl")
            .and_then(Value::as_str)
            .map(|s| sanitize_external_text(s, 200));
        let license = license_url.as_deref().and_then(archive_license_label);

        let mut meta = BTreeMap::new();
        super::archives::add_formats(doc, &mut meta);
        meta.insert("identifier".to_string(), Value::from(id));
        meta.insert("mediatype".to_string(), Value::from(mt));
        meta.insert(
            "download_page".to_string(),
            Value::from(format!("https://archive.org/download/{id}")),
        );
        if let Some(ref lic) = license {
            meta.insert("license".to_string(), Value::from(lic.as_str()));
        }
        if let Some(ref lu) = license_url {
            meta.insert("license_url".to_string(), Value::from(lu.as_str()));
        }

        let snippet = match (license.as_deref(), desc.is_empty()) {
            (Some(lic), true) => sanitize_external_text(&format!("License: {lic}"), 420),
            (Some(lic), false) => sanitize_external_text(&format!("License: {lic} | {desc}"), 420),
            (None, _) => desc,
        };

        hits.push(SearchHit {
            title,
            url: format!("https://archive.org/details/{id}"),
            snippet,
            source: source_name.to_string(),
            category: "creative_asset".to_string(),
            published_at: doc
                .get("date")
                .and_then(Value::as_str)
                .map(|s| sanitize_external_text(s, 40)),
            author: creator,
            score: 0.0,
            decisions: BTreeMap::new(),
            meta,
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wikimedia_commons_imageinfo_and_license() {
        let sample = serde_json::json!({
            "query": {
                "pages": {
                    "123": {
                        "index": 1,
                        "title": "File:Cathedral_Nave.jpg",
                        "imageinfo": [{
                            "url": "https://upload.wikimedia.org/wikipedia/commons/a/ab/Cathedral_Nave.jpg",
                            "descriptionurl": "https://commons.wikimedia.org/wiki/File:Cathedral_Nave.jpg",
                            "mime": "image/jpeg",
                            "width": 1920,
                            "height": 1080,
                            "extmetadata": {
                                "LicenseShortName": { "value": "CC BY-SA 4.0" },
                                "Artist": { "value": "<a href=\"#\">Jane Photographer</a>" },
                                "ImageDescription": { "value": "<p>Sunlit Gothic nave.</p>" }
                            }
                        }]
                    }
                }
            }
        });
        let hits = parse_wikimedia_json(&sample, None, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Cathedral_Nave.jpg");
        assert_eq!(hits[0].author.as_deref(), Some("Jane Photographer"));
        assert_eq!(
            hits[0].meta.get("license").and_then(Value::as_str),
            Some("CC BY-SA 4.0")
        );
        assert_eq!(
            hits[0].meta.get("asset_url").and_then(Value::as_str),
            Some("https://upload.wikimedia.org/wikipedia/commons/a/ab/Cathedral_Nave.jpg")
        );
    }

    #[test]
    fn parses_openverse_audio_and_images() {
        let sample = serde_json::json!({
            "results": [{
                "title": "Ocean Surf Loop",
                "url": "https://cdn.example.org/surf.wav",
                "foreign_landing_url": "https://freesound.org/s/42/",
                "creator": "FieldRecordist",
                "license": "cc0",
                "license_version": "1.0",
                "license_url": "https://creativecommons.org/publicdomain/zero/1.0/",
                "source": "freesound",
                "duration": 14200
            }]
        });
        let hits = parse_openverse_json(&sample, "audio", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "openverse_audio");
        assert_eq!(
            hits[0].meta.get("license").and_then(Value::as_str),
            Some("CC0 1.0")
        );
        assert_eq!(
            hits[0].meta.get("duration_ms").and_then(Value::as_u64),
            Some(14200)
        );
    }

    #[test]
    fn parses_archive_movies_with_download_page() {
        let sample = serde_json::json!({
            "response": {
                "docs": [{
                    "identifier": "apollo-11-launch-1969",
                    "title": "Apollo 11 Saturn V Launch",
                    "description": "Public domain archival footage.",
                    "mediatype": "movies",
                    "date": "1969-07-16",
                    "creator": "NASA",
                    "licenseurl": "https://creativecommons.org/publicdomain/mark/1.0/"
                }]
            }
        });
        let hits = parse_archive_media_json(&sample, "movies", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "archive_video");
        assert_eq!(
            hits[0].meta.get("download_page").and_then(Value::as_str),
            Some("https://archive.org/download/apollo-11-launch-1969")
        );
        assert_eq!(
            hits[0].meta.get("license").and_then(Value::as_str),
            Some("Public Domain Mark 1.0")
        );
        assert!(
            hits[0]
                .snippet
                .starts_with("License: Public Domain Mark 1.0 | ")
        );
    }

    #[test]
    fn strips_tracking_params_from_wikimedia_and_openverse_urls() {
        let sample = serde_json::json!({
            "query": {
                "pages": {
                    "7": {
                        "index": 1,
                        "title": "File:Ocean_waves.ogv",
                        "imageinfo": [{
                            "url": "https://upload.wikimedia.org/wikipedia/commons/e/ee/Ocean_waves.ogv?utm_source=commons.wikimedia.org&utm_campaign=imageinfo&utm_content=original",
                            "descriptionurl": "https://commons.wikimedia.org/wiki/File:Ocean_waves.ogv?utm_medium=api",
                            "mime": "application/ogg"
                        }]
                    }
                }
            }
        });
        let hits = parse_wikimedia_json(&sample, Some("video"), 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].meta.get("asset_url").and_then(Value::as_str),
            Some("https://upload.wikimedia.org/wikipedia/commons/e/ee/Ocean_waves.ogv")
        );
        assert_eq!(
            hits[0].url,
            "https://commons.wikimedia.org/wiki/File:Ocean_waves.ogv"
        );

        let ov = serde_json::json!({
            "results": [{
                "title": "Rain",
                "url": "https://cdn.example.org/rain.mp3?utm_source=openverse&keep=1",
                "foreign_landing_url": "https://freesound.org/s/7/?utm_campaign=ov"
            }]
        });
        let ov_hits = parse_openverse_json(&ov, "audio", 5);
        assert_eq!(
            ov_hits[0].meta.get("asset_url").and_then(Value::as_str),
            Some("https://cdn.example.org/rain.mp3?keep=1")
        );
        assert_eq!(ov_hits[0].url, "https://freesound.org/s/7/");
    }

    #[test]
    fn sanitizes_archive_lucene_metacharacters_and_dangling_operators() {
        assert_eq!(sanitize_archive_query("10:30 (rain)"), "10 30 rain");
        assert_eq!(sanitize_archive_query("music OR"), "music or");
        assert_eq!(
            sanitize_archive_query("C++ [test]: \"a\"^2 ~*!"),
            "C test a 2"
        );
        assert_eq!(sanitize_archive_query("  ::: ()  "), "");
    }

    #[test]
    fn derives_short_license_labels_from_archive_license_urls() {
        assert_eq!(
            archive_license_label("https://creativecommons.org/publicdomain/zero/1.0/").as_deref(),
            Some("CC0 1.0")
        );
        assert_eq!(
            archive_license_label("https://creativecommons.org/publicdomain/mark/1.0/").as_deref(),
            Some("Public Domain Mark 1.0")
        );
        assert_eq!(
            archive_license_label("https://creativecommons.org/licenses/by-sa/4.0/deed.en")
                .as_deref(),
            Some("CC BY-SA 4.0")
        );
        assert_eq!(
            archive_license_label("http://creativecommons.org/licenses/by/3.0/us/").as_deref(),
            Some("CC BY 3.0")
        );
        assert_eq!(archive_license_label("https://example.com/custom"), None);
    }
}

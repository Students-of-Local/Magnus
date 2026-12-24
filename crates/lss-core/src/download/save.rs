//! One public response, one local artifact. No provider, renderer or archive fallback.
use crate::config::Config;
use crate::crawl::markdown::extract_html;
use crate::error::{LssError, Result};
use crate::http::{SafePublicResolver, pace_host};
use crate::scanner::{ThreatSeverity, scan_bytes};
use crate::security::{
    UNTRUSTED_DATA_NOTICE, strip_tracking_params, validate_url_syntax, wrap_untrusted_content,
};
use reqwest::{
    Client, Proxy, Version,
    dns::{Name, Resolve, Resolving},
    header, redirect,
};
use serde_json::{Value, json};
use std::{io::Write, net::IpAddr, path::Path, sync::Arc, time::Duration};
use url::Url;

const MAX_FILE: usize = 96 << 20;
const MAX_HTML: usize = 4 << 20;
const FETCH: &str = "Transfer failed. Check the URL, access and network route.";
const ROUTE: &str = "Verify the trusted local Tor listener and LSS_SAVE_TRUST_TOR. For public direct access use --direct outside private mode.";
const WRITE: &str =
    "Use an existing writable directory and a new name. Existing files are never replaced.";
fn error(message: &str) -> LssError {
    LssError::InvalidArgument {
        field: "save".into(),
        message: message.into(),
    }
}

struct NoDns;
impl Resolve for NoDns {
    fn resolve(&self, _: Name) -> Resolving {
        Box::pin(async { Err("Local resolution disabled".into()) })
    }
}

fn client(cfg: &Config, private: bool) -> Result<Client> {
    if private {
        let p = Url::parse(&cfg.proxy.tor_socks_url).map_err(|_| error(ROUTE))?;
        if std::env::var("LSS_SAVE_TRUST_TOR").as_deref() != Ok("1")
            || p.scheme() != "socks5h"
            || p.port().unwrap_or(0) == 0
            || !p.username().is_empty()
            || p.password().is_some()
            || !p
                .host_str()
                .and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback())
        {
            return Err(error(ROUTE));
        }
        return transfer_client(cfg, Some(p));
    }
    transfer_client(cfg, None)
}

pub(super) fn transfer_client(cfg: &Config, proxy: Option<Url>) -> Result<Client> {
    let mut builder = Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(redirect::Policy::none())
        .referer(false)
        .user_agent(if proxy.is_some() {
            crate::http::PRIVATE_MODE_UA
        } else {
            &cfg.network.user_agent
        });
    if let Some(p) = proxy {
        builder = builder
            .dns_resolver(Arc::new(NoDns))
            .proxy(Proxy::all(p).map_err(|_| error(ROUTE))?);
    } else if !cfg.network.allow_private_urls {
        builder = builder.dns_resolver(Arc::new(SafePublicResolver));
    }
    builder.build().map_err(|_| error(FETCH))
}

// Inspect the joined chunks once, at EOF or when the page budget is exhausted.
// None means the entire prefix could still precede an HTML document.
fn html_prefix(bytes: &[u8]) -> Option<bool> {
    let mut start = bytes
        .strip_prefix(&[0xef, 0xbb, 0xbf])
        .unwrap_or(bytes)
        .trim_ascii_start();
    while let Some(body) = start.strip_prefix(b"<!--") {
        let end = body.windows(3).position(|s| s == b"-->")?;
        start = body[end + 3..].trim_ascii_start();
    }
    if b"<!--".starts_with(start) {
        return None;
    }
    fn tag(input: &[u8], name: &[u8]) -> Option<bool> {
        let n = name.len().min(input.len());
        if !input[..n].eq_ignore_ascii_case(&name[..n]) {
            return Some(false);
        }
        let b = *input.get(name.len())?;
        Some(b.is_ascii_whitespace() || b == b'>' || b == b'/')
    }
    const DOCTYPE: &[u8] = b"<!doctype";
    if tag(start, DOCTYPE)? {
        return tag(start[DOCTYPE.len()..].trim_ascii_start(), b"html");
    }
    for name in [
        "<html",
        "<head",
        "<body",
        "<title",
        "<meta",
        "<link",
        "<style",
        "<base",
        "<noscript",
        "<main",
        "<script",
        "<form",
        "<article",
        "<div",
        "<p",
        "<h1",
        "<section",
        "<nav",
        "<iframe",
        "<input",
    ] {
        if tag(start, name.as_bytes())? {
            return Some(true);
        }
    }
    Some(false)
}

pub(super) async fn receive(
    mut res: reqwest::Response,
    html: &mut bool,
    sniff: bool,
    cap: usize,
    page_cap: usize,
) -> Result<Vec<u8>> {
    let headers = res.headers();
    let mut encodings = headers.get_all(header::TRANSFER_ENCODING).iter();
    let framed = match encodings.next() {
        Some(h) => {
            res.version() == Version::HTTP_11
                && h.as_bytes().eq_ignore_ascii_case(b"chunked")
                && encodings.next().is_none()
                && !headers.contains_key(header::CONTENT_LENGTH)
        }
        None => {
            !matches!(res.version(), Version::HTTP_10 | Version::HTTP_11)
                || res.content_length().is_some()
        }
    };
    if !framed
        || res.status() != 200
        || headers.contains_key(header::CONTENT_RANGE)
        || headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|h| !h.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(error(&format!(
            "HTTP {}. Expected a complete, uncompressed file.",
            res.status().as_u16()
        )));
    }
    let size = res.content_length();
    let mut bytes = Vec::new();
    let limit = |is_page| if is_page { page_cap } else { cap };
    let too_big = || LssError::BudgetExceeded {
        resource: "download_bytes".into(),
        limit: limit(*html),
    };
    if size.is_some_and(|n| n > limit(*html) as u64) {
        return Err(too_big());
    }
    while let Some(chunk) = res.chunk().await.map_err(|_| error(FETCH))? {
        let n = bytes.len().saturating_add(chunk.len());
        if n > limit(*html) {
            return Err(too_big());
        }
        if sniff && bytes.len() <= page_cap && n > page_cap {
            bytes.extend_from_slice(&chunk[..page_cap - bytes.len()]);
            if html_prefix(&bytes) != Some(false) {
                return Err(too_big());
            }
            bytes.extend_from_slice(&chunk[chunk.len() - (n - page_cap)..]);
        } else {
            bytes.extend_from_slice(&chunk);
        }
    }
    if bytes.is_empty() || size.is_some_and(|n| n != bytes.len() as u64) {
        return Err(error(FETCH));
    }
    if sniff && bytes.len() <= page_cap && html_prefix(&bytes) == Some(true) {
        *html = true;
    }
    Ok(bytes)
}

struct File {
    source: String,
    mime: String,
    html: bool,
    bytes: Vec<u8>,
}

async fn fetch(raw: &str, cfg: &Config, private: bool) -> Result<File> {
    let client = client(cfg, private)?;
    let mut url = Url::parse(raw).map_err(|_| error(FETCH))?;
    let mut document = false;
    for _ in 0..=cfg.network.max_redirects.min(6) {
        validate_url_syntax(url.as_str(), !private && cfg.network.allow_private_urls)
            .map_err(|_| error(FETCH))?;
        let host = url.host_str().ok_or_else(|| error(FETCH))?;
        if host.ends_with('.')
            || host.ends_with(".onion")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.as_str().len() > 4096
        {
            return Err(error(FETCH));
        }
        const DOCUMENTS: &[&str] = &[
            "pdf", "epub", "docx", "xlsx", "zip", "pptx", "csv", "mp4", "mp3", "png", "jpg", "jpeg",
        ];
        document |= url
            .path()
            .rsplit_once('.')
            .is_some_and(|(_, ext)| DOCUMENTS.iter().any(|d| d.eq_ignore_ascii_case(ext)));
        pace_host(host, Duration::from_millis(100), Duration::from_secs(5))
            .await
            .map_err(|_| error(FETCH))?;
        if private {
            url = strip_tracking_params(&url);
        }
        let mut request = client.get(url.clone());
        if private {
            request = request.header("DNT", "1").header("Sec-GPC", "1");
        }
        let res = request
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| error(if private { ROUTE } else { FETCH }))?;
        if matches!(res.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let next = res
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|p| url.join(p).ok())
                .ok_or_else(|| error(FETCH))?;
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err(error(FETCH));
            }
            url = next;
            continue;
        }
        let mime = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut html = matches!(mime.as_str(), "text/html" | "application/xhtml+xml");
        // XML papers and Markdown often start with HTML-like elements. Honor
        // explicit text formats unless a file link may have led to a login page.
        let text_file = mime.starts_with("text/")
            || mime.ends_with("+xml")
            || matches!(mime.as_str(), "application/xml" | "application/markdown");
        let sniff = !html && (document || !text_file);
        let bytes = receive(res, &mut html, sniff, MAX_FILE, MAX_HTML)
            .await
            .map_err(|e| match e {
                LssError::BudgetExceeded { .. } => {
                    error("Response exceeds the file or page size limit.")
                }
                other => other,
            })?;
        if html && document {
            return Err(error(
                "Expected a file but received a web page. Check the download link.",
            ));
        }
        url.set_query(None);
        url.set_fragment(None);
        return Ok(File {
            source: url.into(),
            mime,
            html,
            bytes,
        });
    }
    Err(error("Too many redirects. Use the final public URL."))
}

fn scan(bytes: &[u8], ext: &str) -> Result<crate::scanner::ScanReport> {
    let report = scan_bytes(bytes, &format!("saved.{ext}"), None);
    if report
        .findings
        .iter()
        .any(|f| f.severity == ThreatSeverity::Critical)
    {
        return Err(error("Critical scan finding. Nothing saved."));
    }
    Ok(report)
}

fn publish(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| error(WRITE))?;
    file.write_all(data)
        .and_then(|_| file.flush())
        .map_err(|_| error(WRITE))?;
    file.persist_noclobber(dir.join(name))
        .map_err(|_| error(WRITE))?;
    Ok(())
}

fn suffix(bytes: &[u8], mime: &str) -> &'static str {
    match bytes {
        [b'%', b'P', b'D', b'F', b'-', ..] => "pdf",
        [0x89, b'P', b'N', b'G', 13, 10, 26, 10, ..] => "png",
        [0xff, 0xd8, 0xff, ..] => "jpg",
        [b'P', b'K', 3, 4, ..] => match mime {
            "application/epub+zip" => "epub",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
            _ => "zip",
        },
        [_, _, _, _, b'f', b't', b'y', b'p', ..] if mime == "video/mp4" => "mp4",
        [b'I', b'D', b'3', ..] if mime == "audio/mpeg" => "mp3",
        _ if mime == "text/plain" && std::str::from_utf8(bytes).is_ok() => "txt",
        _ if mime == "application/json"
            && serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok() =>
        {
            "json"
        }
        _ => "bin",
    }
}

pub async fn save(
    raw: &str,
    dir: &Path,
    stem: Option<&str>,
    original: bool,
    direct: bool,
    cfg: &Config,
) -> Result<Value> {
    // Avoid following a final symlink via a trailing slash or dot.
    let dir = dir.components().collect::<std::path::PathBuf>();
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(error(WRITE));
    }
    if let Some(s) = stem
        && (!regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$")
            .unwrap()
            .is_match(s)
            || regex::Regex::new(r"(?i)^(aux|prn|con|nul|com[0-9]|lpt[0-9])$")
                .unwrap()
                .is_match(s))
    {
        return Err(error("Use a short name without a path or extension."));
    }
    if raw.len() > 4096 || raw.chars().any(char::is_control) {
        return Err(error(FETCH));
    }
    let private = !direct || cfg.network.private_mode;
    let timeout = Duration::from_secs(cfg.network.timeout_secs.clamp(1, 120));
    let File {
        source,
        mime,
        html,
        mut bytes,
    } = tokio::time::timeout(timeout, fetch(raw, cfg, private))
        .await
        .map_err(|_| error("Transfer timed out."))??;
    let mut ext = if html {
        "html.txt"
    } else {
        suffix(&bytes, &mime)
    };
    let report = scan(&bytes, ext)?;
    let mut warnings = report.findings.len();
    let mut sha256 = report.sha256;
    if html {
        let page = extract_html(
            std::str::from_utf8(&bytes).map_err(|_| error("Expected UTF-8 HTML."))?,
            &source,
            MAX_HTML + 1,
        );
        if page.challenge_detected.is_some()
            || (!original && (page.js_heavy_detected || page.markdown.trim().is_empty()))
        {
            return Err(error(
                "Blocked or empty page. Check access or use a rendered scrape.",
            ));
        }
        warnings += page.injection_warnings.len();
        if !original {
            ext = "md";
            // The trusted closing delimiter is itself a critical signature in remote text.
            // Scan both external representations before adding our own delimiters.
            let literal = source.replace('!', "%21").replace(char::from(96), "%60");
            let body = format!("Source: `{literal}`\n\n{}", page.markdown);
            warnings += scan(body.as_bytes(), ext)?.findings.len();
            bytes = format!("{}\n", wrap_untrusted_content("page", &body)).into_bytes();
            if bytes.len() > MAX_HTML {
                return Err(error("Extracted page too large."));
            }
            sha256 = ring::digest::digest(&ring::digest::SHA256, &bytes)
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
        }
    }
    let label = stem
        .map(str::to_owned)
        .unwrap_or_else(|| format!("saved-{}", &sha256[..16]));
    let filename = format!("{label}.{ext}");
    publish(&dir, &filename, &bytes)?;
    Ok(
        json!({"filename":filename,"format":ext,"source":source,"bytes":bytes.len(),"sha256":sha256,
        "warnings":warnings,"private":private,"safety_notice":UNTRUSTED_DATA_NOTICE}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn sniff_after_preamble_and_require_complete_tags() {
        assert_eq!(html_prefix(b"<!-- a --><header>"), Some(false));
        assert_eq!(
            html_prefix(b"\xef\xbb\xbf  <!-- a --> <HtML lang='en'>"),
            Some(true)
        );
        assert_eq!(html_prefix(b"  <!-- a --> <ht"), None);
        assert_eq!(html_prefix(&[b' '; 4096]), None);
        assert_eq!(html_prefix(b"<!DOCTYPE \n\thTmL>"), Some(true));
        assert_eq!(html_prefix(b"<!doctype archive>"), Some(false));
        assert_eq!(html_prefix(b"<link rel='stylesheet'>"), Some(true));
        assert_eq!(html_prefix(b"<meta charset='utf-8'>"), Some(true));
    }

    #[tokio::test]
    async fn stream_limits_reject_one_extra_byte_and_broken_framing() {
        for (page, wire, ok) in [
            (false, "6\r\nabcdef\r\n0\r\n\r\n", true),
            (false, "6\r\nabcdef\r\n1\r\nx\r\n0\r\n\r\n", false),
            (true, "3\r\nabc\r\n0\r\n\r\n", true),
            (true, "4\r\nabcd\r\n0\r\n\r\n", false),
            (false, "3\r\nabc\r\n", false),
            (false, "2\r\n  \r\n4\r\n<htm\r\n0\r\n\r\n", false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                while lines
                    .next_line()
                    .await
                    .unwrap()
                    .is_some_and(|line| !line.is_empty())
                {}
                stream.write_all(format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{wire}").as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            });
            let res = Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            let mut html = page;
            assert_eq!(receive(res, &mut html, !page, 6, 3).await.is_ok(), ok);
        }
    }
}

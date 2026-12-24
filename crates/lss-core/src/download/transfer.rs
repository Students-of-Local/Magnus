//! HTTP file transfers. The only commit point is the final no-clobber publication.
use super::{Config, LssError, Path, PathBuf, Result, ScanReport, ThreatSeverity, save, scanner};
use crate::security::{is_private_or_reserved_ip, validate_url_syntax};
use reqwest::{Client, header};
use std::{net::IpAddr, time::Duration};
use tokio::time::timeout;
use url::{Position, Url};

pub(super) fn origin(raw: &str) -> String {
    Url::parse(raw)
        .ok()
        .filter(|u| u.has_host())
        .map(|u| {
            format!(
                "{}://{}",
                u.scheme(),
                &u[Position::BeforeHost..Position::AfterPort]
            )
        })
        .unwrap_or_default()
}

fn fail() -> LssError {
    LssError::Config(
        "File download rejected. Check the public URL, route, size and response.".into(),
    )
}

fn route(cfg: &Config, proxy: Option<&str>) -> Result<Option<Url>> {
    let Some(raw) = proxy else {
        return if cfg.network.private_mode {
            Err(fail())
        } else {
            Ok(None)
        };
    };
    let url = Url::parse(raw).map_err(|_| fail())?;
    // Trust one configured listener, never a pool entry just because it answered a probe.
    if raw == cfg.proxy.tor_socks_url
        && super::parse_socks_socket_addr(raw).is_some()
        && std::env::var("LSS_SAVE_TRUST_TOR").as_deref() == Ok("1")
    {
        return Ok(Some(url));
    }
    if !cfg.network.private_mode
        && matches!(url.scheme(), "http" | "https")
        && url
            .host_str()
            .and_then(|s| s.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| !is_private_or_reserved_ip(ip))
        && cfg.proxy.static_proxies.iter().any(|s| s == raw)
        && std::env::var("LSS_DOWNLOAD_TRUST_PROXY").as_deref() == Ok("1")
    {
        return Ok(Some(url));
    }
    Err(LssError::Config("Verify the configured public-only resolver and set LSS_SAVE_TRUST_TOR for local Tor or LSS_DOWNLOAD_TRUST_PROXY for a static proxy.".into()))
}

async fn fetch(
    client: Client,
    mut url: Url,
    local: bool,
    redirects: usize,
    cap: usize,
) -> Result<(Vec<u8>, String)> {
    for _ in 0..=redirects.min(6) {
        validate_url_syntax(url.as_str(), local).map_err(|_| fail())?;
        let host = url.host_str().ok_or_else(fail)?;
        if host.ends_with('.')
            || host.ends_with(".onion")
            || url.as_str().len() > 4096
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(fail());
        }
        let res = client
            .get(url.clone())
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| fail())?;
        if matches!(res.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            let next = res
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| url.join(s).ok())
                .ok_or_else(fail)?;
            if host == "api.x.com" || (url.scheme() == "https" && next.scheme() != "https") {
                return Err(fail());
            }
            url = next;
            continue;
        }
        let bytes = save::receive(res, &mut false, false, cap, cap)
            .await
            .map_err(|e| match e {
                LssError::InvalidArgument { message, .. } => LssError::Upstream {
                    provider: "download".into(),
                    message,
                },
                other => other,
            })?;
        return Ok((bytes, origin(url.as_str())));
    }
    Err(fail())
}

fn enforce(scan: &ScanReport, length: u64) -> Result<()> {
    if scan.bytes_scanned < length {
        return Err(fail());
    }
    if scan
        .findings
        .iter()
        .any(|f| f.severity == ThreatSeverity::Critical)
    {
        return Err(LssError::Config(
            "Critical scan finding. File rejected before publication.".into(),
        ));
    }
    Ok(())
}

fn write_error() -> LssError {
    LssError::Config(
        "Use a writable directory without links or .. and a new filename. Existing files are never replaced.".into(),
    )
}

fn directory(dir: &Path) -> Result<()> {
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(write_error()),
    }
}

#[cfg(unix)]
mod output {
    use ring::rand::{SecureRandom, SystemRandom};
    use rustix::fs::{AtFlags, CWD, Mode, OFlags, linkat, mkdirat, openat, unlinkat};
    use rustix::io::Errno;
    use std::{
        fs::File,
        io::{self, Write},
        os::unix::fs::MetadataExt,
        path::Path,
    };

    // Never resolve a multi-component name in a write operation.
    fn parent(dir: &Path, create: bool) -> io::Result<File> {
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let start = if dir.is_absolute() { "/" } else { "." };
        let mut fd = openat(CWD, start, flags, Mode::empty())?;
        for part in dir.iter().skip(usize::from(dir.is_absolute())) {
            fd = match openat(&fd, part, flags, Mode::empty()) {
                Err(Errno::NOENT) if create => {
                    match mkdirat(&fd, part, Mode::RWXU) {
                        Ok(()) | Err(Errno::EXIST) => (),
                        Err(e) => return Err(e.into()),
                    }
                    openat(&fd, part, flags, Mode::empty())?
                }
                result => result?,
            };
        }
        Ok(fd.into())
    }

    pub(super) struct Staged(File, String);
    impl Drop for Staged {
        fn drop(&mut self) {
            let _ = unlinkat(&self.0, self.1.as_str(), AtFlags::empty());
        }
    }

    pub(super) fn stage(dir: &Path, data: &[u8]) -> io::Result<Staged> {
        let fd = parent(dir, true)?;
        let mut random = [0; 16];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| io::Error::other("randomness unavailable"))?;
        let temp = format!(".part-{:032x}", u128::from_ne_bytes(random));
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
        let mut file = File::from(openat(&fd, temp.as_str(), flags, Mode::RUSR | Mode::WUSR)?);
        let staged = Staged(fd, temp);
        file.write_all(data)?;
        Ok(staged)
    }

    impl Staged {
        pub(super) fn publish(self, dir: &Path, name: &str) -> io::Result<()> {
            let a = parent(dir, false)?.metadata()?;
            let b = self.0.metadata()?;
            if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            linkat(&self.0, self.1.as_str(), &self.0, name, AtFlags::empty())?;
            Ok(())
        }
    }
}

#[cfg(windows)]
mod output {
    use std::{
        fs::{self, File},
        io::{self, Write},
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::Path,
    };
    pub(super) struct Staged(tempfile::TempPath, Vec<File>);

    pub(super) fn stage(dir: &Path, data: &[u8]) -> io::Result<Staged> {
        let mut locks = Vec::new();
        let ancestors = dir
            .ancestors()
            .filter(|p| p.file_name().is_some())
            .collect::<Vec<_>>();
        for path in ancestors.into_iter().rev() {
            match fs::create_dir(path) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
            // Open the reparse point itself. Deny delete sharing until cleanup.
            let lock = File::options()
                .access_mode(0x80)
                .share_mode(3)
                .custom_flags(0x02000000 | 0x00200000)
                .open(path)?;
            let meta = lock.metadata()?;
            if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            locks.push(lock);
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(data)?;
        Ok(Staged(file.into_temp_path(), locks))
    }

    impl Staged {
        pub(super) fn publish(self, dir: &Path, name: &str) -> io::Result<()> {
            let Self(temp, _locks) = self;
            temp.persist_noclobber(dir.join(name)).map_err(|e| e.error)
        }
    }
}

async fn stage(dir: &Path, data: Vec<u8>) -> Result<output::Staged> {
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || output::stage(&dir, &data))
        .await
        .map_err(|_| write_error())?
        .map_err(|_| write_error())
}

pub(super) async fn stream_http_to_disk(
    raw: &str,
    dir: &Path,
    name: &str,
    proxy: Option<&str>,
    max: u64,
    cfg: &Config,
) -> Result<(PathBuf, u64, ScanReport, String)> {
    if name.is_empty()
        || name.len() > 255
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || crate::security::sanitize_external_text(name, 255) != name
    {
        return Err(LssError::InvalidArgument {
            field: "filename".into(),
            message: "Use a single visible filename without a path.".into(),
        });
    }
    let dir = dir.components().collect::<PathBuf>();
    // macOS has fixed system aliases for temporary folders.
    #[cfg(target_os = "macos")]
    let dir = if dir.starts_with("/var") || dir.starts_with("/tmp") {
        Path::new("/private").join(dir.strip_prefix("/").unwrap())
    } else {
        dir
    };
    if dir.as_os_str().is_empty() || dir.iter().any(|part| part == "..") {
        return Err(write_error());
    }
    let mut prefix = PathBuf::new();
    for part in &dir {
        prefix.push(part);
        directory(&prefix)?;
    }
    let dest = dir.join(name);
    if dest.symlink_metadata().is_ok() {
        return Err(write_error());
    }
    let url = Url::parse(raw).map_err(|_| fail())?;
    let client = save::transfer_client(cfg, route(cfg, proxy)?).map_err(|_| fail())?;
    let limit = Duration::from_secs(cfg.network.timeout_secs.max(120));
    let cap = usize::try_from(max).unwrap_or(usize::MAX);
    let (bytes, source) = timeout(
        limit,
        fetch(
            client,
            url,
            proxy.is_none() && cfg.network.allow_private_urls,
            cfg.network.max_redirects,
            cap,
        ),
    )
    .await
    .map_err(|_| fail())??;
    let size = bytes.len() as u64;
    let label = name.to_owned();
    let (bytes, report) = timeout(
        limit,
        tokio::task::spawn_blocking(move || {
            let report = scanner::scan_bytes(&bytes, &label, None);
            (bytes, report)
        }),
    )
    .await
    .map_err(|_| fail())?
    .map_err(|_| fail())?;
    enforce(&report, size)?;
    // A cancelled blocking task may finish writing its private temporary file.
    // It cannot publish it. Dropping the staged result discards only that file.
    let staged = stage(&dir, bytes).await?;
    #[cfg(test)]
    if let Ok(sender) = BEFORE_PUBLISH.try_with(Clone::clone) {
        let (release, wait) = tokio::sync::oneshot::channel();
        sender.send(release).unwrap();
        wait.await.unwrap();
    }
    staged.publish(&dir, name).map_err(|_| write_error())?;
    Ok((dest, size, report, source))
}

#[cfg(test)]
tokio::task_local! {
    static BEFORE_PUBLISH: tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn config() -> Config {
        let mut cfg = Config::default();
        cfg.network.allow_private_urls = true;
        cfg
    }

    async fn reply(response: impl Into<String>) -> String {
        let response = response.into();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0; 2048];
            let _ = stream.read(&mut buf).await.unwrap();
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn reject_conflicting_transfer_encodings() {
        for fields in [
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: gzip",
            "Transfer-Encoding: gzip\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: gzip, chunked",
        ] {
            let response = format!("HTTP/1.1 200 OK\r\n{fields}\r\n\r\n3\r\nabc\r\n0\r\n\r\n");
            let raw = reply(response).await;
            let tmp = tempfile::tempdir().unwrap();
            assert!(
                stream_http_to_disk(&raw, tmp.path(), "item", None, 80, &config())
                    .await
                    .is_err(),
                "{fields}"
            );
            assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reject_linked_output_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, tmp.path().join("link")).unwrap();
        for path in ["link", "link/", "link/.", "link/missing"] {
            let raw = reply("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc").await;
            let dir = tmp.path().join(path);
            assert!(
                stream_http_to_disk(&raw, &dir, "item", None, 4, &config())
                    .await
                    .is_err()
            );
            assert_eq!(target.read_dir().unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_ancestor_cannot_redirect_creation_or_publication() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir(other.path().join("exists")).unwrap();
        std::os::unix::fs::symlink(other.path(), root.join("link")).unwrap();
        for child in ["missing", "exists"] {
            let dir = root.join("link").join(child);
            assert!(output::stage(&dir, b"abc").is_err());
            assert!(!other.path().join("missing").exists());
            assert_eq!(other.path().join("exists").read_dir().unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn swapped_ancestor_cannot_redirect_commit_or_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("a/b");
        let moved = root.join("original");
        let staged = stage(&dir, b"abc".to_vec()).await.unwrap();
        std::fs::rename(root.join("a"), &moved).unwrap();
        std::fs::create_dir_all(root.join("other/b")).unwrap();
        std::os::unix::fs::symlink("other", root.join("a")).unwrap();
        assert!(staged.publish(&dir, "item").is_err());
        assert_eq!(moved.join("b").read_dir().unwrap().count(), 0);
        assert_eq!(dir.read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn status_and_budget_survive_redaction() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let large = reply("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc").await;
        assert!(matches!(
            stream_http_to_disk(&large, dir, "item", None, 2, &config()).await,
            Err(LssError::BudgetExceeded { limit: 2, .. })
        ));
        let raw = reply("HTTP/1.1 404 private-marker\r\nContent-Length: 0\r\n\r\n").await;
        let err = stream_http_to_disk(
            &format!("{raw}/?q=private-marker"),
            dir,
            "item",
            None,
            2,
            &config(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("404") && !err.contains("private-marker"));
    }

    #[tokio::test]
    async fn complete_or_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = config();
        for response in [
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            // The HTTP stack discards Content-Length in favor of chunked framing.
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\n\r\n3\r\nabc\r\n",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabc",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabc",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabcde",
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\n\r\nabc",
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\n\r\nabc",
            "HTTP/1.1 200 OK\r\nContent-Range: bytes 0-2/4\r\nContent-Length: 3\r\n\r\nabc",
        ] {
            let raw = format!("{}/?id=private-marker", reply(response).await);
            let err = stream_http_to_disk(&raw, tmp.path(), "item", None, 4, &cfg)
                .await
                .unwrap_err();
            assert!(!err.to_string().contains("private-marker"));
            assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
        }
        let ok =
            reply("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n")
                .await;
        let url = format!("{ok}/book?id=private-marker");
        let (file, n, mut scan, source) =
            stream_http_to_disk(&url, tmp.path(), "item", None, 4, &cfg)
                .await
                .unwrap();
        assert_eq!(source, ok);
        assert_eq!(n, 3);
        scan.bytes_scanned = 2;
        assert!(enforce(&scan, n).is_err());
        assert!(
            stream_http_to_disk(&url, tmp.path(), "item", None, 4, &cfg)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"abc");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, tmp.path().join("link")).unwrap();
            let url = reply("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nxyz").await;
            assert!(
                stream_http_to_disk(&url, tmp.path(), "link", None, 4, &cfg)
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read(&file).unwrap(), b"abc");
        }
    }

    #[tokio::test]
    async fn interrupted_body_leaves_no_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let cfg = config();
        let mut request = Box::pin(stream_http_to_disk(
            &url,
            tmp.path(),
            "file",
            None,
            64,
            &cfg,
        ));
        let mut peer = tokio::select! {
            _ = &mut request => panic!(),
            peer = listener.accept() => peer.unwrap().0,
        };
        tokio::select! {
            _ = &mut request => panic!(),
            result = async {
                let mut buf = [0; 2048];
                peer.read_exact(&mut buf[..3]).await.unwrap();
                peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\nabc").await
            } => result.unwrap(),
        }
        drop(request);
        assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn concurrent_and_cancelled_writes_cannot_replace_the_winner() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let dest = dir.join("winner");
        let run = async |body: &str| {
            let raw = reply(format!(
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{body}"
            ))
            .await;
            stream_http_to_disk(&raw, dir, "winner", None, 4, &config()).await
        };
        let (ready, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut cancelled = Box::pin(BEFORE_PUBLISH.scope(ready.clone(), run("bad")));
        let cancel = tokio::select! {
            _ = &mut cancelled => panic!(),
            signal = rx.recv() => signal.unwrap(),
        };
        let mut pair =
            Box::pin(BEFORE_PUBLISH.scope(ready, async { tokio::join!(run("one"), run("two")) }));
        let (a, b) = tokio::select! {
            _ = &mut pair => panic!(),
            signals = async { (rx.recv().await.unwrap(),rx.recv().await.unwrap()) } => signals,
        };
        assert!(!dest.exists());
        a.send(()).unwrap();
        b.send(()).unwrap();
        let (first, second) = pair.await;
        assert_ne!(first.is_ok(), second.is_ok());
        drop(cancelled);
        assert!(cancel.send(()).is_err());
        assert_eq!(
            std::fs::read(dest).unwrap(),
            if first.is_ok() { b"one" } else { b"two" }
        );
        assert_eq!(dir.read_dir().unwrap().count(), 1);
    }

    #[tokio::test]
    async fn proxy_resolves_names_and_cannot_redirect_to_private_hosts() {
        let cfg = Config::default();
        let url = Url::parse("http://download.invalid/item").unwrap();
        for (response, ok) in [
            ("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc", true),
            (
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1/\r\nContent-Length: 0\r\n\r\n",
                false,
            ),
        ] {
            let proxy = reply(response).await;
            assert!(route(&cfg, Some(&proxy)).is_err());
            let client = save::transfer_client(&cfg, Some(Url::parse(&proxy).unwrap())).unwrap();
            assert_eq!(fetch(client, url.clone(), false, 2, 4).await.is_ok(), ok);
        }
        let mut cfg = cfg;
        cfg.network.private_mode = true;
        assert!(route(&cfg, None).is_err());
        assert!(super::super::parse_socks_socket_addr("socks5://127.0.0.1:9050").is_none());
        assert!(!super::super::looks_like_streaming_media_url(
            "https://example.org/doc?next=youtu.be/clip"
        ));
        assert_eq!(
            origin("https://user:private-marker@example.org/secret?test"),
            "https://example.org"
        );
    }
}

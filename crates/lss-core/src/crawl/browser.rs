use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;

use crate::config::{BrowserConfig, NetworkConfig};
use crate::crawl::urlencoding_component;
use crate::error::{LssError, Result};
use crate::http::build_client;

/// Summary of available browser escalation tiers detected on this host or configured by env/config.
#[derive(Debug, Clone)]
pub struct DetectedBrowserTier {
    pub kind: String,
    pub target: String,
}

/// Public rendering never discovers a personal browser session or the retired extension.
fn automatic_lsu(
    cfg: &BrowserConfig,
    private: bool,
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> Option<String> {
    if private || !cfg.auto_detect_local || cfg.chrome_bin.as_deref().is_some_and(|s| !s.is_empty())
    {
        return None;
    }
    lookup("lsu").or_else(|| lookup("lsc"))
}

fn is_lsu(bin: &str) -> bool {
    let name = std::path::Path::new(bin)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    name.eq_ignore_ascii_case("lsu")
        || name.eq_ignore_ascii_case("local-studio-use")
        || name.eq_ignore_ascii_case("lsc")
        || name.eq_ignore_ascii_case("local-studio-computer-cli")
}

fn cli_kind(bin: &str) -> &'static str {
    let _ = bin;
    "local_studio_use"
}

/// Report the first non-private renderer in the same order used by the crawler.
pub fn detect_available_browser(cfg: &BrowserConfig) -> Option<DetectedBrowserTier> {
    let tier = |kind: &str, target: &str| {
        Some(DetectedBrowserTier {
            kind: kind.into(),
            target: target.into(),
        })
    };
    if let Some(url) = cfg.browserless_url.as_deref().filter(|s| !s.is_empty()) {
        return tier("browserless_cdp", url);
    }
    if let Some(bin) = cfg
        .local_studio_browser_bin
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        return tier(cli_kind(bin), bin);
    }
    if let Some(bin) = automatic_lsu(cfg, false, find_in_path) {
        return tier("local_studio_use", &bin);
    }
    if let Some(chrome) = chromium(cfg) {
        return tier("headless_chromium", &chrome);
    }
    tier(
        "custom_renderer",
        cfg.renderer_url.as_deref().filter(|s| !s.is_empty())?,
    )
}

fn chromium(cfg: &BrowserConfig) -> Option<String> {
    cfg.chrome_bin
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cfg.auto_detect_local
                .then(find_local_chromium_binary)
                .flatten()
        })
}

/// Find a clean headless-capable Chromium-based browser on PATH or standard OS install paths.
/// Explicitly avoids touching Helium or user-specific default profiles.
pub fn find_local_chromium_binary() -> Option<String> {
    #[allow(unused_mut)]
    let mut candidates: Vec<String> = vec![
        "chromium".into(),
        "chromium-browser".into(),
        "google-chrome-stable".into(),
        "google-chrome".into(),
        "chrome".into(),
        "brave-browser".into(),
        "brave".into(),
        "microsoft-edge".into(),
        "msedge".into(),
        "/usr/bin/chromium".into(),
        "/usr/bin/google-chrome-stable".into(),
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
        "/Applications/Chromium.app/Contents/MacOS/Chromium".into(),
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser".into(),
    ];

    #[cfg(windows)]
    {
        for env_key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(env_key) {
                let base = PathBuf::from(root);
                for rel in [
                    r"Google\Chrome\Application\chrome.exe",
                    r"Microsoft\Edge\Application\msedge.exe",
                    r"BraveSoftware\Brave-Browser\Application\brave.exe",
                ] {
                    candidates.push(base.join(rel).to_string_lossy().into_owned());
                }
            }
        }
    }

    for candidate in candidates {
        let p = std::path::Path::new(&candidate);
        if p.is_absolute() {
            if p.is_file() {
                return Some(candidate);
            }
        } else if let Some(found) = find_in_path(&candidate) {
            // Ensure symlink doesn't point at Helium personal browser.
            let resolved = std::fs::canonicalize(&found)
                .map(|p| p.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !resolved.contains("helium") {
                return Some(found);
            }
        }
    }
    None
}

fn find_in_path(bin: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{bin}.{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext.to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

/// Try the configured service or CLI, then local rendering and the HTTP renderer.
/// Never attempts to solve CAPTCHAs or anti-bot challenges.
/// In `private_mode`, refuses to launch a direct-IP browser tier unless `proxy_url` is supplied.
pub async fn fetch_via_browser_escalation(
    url: &str,
    browser_cfg: &BrowserConfig,
    net: &NetworkConfig,
) -> Result<Option<(String, String)>> {
    fetch_via_browser_escalation_with_transport(url, browser_cfg, net, None, net.private_mode).await
}

pub async fn fetch_via_browser_escalation_with_transport(
    url: &str,
    browser_cfg: &BrowserConfig,
    net: &NetworkConfig,
    proxy_url: Option<&str>,
    private_mode: bool,
) -> Result<Option<(String, String)>> {
    if private_mode && proxy_url.is_none() {
        // Never leak the user's real IP via a browser escalation in private mode.
        return Ok(None);
    }

    // Tier 1: Browserless v2 `/content`
    if let Some(base) = browser_cfg
        .browserless_url
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        let html = fetch_via_browserless(
            url,
            base,
            browser_cfg.browserless_token.as_deref(),
            proxy_url,
            net,
        )
        .await?;
        return Ok(Some((html, "browserless_cdp".to_string())));
    }

    // The CLI and HTTP renderer cannot enforce a requested proxy.
    let direct = !private_mode && proxy_url.is_none();
    if direct
        && let Some(bin) = browser_cfg
            .local_studio_browser_bin
            .as_deref()
            .filter(|s| !s.is_empty())
    {
        let text = fetch_via_local_studio_use(url, bin, net.timeout_secs).await?;
        return Ok(Some((text, cli_kind(bin).to_string())));
    }

    if let Some(bin) = automatic_lsu(browser_cfg, !direct, find_in_path)
        && let Ok(html) = fetch_via_local_studio_use(url, &bin, net.timeout_secs).await
        && !html.trim().is_empty()
    {
        return Ok(Some((html, "local_studio_use".into())));
    }

    if let Some(chrome) = chromium(browser_cfg)
        && let Ok(html) =
            fetch_via_headless_chromium(url, &chrome, proxy_url, net.timeout_secs).await
        && html.len() > 200
    {
        return Ok(Some((html, "headless_chromium".to_string())));
    }

    // Tier 5: Generic HTTP renderer (e.g. Lightpanda / Splash)
    if direct
        && let Some(renderer) = browser_cfg
            .renderer_url
            .as_deref()
            .filter(|s| !s.is_empty())
    {
        let html = fetch_via_custom_renderer(url, renderer, net).await?;
        return Ok(Some((html, "custom_renderer".to_string())));
    }

    Ok(None)
}

async fn fetch_via_browserless(
    target_url: &str,
    browserless_base: &str,
    token: Option<&str>,
    proxy_url: Option<&str>,
    net: &NetworkConfig,
) -> Result<String> {
    let mut local_net = net.clone();
    local_net.allow_private_urls = true;
    let client = build_client(&local_net, None)?;

    let mut endpoint = format!("{}/content", browserless_base.trim_end_matches('/'));
    let mut q_params = Vec::new();
    if let Some(tok) = token.filter(|s| !s.is_empty()) {
        q_params.push(format!("token={}", urlencoding_component(tok)));
    }
    if let Some(proxy) = proxy_url.filter(|s| !s.is_empty()) {
        q_params.push(format!("--proxy-server={}", urlencoding_component(proxy)));
    }
    if !q_params.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&q_params.join("&"));
    }

    let payload = json!({
        "url": target_url,
        "rejectResourceTypes": ["image", "media", "font", "stylesheet"],
        "gotoOptions": {
            "waitUntil": "networkidle2",
            "timeout": (net.timeout_secs.max(10) * 1000)
        }
    });

    let resp = client
        .post(&endpoint)
        .json(&payload)
        .timeout(Duration::from_secs(net.timeout_secs.max(15) + 5))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "browserless".to_string(),
            message: format!("failed to call Browserless /content: {e}"),
        })?;

    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "browserless".to_string(),
            message: format!("Browserless returned HTTP {}", resp.status()),
        });
    }

    resp.text().await.map_err(|e| LssError::Upstream {
        provider: "browserless".to_string(),
        message: format!("failed to read Browserless response: {e}"),
    })
}

async fn fetch_via_headless_chromium(
    target_url: &str,
    chrome_bin: &str,
    proxy_url: Option<&str>,
    timeout_secs: u64,
) -> Result<String> {
    // Ephemeral isolated profile directory (always deleted when done; never touches user browser profiles).
    // Prefer short `/tmp/lss-c-...` on Unix so Chromium's AF_UNIX SingletonSocket never exceeds the 108-byte sun_path limit
    // inside deeply nested TMPDIR / XDG_RUNTIME_DIR agent sandboxes.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let base_tmp = if cfg!(unix) && std::path::Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let profile_dir: PathBuf = base_tmp.join(format!("lss-c-{}-{nonce:x}", std::process::id()));
    let _ = std::fs::create_dir_all(&profile_dir);

    let mut cmd = Command::new(chrome_bin);
    #[cfg(unix)]
    {
        cmd.env("TMPDIR", &profile_dir);
        cmd.env("XDG_RUNTIME_DIR", &profile_dir);
    }
    cmd.args([
        "--headless=new",
        "--incognito",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-gpu",
        "--disable-extensions",
        "--disable-background-networking",
        "--disable-sync",
        "--metrics-recording-only",
        "--mute-audio",
        "--blink-settings=imagesEnabled=false",
        "--window-size=1280,900",
        "--virtual-time-budget=5500",
        "--dump-dom",
    ]);
    cmd.arg(format!("--user-data-dir={}", profile_dir.display()));
    if let Some(proxy) = proxy_url.filter(|s| !s.is_empty()) {
        // Chromium accepts socks5:// (and routes DNS through socks5 by default when proxy-server is socks5://).
        let normalized = proxy.replacen("socks5h://", "socks5://", 1);
        cmd.arg(format!("--proxy-server={normalized}"));
    }
    cmd.arg(target_url);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::null());

    let child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_dir_all(&profile_dir);
        LssError::ToolMissing {
            tool: chrome_bin.to_string(),
            hint: format!("failed to spawn headless Chromium ({e})"),
        }
    })?;

    let wait_budget = Duration::from_secs(timeout_secs.clamp(8, 25));
    let res = tokio::time::timeout(wait_budget, child.wait_with_output()).await;
    let _ = std::fs::remove_dir_all(&profile_dir);

    let output = res
        .map_err(|_| LssError::Upstream {
            provider: "headless_chromium".to_string(),
            message: format!(
                "headless Chromium timed out after {}s",
                wait_budget.as_secs()
            ),
        })?
        .map_err(|e| LssError::Upstream {
            provider: "headless_chromium".to_string(),
            message: e.to_string(),
        })?;

    if !output.status.success() && output.stdout.is_empty() {
        return Err(LssError::Upstream {
            provider: "headless_chromium".to_string(),
            message: format!("headless Chromium exited {}", output.status),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn fetch_via_custom_renderer(
    target_url: &str,
    renderer_base: &str,
    net: &NetworkConfig,
) -> Result<String> {
    let mut local_net = net.clone();
    local_net.allow_private_urls = true;
    let client = build_client(&local_net, None)?;

    let encoded = urlencoding_component(target_url);
    let endpoint = if renderer_base.contains("{url}") {
        renderer_base.replace("{url}", &encoded)
    } else if renderer_base.contains('?') {
        format!("{renderer_base}&url={encoded}")
    } else {
        format!("{renderer_base}?url={encoded}")
    };

    let resp = client
        .get(&endpoint)
        .timeout(Duration::from_secs(net.timeout_secs.max(15)))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "custom_renderer".to_string(),
            message: format!("failed to call renderer: {e}"),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "custom_renderer".to_string(),
            message: format!("renderer returned HTTP {}", resp.status()),
        });
    }
    resp.text().await.map_err(|e| LssError::Upstream {
        provider: "custom_renderer".to_string(),
        message: e.to_string(),
    })
}

async fn fetch_via_local_studio_use(
    target_url: &str,
    bin: &str,
    timeout_secs: u64,
) -> Result<String> {
    let base = std::path::Path::new(bin)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(bin)
        .to_ascii_lowercase();
    let mut command = Command::new(bin);
    if is_lsu(bin) {
        // The extractor expects the rendered DOM, including links, structure and metadata.
        // Keep the URL out of the script even when it contains quotes or newlines.
        let budget = timeout_secs.max(15).saturating_sub(2).min(3600) * 1000;
        let script = format!(
            "return await withTab(process.env.LSS_RENDER_TARGET, p => p.eval({}))",
            serde_json::to_string(include_str!("settle.js")).unwrap()
        );
        command.env("LSS_RENDER_TARGET", target_url).args([
            "repl",
            "--timeout",
            &budget.to_string(),
            "-e",
            &script,
        ]);
    } else if base == "ardia" || base == "ardia.exe" {
        command.args(["browse", target_url]);
    } else {
        command.args(["read", target_url]);
    }
    let child = command.kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| LssError::ToolMissing {
            tool: bin.to_string(),
            hint: format!("could not launch Local Studio Use CLI ({e}); install Students-of-Local/local-studio-use"),
        })?;

    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs.max(15)),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| LssError::Upstream {
        provider: "local-studio-use".to_string(),
        message: format!("timed out waiting for {base} read"),
    })?
    .map_err(|e| LssError::Upstream {
        provider: "local-studio-use".to_string(),
        message: e.to_string(),
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(LssError::Upstream {
            provider: "local-studio-use".to_string(),
            message: format!("{base} exited {}: {}", output.status, stderr.trim()),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn automatic_rendering_respects_transport_and_fallback() {
        use std::os::unix::fs::PermissionsExt;
        // A child test gets its own PATH. Other tests can discover browsers concurrently.
        if let Ok(mode) = std::env::var("LSS_TEST_RENDER_CASE") {
            let proxy = (mode == "proxy").then_some("socks5h://127.0.0.1:1234");
            let (html, kind) = fetch_via_browser_escalation_with_transport(
                "https://example.org/",
                &BrowserConfig::default(),
                &NetworkConfig::default(),
                proxy,
                false,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                kind,
                if mode == "auto" {
                    "local_studio_use"
                } else {
                    "headless_chromium"
                }
            );
            assert_eq!(
                html.contains("--proxy-server=socks5://127.0.0.1:1234"),
                proxy.is_some()
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for (name, script) in [
            (
                "lsu",
                r#"echo called > "$PATH/called"
[ "$LSS_TEST_RENDER_CASE" != fallback ] || exit 1
echo '<main>LSU</main>'"#,
            ),
            ("chromium", r#"printf '%0250d %s' 0 "$*""#),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for mode in ["proxy", "auto", "fallback"] {
            let result = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "crawl::browser::tests::automatic_rendering_respects_transport_and_fallback",
                ])
                .env("PATH", dir.path())
                .env("LSS_TEST_RENDER_CASE", mode)
                .output()
                .await
                .unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && stdout.contains("1 passed"),
                "{stdout}"
            );
            let called = dir.path().join("called");
            assert_eq!(called.exists(), mode != "proxy");
            if called.exists() {
                std::fs::remove_file(called).unwrap();
            }
        }
    }

    #[test]
    fn public_auto_rendering_prefers_lsu_falls_back_to_lsc_and_preserves_explicit_chrome() {
        let mut cfg = BrowserConfig::default();
        assert_eq!(
            automatic_lsu(&cfg, false, |name| Some(name.into())).as_deref(),
            Some("lsu")
        );
        assert_eq!(
            automatic_lsu(&cfg, false, |name| (name == "lsc").then(|| name.into())).as_deref(),
            Some("lsc")
        );
        assert!(automatic_lsu(&cfg, true, |_| panic!("private lookup")).is_none());
        cfg.chrome_bin = Some("pinned".into());
        assert!(automatic_lsu(&cfg, false, |_| panic!("unexpected lookup")).is_none());
        assert_eq!(detect_available_browser(&cfg).unwrap().target, "pinned");
        cfg.auto_detect_local = false;
        cfg.chrome_bin = None;
        assert!(automatic_lsu(&cfg, false, |_| panic!("disabled lookup")).is_none());
        cfg.local_studio_browser_bin = Some("LSU.CMD".into());
        assert_eq!(
            detect_available_browser(&cfg).unwrap().kind,
            "local_studio_use"
        );
        assert!(is_lsu("lsu"));
        assert!(is_lsu("local-studio-use"));
        assert!(is_lsu("LSC.CMD"));
        assert!(!is_lsu("local-studio-computer"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn lsu_returns_rendered_markup_and_keeps_the_url_out_of_code() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("lsu");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
set -eu
test "$1" = repl && test "$2" = --timeout && test "$4" = -e || exit 1
case "$5" in *unique-marker*) exit 2;; *document.documentElement.outerHTML*) :;; *) exit 3;; esac
printf '%s' "$5" > "$0.script"
test "$LSS_RENDER_TARGET" = "https://example.org/unique-marker?x='"
printf '<main><h1>Title</h1><a href="/more">Read</a></main>'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let html = fetch_via_local_studio_use(
            "https://example.org/unique-marker?x='",
            bin.to_str().unwrap(),
            15,
        )
        .await
        .unwrap();
        let script = std::fs::read_to_string(bin.with_extension("script")).unwrap();
        assert!(script.contains(&serde_json::to_string(include_str!("settle.js")).unwrap()));
        assert!(html.contains("<h1>Title</h1>") && html.contains("href="));
    }
}

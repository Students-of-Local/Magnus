//! Pure-Rust VirusTotal YARA-X rule compilation and scanning engine.
//!
//! Ships an embedded high-signal YARA-X ruleset covering reverse shells, staged droppers,
//! credential/SSH/keychain exfiltration, obfuscated dynamic execution, Office VBA macro
//! launchers, PDF exploit primitives, and supply-chain / agent-hijack payloads, while also
//! supporting arbitrary external `.yar` / `.yara` files and rule directories.

use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use crate::error::{LssError, Result};
use crate::scanner::{ThreatCategory, ThreatFinding, ThreatSeverity};

/// Embedded high-signal YARA-X ruleset compiled once and cached process-wide.
pub const BUILTIN_YARA_RULES: &str = r#"
rule LSS_ReverseShell_Interactive {
    meta:
        severity = "critical"
        detail = "Interactive reverse shell payload detected"
    strings:
        $bash_tcp = /bash\s+-i\s+>&\s*\/dev\/tcp\/[0-9a-zA-Z._-]+\/[0-9]+/ nocase
        $nc_exec  = /\b(nc|ncat|netcat)\b[^\n]{0,40}\s(-e|-c)\s+(\/bin\/)?(sh|bash|zsh|cmd)/ nocase
        $py_sock  = "socket.socket(" ascii
        $py_dup   = "os.dup2(" ascii
        $py_pty   = "pty.spawn(" ascii
        $ps_tcp   = "Net.Sockets.TCPClient" ascii nocase
        $ps_strm  = "GetStream(" ascii nocase
    condition:
        $bash_tcp or $nc_exec or ($py_sock and ($py_dup or $py_pty)) or ($ps_tcp and $ps_strm)
}

rule LSS_Staged_Remote_Dropper {
    meta:
        severity = "critical"
        detail = "Remote download piped directly into shell or script interpreter"
    strings:
        $curl_pipe = /\b(curl|wget)\b[^\n|]{1,180}\|\s*(sudo\s+)?(\/bin\/|\/usr\/bin\/)?(sh|bash|zsh|python3?|perl)\b/ nocase
        $ps_iex    = /IEX\s*\(\s*\(New-Object\s+Net\.WebClient\)\.Download(String|File)/ nocase
        $ps_irm    = /\b(irm|Invoke-RestMethod)\b[^\n|]{1,120}\|\s*(iex|Invoke-Expression)\b/ nocase
    condition:
        any of them
}

rule LSS_Obfuscated_Code_Execution {
    meta:
        severity = "high"
        detail = "Obfuscated payload decoded directly into eval/exec"
    strings:
        $py_b64_exec  = /(exec|eval)\s*\(\s*(compile\s*\(\s*)?base64\.b64decode\s*\(/ nocase
        $py_zlib_exec = /(exec|eval)\s*\(\s*zlib\.decompress\s*\(/ nocase
        $py_marshal   = /(exec|eval)\s*\(\s*marshal\.loads\s*\(/ nocase
        $js_atob_eval = /\b(eval|Function)\s*\(\s*(atob|Buffer\.from)\s*\(/ nocase
        $ps_enc_cmd   = /powershell(\.exe)?\s+[^\n]{0,60}(-enc|-encodedcommand)\s+[A-Za-z0-9+\/=]{24,}/ nocase
    condition:
        any of them
}

rule LSS_Credential_Exfiltration_Chain {
    meta:
        severity = "critical"
        detail = "Sensitive credential store access combined with network exfiltration"
    strings:
        $cred_ssh     = ".ssh/id_rsa" ascii
        $cred_ed25519 = ".ssh/id_ed25519" ascii
        $cred_aws     = ".aws/credentials" ascii
        $cred_keych   = "security find-generic-password" ascii
        $cred_kube    = ".kube/config" ascii
        $net_curl     = "curl " ascii nocase
        $net_wget     = "wget " ascii nocase
        $net_http     = "https://" ascii nocase
        $net_urllib   = "urllib.request" ascii
        $net_requests = "requests.post(" ascii
    condition:
        (1 of ($cred_*)) and (1 of ($net_*))
}

rule LSS_Office_Macro_AutoExec_Dropper {
    meta:
        severity = "critical"
        detail = "Office VBA auto-execute macro combined with shell or process launcher"
    strings:
        $auto1 = "AutoOpen" ascii nocase
        $auto2 = "Document_Open" ascii nocase
        $auto3 = "Workbook_Open" ascii nocase
        $auto4 = "Auto_Open" ascii nocase
        $act1  = "WScript.Shell" ascii nocase
        $act2  = "Shell(" ascii nocase
        $act3  = "CreateObject(" ascii nocase
        $act4  = "URLDownloadToFile" ascii nocase
        $act5  = "powershell" ascii nocase
    condition:
        (1 of ($auto*)) and (1 of ($act*))
}

rule LSS_Pdf_Active_Exploit_Action {
    meta:
        severity = "high"
        detail = "PDF document contains active JavaScript, Launch, or OpenAction exploit primitives"
    strings:
        $pdf_hdr = "%PDF-" ascii
        $js1     = "/JavaScript" ascii
        $js2     = "/JS" ascii
        $launch  = "/Launch" ascii
        $open    = "/OpenAction" ascii
        $aa      = "/AA" ascii
    condition:
        $pdf_hdr at 0 and ($launch or ($open and ($js1 or $js2)) or ($aa and $js1))
}

rule LSS_SupplyChain_Persistence_Hook {
    meta:
        severity = "high"
        detail = "Suspicious persistence or shell rc injection pattern"
    strings:
        $rc1 = ">> ~/.bashrc" ascii
        $rc2 = ">> ~/.zshrc" ascii
        $rc3 = ">> $HOME/.bashrc" ascii
        $rc4 = ">> $HOME/.zshrc" ascii
        $cron = "crontab -" ascii
        $ld_pre = "/etc/ld.so.preload" ascii
    condition:
        any of them
}
"#;

/// Compiled YARA-X engine holding ready-to-scan `yara_x::Rules`.
pub struct YaraEngine {
    rules: yara_x::Rules,
    rule_count: usize,
}

impl YaraEngine {
    /// Compile the built-in YARA-X ruleset.
    pub fn builtin() -> Result<Self> {
        Self::compile_sources(&[(BUILTIN_YARA_RULES.to_string(), "<builtin>")])
    }

    /// Compile custom `.yar`/`.yara` files or directories, optionally combined with built-in rules.
    pub fn from_paths(paths: &[&Path], include_builtin: bool) -> Result<Self> {
        let mut sources: Vec<(String, String)> = Vec::new();
        if include_builtin {
            sources.push((BUILTIN_YARA_RULES.to_string(), "<builtin>".to_string()));
        }
        for path in paths {
            collect_yara_sources(path, &mut sources)?;
        }
        let borrowed: Vec<(String, &str)> = sources
            .iter()
            .map(|(src, name)| (src.clone(), name.as_str()))
            .collect();
        Self::compile_sources(&borrowed)
    }

    /// Compile raw YARA source text (used by tests and programmatic callers).
    pub fn from_source(src: &str, include_builtin: bool) -> Result<Self> {
        let mut sources = Vec::new();
        if include_builtin {
            sources.push((BUILTIN_YARA_RULES.to_string(), "<builtin>"));
        }
        sources.push((src.to_string(), "<custom>"));
        Self::compile_sources(&sources)
    }

    fn compile_sources(sources: &[(String, &str)]) -> Result<Self> {
        let mut compiler = yara_x::Compiler::new();
        for (src, label) in sources {
            compiler
                .add_source(src.as_str())
                .map_err(|e| LssError::Parse {
                    source_name: label.to_string(),
                    message: format!("YARA-X compile error: {e}"),
                })?;
        }
        let rules = compiler.build();
        let rule_count = rules.iter().count();
        Ok(Self { rules, rule_count })
    }

    pub fn rule_count(&self) -> usize {
        self.rule_count
    }

    /// Scan raw bytes with this compiled YARA-X engine and append findings.
    pub fn scan_buffer(
        &self,
        data: &[u8],
        container_path: Option<&str>,
        findings: &mut Vec<ThreatFinding>,
        seen: &mut HashSet<String>,
    ) {
        let mut scanner = yara_x::Scanner::new(&self.rules);
        scanner.set_timeout(std::time::Duration::from_secs(5));
        let Ok(results) = scanner.scan(data) else {
            return;
        };
        for matched_rule in results.matching_rules() {
            let id = matched_rule.identifier().to_string();
            let dedup_key = format!("yara:{id}:{}", container_path.unwrap_or(""));
            if !seen.insert(dedup_key) {
                continue;
            }
            let mut severity = ThreatSeverity::High;
            let mut detail = format!("Matched YARA-X rule '{id}'");
            for (k, v) in matched_rule.metadata() {
                if k == "severity"
                    && let yara_x::MetaValue::String(s) = v
                {
                    severity = match s.to_ascii_lowercase().as_str() {
                        "critical" => ThreatSeverity::Critical,
                        "high" => ThreatSeverity::High,
                        "medium" => ThreatSeverity::Medium,
                        "low" => ThreatSeverity::Low,
                        _ => severity,
                    };
                } else if k == "detail"
                    && let yara_x::MetaValue::String(s) = v
                {
                    detail = s.to_string();
                }
            }
            let first_offset = matched_rule
                .patterns()
                .flat_map(|p| p.matches())
                .map(|m| m.range().start)
                .min();

            findings.push(ThreatFinding {
                rule: format!("YARA.{id}"),
                category: ThreatCategory::YaraRule,
                severity,
                detail,
                offset: first_offset,
                container_path: container_path.map(ToOwned::to_owned),
            });
        }
    }
}

/// Process-wide singleton for the embedded YARA-X ruleset (zero per-scan compile cost).
pub fn builtin_yara_engine() -> &'static YaraEngine {
    static ENGINE: OnceLock<YaraEngine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        YaraEngine::builtin().expect("embedded BUILTIN_YARA_RULES must compile cleanly")
    })
}

fn collect_yara_sources(path: &Path, out: &mut Vec<(String, String)>) -> Result<()> {
    if path.is_file() {
        let src = std::fs::read_to_string(path).map_err(|e| LssError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        out.push((src, path.display().to_string()));
        return Ok(());
    }
    if path.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .map_err(|e| LssError::Io {
                path: path.display().to_string(),
                message: e.to_string(),
            })?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                collect_yara_sources(&p, out)?;
            } else if p.is_file() {
                let ext = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(ext.as_str(), "yar" | "yara") {
                    collect_yara_sources(&p, out)?;
                }
            }
        }
        return Ok(());
    }
    Err(LssError::Io {
        path: path.display().to_string(),
        message: "YARA rule path does not exist".to_string(),
    })
}

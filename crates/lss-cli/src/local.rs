use std::ffi::OsString;
use std::process::{Command, Stdio};

#[derive(Clone, clap::ValueEnum)]
pub enum Tool {
    /// Check stdin for possible disclosure. Use --jsonl for JSON Lines. Reports counts, line numbers and warning categories.
    Audit,
    /// Read research cards with show or gaps. Collect report text with report.
    Board,
    /// Match an image inside a PDF or EPUB. Needs NumPy, OpenCV and Poppler for PDF.
    Book,
    /// Export a page, crop, OCR or ruled table. Needs Pillow and optional Tesseract.
    Capture,
    /// Collect stdin as a private JSON Lines file. Also available as lss collect.
    Dataset,
    /// Index, find and extract audio or video. See events models for pinned weights.
    Events,
    /// Find family and associate leads. Pipe a JSON name request line followed by CSV.
    Genealogy,
    /// Track small motion in MP4 START_MS END_MS with OpenCV and FFmpeg.
    Motion,
    /// Inspect csv FILE COLUMN, python FILE or stl FILE [--near X Y Z].
    Inspect,
    /// Run diff, integrate, series or factor on an expression in x with SymPy.
    Math,
    /// Offline GPS. Use index/find/stream for places, roads/route for trips or trails/trail for GPX.
    Places,
    /// Compare publisher claims, hosting hints and declared dependencies from JSON stdin.
    Provenance,
    /// Offline session summaries. Pipe JSONL to index DB or one JSON search to find DB.
    Traces,
}

pub fn error() -> i32 {
    println!(r#"{{"error":"Check lss local --help and LSS_LOCAL_PYTHON (Python 3.11+)"}}"#);
    2
}

// The executable selects the source. User arguments start after both fixed values.
// -I excludes the current directory, user site and PYTHONPATH from module lookup.
const START: &str = r#"
import sys
program = sys.argv.pop(1)
sys.argv[0] = 'lss local ' + sys.argv.pop(1)
try:
    exec(compile(program, '<local>', 'exec'))
except SystemExit as e:
    if not e.code or (isinstance(e.code, int) and sys.argv[0] != 'lss local book'):
        raise
except Exception:
    pass
else:
    sys.exit(0)
print('{"error":"Check local inputs, optional packages and docs/local.md"}')
sys.exit(2)
"#;

pub fn run(tool: &Tool, args: &[OsString]) -> i32 {
    use clap::ValueEnum;
    let program = match tool {
        Tool::Board => include_str!("../../../scripts/lss-board"),
        Tool::Book => include_str!("../../../scripts/lss-figures"),
        Tool::Capture => include_str!("local/capture.py"),
        Tool::Dataset => include_str!("local/dataset.py"),
        Tool::Events => include_str!("local/events.py"),
        Tool::Genealogy => include_str!("local/genealogy.py"),
        Tool::Motion => include_str!("local/motion.py"),
        Tool::Inspect => include_str!("local/inspect_data.py"),
        Tool::Math => include_str!("local/calculus.py"),
        Tool::Provenance => include_str!("local/provenance.py"),
        Tool::Audit | Tool::Traces => include_str!("local/traces.py"),
        Tool::Places => include_str!("local/places.py"),
    };
    let runtime = matches!(tool, Tool::Events | Tool::Math)
        .then(|| std::env::var_os("LSS_MEDIA_PYTHON"))
        .flatten()
        .or_else(|| std::env::var_os("LSS_LOCAL_PYTHON"))
        .unwrap_or_else(|| "python3".into());
    // Clap forwards everything after the first positional, including the global JSON flag.
    let args = match args {
        [rest @ .., last] if last == "--json" && !rest.iter().any(|a| a == "--") => rest,
        args => args,
    };
    let mut cmd = Command::new(runtime);
    cmd.args([
        "-I",
        "-c",
        START,
        program,
        tool.to_possible_value().unwrap().get_name(),
    ])
    .args(args)
    .env_remove("FFREPORT")
    .stdin(
        if matches!(
            tool,
            Tool::Places
                | Tool::Audit
                | Tool::Genealogy
                | Tool::Traces
                | Tool::Provenance
                | Tool::Dataset
        ) {
            Stdio::inherit()
        } else {
            Stdio::null()
        },
    )
    .stderr(Stdio::null());
    // Board stdout can be a dataset. Keep its sanitized diagnostics separate.
    if matches!(tool, Tool::Board) {
        cmd.stdin(Stdio::inherit()).stderr(Stdio::inherit());
    }
    // Keep one PID so the client deadline also stops the interpreter.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let _ = cmd.exec();
    }
    #[cfg(not(unix))]
    if let Ok(status) = cmd.status() {
        return status.code().unwrap_or(2);
    }
    if matches!(tool, Tool::Board) {
        eprintln!("Check LSS_LOCAL_PYTHON and Python 3.11+.");
        return 2;
    }
    error()
}

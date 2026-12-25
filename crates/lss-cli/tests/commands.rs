use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const LSS: &str = env!("CARGO_BIN_EXE_lss");
const MS: &str = env!("CARGO_BIN_EXE_ms");

fn invoke(binary: &str, args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(binary)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("PATH")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn help_and_version_use_the_invoked_name() {
    for (binary, name) in [(LSS, "lss"), (MS, "ms")] {
        let version = invoke(binary, &["--version"], b"");
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8(version.stdout).unwrap().trim(),
            format!("{name} {}", env!("CARGO_PKG_VERSION"))
        );
        let suffix = std::env::consts::EXE_SUFFIX;
        let help = invoke(binary, &["files", "--help"], b"");
        assert!(help.status.success());
        assert!(
            String::from_utf8(help.stdout)
                .unwrap()
                .contains(&format!("Usage: {name}{suffix} files "))
        );
    }
}

fn same_json(args: &[&str], input: &[u8], code: i32) -> Value {
    let expected = invoke(LSS, args, input);
    let result = invoke(MS, args, input);
    assert_eq!(result.status.code(), Some(code));
    assert_eq!(result, expected);
    assert!(result.stderr.is_empty());
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn file_search_and_piped_batch_match() {
    let single = same_json(&["files", "src/bin", "ms.rs", "--json"], b"", 0);
    assert_eq!(single["paths"], json!(["ms.rs"]));
    let batch = same_json(
        &["files", "src/bin", "--batch"],
        br#"["ms.rs","lss.rs"]"#,
        0,
    );
    assert_eq!(batch[0], single);
    assert_eq!(batch[1]["paths"], json!(["lss.rs"]));
}

#[test]
fn malformed_input_stays_private() {
    let error = same_json(&["files", "src/bin", "--batch"], b"private-marker", 1);
    assert_eq!(error["ok"], false);
    assert!(!error.to_string().contains("private-marker"));
}

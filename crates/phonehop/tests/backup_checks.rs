//! What the program says about backups that are old, new or not what they seem.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A backup made by phonehop 0.1.0.
fn v010(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../phonehop-core/tests/fixtures/backup-v0.1.0")
        .join(name)
}

/// Exit code, and both outputs.
fn run(command: &str, backup: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_phonehop"))
        .env_remove("PHONEHOP_PASSWORD")
        .arg(command)
        .arg(backup)
        .args(args)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.code(), String::from_utf8(text).unwrap())
}

#[test]
fn verify_says_what_it_could_not_check_without_the_password() {
    let (code, text) = run("verify", &v010("encrypted"), &[]);
    assert_eq!(code, Some(2), "{text}");
    for name in ["manifest.json.age", "report.json.age"] {
        let line = format!("  not checked: {name} ");
        assert!(text.contains(&line), "{text}");
    }
    let (code, text) = run("verify", &v010("plain"), &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(!text.contains("not checked"), "{text}");
}

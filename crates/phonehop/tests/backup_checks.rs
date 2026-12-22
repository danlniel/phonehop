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

/// Values that a later version may write into the manifest.
#[test]
fn inspect_shows_what_it_knows_of_a_newer_backup() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["header.json", "manifest.json"] {
        std::fs::copy(v010("plain").join(name), tmp.path().join(name)).unwrap();
    }
    let path = tmp.path().join("manifest.json");
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut part = m["parts"][0].clone();
    part["series"] = "holograms".into();
    part["category"] = "holograms".into();
    m["parts"].as_array_mut().unwrap().push(part);
    m["categories"][1]["included"] = false.into();
    m["categories"][1]["newer_reason"] = "needs_a_nose".into();
    std::fs::write(&path, serde_json::to_vec(&m).unwrap()).unwrap();
    let (code, text) = run("inspect", tmp.path(), &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("photos     DCIM"), "{text}");
    // Below the list, after an empty line.
    assert!(
        text.contains(
            "\n\nThis backup also has data from a newer phonehop. Update phonehop to restore it.\n"
        ),
        "{text}"
    );
    assert!(
        text.find("photos     DCIM") < text.find("This backup also"),
        "{text}"
    );
    assert!(
        !text.contains("\\n"),
        "a line break that is shown, not made: {text}"
    );
    let (_, text) = run("inspect", &v010("plain"), &[]);
    assert!(!text.contains("newer phonehop"), "{text}");
}

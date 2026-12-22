//! Every option does what it says, and what is wrong with a command line is said.
#![cfg(feature = "fake")]

mod support;

use support::*;

#[test]
fn a_wrong_command_line_is_one_json_line_with_json() {
    for (args, says) in [
        (&["--json", "backup", "--level", "30"][..], "30"),
        (&["frobnicate", "--json"], "frobnicate"),
        (&["check", "--json", "--no-such-option"], "--no-such-option"),
        (&["--json"], "Usage"),
    ] {
        let out = bin().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(64), "{args:?}: {}", text(&out));
        let lines = events(&out);
        assert_eq!(lines.len(), 1, "{args:?}: {}", text(&out));
        assert_eq!(lines[0]["event"], "error", "{args:?}");
        let message = lines[0]["message"].as_str().unwrap();
        assert!(message.contains(says), "{args:?}: {message}");
        assert!(!message.starts_with("error"), "{args:?}: {message}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "", "{args:?}");
    }
    // Help is text, also with --json, and after `--` it is a file name.
    let out = bin().args(["--json", "--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out).contains("Usage: phonehop"), "{}", text(&out));
    let args = ["inspect", "--", "a", "--json"];
    let out = bin().args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
}

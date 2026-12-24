//! App media in the output of each command.
#![cfg(feature = "fake")]

mod support;

use std::path::Path;
use std::process::Output;

use support::{CHAT, apps_file, bin, events, fake, json, only_entry, outcomes, phone_dir, text};

/// A phone whose chat app has a photo in its media folder, and one that came with the phone.
fn chat_phone() -> tempfile::TempDir {
    let d = phone_dir();
    for (app, bytes) in [(CHAT, 2048), ("com.maker.gallery", 1024)] {
        let folder = d.path().join("Android/media").join(app);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("photo.jpg"), vec![1u8; bytes]).unwrap();
    }
    d
}

fn run(phone: &Path, args: &[&str]) -> Output {
    let extra = tempfile::tempdir().unwrap();
    let mut c = bin();
    fake(&mut c, phone).env("PHONEHOP_FAKE_APPS", apps_file(extra.path()));
    c.args(args).output().unwrap()
}

#[test]
fn check_shows_app_media_per_app() {
    let p = chat_phone();
    let t = text(&run(p.path(), &["check"]));
    let line = t.lines().find(|l| l.contains("App media")).unwrap();
    assert!(line.contains("ready"), "{t}");
    assert!(line.ends_with(" 3.0 KB used on the phone"), "{t}");

    let t = text(&run(p.path(), &["check", "--apps"]));
    let table: Vec<&str> = t.lines().skip_while(|l| !l.contains("Version")).collect();
    let row = |app: &str| {
        let line = table.iter().find(|l| l.trim_start().starts_with(app));
        line.unwrap_or_else(|| panic!("{app}: {t}"))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(row("App "), "App Version APKs Data Media", "{t}");
    assert!(row(CHAT).ends_with("- 2.0 KB"), "{t}");
    // Not in the list of the user's apps: it would never be seen.
    assert_eq!(row("com.maker.gallery"), "com.maker.gallery - - - 1.0 KB");

    let v = json(&run(p.path(), &["check", "--json"]));
    let categories = v["categories"].as_array().unwrap();
    let media = categories.iter().find(|c| c["category"] == "appmedia");
    assert_eq!(media.unwrap()["bytes"], 3072);
    assert_eq!(v["apps"][0]["media_bytes"], 2048);
    assert_eq!(
        v["app_media"],
        serde_json::json!([
            {"package": CHAT, "bytes": 2048},
            {"package": "com.maker.gallery", "bytes": 1024},
        ])
    );
}

#[test]
fn a_phone_without_app_media_has_no_column_for_it() {
    let p = phone_dir();
    let t = text(&run(p.path(), &["check", "--apps"]));
    assert!(!t.contains(" Media"), "{t}");
}

#[test]
fn app_media_through_the_cli() {
    let p = chat_phone();
    let dest = tempfile::tempdir().unwrap();
    let to = dest.path().to_str().unwrap();
    let args = ["backup", "--no-encrypt", "--only", "appmedia", "--to", to];
    let out = run(p.path(), &args);
    let t = text(&out);
    assert!(out.status.success(), "{t}");
    assert!(t.contains("App media") && t.contains("2 done"), "{t}");
    let backup = only_entry(dest.path());
    let b = backup.to_str().unwrap();

    let t = text(&run(p.path(), &["inspect", b]));
    let line = t.lines().find(|l| l.contains(CHAT)).unwrap();
    assert!(
        line.contains("appmedia") && line.contains("1 part(s)"),
        "{t}"
    );
    assert!(!t.contains("older phonehop"), "{t}");

    let new = tempfile::tempdir().unwrap();
    let args = ["--json", "restore", "--yes", "--apps", CHAT, b];
    let out = run(new.path(), &args);
    assert!(out.status.success(), "{}", text(&out));
    let ended = outcomes(&out);
    let items: Vec<&str> = ended.keys().map(String::as_str).collect();
    assert_eq!(items, ["appmedia:com.example.chat", "media-scan"]);
}

/// Nobody may wipe a phone because an older phonehop said nothing about what it left out.
#[test]
fn a_backup_of_an_older_phonehop_is_said_to_lack_app_media() {
    let p = chat_phone();
    let dest = tempfile::tempdir().unwrap();
    let to = dest.path().to_str().unwrap();
    let args = ["backup", "--no-encrypt", "--only", "photos", "--to", to];
    assert!(run(p.path(), &args).status.success());
    let backup = only_entry(dest.path());
    // Without its record, as in a backup of 0.2.0; the checksum list of those had no manifest.
    let path = backup.join("manifest.json");
    let mut m: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    m.as_object_mut()
        .unwrap()
        .remove("newer_categories")
        .unwrap();
    std::fs::write(&path, m.to_string()).unwrap();
    let list = backup.join("checksums.sha256");
    let sums = std::fs::read_to_string(&list).unwrap();
    let kept = sums.lines().filter(|l| !l.ends_with("manifest.json"));
    let kept: String = kept.map(|l| format!("{l}\n")).collect();
    std::fs::write(&list, kept).unwrap();

    let b = backup.to_str().unwrap();
    let t = text(&run(p.path(), &["inspect", b]));
    let line = t.lines().find(|l| l.contains("App media")).unwrap();
    assert!(line.contains("made by an older phonehop"), "{t}");
    let out = run(p.path(), &["verify", b]);
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{t}");
    assert!(
        t.contains("note: The phonehop that made this backup could not copy app media"),
        "{t}"
    );
    let v = json(&run(p.path(), &["verify", "--json", b]));
    let note = v["notes"][0].as_str().unwrap();
    assert!(note.contains("could not copy app media"), "{v}");
    let v = json(&run(p.path(), &["--json", "inspect", b]));
    assert_eq!(v["notes"][0].as_str().unwrap(), note);
    let out = run(p.path(), &["--json", "restore", "--yes", b]);
    let notices = events(&out)
        .iter()
        .filter(|e| e["event"] == "notice")
        .count();
    assert_eq!(notices, 1, "{}", text(&out));
}

/// `check` asks the phone for the space that files use, and a backup counts their bytes: for
/// one chat app that was 816.9 MB and 807.5 MB (a real phone, 2026-12-24).
#[test]
fn check_says_which_sizes_are_space_used_on_the_phone() {
    const TABLE: &str = "The sizes of data and media are the space used on the phone.";
    let p = chat_phone();
    let t = text(&run(p.path(), &["check", "--apps"]));
    let row = |label: &str| {
        let line = t.lines().find(|l| l.trim_start().starts_with(label));
        line.unwrap_or_else(|| panic!("{label}: {t}"))
    };
    for label in ["Photos & videos", "Files & downloads", "App media"] {
        assert!(row(label).ends_with("B used on the phone"), "{t}");
    }
    // The APK files are counted in bytes, here as in a backup.
    assert!(!row("Apps ").contains("used on the phone"), "{t}");
    assert_eq!(t.matches(TABLE).count(), 1, "{t}");
    // No such size in the table, no word about it.
    let t = text(&run(phone_dir().path(), &["check", "--apps"]));
    assert!(t.contains("Version") && !t.contains(TABLE), "{t}");
}

//! Where a password comes from, and what happens when it is not quite the right one.
#![cfg(feature = "fake")]

mod support;

use std::path::{Path, PathBuf};
use std::process::Output;

use support::*;

const BOM: &str = "\u{feff}";

fn password_file(dir: &Path, content: impl AsRef<[u8]>) -> PathBuf {
    let f = dir.join("pw.txt");
    std::fs::write(&f, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    f
}

/// Runs `verify`, `inspect` or `restore` on a backup, with a password file.
fn read_with(cmd: &str, backup: &Path, file: &Path) -> Output {
    let empty = tempfile::tempdir().unwrap();
    fake(&mut bin(), empty.path())
        .arg(cmd)
        .arg(backup)
        .arg("--password-file")
        .arg(file)
        .output()
        .unwrap()
}

/// A new backup with a password file; its folder if one was made.
fn back_up_with(dest: &Path, file: &Path) -> (Output, Option<PathBuf>) {
    let phone = phone_dir();
    let out = fake(&mut bin(), phone.path())
        .env("PHONEHOP_TEST_WORK_FACTOR", "1")
        .args(["backup", "--password-file"])
        .arg(file)
        .arg("--to")
        .arg(dest)
        .output()
        .unwrap();
    let made = std::fs::read_dir(dest).unwrap().next().is_some();
    (out, made.then(|| only_entry(dest)))
}

fn opens(backup: &Path, password: &str) -> bool {
    let pw = phonehop_core::format::Password::new(password);
    let dir = phonehop_core::format::BackupDir::open(backup, Some(pw)).unwrap();
    dir.manifest().is_ok()
}

#[test]
fn a_byte_order_mark_is_not_part_of_a_new_password() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let file = password_file(tmp.path(), format!("{BOM}secret\r\nsecond line\r\n"));
    let (out, backup) = back_up_with(dest.path(), &file);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let backup = backup.unwrap();
    assert!(opens(&backup, "secret"));
    let out = read_with("verify", &backup, &file);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

#[test]
fn a_new_password_with_a_space_around_it_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    for line in [
        "secret \r\n",
        " secret\n",
        "secret\t",
        &format!("{BOM}secret "),
    ] {
        let dest = tempfile::tempdir().unwrap();
        let file = password_file(tmp.path(), line);
        let (out, backup) = back_up_with(dest.path(), &file);
        let t = text(&out);
        assert_eq!(out.status.code(), Some(64), "{line:?}: {t}");
        assert_eq!(backup, None, "{line:?}");
        assert!(t.contains("starts or ends with a space"), "{line:?}: {t}");
        assert!(t.contains("pw.txt"), "{line:?}: {t}");
        assert!(!t.contains("secret"), "never shows a password: {t}");
    }
    let dest = tempfile::tempdir().unwrap();
    let file = password_file(tmp.path(), "two words\n");
    let (out, backup) = back_up_with(dest.path(), &file);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(opens(&backup.unwrap(), "two words"));
}

/// Versions up to 0.2.1 took the first line with everything invisible in it.
#[test]
fn backups_made_with_an_odd_password_file_still_open() {
    let tmp = tempfile::tempdir().unwrap();
    for (made_with, line, note) in [
        // The same file again.
        (
            format!("{BOM}secret"),
            format!("{BOM}secret\n"),
            "byte order mark",
        ),
        ("secret ".into(), "secret \r\n".into(), "a space"),
        (
            format!("{BOM}secret "),
            format!("{BOM}secret \n"),
            "byte order mark",
        ),
        // The file was cleaned up since, or the backup was made with a typed password.
        (format!("{BOM}secret"), "secret\n".into(), "byte order mark"),
        ("secret".into(), format!("{BOM}secret\n"), ""),
        ("secret".into(), "secret \n".into(), ""),
        ("secret".into(), format!("{BOM} secret \n"), ""),
        // UTF-16 without a mark, little and big endian: valid UTF-8 with zero bytes.
        (
            "s\0e\0c\0r\0e\0t\0\r\0".into(),
            "s\0e\0c\0r\0e\0t\0\r\0\n\0".into(),
            "zero bytes",
        ),
        (
            "\0s\0e\0c\0r\0e\0t\0\r\0".into(),
            "\0s\0e\0c\0r\0e\0t\0\r\0\n".into(),
            "zero bytes",
        ),
        (BOM.into(), format!("{BOM}\n"), "byte order mark"),
    ] {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), Some(&made_with), false);
        let file = password_file(tmp.path(), &line);
        let commands = ["verify", "inspect", "restore"];
        // One look at every command is enough; each run takes a while.
        let commands = if note == "a space" {
            &commands[..]
        } else {
            &commands[..1]
        };
        for cmd in commands {
            let out = read_with(cmd, &backup, &file);
            let t = text(&out);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{cmd} {made_with:?} {line:?}: {t}"
            );
            let noted =
                String::from_utf8_lossy(&out.stderr).contains("note: this backup's password");
            assert_eq!(noted, !note.is_empty(), "{cmd} {made_with:?} {line:?}: {t}");
            assert!(t.contains(note), "{cmd} {made_with:?} {line:?}: {t}");
        }
    }
}

#[test]
fn a_typed_password_opens_a_backup_made_with_a_byte_order_mark() {
    let dest = tempfile::tempdir().unwrap();
    let backup = make_backup(dest.path(), Some(&format!("{BOM}secret")), false);
    let out = within_time(answering(&["secret"]).arg("inspect").arg(&backup));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let out = bin()
        .env("PHONEHOP_PASSWORD", "secret")
        .arg("verify")
        .arg(&backup)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
}

/// `ü` is one character, or a `u` and two dots: nobody sees which one a keyboard or a password
/// file gives.
#[test]
fn a_password_opens_a_backup_in_either_spelling() {
    let (one, two) = ("Gr\u{fc}n", "Gru\u{308}n");
    for (made_with, given) in [(one, two), (two, one)] {
        let dest = tempfile::tempdir().unwrap();
        let backup = make_backup(dest.path(), Some(made_with), false);
        let file = password_file(dest.path(), given);
        for cmd in ["verify", "inspect", "restore"] {
            let out = read_with(cmd, &backup, &file);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{cmd} {given:?}: {}",
                text(&out)
            );
        }
        let out = within_time(answering(&[given]).arg("inspect").arg(&backup));
        assert_eq!(out.status.code(), Some(0), "{given:?}: {}", text(&out));
        // Together with a space that somebody left at the end.
        let file = password_file(dest.path(), format!("{given} "));
        let out = read_with("verify", &backup, &file);
        assert_eq!(out.status.code(), Some(0), "{given:?}: {}", text(&out));
        let file = password_file(dest.path(), "Grun");
        let out = read_with("verify", &backup, &file);
        assert_eq!(out.status.code(), Some(1), "{made_with:?}: {}", text(&out));
        assert!(text(&out).contains("wrong password"), "{}", text(&out));
    }
}

#[test]
fn a_wrong_password_stays_wrong() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(tmp.path(), Some("secret"), false);
    for line in ["secret!", &format!("{BOM}other ")] {
        let file = password_file(state_dir().as_path(), line);
        for cmd in ["verify", "inspect", "restore"] {
            let out = read_with(cmd, &backup, &file);
            let t = text(&out);
            assert_eq!(out.status.code(), Some(1), "{cmd} {line:?}: {t}");
            assert!(t.contains("wrong password"), "{cmd} {line:?}: {t}");
        }
    }
}

#[test]
fn a_password_file_that_cannot_be_used_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), Some("secret"), false);
    let utf16 = |le: bool, bom: bool| -> Vec<u8> {
        let units = bom
            .then_some(0xfeff)
            .into_iter()
            .chain("secret\r\n".encode_utf16());
        units
            .flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })
            .collect()
    };
    let utf8 = "save it as UTF-8";
    for (content, says) in [
        (utf16(true, true), utf8),
        (utf16(false, true), utf8),
        (utf16(true, false), utf8),
        (b"s\xe9cret\n".to_vec(), utf8),
        (Vec::new(), "empty"),
        (b"\nsecret\n".to_vec(), "empty"),
        (BOM.as_bytes().to_vec(), "empty"),
    ] {
        let file = password_file(tmp.path(), &content);
        let dest = tempfile::tempdir().unwrap();
        let (new, made) = back_up_with(dest.path(), &file);
        assert_eq!(made, None, "{content:?}");
        // Such a file may be the only key of a backup made by 0.2.1.
        let is_a_key = std::str::from_utf8(&content).is_ok_and(|c| c.contains('\0'));
        let keep = text(&new).contains("keep this one");
        assert_eq!(keep, is_a_key, "{content:?}: {}", text(&new));
        for out in [new, read_with("verify", &backup, &file)] {
            let t = text(&out);
            assert_eq!(out.status.code(), Some(64), "{content:?}: {t}");
            assert!(t.contains("pw.txt") && t.contains(says), "{content:?}: {t}");
        }
    }
    let out = read_with("inspect", &backup, &tmp.path().join("not-there.txt"));
    assert_eq!(out.status.code(), Some(64), "{}", text(&out));
    assert!(text(&out).contains("not-there.txt"), "{}", text(&out));
}

/// Nothing in such a backup shows whether the password is right.
#[test]
fn an_unproven_password_gets_no_note() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), Some("secret"), false);
    for name in ["manifest.json.age", "report.json.age"] {
        std::fs::remove_file(backup.join(name)).unwrap();
    }
    let file = password_file(tmp.path(), "wrong \n");
    for cmd in ["verify", "inspect"] {
        let out = read_with(cmd, &backup, &file);
        assert_ne!(out.status.code(), Some(0), "{cmd}: {}", text(&out));
        assert!(!text(&out).contains("note:"), "{cmd}: {}", text(&out));
    }
}

/// `export PHONEHOP_PASSWORD=$(cat pw.txt)`
#[test]
fn a_byte_order_mark_in_the_environment_is_not_part_of_a_new_password() {
    let phone = phone_dir();
    for (password, code) in [(format!("{BOM}secret"), 0), (BOM.into(), 64)] {
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), phone.path())
            .env("PHONEHOP_TEST_WORK_FACTOR", "1")
            .env("PHONEHOP_PASSWORD", &password)
            .args(["backup", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{}", text(&out));
        if code == 0 {
            assert!(opens(&only_entry(dest.path()), "secret"));
        }
    }
}

/// `set PHONEHOP_PASSWORD=secret && phonehop …` in Windows cmd puts a space at its end.
#[test]
fn a_space_around_a_new_password_from_the_environment_gets_a_warning() {
    let phone = phone_dir();
    for (password, warns) in [("secret ", true), ("se cret", false)] {
        let dest = tempfile::tempdir().unwrap();
        let out = fake(&mut bin(), phone.path())
            .env("PHONEHOP_TEST_WORK_FACTOR", "1")
            .env("PHONEHOP_PASSWORD", password)
            .args(["backup", "--to"])
            .arg(dest.path())
            .output()
            .unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(0), "{t}");
        assert!(opens(&only_entry(dest.path()), password));
        let warned = t.contains("warning: PHONEHOP_PASSWORD starts or ends with a space");
        assert_eq!(warned, warns, "{password:?}: {t}");
    }
}

#[test]
fn a_plain_backup_with_a_password_file_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), None, false);
    let file = password_file(tmp.path(), "secret\n");
    for cmd in ["verify", "inspect", "restore", "export"] {
        let empty = tempfile::tempdir().unwrap();
        let commands = tmp.path().join("commands");
        let mut c = bin();
        fake(&mut c, empty.path())
            .env("PHONEHOP_FAKE_DUMP_COMMANDS", &commands)
            .arg(cmd)
            .arg(&backup)
            .arg("--password-file")
            .arg(&file);
        if cmd == "export" {
            c.arg("--to").arg(empty.path());
        }
        let out = c.output().unwrap();
        let t = text(&out);
        assert_eq!(out.status.code(), Some(64), "{cmd}: {t}");
        assert!(
            t.contains("is not encrypted, but a password was given") && t.contains("do not use it"),
            "{cmd}: {t}"
        );
        assert!(!t.contains("Backup is OK"), "{cmd}: {t}");
        assert!(!commands.exists(), "{cmd} opened the phone");
    }
}

#[test]
fn a_plain_backup_with_only_the_environment_password_is_read_with_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(tmp.path(), None, false);
    for cmd in ["verify", "inspect", "restore", "export"] {
        for json in [false, true] {
            let empty = tempfile::tempdir().unwrap();
            let mut c = bin();
            fake(&mut c, empty.path())
                .env("PHONEHOP_PASSWORD", "secret")
                .arg(cmd)
                .arg(&backup);
            if cmd == "export" {
                c.arg("--to").arg(empty.path());
            }
            if json {
                c.arg("--json");
            }
            let out = c.output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(0), "{cmd}: {}", text(&out));
            assert!(
                err.contains("warning: this backup is not encrypted")
                    && err.contains("PHONEHOP_PASSWORD")
                    && err.contains("do not use it"),
                "{cmd}: {err}"
            );
            if json {
                assert!(!events(&out).is_empty(), "stdout stays JSON");
            }
        }
    }
}

#[test]
fn the_restore_question_says_when_a_backup_is_not_encrypted() {
    let tmp = tempfile::tempdir().unwrap();
    for (password, answers) in [(None, &["n"][..]), (Some("pw"), &["pw", "n"])] {
        let backup = make_backup(&tmp.path().join(answers.len().to_string()), password, false);
        let empty = tempfile::tempdir().unwrap();
        let out = within_time(
            fake(&mut answering(answers), empty.path())
                .arg("restore")
                .arg(&backup),
        );
        let t = text(&out);
        assert!(t.contains("Restore "), "{t}");
        assert_eq!(
            t.contains("This backup is NOT encrypted."),
            password.is_none(),
            "{t}"
        );
    }
}

#[test]
fn verify_asks_for_the_password_in_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("secret"), Some("pw"), false);
    let verify = |answers: &[&str], args: &[&str]| {
        let out = within_time(answering(answers).arg("verify").arg(&backup).args(args));
        (out.status.code(), text(&out))
    };
    let (code, t) = verify(&["pw"], &[]);
    assert!(code == Some(0) && t.contains("Backup is OK."), "{t}");
    assert!(!t.contains("not encrypted"), "{t}");
    let (code, t) = verify(&["wrong"], &[]);
    assert!(code == Some(1) && t.contains("wrong password"), "{t}");
    // Without an answer it checks what it can.
    for none in [&[][..], &[""]] {
        let (code, t) = verify(none, &[]);
        assert_eq!(code, Some(2), "{t}");
        assert!(t.contains("give the password to also check"), "{t}");
    }
    let (code, t) = verify(&["pw"], &["--json"]);
    assert!(code == Some(2) && !t.contains("password:"), "{t}");
    // A plain backup has none to ask for.
    let plain = make_backup(&tmp.path().join("plain"), None, false);
    let out = within_time(answering(&["pw"]).arg("verify").arg(&plain));
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(!text(&out).contains("password"), "{}", text(&out));
    // Whoever expected the question sees why there was none.
    assert!(text(&out).contains("(not encrypted)"), "{}", text(&out));
}

#[cfg(unix)]
#[test]
fn a_password_file_that_others_can_read_gets_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let backup = make_backup(&tmp.path().join("b"), Some("secret"), false);
    let file = password_file(tmp.path(), "secret\n");
    for (mode, warns) in [(0o600, false), (0o400, false), (0o640, true), (0o604, true)] {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        let dest = tempfile::tempdir().unwrap();
        for out in [
            read_with("verify", &backup, &file),
            back_up_with(dest.path(), &file).0,
        ] {
            let t = text(&out);
            assert_eq!(out.status.code(), Some(0), "{mode:o}: {t}");
            let warned = t.contains("warning: other users of this computer can read");
            assert_eq!(warned, warns, "{mode:o}: {t}");
            assert_eq!(t.contains("chmod 600"), warns, "{mode:o}: {t}");
        }
    }
}

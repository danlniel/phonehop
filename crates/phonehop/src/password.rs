//! Where the password comes from, and which readings of it open an existing backup.

use std::path::Path;

use phonehop_core::engine::{AnyBackup, Look, describe_files, look};
use phonehop_core::format::Password;
use phonehop_core::journal::Journal;
use phonehop_core::stop::StopFlag;
use phonehop_core::{Error, Result};

use crate::cli::Cli;
use crate::output;
use crate::prompt::{self, NewPassword};

/// Notepad and Windows PowerShell put it in front of a UTF-8 file. No editor shows it.
const BYTE_ORDER_MARK: char = '\u{feff}';

fn problem(file: &Path, what: impl std::fmt::Display) -> Error {
    Error::Usage(format!("password file {}: {what}", file.display()))
}

/// The first line of a password file, as it is.
fn read_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).map_err(|e| problem(path, e))?;
    let line = bytes.split(|b| *b == b'\n').next().unwrap_or_default();
    let line = std::str::from_utf8(line)
        .map_err(|_| problem(path, "this is not UTF-8 text; save it as UTF-8"))?
        .trim_end_matches('\r');
    if line.is_empty() {
        return Err(problem(path, "the first line is empty"));
    }
    warn_if_others_can_read(path);
    Ok(line.into())
}

/// Why this line of a file cannot be meant as a password. Versions up to 0.2.1 took it, so it
/// may still be the key of an existing backup.
fn no_password_in(line: &str) -> Option<&'static str> {
    if line.contains('\0') {
        // UTF-16 without a byte order mark has a zero byte in every plain letter.
        Some(
            "this is not UTF-8 text; save it as UTF-8 in a new file, and keep this one for backups made with it",
        )
    } else if without_mark(line).is_empty() {
        Some("the first line is empty")
    } else {
        None
    }
}

fn without_mark(line: &str) -> &str {
    line.strip_prefix(BYTE_ORDER_MARK).unwrap_or(line)
}

#[cfg(unix)]
fn warn_if_others_can_read(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    // Not a pipe, as in `--password-file <(command)`: nobody else can open that.
    let open_to_others =
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o044 != 0);
    if open_to_others {
        output::say(format!(
            "warning: other users of this computer can read the password file; to stop that: chmod 600 {}",
            path.display()
        ));
    }
}

#[cfg(not(unix))]
fn warn_if_others_can_read(_: &Path) {}

fn from_env() -> Option<String> {
    std::env::var("PHONEHOP_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty())
}

/// What a given password can mean for an existing backup, the most likely reading first.
/// Up to version 0.2.1, a new backup took the first line of a password file with every
/// invisible character in it. The terminal UI and the page try the same readings.
pub(crate) fn readings(given: &str) -> Vec<String> {
    let text = without_mark(given);
    let as_written = [text, given, text.trim()].map(str::to_string);
    let spelled = [text, text.trim()]
        .into_iter()
        .flat_map(Password::spellings);
    let marked = format!("{BYTE_ORDER_MARK}{text}");
    let mut all: Vec<String> = Vec::new();
    for reading in as_written.into_iter().chain(spelled).chain([marked]) {
        if !reading.is_empty() && !all.contains(&reading) {
            all.push(reading);
        }
    }
    all
}

/// Why typing this password by hand could fail.
fn hidden_part(password: &str) -> Option<&'static str> {
    if password.starts_with(BYTE_ORDER_MARK) {
        Some(
            "starts with an invisible byte order mark from a password file; phonehop adds the mark itself, but other programs need it",
        )
    } else if password.contains('\0') {
        Some("has zero bytes in it, which nobody can type; keep the password file")
    } else if password != password.trim() {
        Some("starts or ends with a space; type the space too when you enter it by hand")
    } else {
        None
    }
}

/// What to do with an encrypted backup when nobody gives the password.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// Stop with an error.
    Stop,
    /// Read what can be read without it.
    Go,
}

const OF_AN_IPHONE: &str = "The password of an iPhone backup is the one that was set for \"Encrypt local backup\" on the computer, not the passcode of the iPhone.";

/// The password for an existing backup: file, environment, then a question if somebody can
/// answer.
fn given(cli: &Cli, found: &Look, file: Option<&Path>, missing: Missing) -> Result<Option<String>> {
    if let Some(f) = file {
        return read_file(f).map(Some);
    }
    if let Some(p) = from_env() {
        return Ok(Some(p));
    }
    if prompt::can_ask(cli) {
        if found.iphone.is_some() {
            output::say(OF_AN_IPHONE);
        }
        if let Some(p) = prompt::backup_password(missing == Missing::Go)? {
            return Ok(Some(p));
        }
    }
    match missing {
        Missing::Go => Ok(None),
        Missing::Stop => Err(Error::Usage(
            "This backup is encrypted. Use --password-file FILE or set PHONEHOP_PASSWORD.".into(),
        )),
    }
}

/// Opens an existing backup and reads it with `read`, which runs once for each reading of the
/// password until one is right. `hidden_photos`: also those of an iPhone's Hidden album.
///
/// Whether a backup is encrypted stands in a file that anybody who can write to the folder can
/// change. So a password for a backup without one is a sign that it was replaced.
pub fn open_backup<T>(
    cli: &Cli,
    backup: &Path,
    file: Option<&Path>,
    missing: Missing,
    hidden_photos: bool,
    read: impl Fn(&AnyBackup) -> Result<T>,
) -> Result<T> {
    let found = look(backup)?;
    let (journal, stop) = (Journal::in_state_dir(), StopFlag::default());
    let open = |password: Option<&Password>| {
        AnyBackup::open(&found.folder, password, hidden_photos, &journal, &stop)
    };
    if !found.encrypted {
        if let Some(files) = &found.sms_backup {
            if file.is_some() {
                return Err(Error::Usage("the files of SMS Backup & Restore that phonehop can read have no password: leave out --password-file".into()));
            }
            // Half a second for each 100 MB, and people have files of many GB.
            if files.files.iter().map(|f| f.bytes).sum::<u64>() > 500_000_000 {
                output::say(format!("Reading {}…", describe_files(files)));
            }
        }
        if file.is_some() && found.iphone.is_some() {
            return Err(Error::Usage(format!(
                "{} is an iPhone backup that is not encrypted, but a password was given. If you had switched on \"Encrypt local backup\", this is not that backup: do not use it. If not, leave out --password-file.",
                found.folder.display()
            )));
        }
        if file.is_some() {
            return Err(Error::Usage(format!(
                "{} is not encrypted, but a password was given. If you made this backup with a password, somebody has replaced it: do not use it. If you made it without one, leave out --password-file.",
                backup.display()
            )));
        }
        // The files of the app never had one that somebody could have taken away.
        if from_env().is_some() && found.sms_backup.is_none() {
            output::say(
                "warning: this backup is not encrypted, so PHONEHOP_PASSWORD was not used. If you made the backup with a password, somebody has replaced it: do not use it.",
            );
        }
        return read(&open(None)?);
    }
    let Some(given) = given(cli, &found, file, missing)? else {
        return read(&open(None)?);
    };
    if found.iphone.is_some() {
        output::say("Checking the password of the iPhone backup…");
    }
    for password in readings(&given) {
        // An iPhone backup knows at once, one of phonehop's when it is read.
        let opened = match open(Some(&Password::new(password.as_str()))) {
            Err(Error::WrongPassword) => continue,
            opened => opened?,
        };
        match read(&opened) {
            Err(Error::WrongPassword) => continue,
            result => {
                // `read` may have met no file that shows whether the password is right.
                if let Some(why) = hidden_part(&password).filter(|_| opened.manifest().is_ok()) {
                    output::say(format!("note: this backup's password {why}"));
                }
                return result;
            }
        }
    }
    if found.iphone.is_some() {
        output::say(OF_AN_IPHONE);
    }
    match (file, no_password_in(&given)) {
        (Some(f), Some(why)) => Err(problem(f, why)),
        _ => Err(Error::WrongPassword),
    }
}

/// How a new backup gets its password.
#[derive(Debug)]
enum BackupPassword {
    Plain,
    Use(Password),
    Prompt,
}

/// The password rules for a new backup: `--no-encrypt`, then `--password-file`,
/// then `PHONEHOP_PASSWORD`, then a prompt if somebody can answer; otherwise a usage error.
fn decide_backup(
    no_encrypt: bool,
    file: Option<&Path>,
    env: Option<String>,
    can_ask: bool,
) -> Result<BackupPassword> {
    if no_encrypt {
        return Ok(BackupPassword::Plain);
    }
    if let Some(f) = file {
        let line = read_file(f)?;
        if let Some(why) = no_password_in(&line) {
            return Err(problem(f, why));
        }
        let text = without_mark(&line);
        if text != text.trim() {
            return Err(problem(
                f,
                "the password starts or ends with a space, which is easy to miss when you type it later. Remove the space, or set PHONEHOP_PASSWORD if it belongs to the password.",
            ));
        }
        return Ok(BackupPassword::Use(Password::new(text)));
    }
    // `PHONEHOP_PASSWORD=$(cat pw.txt)` takes the mark along.
    let env = env.as_deref().map(without_mark);
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        if e != e.trim() {
            output::say(
                "warning: PHONEHOP_PASSWORD starts or ends with a space, and the space is part of this backup's password",
            );
        }
        return Ok(BackupPassword::Use(Password::new(e)));
    }
    if can_ask {
        return Ok(BackupPassword::Prompt);
    }
    Err(no_password())
}

fn no_password() -> Error {
    Error::Usage(
        "No password given. Use --password-file FILE, set PHONEHOP_PASSWORD, or pass --no-encrypt to store the backup unencrypted.".into(),
    )
}

pub fn for_backup(cli: &Cli, no_encrypt: bool, file: Option<&Path>) -> Result<Option<Password>> {
    match decide_backup(no_encrypt, file, from_env(), prompt::can_ask(cli))? {
        BackupPassword::Plain => Ok(None),
        BackupPassword::Use(p) => Ok(Some(p)),
        BackupPassword::Prompt => match prompt::new_password()? {
            NewPassword::Use(p) => Ok(Some(p)),
            NewPassword::Without => Ok(None),
            NewPassword::NoAnswer => Err(no_password()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_password_decisions() {
        assert!(matches!(
            decide_backup(true, None, None, false).unwrap(),
            BackupPassword::Plain
        ));
        assert!(matches!(
            decide_backup(false, None, Some("x".into()), false).unwrap(),
            BackupPassword::Use(_)
        ));
        assert!(matches!(
            decide_backup(false, None, None, true).unwrap(),
            BackupPassword::Prompt
        ));
        let err = decide_backup(false, None, None, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--no-encrypt") && err.contains("--password-file"),
            "{err}"
        );
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("pw");
        std::fs::write(&f, "secret\n").unwrap();
        assert!(matches!(
            decide_backup(false, Some(&f), None, false).unwrap(),
            BackupPassword::Use(_)
        ));
        std::fs::write(&f, "\n").unwrap();
        assert!(decide_backup(false, Some(&f), None, false).is_err());
    }

    #[test]
    fn the_readings_of_a_password_come_in_order() {
        assert_eq!(readings("pw"), ["pw", "\u{feff}pw"]);
        assert_eq!(readings("\u{feff}pw"), ["pw", "\u{feff}pw"]);
        assert_eq!(readings("pw "), ["pw ", "pw", "\u{feff}pw "]);
        assert_eq!(
            readings("\u{feff} pw"),
            [" pw", "\u{feff} pw", "pw"],
            "without the mark, as written, trimmed"
        );
        assert_eq!(readings(" "), [" ", "\u{feff} "]);
    }

    /// Each reading takes seconds to try, so there are more only for a password with letters
    /// that Unicode writes in two ways.
    #[test]
    fn only_a_password_with_two_spellings_is_tried_in_both() {
        assert_eq!(readings("abc 1\u{df}").len(), 2, "as before");
        let (one, two) = ("a\u{fc}", "au\u{308}");
        let mark = |text: &str| format!("\u{feff}{text}");
        assert_eq!(readings(one), [one, two, &mark(one)]);
        assert_eq!(readings(two), [two, one, &mark(two)]);
        assert_eq!(readings(&mark(one)), [one, &mark(one), two]);
        assert_eq!(
            readings("\u{fc} "),
            [
                "\u{fc} ",
                "\u{fc}",
                "u\u{308} ",
                "u\u{308}",
                &mark("\u{fc} ")
            ],
            "the other one without the space, too"
        );
        let mixed = "\u{fc}u\u{308}";
        let (all_one, all_two) = ("\u{fc}\u{fc}", "u\u{308}u\u{308}");
        assert_eq!(readings(mixed), [mixed, all_one, all_two, &mark(mixed)]);
    }
}

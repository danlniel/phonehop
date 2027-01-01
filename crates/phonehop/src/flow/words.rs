//! The words that both UIs say.

use std::time::Duration;

use super::{Ask, Consent, Flow, Kind, Opt, Screen};
use crate::render::{human_bytes, thousands};

/// While a move waits for both phones: it cannot say which one, nor whether it waits.
pub const RESTARTED: &str = "If a phone was restarted, unlock it.";

fn verb(kind: Kind) -> &'static str {
    match kind {
        Kind::Backup => "Back up",
        Kind::Restore => "Restore",
        Kind::Transfer => "Move",
        Kind::Export => "Export",
    }
}

pub fn title(f: &Flow) -> String {
    let verb = verb(f.spec.kind);
    let p = &f.progress;
    match f.screen {
        Screen::Home => "phonehop".into(),
        Screen::Phone { new: true } => "Which one is the NEW phone?".into(),
        Screen::Phone { new: false } if f.spec.kind == Kind::Transfer => {
            "Which one is the OLD phone?".into()
        }
        Screen::Phone { .. } => "Which phone?".into(),
        Screen::Text(Ask::BackupPath) if f.spec.kind == Kind::Export => {
            "Folder or file of the backup to export".into()
        }
        Screen::Text(Ask::BackupPath) => "Folder or file of the backup to restore".into(),
        Screen::Text(Ask::OpenPassword) if f.of_an_iphone => {
            "Password set for \"Encrypt local backup\" (not the passcode)".into()
        }
        Screen::Text(Ask::OpenPassword) => "Password of this backup".into(),
        Screen::Text(Ask::SaveTo) if f.spec.kind == Kind::Export => {
            "Folder to put the export in".into()
        }
        Screen::Text(Ask::SaveTo) => "Folder to save backups in".into(),
        Screen::Text(Ask::Excludes) => "Skip these paths (comma between them)".into(),
        Screen::Text(Ask::NewPassword) => "Password to protect the backup".into(),
        Screen::Text(Ask::RepeatPassword) => "Type the password again".into(),
        Screen::Busy(what) => format!("{what}…"),
        Screen::Choose(_) | Screen::Confirm => format!("{verb}: {}", f.offer.title),
        Screen::Running if p.job.is_empty() => format!("{verb}: getting ready…"),
        // A move that keeps a copy runs a backup, then a restore.
        Screen::Running if f.spec.keep_copy => {
            format!("{verb} ({}): {}% done", p.job, p.percent())
        }
        Screen::Running => format!("{verb}: {}% done", p.percent()),
        Screen::Done if f.reports.is_empty() => "It did not start".into(),
        Screen::Done if f.failed => "It did not finish".into(),
        Screen::Done => match f.reports.iter().map(|r| r.exit_code()).max() {
            Some(0) => "Done".into(),
            _ if f.reports.iter().any(|r| r.stopped.is_some()) => "Stopped early".into(),
            _ => "Finished, but some items failed".into(),
        },
    }
}

pub fn option(o: Opt) -> &'static str {
    match o {
        Opt::SaveTo => "Save in",
        Opt::KeepCopy => "Also keep a backup on this computer",
        Opt::Encrypt => "Protect the backup with a password",
        Opt::Level => "Compression",
        Opt::Excludes => "Skip paths",
        Opt::Overwrite => "Replace files the phone already has",
        Opt::HiddenPhotos => "Also copy the photos of the Hidden album",
    }
}

pub fn consent(c: Consent) -> &'static str {
    match c {
        Consent::PlayProtect => "Pause Play Protect while installing",
        Consent::AppData => "Replace the apps' data",
        Consent::DeviceId => "Restart the screen for device IDs",
        // Whole in the smallest window: a cut one would hide what it does.
        Consent::ContactsToGoogle => "Upload contacts to the account",
    }
}

/// Said after a job was left at once, in the middle of a file.
pub fn left_at_once(kind: Kind) -> &'static str {
    match kind {
        Kind::Export => {
            "Stopped. The export is unfinished: delete its folder before you try again."
        }
        _ => "Stopped. Run phonehop again to finish or clean up.",
    }
}

/// "1.2 GB of 3.4 GB", the speed and the time left, or how long nothing has come.
pub fn numbers(f: &Flow) -> Vec<String> {
    let p = &f.progress;
    let mut parts = Vec::new();
    if p.total_bytes > 0 {
        let (done, total) = (human_bytes(p.done_bytes()), human_bytes(p.total_bytes));
        parts.push(format!("{done} of {total}"));
    }
    match p.quiet(f.now).map(|d| d.as_secs()) {
        Some(s) if s < 120 => parts.push(format!("No data for {s} s")),
        Some(s) => parts.push(format!("No data for {} min", s / 60)),
        None => {
            parts.extend(p.rate(f.now).map(|r| format!("{}/s", human_bytes(r))));
            // The last steps move no data: no time to guess from it.
            let left_now = p.left(f.now).filter(|_| p.last_steps().is_none());
            parts.extend(left_now.map(left));
        }
    }
    parts
}

/// "Item 1 of 2: messages, 3,200 of 12,345".
pub fn item(f: &Flow) -> Option<String> {
    let p = &f.progress;
    if p.item.is_empty() {
        return None;
    }
    let mut text = format!("Item {} of {}: {}", p.current(), p.items, p.item);
    if let Some((done, total)) = p.counted {
        text.push_str(&format!(", {} of {}", thousands(done), thousands(total)));
    }
    Some(text)
}

fn left(d: Duration) -> String {
    let min = d.as_secs().div_ceil(60);
    match d.as_secs() {
        s if s < 60 => "less than a minute left".into(),
        _ if min < 60 => format!("about {min} min left"),
        _ => format!("about {} h {} min left", min / 60, min % 60),
    }
}

use std::path::Path;

use phonehop_core::engine::{AnyBackup, Outcome, look};
use phonehop_core::format::verify::{VerifyReport, verify};
use phonehop_core::{Error, Result};

use crate::cli::Cli;
use crate::output::{Text, print_json};
use crate::password::{Missing, open_backup};
use crate::render::not_everything;

/// An iPhone backup has no checksums of what is in it.
fn of_an_iphone(backup: &Path) -> Error {
    Error::Usage(format!(
        "{} is the backup of an iPhone, which has no checksums to verify. `phonehop inspect` shows whether it can be read.",
        backup.display()
    ))
}

/// Nor have the files of SMS Backup & Restore.
fn of_the_app(backup: &Path) -> Error {
    Error::Usage(format!(
        "{}: files of SMS Backup & Restore have no checksums to verify. `phonehop inspect` shows whether they can be read.",
        backup.display()
    ))
}

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    // Before anybody is asked for a password.
    let found = look(backup)?;
    if found.iphone.is_some() {
        return Err(of_an_iphone(backup));
    }
    if found.sms_backup.is_some() {
        return Err(of_the_app(backup));
    }
    let read = |b: &AnyBackup| match b {
        AnyBackup::Phonehop(dir) => Ok((dir.header().encrypted, verify(dir)?)),
        AnyBackup::Iphone(_) => Err(of_an_iphone(backup)),
        AnyBackup::SmsBackup(_) => Err(of_the_app(backup)),
    };
    let (encrypted, r) = open_backup(cli, backup, password_file, Missing::Go, false, read)?;
    if cli.json {
        print_json(&serde_json::to_string(&r)?)?;
    } else {
        let mut out = Text::default();
        out.line(format!(
            "{} parts checked, {} entries read{}",
            r.parts_checked,
            r.entries_checked,
            match (encrypted, r.deep) {
                (false, _) => " (not encrypted)",
                (true, true) => "",
                (true, false) => " (encrypted: give --password-file to also check contents)",
            }
        ));
        for p in &r.damaged {
            out.line(format!("  damaged: {p}"));
        }
        for p in &r.missing {
            out.line(format!("  missing: {p}"));
        }
        for p in &r.unchecked {
            out.line(format!(
                "  not checked: {p} (there is no checksum for it, as in older backups; give the password to check it)"
            ));
        }
        for i in &r.not_done {
            if let Outcome::Failed { error } = &i.outcome {
                out.line(format!("  not backed up: {}: {error}", i.item));
            }
        }
        for i in &r.with_warnings {
            for w in &i.warnings {
                out.line(format!("  warning: {}: {w}", i.item));
            }
        }
        if let Some(why) = &r.stopped {
            out.line(format!("  Stopped early: {why}"));
        }
        for note in &r.notes {
            out.line(format!("  note: {note}"));
        }
        out.line(verdict(&r));
        if r.ok() {
            out.line(not_everything());
        }
        out.print()?;
    }
    Ok(r.exit_code())
}

/// "Apps (3 of 40), Files & downloads": the count only when part of the category is there.
fn gaps(r: &VerifyReport) -> String {
    let names: Vec<String> = r
        .gaps
        .iter()
        .map(|g| {
            if g.not_done == g.total {
                g.category.label().to_string()
            } else {
                format!("{} ({} of {})", g.category.label(), g.not_done, g.total)
            }
        })
        .collect();
    names.join(", ")
}

fn verdict(r: &VerifyReport) -> String {
    if r.ok() {
        return match r.with_warnings.iter().map(|i| i.warnings.len()).sum() {
            0 => "Backup is OK.".into(),
            1 => "Backup is OK, but it was made with 1 warning (above).".into(),
            n => format!("Backup is OK, but it was made with {n} warnings (above)."),
        };
    }
    let killed = r.missing.iter().any(|m| m.starts_with("manifest.json"));
    if !r.has_report && killed {
        return "This backup was interrupted before it finished and cannot be restored. \
                Make a new backup."
            .into();
    }
    let start = if r.intact() {
        "The parts are intact, but"
    } else {
        "Backup is damaged. Also,"
    };
    if !r.has_report {
        return format!(
            "{start} this backup was interrupted before it finished (it has no report), \
             so something may be missing. Make a new backup."
        );
    }
    match r.complete {
        Some(false) => {
            let how = if r.stopped.is_some() {
                "stopped before it finished"
            } else {
                "finished with failed items"
            };
            let what = gaps(r);
            if what.is_empty() {
                format!("{start} this backup {how}.")
            } else {
                format!("{start} this backup {how}. Not backed up: {what}.")
            }
        }
        None if r.intact() => {
            "The parts are intact; give the password to also check that the backup finished.".into()
        }
        _ => "Backup is damaged.".into(),
    }
}

use std::path::Path;

use phonehop_core::Result;
use phonehop_core::engine::Outcome;
use phonehop_core::format::BackupDir;
use phonehop_core::format::manifest::NO_APP_MEDIA;
use phonehop_core::format::verify::{VerifyReport, verify};
use phonehop_core::model::category::CategoryId;

use crate::cli::Cli;
use crate::output::{Text, print_json};
use crate::password::{Missing, open_backup};

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    let read = |dir: &BackupDir| Ok((dir.header().encrypted, verify(dir)?));
    let (encrypted, r) = open_backup(cli, backup, password_file, Missing::Go, read)?;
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
        if r.unknown_to_maker.contains(&CategoryId::AppMedia) {
            out.line(format!("  note: {NO_APP_MEDIA}"));
        }
        out.line(verdict(&r));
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

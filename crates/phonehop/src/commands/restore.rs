use std::io::IsTerminal;

use phonehop_core::category::apps::parse_app_list;
use phonehop_core::category::shared_storage::Conflict;
use phonehop_core::engine::{RestoreJob, plan_restore, run_restore};
use phonehop_core::format::{BackupDir, Manifest};
use phonehop_core::model::capability::parse_only;
use phonehop_core::{Error, Result};

use crate::cli::{Cli, RestoreArgs};
use crate::connect::{finish_phone, open_phone};
use crate::password;
use crate::render::{JsonEvents, TextProgress};

/// A `[Y/n]` / `[y/N]` answer; anything unclear takes the default.
pub fn answer(line: &str, default_yes: bool) -> bool {
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default_yes,
    }
}

fn ask(question: &str, default_yes: bool) -> Result<bool> {
    eprint!(
        "{question} {} ",
        if default_yes { "[Y/n]" } else { "[y/N]" }
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(answer(&line, default_yes))
}

pub fn run(cli: &Cli, a: &RestoreArgs) -> Result<i32> {
    let interactive = !cli.json && std::io::stdin().is_terminal();
    if a.overwrite && !a.yes && !interactive {
        return Err(Error::Usage(
            "--overwrite replaces files on the phone; add --yes to do that without a terminal"
                .into(),
        ));
    }
    let only = a.only.as_deref().map(parse_only).transpose()?;
    let apps = a.apps.as_deref().map(parse_app_list).transpose()?;
    let encrypted = BackupDir::open(&a.backup, None)?.header().encrypted;
    let pw = password::for_reading(encrypted, a.password_file.as_deref())?;
    let manifest: Manifest = BackupDir::open(&a.backup, pw.clone())?.read_json("manifest.json")?;
    let phone = open_phone(cli, a.device.as_deref())?;
    let dev = phone.device();
    let plan = plan_restore(
        dev.info(),
        &manifest,
        encrypted,
        only.as_deref(),
        apps.as_deref(),
    )?;
    if !a.yes && interactive {
        // With --overwrite the safe answer is no.
        let warn = if a.overwrite {
            " Files the phone already has will be REPLACED."
        } else {
            ""
        };
        let q = format!(
            "Restore {} to {} ({})?{warn}",
            a.backup.display(),
            dev.info().display_name(),
            dev.info().serial
        );
        if !ask(&q, !a.overwrite)? {
            eprintln!("Cancelled.");
            return Ok(1);
        }
    }
    let confirm = |q: &str| -> Result<bool> { Ok(a.yes || (interactive && ask(q, false)?)) };
    let confirm_app_data = plan.data_apps() > 0
        && confirm(&format!(
            "Replace the app data of {} app(s) on this phone with the backup's?",
            plan.data_apps()
        ))?;
    let confirm_device_id = !plan.deviceid.is_empty()
        && confirm("Restoring device IDs restarts the phone's screen (about a minute). Continue?")?;
    let pause = a.pause_play_protect
        || (plan.installs() > 0
            && interactive
            && ask(
                "Play Protect may ask about each app on the phone. Pause 'Verify apps over USB' while installing? It is switched back on at the end.",
                true,
            )?);
    let mut job = RestoreJob::new(dev, a.backup.clone());
    job.password = pw;
    job.only = only;
    job.apps = apps;
    job.conflict = if a.overwrite {
        Conflict::Overwrite
    } else {
        Conflict::KeepPhone
    };
    job.pause_play_protect = pause;
    job.confirm_app_data = confirm_app_data;
    job.confirm_device_id = confirm_device_id;
    let result = if cli.json {
        run_restore(job, &mut JsonEvents)
    } else {
        run_restore(job, &mut TextProgress::new())
    };
    finish_phone(&phone)?;
    Ok(result?.exit_code())
}

#[cfg(test)]
mod tests {
    use super::answer;

    #[test]
    fn answers_and_defaults() {
        assert!(answer("\n", true));
        assert!(!answer("", false));
        assert!(answer("Y\n", false));
        assert!(answer("yes", false));
        assert!(!answer("n", true));
        assert!(!answer("maybe", false));
    }
}

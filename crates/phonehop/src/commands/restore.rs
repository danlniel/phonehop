use phonehop_core::engine::{
    Conflict, Incomplete, RestoreJob, contacts_go_to_an_account, plan_restore, run_restore,
};
use phonehop_core::format::BackupDir;
use phonehop_core::model::category::CategoryId;
use phonehop_core::{Error, Result};

use crate::awake::KeepAwake;
use crate::cli::{Cli, RestoreArgs, parse_categories, parse_packages};
use crate::fake_setup::save_fake_phone;
use crate::output;
use crate::password::{Missing, open_backup};
use crate::phones::open_phone;
use crate::prompt::{self, ask};
use crate::render::{JsonEvents, TextProgress, contacts_question};

pub fn run(cli: &Cli, a: &RestoreArgs) -> Result<i32> {
    let interactive = prompt::can_ask(cli);
    if a.overwrite && !a.yes && !interactive {
        return Err(Error::Usage(
            "--overwrite replaces files on the phone; add --yes to do that without a terminal"
                .into(),
        ));
    }
    let only = a.only.as_deref().map(parse_categories).transpose()?;
    let apps = a.apps.as_deref().map(parse_packages).transpose()?;
    let read = |dir: &BackupDir| {
        let manifest = dir.manifest()?;
        Ok((dir.password().cloned(), manifest, Incomplete::of(dir)?))
    };
    let file = a.password_file.as_deref();
    let (pw, manifest, incomplete) = open_backup(cli, &a.backup, file, Missing::Stop, read)?;
    let encrypted = pw.is_some();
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
        let mut q = format!(
            "Restore {} to {} ({})?",
            a.backup.display(),
            dev.info().display_name(),
            dev.info().serial
        );
        if !encrypted {
            q.push_str(" This backup is NOT encrypted.");
        }
        if let Some(lacks) = incomplete.sentence() {
            q.push(' ');
            q.push_str(&lacks);
        }
        if let Some(slow) = plan.slow_messages() {
            q.push(' ');
            q.push_str(&slow);
        }
        if a.overwrite {
            q.push_str(" Files the phone already has will be REPLACED.");
        }
        // With --overwrite the safe answer is no.
        if !ask(&q, !a.overwrite)? {
            output::say("Cancelled.");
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
    // It uploads them, so `--yes` alone does not mean it.
    let contacts_to_google = a.contacts_to_google
        || (plan.phone_data.contains_key(&CategoryId::Contacts)
            && !a.yes
            && interactive
            && contacts_go_to_an_account(dev)?
            && ask(&contacts_question("this phone"), false)?);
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
    job.contacts_to_google = contacts_to_google;
    job.skip_folders = a.skip_folder.clone();
    let (awake, says) = KeepAwake::start();
    let result = if cli.json {
        run_restore(job, &mut JsonEvents::default())
    } else {
        run_restore(job, &mut TextProgress::new(says))
    };
    drop(awake);
    save_fake_phone(&phone)?;
    Ok(result?.exit_code())
}

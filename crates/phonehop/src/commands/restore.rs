use phonehop_core::engine::{
    AnyBackup, Conflict, RestoreJob, describe, describe_files, plan_restore, run_restore,
};
use phonehop_core::{Error, Result};

use crate::awake::KeepAwake;
use crate::cli::{Cli, RestoreArgs, parse_categories, parse_packages};
use crate::commands::{ask_about_contacts, confirm, hidden_photos_stay};
use crate::fake_setup::save_fake_phone;
use crate::output;
use crate::password::{Missing, open_backup};
use crate::phones::open_phone;
use crate::prompt::{self, ask};
use crate::render::{JsonEvents, TextProgress};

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
    let read = |b: &AnyBackup| {
        let name = match (b.iphone(), b.sms_backup()) {
            (Some(facts), _) => describe(facts),
            (_, Some(s)) => describe_files(s.files()),
            _ => a.backup.display().to_string(),
        };
        let about = (b.password().cloned(), b.manifest()?, b.incomplete()?);
        Ok((about, name, b.hidden_photos()))
    };
    let file = a.password_file.as_deref();
    let ((pw, manifest, incomplete), name, hidden) =
        open_backup(cli, &a.backup, file, Missing::Stop, a.hidden_photos, read)?;
    let hidden = hidden_photos_stay(hidden, only.as_deref());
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
            "Restore {name} to {} ({})?",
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
        if let Some(stay) = &hidden {
            q.push(' ');
            q.push_str(stay);
        }
        if a.overwrite {
            q.push_str(" Files the phone already has will be REPLACED.");
        }
        // With --overwrite the safe answer is no.
        if !ask(&q, !a.overwrite)? {
            output::say("Cancelled.");
            return Ok(1);
        }
    } else if let (Some(stay), false) = (&hidden, cli.json) {
        output::say(format!("note: {stay}"));
    }
    let confirm_app_data = match plan.data_apps() {
        0 => None,
        n => confirm(
            a.yes,
            interactive,
            &format!("Replace the app data of {n} app(s) on this phone with the backup's?"),
        )?,
    };
    let confirm_device_id = match plan.deviceid.is_empty() {
        true => None,
        false => confirm(
            a.yes,
            interactive,
            "Restoring device IDs restarts the phone's screen (about a minute). Continue?",
        )?,
    };
    let contacts_to_google = match a.contacts_to_google {
        true => Some(true),
        false => ask_about_contacts(interactive && !a.yes, &plan, dev, "this phone")?,
    };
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
    job.hidden_photos = a.hidden_photos;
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

//! `phonehop transfer`: from an old phone straight to a new one.

use phonehop_core::engine::{
    BackupJob, Conflict, EventSink, RestoreJob, TransferJob, TransferPlan, plan_transfer,
    run_transfer, run_transfer_with_copy, wait_for_phones,
};
use phonehop_core::model::capability::{Reason, another_way};
use phonehop_core::model::category::{CategoryId, not_copied};
use phonehop_core::{Error, Result};

use crate::awake::KeepAwake;
use crate::cli::{Cli, TransferArgs, parse_categories, parse_packages};
use crate::commands::{ask_about_contacts, confirm};
use crate::fake_setup::{save_fake_phone, wait_for_a_phone};
use crate::output;
use crate::password;
use crate::phones::open_pair;
use crate::prompt::{self, ask};
use crate::render::{JsonEvents, TextProgress, about};

/// The worst of several exit codes: a job that failed or stopped beats one with failed items.
fn worst(codes: impl IntoIterator<Item = i32>) -> i32 {
    codes
        .into_iter()
        .fold(0, |worst, code| match (worst, code) {
            (1, _) | (_, 1) => 1,
            (2, _) | (_, 2) => 2,
            _ => 0,
        })
}

/// What does not move: categories the phones cannot give or take, with the reason, and what
/// no version of phonehop copies yet. `unencrypted_copy`: the move goes through a copy
/// without a password, which takes nothing that holds passwords or logins.
fn stays_behind(plan: &TransferPlan, unencrypted_copy: bool) -> Vec<String> {
    let states = plan.restore.states.iter();
    let ready = states.filter(|s| s.category.backup_ready());
    let mut lines: Vec<String> = ready
        .filter_map(|s| {
            let why = match s.availability.reason() {
                Some(reason) => reason,
                None if unencrypted_copy && s.category.holds_secrets() => Reason::NeedsPassword,
                None => return None,
            };
            Some(format!("{}: {}", s.category.label(), why.message()))
        })
        .collect();
    lines.push(not_copied());
    lines
}

/// What the user chose for the new phone: the same for a move and for the restore of a kept
/// copy.
struct Choices {
    only: Option<Vec<CategoryId>>,
    apps: Option<Vec<String>>,
    conflict: Conflict,
    pause: bool,
    confirm_app_data: Option<bool>,
    confirm_device_id: Option<bool>,
    contacts_to_google: Option<bool>,
}

impl Choices {
    fn apply<'a>(&self, mut r: RestoreJob<'a>) -> RestoreJob<'a> {
        r.only = self.only.clone();
        r.apps = self.apps.clone();
        r.conflict = self.conflict;
        r.pause_play_protect = self.pause;
        r.confirm_app_data = self.confirm_app_data;
        r.confirm_device_id = self.confirm_device_id;
        r.contacts_to_google = self.contacts_to_google;
        r
    }
}

const KEEP_THE_OLD_PHONE: &str = "Keep the old phone until you have checked the new one.";

pub fn run(cli: &Cli, a: &TransferArgs) -> Result<i32> {
    let interactive = prompt::can_ask(cli);
    if a.overwrite && !a.yes && !interactive {
        return Err(Error::Usage(
            "--overwrite replaces files on the new phone; add --yes to do that without a terminal"
                .into(),
        ));
    }
    let only = a.only.as_deref().map(parse_categories).transpose()?;
    let apps = a.apps.as_deref().map(parse_packages).transpose()?;
    let (old, new) = open_pair(cli, "transfer", a.from.as_deref(), a.to.as_deref())?;
    let (source, target) = (old.device(), new.device());
    // The question names the size: a phone that is locked or still starting would show too
    // little. The move waits the same way, and says it the same way.
    let mut early: Box<dyn EventSink> = if cli.json {
        Box::new(JsonEvents::default())
    } else {
        Box::new(TextProgress::new(""))
    };
    // A phone that does not say whether it is locked got its full wait here: the jobs go by
    // its storage at once.
    let wait = wait_for_a_phone();
    let unclear = wait_for_phones(source, target, only.as_deref(), wait, &mut *early)?;
    let plan = plan_transfer(source, target, only.as_deref(), apps.as_deref(), &a.exclude)?;
    let unencrypted_copy = a.keep_copy.is_some() && a.no_encrypt;
    // Before the start, also when nobody is asked.
    if !cli.json {
        output::say("Not moved:");
        for line in stays_behind(&plan, unencrypted_copy) {
            output::say(format!("  {line}"));
        }
        if let Some(way) = another_way(&plan.restore.states) {
            output::say(way);
        }
        output::say(
            "Apps come without their logins unless their app data moves. Don't open the moved apps until phonehop is done.",
        );
        output::say(KEEP_THE_OLD_PHONE);
    }
    if !a.yes && interactive {
        let name = |d: &dyn phonehop_core::device::Device| {
            format!("{} ({})", d.info().display_name(), d.info().serial)
        };
        let mut q = format!(
            "Move from {} to {}{}?",
            name(source),
            name(target),
            about(plan.bytes())
        );
        if let Some(slow) = plan.restore.slow_messages() {
            q.push(' ');
            q.push_str(&slow);
        }
        if a.overwrite {
            q.push_str(" Files the new phone already has will be REPLACED.");
        }
        if !ask(&q, !a.overwrite)? {
            output::say("Cancelled.");
            return Ok(1);
        }
    }
    // A copy without a password takes no app data and no device IDs: nothing to agree to.
    let confirm_app_data = match plan.restore.data_apps() {
        0 => None,
        _ if unencrypted_copy => None,
        n => confirm(
            a.yes,
            interactive,
            &format!("Replace the app data of {n} app(s) on the new phone with the old phone's?"),
        )?,
    };
    let confirm_device_id = match plan.restore.deviceid.is_empty() || unencrypted_copy {
        true => None,
        false => confirm(
            a.yes,
            interactive,
            "Moving device IDs restarts the new phone's screen (about a minute). Continue?",
        )?,
    };
    let contacts_to_google = match a.contacts_to_google {
        true => Some(true),
        false => {
            let may_ask = interactive && !a.yes;
            ask_about_contacts(may_ask, &plan.restore, target, "the new phone")?
        }
    };
    let pause = a.pause_play_protect
        || (plan.restore.installs() > 0
            && interactive
            && ask(
                "Play Protect may ask about each app on the new phone. Pause 'Verify apps over USB' while installing? It is switched back on at the end.",
                true,
            )?);
    let conflict = if a.overwrite {
        Conflict::Overwrite
    } else {
        Conflict::KeepPhone
    };
    let choices = Choices {
        only: only.clone(),
        apps: apps.clone(),
        conflict,
        pause,
        confirm_app_data,
        confirm_device_id,
        contacts_to_google,
    };
    let (awake, says) = KeepAwake::start();
    let mut sink: Box<dyn EventSink> = if cli.json {
        Box::new(JsonEvents::default())
    } else {
        Box::new(TextProgress::new(says))
    };
    let result = match &a.keep_copy {
        None => {
            let mut job = TransferJob::new(source, target);
            job.excludes = a.exclude.clone();
            job.target = choices.apply(job.target);
            job.target.reconnect_timeout = wait;
            job.target.lock_unclear = unclear;
            run_transfer(job, &mut *sink).map(|r| r.exit_code())
        }
        Some(folder) => {
            let pw = password::for_backup(cli, a.no_encrypt, a.password_file.as_deref())?;
            let mut backup = BackupJob::new(source, folder.clone());
            backup.only = only.clone();
            backup.apps = apps.clone();
            backup.excludes = a.exclude.clone();
            backup.level = a.level;
            backup.password = pw.clone();
            backup.reconnect_timeout = wait;
            backup.lock_unclear = unclear.clone();
            #[cfg(feature = "fake")]
            if let Ok(wf) = std::env::var("PHONEHOP_TEST_WORK_FACTOR") {
                backup.work_factor = wf.parse().ok();
            }
            let restore = |dir| {
                let mut r = choices.apply(RestoreJob::new(target, dir));
                r.password = pw;
                r.reconnect_timeout = wait;
                r.lock_unclear = unclear;
                r
            };
            run_transfer_with_copy(backup, target, restore, &mut *sink)
                .map(|(_, reports)| worst(reports.iter().map(|r| r.exit_code())))
        }
    };
    drop(awake);
    save_fake_phone(&old)?;
    save_fake_phone(&new)?;
    let code = result?;
    if !cli.json {
        output::say(KEEP_THE_OLD_PHONE);
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_job_counts_more_than_failed_items() {
        assert_eq!(worst([0, 0]), 0);
        assert_eq!(worst([0, 2]), 2);
        assert_eq!(worst([2, 1]), 1);
        assert_eq!(worst([1, 0]), 1);
        assert_eq!(worst([]), 0);
    }
}

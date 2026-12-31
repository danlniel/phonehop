use phonehop_core::engine::{BackupJob, run_backup};
use phonehop_core::model::capability::{CategoryState, Reason, another_way, backup_states};
use phonehop_core::{Error, Result};

use crate::awake::KeepAwake;
use crate::cli::{BackupArgs, Cli, parse_categories, parse_packages};
use crate::fake_setup::save_fake_phone;
use crate::output;
use crate::password;
use crate::phones::open_phone;
use crate::render::{JsonEvents, TextProgress};

pub fn run(cli: &Cli, a: &BackupArgs) -> Result<i32> {
    let only = a.only.as_deref().map(parse_categories).transpose()?;
    let apps = a.apps.as_deref().map(parse_packages).transpose()?;
    let phone = open_phone(cli, a.device.as_deref())?;
    let pw = password::for_backup(cli, a.no_encrypt, a.password_file.as_deref())?;
    // For what was asked for; a script needs no advice.
    let asked = |s: &CategoryState| only.as_ref().is_none_or(|o| o.contains(&s.category));
    let mut states = backup_states(phone.device().info(), pw.is_some());
    states.retain(asked);
    let way = another_way(&states).filter(|_| !cli.json);
    let mut job = BackupJob::new(phone.device(), a.to.clone());
    job.only = only;
    job.excludes = a.exclude.clone();
    job.apps = apps;
    job.level = a.level;
    job.password = pw;
    #[cfg(feature = "fake")]
    if let Ok(wf) = std::env::var("PHONEHOP_TEST_WORK_FACTOR") {
        job.work_factor = wf.parse().ok();
    }
    let (awake, says) = KeepAwake::start();
    let result = if cli.json {
        run_backup(job, &mut JsonEvents::default())
    } else {
        run_backup(job, &mut TextProgress::new(says))
    };
    drop(awake);
    save_fake_phone(&phone)?;
    let (_dir, report) = result.map_err(|e| match (e, way) {
        // Nothing else was asked for.
        (Error::Usage(why), Some(way)) if why.contains(Reason::NeedsAndroid12.message()) => {
            Error::Usage(format!("{why}\n{way}"))
        }
        (e, _) => e,
    })?;
    if let Some(way) = way {
        output::say(way);
    }
    Ok(report.exit_code())
}

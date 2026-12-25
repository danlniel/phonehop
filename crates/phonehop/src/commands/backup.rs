use phonehop_core::Result;
use phonehop_core::engine::{BackupJob, run_backup};

use crate::awake::KeepAwake;
use crate::cli::{BackupArgs, Cli, parse_categories, parse_packages};
use crate::fake_setup::save_fake_phone;
use crate::password;
use crate::phones::open_phone;
use crate::render::{JsonEvents, TextProgress};

pub fn run(cli: &Cli, a: &BackupArgs) -> Result<i32> {
    let only = a.only.as_deref().map(parse_categories).transpose()?;
    let apps = a.apps.as_deref().map(parse_packages).transpose()?;
    let phone = open_phone(cli, a.device.as_deref())?;
    let pw = password::for_backup(cli, a.no_encrypt, a.password_file.as_deref())?;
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
    let (_dir, report) = result?;
    Ok(report.exit_code())
}

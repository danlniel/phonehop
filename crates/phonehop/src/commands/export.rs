use phonehop_core::Result;
use phonehop_core::engine::{ExportJob, run_export};
use phonehop_core::format::BackupDir;

use crate::cli::{Cli, ExportArgs, parse_categories};
use crate::password::{Missing, open_backup};
use crate::render::{JsonEvents, TextProgress};

const NOT_ENCRYPTED: &str =
    "The export is not encrypted: anyone who can open its folder can read everything in it.";

pub fn run(cli: &Cli, a: &ExportArgs) -> Result<i32> {
    let only = a.only.as_deref().map(parse_categories).transpose()?;
    let read = |dir: &BackupDir| {
        dir.manifest()?; // shows whether the password is right
        Ok(dir.password().cloned())
    };
    let file = a.password_file.as_deref();
    let mut job = ExportJob::new(a.backup.clone(), a.to.clone());
    job.password = open_backup(cli, &a.backup, file, Missing::Stop, read)?;
    job.only = only;
    let (_, report) = if cli.json {
        run_export(job, &mut JsonEvents::default())?
    } else {
        run_export(job, &mut TextProgress::new(NOT_ENCRYPTED))?
    };
    Ok(report.exit_code())
}

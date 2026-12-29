use phonehop_core::Result;
use phonehop_core::engine::{AnyBackup, ExportJob, run_export};

use crate::cli::{Cli, ExportArgs, parse_categories};
use crate::commands::hidden_photos_stay;
use crate::output;
use crate::password::{Missing, open_backup};
use crate::render::{JsonEvents, NOT_ENCRYPTED, TextProgress};

pub fn run(cli: &Cli, a: &ExportArgs) -> Result<i32> {
    let only = a.only.as_deref().map(parse_categories).transpose()?;
    let read = |b: &AnyBackup| {
        b.manifest()?; // shows whether the password is right
        Ok((b.password().cloned(), b.hidden_photos()))
    };
    let file = a.password_file.as_deref();
    let mut job = ExportJob::new(a.backup.clone(), a.to.clone());
    job.hidden_photos = a.hidden_photos;
    let (password, hidden) =
        open_backup(cli, &a.backup, file, Missing::Stop, a.hidden_photos, read)?;
    if let (Some(stay), false) = (hidden_photos_stay(hidden, only.as_deref()), cli.json) {
        output::say(format!("note: {stay}"));
    }
    job.password = password;
    job.only = only;
    let (_, report) = if cli.json {
        run_export(job, &mut JsonEvents::default())?
    } else {
        run_export(job, &mut TextProgress::new(NOT_ENCRYPTED))?
    };
    Ok(report.exit_code())
}

use std::io::IsTerminal;

use phonehop_core::Result;
use phonehop_core::capability::parse_only;
use phonehop_core::category::media::Conflict;
use phonehop_core::engine::{RestoreJob, run_restore};
use phonehop_core::format::BackupDir;

use crate::cli::{Cli, RestoreArgs};
use crate::connect::{finish_phone, open_phone};
use crate::password;
use crate::render::{JsonEvents, TextProgress};

pub fn run(cli: &Cli, a: &RestoreArgs) -> Result<i32> {
    let only = a.only.as_deref().map(parse_only).transpose()?;
    let encrypted = BackupDir::open(&a.backup, None)?.header().encrypted;
    let pw = password::for_reading(encrypted, a.password_file.as_deref())?;
    let phone = open_phone(cli, a.device.as_deref())?;
    let dev = phone.device();
    if !a.yes && !cli.json && std::io::stdin().is_terminal() {
        let warn = if a.overwrite {
            " Files the phone already has will be REPLACED."
        } else {
            ""
        };
        eprint!(
            "Restore {} to {} ({})?{warn} [Y/n] ",
            a.backup.display(),
            dev.info().display_name(),
            dev.info().serial
        );
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if line.trim().eq_ignore_ascii_case("n") {
            eprintln!("Cancelled.");
            return Ok(1);
        }
    }
    let mut job = RestoreJob::new(dev, a.backup.clone());
    job.password = pw;
    job.only = only;
    job.conflict = if a.overwrite {
        Conflict::Overwrite
    } else {
        Conflict::KeepPhone
    };
    let result = if cli.json {
        run_restore(job, &mut JsonEvents)
    } else {
        run_restore(job, &mut TextProgress::new())
    };
    finish_phone(&phone)?;
    Ok(result?.exit_code())
}

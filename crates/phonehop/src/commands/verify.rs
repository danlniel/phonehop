use std::path::Path;

use phonehop_core::Result;
use phonehop_core::format::BackupDir;
use phonehop_core::format::verify::verify;

use crate::cli::Cli;
use crate::password;

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    let pw = password::optional(password_file)?;
    let dir = BackupDir::open(backup, pw)?;
    let r = verify(&dir)?;
    if cli.json {
        println!("{}", serde_json::to_string(&r)?);
    } else {
        println!(
            "{} parts checked, {} entries read{}",
            r.parts_checked,
            r.entries_checked,
            if r.deep {
                ""
            } else {
                " (encrypted: give --password-file to also check contents)"
            }
        );
        for p in &r.damaged {
            println!("  damaged: {p}");
        }
        for p in &r.missing {
            println!("  missing: {p}");
        }
        println!(
            "{}",
            if r.ok() {
                "Backup is OK."
            } else {
                "Backup is damaged."
            }
        );
    }
    Ok(if r.ok() { 0 } else { 1 })
}

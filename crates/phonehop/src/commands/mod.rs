pub mod backup;
pub mod check;
pub mod devices;
pub mod inspect;
pub mod restore;
pub mod transfer;
pub mod verify;

use phonehop_core::Result;

use crate::cli::{Cli, Command};

/// Returns the process exit code.
pub fn dispatch(cli: &Cli) -> Result<i32> {
    match &cli.command {
        Command::Devices => devices::run(cli),
        Command::Check {
            from: None,
            to: None,
            device,
            apps,
        } => check::run(cli, device.as_deref(), *apps),
        Command::Check { from, to, .. } => check::preview(cli, from.as_deref(), to.as_deref()),
        Command::Inspect {
            backup,
            password_file,
        } => inspect::run(cli, backup, password_file.as_deref()),
        Command::Verify {
            backup,
            password_file,
        } => verify::run(cli, backup, password_file.as_deref()),
        Command::Backup(a) => backup::run(cli, a),
        Command::Restore(a) => restore::run(cli, a),
        Command::Transfer(a) => transfer::run(cli, a),
    }
}

pub mod backup;
pub mod check;
pub mod devices;
pub mod inspect;
pub mod restore;
pub mod verify;

use phonehop_core::Result;

use crate::cli::{Cli, Cmd};

/// Returns the process exit code.
pub fn dispatch(cli: &Cli) -> Result<i32> {
    match &cli.command {
        Cmd::Devices => devices::run(cli),
        Cmd::Check { device, apps } => check::run(cli, device.as_deref(), *apps),
        Cmd::Inspect {
            backup,
            password_file,
        } => inspect::run(cli, backup, password_file.as_deref()),
        Cmd::Verify {
            backup,
            password_file,
        } => verify::run(cli, backup, password_file.as_deref()),
        Cmd::Backup(a) => backup::run(cli, a),
        Cmd::Restore(a) => restore::run(cli, a),
    }
}

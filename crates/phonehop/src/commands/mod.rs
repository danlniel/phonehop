pub mod check;
pub mod devices;
pub mod inspect;
pub mod verify;

use phonehop_core::Result;

use crate::cli::{Cli, Cmd};

/// Returns the process exit code.
pub fn dispatch(cli: &Cli) -> Result<i32> {
    match &cli.command {
        Cmd::Devices => devices::run(cli),
        Cmd::Check { device } => check::run(cli, device.as_deref()),
        Cmd::Inspect {
            backup,
            password_file,
        } => inspect::run(cli, backup, password_file.as_deref()),
        Cmd::Verify {
            backup,
            password_file,
        } => verify::run(cli, backup, password_file.as_deref()),
        Cmd::Backup(_) | Cmd::Restore(_) => {
            Err(phonehop_core::Error::Usage("not implemented yet".into()))
        }
    }
}

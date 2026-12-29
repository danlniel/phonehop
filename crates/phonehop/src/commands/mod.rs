pub mod backup;
pub mod check;
pub mod devices;
pub mod export;
pub mod inspect;
pub mod iphone;
pub mod restore;
pub mod transfer;
pub mod verify;

use clap::CommandFactory;
use clap::error::ErrorKind;
use phonehop_core::Result;
use phonehop_core::device::Device;
use phonehop_core::engine::{RestorePlan, contacts_go_to_an_account};
use phonehop_core::model::category::CategoryId;

use crate::cli::{Cli, Command};
use crate::output::Text;
use crate::prompt;
use crate::render;
use crate::tui;

/// Whether contacts may go into the account that the phone uses for new ones, if it does. `name`:
/// "this phone" or "the new phone". None: nobody was asked. `--yes` alone does not mean it,
/// because it uploads them, so with that flag nobody has answered.
fn ask_about_contacts(
    may_ask: bool,
    plan: &RestorePlan,
    phone: &dyn Device,
    name: &str,
) -> Result<Option<bool>> {
    let matters = may_ask
        && plan.phone_data.contains_key(&CategoryId::Contacts)
        && contacts_go_to_an_account(phone)?;
    match matters {
        true => prompt::ask(&render::contacts_question(name), false).map(Some),
        false => Ok(None),
    }
}

/// The answer to a question about replacing something on a phone: yes with `--yes`, the
/// person's own answer in a terminal; None when nobody could be asked.
fn confirm(yes: bool, interactive: bool, question: &str) -> Result<Option<bool>> {
    match (yes, interactive) {
        (true, _) => Ok(Some(true)),
        (false, true) => prompt::ask(question, false).map(Some),
        (false, false) => Ok(None),
    }
}

/// Said when a job that wants photos (`only`: None is everything) leaves this many hidden ones out:
/// the option is the command line's, so the library cannot name it.
fn hidden_photos_stay(hidden: u64, only: Option<&[CategoryId]>) -> Option<String> {
    let wanted = only.is_none_or(|only| only.contains(&CategoryId::Photos));
    match hidden {
        _ if !wanted => None,
        0 => None,
        1 => Some("1 photo of the Hidden album stays out; --hidden-photos copies it, too.".into()),
        n => Some(format!(
            "{n} photos of the Hidden album stay out; --hidden-photos copies them, too."
        )),
    }
}

/// Returns the process exit code.
pub fn dispatch(cli: &Cli) -> Result<i32> {
    let Some(command) = &cli.command else {
        return without_command(cli);
    };
    match command {
        Command::Devices => devices::run(cli),
        Command::Iphone { folder } => iphone::run(cli, folder.as_deref()),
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
        Command::Export(a) => export::run(cli, a),
        Command::Transfer(a) => transfer::run(cli, a),
        Command::Gui { no_browser } => crate::web::run(cli, *no_browser),
    }
}

/// `phonehop` alone: the terminal UI in a terminal. Otherwise a usage error: with --json one
/// error event, as for any command line that cannot be parsed, else the help.
fn without_command(cli: &Cli) -> Result<i32> {
    if cli.json {
        let e = Cli::command().error(ErrorKind::MissingSubcommand, "name a command");
        let message = e.to_string();
        let message = message.strip_prefix("error: ").unwrap_or(&message);
        render::print_error_event(message.trim_end());
        return Ok(64);
    }
    if tui::usable() {
        return tui::run(cli);
    }
    let mut help = Text::default();
    help.lines(&Cli::command().render_help().to_string());
    help.say();
    Ok(64)
}

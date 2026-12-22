//! Every question phonehop asks in a terminal.

use std::io::{BufRead, ErrorKind, IsTerminal};
use std::path::Path;

use phonehop_core::Result;
use phonehop_core::device::adb_program;
use phonehop_core::format::Password;

use crate::cli::Cli;
use crate::fake_setup::{fake_answer, has_fake_answers};
use crate::output;

/// Somebody can answer. Never with `--json`: a program reads the output then.
pub fn can_ask(cli: &Cli) -> bool {
    !cli.json && (has_fake_answers() || std::io::stdin().is_terminal())
}

/// One typed line; `None` at the end of the input (Ctrl-D).
fn read_line() -> Result<Option<String>> {
    if let Some(typed) = fake_answer() {
        return Ok(typed);
    }
    let mut line = Vec::new();
    std::io::stdin().lock().read_until(b'\n', &mut line)?;
    Ok((!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned()))
}

/// One typed password; `None` at the end of the input (Ctrl-D).
fn read_password(question: &str) -> Result<Option<String>> {
    if let Some(typed) = fake_answer() {
        output::say_question(question);
        return Ok(typed);
    }
    match rpassword::prompt_password(question) {
        Ok(typed) => Ok(Some(typed)),
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
            output::say(""); // Ctrl-D leaves the cursor behind the question
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// What a line means as an answer to a `[Y/n]` / `[y/N]` question; `None`: ask again.
fn answer(line: &str, default_yes: bool) -> Option<bool> {
    match line.trim().to_lowercase().as_str() {
        "" => Some(default_yes),
        "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

/// Every yes-or-no question. An empty line takes the default, the end of the input means no.
pub fn ask(question: &str, default_yes: bool) -> Result<bool> {
    let choices = if default_yes { "[Y/n]" } else { "[y/N]" };
    loop {
        output::say_question(&format!("{question} {choices}"));
        let Some(line) = read_line()? else {
            output::say("");
            return Ok(false);
        };
        if let Some(yes) = answer(&line, default_yes) {
            return Ok(yes);
        }
        output::say("Please answer y or n.");
    }
}

pub fn download_adb(folder: &Path) -> Result<bool> {
    let question = format!(
        "adb was not found. Download Google's platform-tools {} (about 15 MB) into {}?",
        adb_program::PLATFORM_TOOLS_VERSION,
        folder.display()
    );
    ask(&question, true)
}

/// The password of an existing backup; `None` when the user gives none.
pub fn backup_password(optional: bool) -> Result<Option<String>> {
    let question = if optional {
        "Backup password (leave empty to check only for damage): "
    } else {
        "Backup password: "
    };
    Ok(read_password(question)?.filter(|typed| !typed.is_empty()))
}

/// The user's choice for a new backup.
pub enum NewPassword {
    Use(Password),
    /// The user agreed to a backup that anyone can read.
    Without,
    /// The input ended before there was a choice.
    NoAnswer,
}

/// The password of a new backup, typed twice.
pub fn new_password() -> Result<NewPassword> {
    loop {
        let question = "Password to protect the backup (leave empty for none): ";
        let Some(a) = read_password(question)? else {
            return Ok(NewPassword::NoAnswer);
        };
        if a.is_empty() {
            let question =
                "Save the backup WITHOUT a password? Anyone with the files can read them.";
            if ask(question, false)? {
                return Ok(NewPassword::Without);
            }
            continue;
        }
        let Some(b) = read_password("Type it again: ")? else {
            return Ok(NewPassword::NoAnswer);
        };
        if a == b {
            return Ok(NewPassword::Use(Password::new(a)));
        }
        output::say("The passwords don't match. Try again.");
    }
}

#[cfg(test)]
mod tests {
    use super::answer;

    #[test]
    fn answers_and_defaults() {
        for default in [true, false] {
            for (line, want) in [
                ("\n", Some(default)),
                ("  \r\n", Some(default)),
                ("y\n", Some(true)),
                ("Yes\r\n", Some(true)),
                ("n", Some(false)),
                (" NO \n", Some(false)),
                ("maybe\n", None),
                ("cancel\n", None),
                ("yn\n", None),
            ] {
                assert_eq!(answer(line, default), want, "{line:?}, default {default}");
            }
        }
    }
}

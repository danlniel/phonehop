//! Every question phonehop asks in a terminal.

use std::io::IsTerminal;
use std::path::Path;

use phonehop_core::Result;
use phonehop_core::device::adb_program;
use phonehop_core::format::Password;

use crate::fake_setup::{fake_answer, has_fake_answers};

/// Somebody can answer.
pub fn can_ask() -> bool {
    has_fake_answers() || std::io::stdin().is_terminal()
}

fn read_line() -> Result<String> {
    if let Some(typed) = fake_answer() {
        return Ok(typed.unwrap_or_default());
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line)
}

fn read_password(question: &str) -> Result<String> {
    if let Some(typed) = fake_answer() {
        eprint!("{question}");
        return Ok(typed.unwrap_or_default());
    }
    Ok(rpassword::prompt_password(question)?)
}

/// A `[Y/n]` / `[y/N]` answer; anything unclear takes the default.
fn answer(line: &str, default_yes: bool) -> bool {
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default_yes,
    }
}

pub fn ask(question: &str, default_yes: bool) -> Result<bool> {
    eprint!(
        "{question} {} ",
        if default_yes { "[Y/n]" } else { "[y/N]" }
    );
    Ok(answer(&read_line()?, default_yes))
}

/// Only a plain `n` means no here.
pub fn download_adb(folder: &Path) -> Result<bool> {
    eprint!(
        "adb was not found. Download Google's platform-tools {} (about 15 MB) into {}? [Y/n] ",
        adb_program::PLATFORM_TOOLS_VERSION,
        folder.display()
    );
    Ok(!read_line()?.trim().eq_ignore_ascii_case("n"))
}

/// The password of an existing backup.
pub fn backup_password() -> Result<Password> {
    Ok(Password::new(read_password("Backup password: ")?))
}

/// The password of a new backup, typed twice; None when the user wants none.
pub fn new_password() -> Result<Option<Password>> {
    loop {
        let a = read_password("Password to protect the backup (leave empty for none): ")?;
        if a.is_empty() {
            eprint!(
                "Save the backup WITHOUT a password? Anyone with the files can read them. [y/N] "
            );
            if read_line()?.trim().eq_ignore_ascii_case("y") {
                return Ok(None);
            }
            continue;
        }
        let b = read_password("Type it again: ")?;
        if a == b {
            return Ok(Some(Password::new(a)));
        }
        eprintln!("The passwords don't match. Try again.");
    }
}

#[cfg(test)]
mod tests {
    use super::answer;

    #[test]
    fn answers_and_defaults() {
        assert!(answer("\n", true));
        assert!(!answer("", false));
        assert!(answer("Y\n", false));
        assert!(answer("yes", false));
        assert!(!answer("n", true));
        assert!(!answer("maybe", false));
    }
}

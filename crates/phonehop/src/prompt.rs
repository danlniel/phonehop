//! Every question phonehop asks in a terminal.

use std::io::IsTerminal;
use std::path::Path;

use phonehop_core::Result;
use phonehop_core::device::adb_program;
use phonehop_core::format::Password;

/// Somebody can answer.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal()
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
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(answer(&line, default_yes))
}

/// Only a plain `n` means no here.
pub fn download_adb(folder: &Path) -> Result<bool> {
    eprint!(
        "adb was not found. Download Google's platform-tools {} (about 15 MB) into {}? [Y/n] ",
        adb_program::PLATFORM_TOOLS_VERSION,
        folder.display()
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(!line.trim().eq_ignore_ascii_case("n"))
}

/// The password of an existing backup.
pub fn backup_password() -> Result<Password> {
    Ok(Password::new(rpassword::prompt_password(
        "Backup password: ",
    )?))
}

/// The password of a new backup, typed twice; None when the user wants none.
pub fn new_password() -> Result<Option<Password>> {
    loop {
        let a =
            rpassword::prompt_password("Password to protect the backup (leave empty for none): ")?;
        if a.is_empty() {
            eprint!(
                "Save the backup WITHOUT a password? Anyone with the files can read them. [y/N] "
            );
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            if line.trim().eq_ignore_ascii_case("y") {
                return Ok(None);
            }
            continue;
        }
        let b = rpassword::prompt_password("Type it again: ")?;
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

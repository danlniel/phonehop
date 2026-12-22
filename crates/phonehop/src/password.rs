//! Where the password comes from.

use std::path::Path;

use phonehop_core::format::Password;
use phonehop_core::{Error, Result};

use crate::cli::Cli;
use crate::prompt::{self, NewPassword};

pub fn read_file(path: &Path) -> Result<Password> {
    let text = std::fs::read_to_string(path)?;
    let line = text.lines().next().unwrap_or("").trim_end_matches('\r');
    if line.is_empty() {
        return Err(Error::Usage(format!("{} is empty", path.display())));
    }
    Ok(Password::new(line))
}

fn from_env() -> Option<Password> {
    std::env::var("PHONEHOP_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty())
        .map(Password::new)
}

/// A password if one was supplied (file or env); never prompts.
pub fn from_file_or_env(file: Option<&Path>) -> Result<Option<Password>> {
    match file {
        Some(f) => Ok(Some(read_file(f)?)),
        None => Ok(from_env()),
    }
}

/// For reading an existing backup: file, env, then a question if somebody can answer.
pub fn for_reading(cli: &Cli, encrypted: bool, file: Option<&Path>) -> Result<Option<Password>> {
    if !encrypted {
        return Ok(None);
    }
    if let Some(p) = from_file_or_env(file)? {
        return Ok(Some(p));
    }
    if prompt::can_ask(cli) {
        if let Some(p) = prompt::backup_password()? {
            return Ok(Some(p));
        }
    }
    Err(Error::Usage(
        "This backup is encrypted. Use --password-file FILE or set PHONEHOP_PASSWORD.".into(),
    ))
}

/// How a new backup gets its password.
#[derive(Debug)]
pub enum BackupPassword {
    Plain,
    Use(Password),
    Prompt,
}

/// The password rules for a new backup: `--no-encrypt`, then `--password-file`,
/// then `PHONEHOP_PASSWORD`, then a prompt in a terminal; otherwise a usage error.
pub fn decide_backup(
    no_encrypt: bool,
    file: Option<&Path>,
    env: Option<String>,
    tty: bool,
) -> Result<BackupPassword> {
    if no_encrypt {
        return Ok(BackupPassword::Plain);
    }
    if let Some(f) = file {
        return Ok(BackupPassword::Use(read_file(f)?));
    }
    if let Some(e) = env.filter(|s| !s.is_empty()) {
        return Ok(BackupPassword::Use(Password::new(e)));
    }
    if tty {
        return Ok(BackupPassword::Prompt);
    }
    Err(no_password())
}

fn no_password() -> Error {
    Error::Usage(
        "No password given. Use --password-file FILE, set PHONEHOP_PASSWORD, or pass --no-encrypt to store the backup unencrypted.".into(),
    )
}

pub fn for_backup(cli: &Cli, no_encrypt: bool, file: Option<&Path>) -> Result<Option<Password>> {
    let env = std::env::var("PHONEHOP_PASSWORD").ok();
    match decide_backup(no_encrypt, file, env, prompt::can_ask(cli))? {
        BackupPassword::Plain => Ok(None),
        BackupPassword::Use(p) => Ok(Some(p)),
        BackupPassword::Prompt => match prompt::new_password()? {
            NewPassword::Use(p) => Ok(Some(p)),
            NewPassword::Without => Ok(None),
            NewPassword::NoAnswer => Err(no_password()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_password_decisions() {
        assert!(matches!(
            decide_backup(true, None, None, false).unwrap(),
            BackupPassword::Plain
        ));
        assert!(matches!(
            decide_backup(false, None, Some("x".into()), false).unwrap(),
            BackupPassword::Use(_)
        ));
        assert!(matches!(
            decide_backup(false, None, None, true).unwrap(),
            BackupPassword::Prompt
        ));
        let err = decide_backup(false, None, None, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--no-encrypt") && err.contains("--password-file"),
            "{err}"
        );
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("pw");
        std::fs::write(&f, "secret\n").unwrap();
        assert!(matches!(
            decide_backup(false, Some(&f), None, false).unwrap(),
            BackupPassword::Use(_)
        ));
        std::fs::write(&f, "\n").unwrap();
        assert!(decide_backup(false, Some(&f), None, false).is_err());
    }
}

use std::io::IsTerminal;
use std::path::Path;

use phonehop_core::format::Password;
use phonehop_core::{Error, Result};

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

/// For reading an existing backup: file, env, then prompt in a terminal.
pub fn for_reading(encrypted: bool, file: Option<&Path>) -> Result<Option<Password>> {
    if !encrypted {
        return Ok(None);
    }
    if let Some(p) = from_file_or_env(file)? {
        return Ok(Some(p));
    }
    if std::io::stdin().is_terminal() {
        let s = rpassword::prompt_password("Backup password: ")?;
        return Ok(Some(Password::new(s)));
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
    Err(Error::Usage(
        "No password given. Use --password-file FILE, set PHONEHOP_PASSWORD, or pass --no-encrypt to store the backup unencrypted.".into(),
    ))
}

fn prompt_new() -> Result<Option<Password>> {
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

pub fn for_backup(no_encrypt: bool, file: Option<&Path>) -> Result<Option<Password>> {
    let env = std::env::var("PHONEHOP_PASSWORD").ok();
    match decide_backup(no_encrypt, file, env, std::io::stdin().is_terminal())? {
        BackupPassword::Plain => Ok(None),
        BackupPassword::Use(p) => Ok(Some(p)),
        BackupPassword::Prompt => prompt_new(),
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

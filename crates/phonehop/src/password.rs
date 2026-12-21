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
pub fn optional(file: Option<&Path>) -> Result<Option<Password>> {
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
    if let Some(p) = optional(file)? {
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

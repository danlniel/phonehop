//! Commands and options, and the lists that `--only` and `--apps` take.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use phonehop_core::model::category::CategoryId;
use phonehop_core::model::package_name::valid_package;
use phonehop_core::{Error, Result};

#[derive(Parser, Debug)]
#[command(
    name = "phonehop",
    version,
    about = "Back up, restore and move Android phones from your computer"
)]
pub struct Cli {
    /// Path to adb (default: $PHONEHOP_ADB, then PATH, then phonehop's own copy)
    #[arg(long, global = true)]
    pub adb: Option<PathBuf>,
    /// If adb is missing, download Google's platform-tools without asking
    #[arg(long, global = true)]
    pub download_adb: bool,
    /// Print JSON lines instead of text (for scripts)
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List connected phones
    Devices,
    /// Show what can be backed up from a phone, with sizes and reasons
    Check {
        /// Phone serial (see `phonehop devices`)
        #[arg(short = 'd', long)]
        device: Option<String>,
        /// Also list every app, with its version and sizes
        #[arg(long)]
        apps: bool,
    },
    /// Back up a phone; everything available unless --only is given
    Backup(BackupArgs),
    /// Restore a backup to a phone
    Restore(RestoreArgs),
    /// Check that a backup is intact and that it finished (encrypted: needs the password)
    Verify {
        backup: PathBuf,
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    /// Show what is inside a backup
    Inspect {
        backup: PathBuf,
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
}

#[derive(Args, Debug)]
pub struct BackupArgs {
    #[arg(short = 'd', long)]
    pub device: Option<String>,
    /// Folder to create the backup in
    #[arg(long, default_value = ".")]
    pub to: PathBuf,
    /// Comma-separated categories, e.g. photos,files
    #[arg(long)]
    pub only: Option<String>,
    /// Only these apps (comma-separated package names), for apps, permissions and app data
    #[arg(long)]
    pub apps: Option<String>,
    /// Skip paths matching this pattern (repeatable), e.g. --exclude 'Download/*.iso'
    #[arg(long)]
    pub exclude: Vec<String>,
    /// Store the backup without encryption
    #[arg(long, conflicts_with = "password_file")]
    pub no_encrypt: bool,
    /// Read the password from the first line of this file
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// zstd compression level, 1 (fast) to 19 (small)
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(i32).range(1..=19))]
    pub level: i32,
}

#[derive(Args, Debug)]
pub struct RestoreArgs {
    pub backup: PathBuf,
    #[arg(short = 'd', long)]
    pub device: Option<String>,
    #[arg(long)]
    pub only: Option<String>,
    /// Only these apps (comma-separated package names), for apps, permissions and app data
    #[arg(long)]
    pub apps: Option<String>,
    /// Pause Play Protect's "Verify apps over USB" while apps install (switched back on after)
    #[arg(long)]
    pub pause_play_protect: bool,
    /// Replace files the phone already has with the backup's version (in scripts: with --yes)
    #[arg(long)]
    pub overwrite: bool,
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// Don't ask for confirmation
    #[arg(long, short = 'y')]
    pub yes: bool,
}

/// The names in a list like `a,b`. An empty list is a mistake, such as a variable of a script
/// that is not set: nothing would be copied, and nobody would notice.
fn names<'a>(option: &str, list: &'a str) -> Result<Vec<&'a str>> {
    let names: Vec<&str> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        return Err(Error::Usage(format!(
            "{option} is empty; name at least one, or leave the option out"
        )));
    }
    Ok(names)
}

/// `--only photos,files`.
pub fn parse_categories(list: &str) -> Result<Vec<CategoryId>> {
    let parse = |s: &str| {
        CategoryId::from_id(s).ok_or_else(|| {
            let valid: Vec<&str> = CategoryId::ALL.iter().map(|c| c.id()).collect();
            Error::Usage(format!(
                "unknown category `{s}`; valid: {}",
                valid.join(", ")
            ))
        })
    };
    names("--only", list)?.into_iter().map(parse).collect()
}

/// `--apps com.a,com.b`.
pub fn parse_packages(list: &str) -> Result<Vec<String>> {
    let parse = |s: &str| {
        if valid_package(s) {
            Ok(s.to_string())
        } else {
            Err(Error::Usage(format!(
                "`{s}` is not an app package name (like com.example.chat)"
            )))
        }
    };
    names("--apps", list)?.into_iter().map(parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_only_and_ids() {
        assert_eq!(
            parse_categories("photos, files").unwrap(),
            vec![CategoryId::Photos, CategoryId::Files]
        );
        let err = parse_categories("photo").unwrap_err().to_string();
        assert!(err.contains("photo") && err.contains("photos"), "{err}");
        for c in CategoryId::ALL {
            assert_eq!(CategoryId::from_id(c.id()), Some(c));
        }
    }

    #[test]
    fn app_lists_from_the_command_line() {
        assert_eq!(
            parse_packages("com.a.b, org.c.d").unwrap(),
            vec!["com.a.b", "org.c.d"]
        );
        assert!(matches!(
            parse_packages("com.a.b,bad"),
            Err(Error::Usage(_))
        ));
    }
}

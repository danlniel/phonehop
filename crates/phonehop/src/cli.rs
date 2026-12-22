use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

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

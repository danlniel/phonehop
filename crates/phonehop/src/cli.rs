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
    // None: the terminal UI, or the help where there is no terminal.
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// List connected phones
    Devices,
    /// List the backups of iPhones on this computer. Restore and export can read them
    Iphone {
        /// Look in this folder, not where Finder, iTunes and the Apple Devices app keep them
        folder: Option<PathBuf>,
    },
    /// Show what can be backed up from a phone, or moved from one to another, with sizes and reasons
    Check {
        /// Phone serial (see `phonehop devices`); needed when several phones are connected
        #[arg(short = 'd', long, conflicts_with_all = ["from", "to"])]
        device: Option<String>,
        /// Also list every app, with its version and sizes
        #[arg(long, conflicts_with_all = ["from", "to"])]
        apps: bool,
        /// With --to: show what a move from this phone would copy, and move nothing
        #[arg(long)]
        from: Option<String>,
        /// With --from: the new phone of that move
        #[arg(long)]
        to: Option<String>,
    },
    /// Back up a phone; everything available unless --only is given
    Backup(BackupArgs),
    /// Restore a backup to a phone
    Restore(RestoreArgs),
    /// Write what is in a backup as files that other programs open: photos, contacts,
    /// calendars, and messages as pages for a browser. Needs no phone
    Export(ExportArgs),
    /// Move photos, files, apps and more from an old phone straight to a new one
    Transfer(TransferArgs),
    /// Open phonehop as a page in the browser of this computer: back up, restore, move and
    /// export with the mouse
    Gui {
        /// Only print the link of the page; open it yourself
        #[arg(long)]
        no_browser: bool,
    },
    /// Check that a backup is intact and that it finished (encrypted: needs the password)
    Verify {
        /// The backup: the folder that `phonehop backup` made
        backup: PathBuf,
        /// Read the password from the first line of this file (UTF-8)
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    /// Show what is inside a backup
    Inspect {
        /// The backup: the folder that `phonehop backup` made, the backup of an iPhone (see
        /// `phonehop iphone`), or a file or a folder of files of the Android app SMS Backup &
        /// Restore
        backup: PathBuf,
        /// Read the password from the first line of this file (UTF-8)
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
}

#[derive(Args, Debug)]
pub struct BackupArgs {
    /// Phone serial (see `phonehop devices`); needed when several phones are connected
    #[arg(short = 'd', long)]
    pub device: Option<String>,
    /// Folder to create the backup in
    #[arg(long, default_value = ".")]
    pub to: PathBuf,
    /// Only these categories (comma-separated): photos, files, appmedia, apps,
    /// permissions, appdata, contacts, messages, calls, calendar, wifi, deviceid
    #[arg(long)]
    pub only: Option<String>,
    /// Only these apps (comma-separated package names), for apps, permissions, app
    /// data and app media
    #[arg(long)]
    pub apps: Option<String>,
    /// Skip paths matching this pattern (repeatable), e.g. --exclude 'Download/*.iso'. * matches
    /// any characters, also /, and ? one; \*, \? and \\ stand for the character itself
    #[arg(long)]
    pub exclude: Vec<String>,
    /// Store the backup without encryption
    #[arg(long, conflicts_with = "password_file")]
    pub no_encrypt: bool,
    /// Read the password from the first line of this file (UTF-8)
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// zstd compression level, 1 (fast) to 19 (small)
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(i32).range(1..=19))]
    pub level: i32,
}

#[derive(Args, Debug)]
pub struct RestoreArgs {
    /// The backup: the folder that `phonehop backup` made, the backup of an iPhone (see
    /// `phonehop iphone`), or a file or a folder of files of the Android app SMS Backup &
    /// Restore
    pub backup: PathBuf,
    /// Phone serial (see `phonehop devices`); needed when several phones are connected
    #[arg(short = 'd', long)]
    pub device: Option<String>,
    /// Only these categories (comma-separated): photos, files, appmedia, apps,
    /// permissions, appdata, contacts, messages, calls, calendar, wifi, deviceid
    #[arg(long)]
    pub only: Option<String>,
    /// Only these apps (comma-separated package names), for apps, permissions, app
    /// data and app media
    #[arg(long)]
    pub apps: Option<String>,
    /// Pause Play Protect's "Verify apps over USB" while apps install (switched back on after)
    #[arg(long)]
    pub pause_play_protect: bool,
    /// Replace files the phone already has with the backup's version (in scripts: with --yes)
    #[arg(long)]
    pub overwrite: bool,
    /// Read the password from the first line of this file (UTF-8)
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// Answer yes to the questions of a restore, also to replace app data and restore device IDs
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// On Android 16 or newer, where new contacts can go to an account such as Google: put the
    /// phone's own contacts there too, which uploads them. --yes does not include this
    #[arg(long)]
    pub contacts_to_google: bool,
    /// Leave out this folder (repeatable), e.g. --skip-folder Download or
    /// --skip-folder Android/media/com.example.chat
    #[arg(long = "skip-folder", value_name = "FOLDER")]
    pub skip_folder: Vec<String>,
    /// From the backup of an iPhone: also the photos of its Hidden album. They go into a folder
    /// that the gallery does not show
    #[arg(long)]
    pub hidden_photos: bool,
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    /// The backup: the folder that `phonehop backup` made, the backup of an iPhone (see
    /// `phonehop iphone`), or a file or a folder of files of the Android app SMS Backup &
    /// Restore
    pub backup: PathBuf,
    /// Folder to create the export in. It is not encrypted, also when the backup is
    #[arg(long)]
    pub to: PathBuf,
    /// Only these categories (comma-separated): photos, files, appmedia, contacts,
    /// messages, calls, calendar
    #[arg(long)]
    pub only: Option<String>,
    /// Read the password from the first line of this file (UTF-8)
    #[arg(long)]
    pub password_file: Option<PathBuf>,
    /// From the backup of an iPhone: also the photos of its Hidden album. They go into a folder
    /// that the gallery does not show
    #[arg(long)]
    pub hidden_photos: bool,
}

#[derive(Args, Debug)]
pub struct TransferArgs {
    /// The old phone: its serial (see `phonehop devices`). It is only read
    #[arg(long)]
    pub from: Option<String>,
    /// The new phone: its serial (see `phonehop devices`)
    #[arg(long)]
    pub to: Option<String>,
    /// Only these categories (comma-separated): photos, files, appmedia, apps,
    /// permissions, appdata, contacts, messages, calls, calendar, wifi, deviceid
    #[arg(long)]
    pub only: Option<String>,
    /// Only these apps (comma-separated package names), for apps, permissions, app
    /// data and app media
    #[arg(long)]
    pub apps: Option<String>,
    /// Skip paths matching this pattern (repeatable), e.g. --exclude 'Download/*.iso'. * matches
    /// any characters, also /, and ? one; \*, \? and \\ stand for the character itself
    #[arg(long)]
    pub exclude: Vec<String>,
    /// Replace files the new phone already has with the old phone's version (in scripts: with --yes)
    #[arg(long)]
    pub overwrite: bool,
    /// Pause Play Protect's "Verify apps over USB" while apps install (switched back on after)
    #[arg(long)]
    pub pause_play_protect: bool,
    /// Answer yes to the questions of a move, also to replace app data and move device IDs
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// On Android 16 or newer, where new contacts can go to an account such as Google: put the
    /// phone's own contacts there too, which uploads them. --yes does not include this
    #[arg(long)]
    pub contacts_to_google: bool,
    /// Also keep a normal backup of the old phone in this folder: a backup, then a restore of it
    #[arg(long)]
    pub keep_copy: Option<PathBuf>,
    /// With --keep-copy: store the copy without encryption
    #[arg(long, requires = "keep_copy", conflicts_with = "password_file")]
    pub no_encrypt: bool,
    /// With --keep-copy: read its password from the first line of this file (UTF-8)
    #[arg(long, requires = "keep_copy")]
    pub password_file: Option<PathBuf>,
    /// With --keep-copy: zstd compression level, 1 (fast) to 19 (small)
    #[arg(long, requires = "keep_copy", default_value_t = 3, value_parser = clap::value_parser!(i32).range(1..=19))]
    pub level: i32,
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

    /// `phonehop COMMAND --help` lists every option, and each says what it does.
    #[test]
    fn every_command_and_option_has_a_help_text() {
        use clap::CommandFactory;
        let mut program = Cli::command();
        program.build();
        for c in program.get_subcommands().filter(|c| c.get_name() != "help") {
            assert!(c.get_about().is_some(), "{}", c.get_name());
            for a in c.get_arguments() {
                assert!(a.get_help().is_some(), "{} {}", c.get_name(), a.get_id());
            }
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

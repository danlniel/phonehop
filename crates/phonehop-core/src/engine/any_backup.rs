//! What a restore or an export reads: a backup that phonehop made, or one that Finder, iTunes or
//! the Apple Devices app made of an iPhone.

use std::path::{Path, PathBuf};

use crate::engine::iphone_source::{IMESSAGE, IphoneSource};
use crate::engine::restore::incomplete::Incomplete;
use crate::engine::restore::parts::Parts;
use crate::format::{BackupDir, Manifest, Password};
use crate::iphone::Facts;
use crate::iphone::places::{self, Found, MORE_FOLDERS, Search};
use crate::journal::Journal;
use crate::model::category::CategoryId;
use crate::stop::StopFlag;
use crate::time::{utc_iso, utc_stamp};
use crate::{Error, Result};

/// What anybody can see of a backup without its password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// The backup itself: Finder's folder may be given, when it holds one iPhone backup.
    pub folder: PathBuf,
    pub encrypted: bool,
    /// None: phonehop made it.
    pub iphone: Option<Facts>,
}

/// One line about an iPhone backup, for a list.
pub fn describe(facts: &Facts) -> String {
    let made_at = facts.made_at.map(utc_iso);
    let made_at = made_at.unwrap_or_else(|| "made at an unknown time".into());
    match facts.ios.is_empty() {
        true => format!("{} · {made_at}", facts.model),
        false => format!("{} · iOS {} · {made_at}", facts.model, facts.ios),
    }
}

/// What somebody reads who named a folder with several backups, or with some that phonehop cannot
/// read.
fn which_one(folder: &Path, all: &Search) -> String {
    let line =
        |folder: &Path, facts: &Facts| format!("\n  {}: {}", folder.display(), describe(facts));
    let here = folder.display();
    let backups = all.found.len() + all.unreadable.len();
    let mut text = match (all.found.len(), backups) {
        (0, 0) => format!("{here}: no backup found."),
        (0, _) => format!("{here}: phonehop cannot read any of the iPhone backups here:"),
        (1, 1) => format!("{here} has an iPhone backup; name its folder:"),
        (1, n) => format!(
            "{here} has {n} iPhone backups; phonehop can read this one, so name its folder:"
        ),
        (_, n) => format!("{here} has {n} iPhone backups; choose one of them:"),
    };
    for f in &all.found {
        text += &line(&f.folder, &f.facts);
    }
    if !all.found.is_empty() && !all.unreadable.is_empty() {
        text += "\nphonehop cannot read:";
    }
    for u in &all.unreadable {
        text += &format!("{} · {}", line(&u.folder, &u.facts), u.why.message());
    }
    if all.more {
        text += &format!("\n{MORE_FOLDERS}");
    }
    text
}

pub fn look(path: &Path) -> Result<Look> {
    let not_ours = match BackupDir::open(path, None) {
        Ok(dir) => {
            return Ok(Look {
                folder: path.into(),
                encrypted: dir.header().encrypted,
                iphone: None,
            });
        }
        Err(e) => e,
    };
    // One of phonehop's with a damaged header is not searched for iPhones.
    if !path.is_dir() || path.join("header.json").exists() {
        return Err(not_ours);
    }
    let mut all = places::backups_in(path)?;
    if all.found.is_empty() && all.unreadable.is_empty() && !all.more {
        return Err(not_ours);
    }
    // The only one is taken, unless there is something to say: that another one cannot be read, or
    // was perhaps not found.
    let Found { folder, facts } = match all.found.pop() {
        Some(only) if all.found.is_empty() && all.unreadable.is_empty() && !all.more => only,
        last => {
            all.found.extend(last);
            return Err(Error::Usage(which_one(path, &all)));
        }
    };
    Ok(Look {
        folder,
        encrypted: facts.encrypted,
        iphone: Some(facts),
    })
}

pub enum AnyBackup {
    Phonehop(BackupDir),
    Iphone(Box<IphoneSource>),
}

impl AnyBackup {
    /// `hidden_photos`: also those in the Hidden album of an iPhone. `journal`: beside it, what
    /// passes through this computer has its folder.
    pub fn open(
        path: &Path,
        password: Option<&Password>,
        hidden_photos: bool,
        journal: &Journal,
        stop: &StopFlag,
    ) -> Result<AnyBackup> {
        let found = look(path)?;
        if found.iphone.is_some() {
            let source = IphoneSource::open(&found.folder, password, hidden_photos, journal, stop)?;
            return Ok(AnyBackup::Iphone(Box::new(source)));
        }
        if hidden_photos {
            return Err(Error::Usage(
                "only the backup of an iPhone can have hidden photos; this one was made by phonehop".into(),
            ));
        }
        BackupDir::open(path, password.cloned()).map(AnyBackup::Phonehop)
    }

    pub fn encrypted(&self) -> bool {
        match self {
            AnyBackup::Phonehop(dir) => dir.header().encrypted,
            AnyBackup::Iphone(i) => i.facts().encrypted,
        }
    }

    pub fn password(&self) -> Option<&Password> {
        match self {
            AnyBackup::Phonehop(dir) => dir.password(),
            AnyBackup::Iphone(i) => i.password(),
        }
    }

    pub fn manifest(&self) -> Result<Manifest> {
        match self {
            AnyBackup::Phonehop(dir) => dir.manifest(),
            AnyBackup::Iphone(i) => Ok(i.manifest().clone()),
        }
    }

    pub fn incomplete(&self) -> Result<Incomplete> {
        match self {
            AnyBackup::Phonehop(dir) => Incomplete::of(dir),
            AnyBackup::Iphone(i) => Ok(Incomplete {
                iphone_unfinished: !i.facts().finished,
                ..Incomplete::default()
            }),
        }
    }

    /// None: phonehop made it.
    pub fn iphone(&self) -> Option<&Facts> {
        match self {
            AnyBackup::Phonehop(_) => None,
            AnyBackup::Iphone(i) => Some(i.facts()),
        }
    }

    pub fn folder(&self) -> &Path {
        match self {
            AnyBackup::Phonehop(dir) => dir.root(),
            AnyBackup::Iphone(i) => i.folder(),
        }
    }

    /// How many photos of the Hidden album were left out.
    pub fn hidden_photos(&self) -> u64 {
        match self {
            AnyBackup::Phonehop(_) => 0,
            AnyBackup::Iphone(i) => i.photos().hidden,
        }
    }

    /// What to know about the photos: which ones are not in the backup, say.
    pub fn photo_notes(&self) -> Vec<String> {
        match self {
            AnyBackup::Phonehop(_) => Vec::new(),
            AnyBackup::Iphone(i) => {
                let notes = i.photos().notes.iter();
                notes.map(|n| format!("Photos: {n}.")).collect()
            }
        }
    }

    /// The same for a job that was asked for `only` these (None: for everything). Also when no
    /// photo comes: then somebody has to know it most.
    pub(super) fn photo_notes_for(&self, only: Option<&[CategoryId]>) -> Vec<String> {
        match only.is_none_or(|only| only.contains(&CategoryId::Photos)) {
            true => self.photo_notes(),
            false => Vec::new(),
        }
    }

    /// Said when messages go to the phone. None: nothing to do first, or there are no messages.
    pub fn before_messages(&self) -> Option<&'static str> {
        let AnyBackup::Iphone(i) = self else {
            return None;
        };
        let mut kinds = i.manifest().categories.iter();
        let messages = kinds.find(|c| c.category == CategoryId::Messages)?;
        // Without a count they could not be read, and a restore says why.
        (messages.included && messages.count != Some(0)).then_some(IMESSAGE)
    }

    pub(super) fn parts(&self) -> &dyn Parts {
        match self {
            AnyBackup::Phonehop(dir) => dir,
            AnyBackup::Iphone(i) => i.as_ref(),
        }
    }

    /// Who made the backup and when: the restore logs of earlier runs name it.
    pub(super) fn id(&self, manifest: &Manifest) -> String {
        match self {
            AnyBackup::Phonehop(_) => {
                format!("{}|{}", manifest.created_at, manifest.source.serial)
            }
            AnyBackup::Iphone(i) => format!("iphone|{}", i.facts().id),
        }
    }

    /// For the folder of an export. That of an iPhone backup is the number of the iPhone.
    pub(super) fn name(&self) -> Result<String> {
        match self {
            AnyBackup::Phonehop(dir) => {
                let folder = std::fs::canonicalize(dir.root())?;
                let name = folder.file_name().unwrap_or("phonehop".as_ref());
                Ok(name.to_string_lossy().into_owned())
            }
            AnyBackup::Iphone(i) => Ok(match i.facts().made_at {
                Some(at) => format!("iPhone_{}Z", utc_stamp(at)),
                None => "iPhone".into(),
            }),
        }
    }
}

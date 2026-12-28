//! Where the data that goes to a phone comes from. A restore and a move share their steps
//! (spec §8.3), and the texts of those steps name it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A backup folder: a restore.
    Backup,
    /// The old phone: a move.
    OldPhone,
}

impl Source {
    /// "the backup", or "the old phone".
    pub fn the(self) -> &'static str {
        match self {
            Source::Backup => "the backup",
            Source::OldPhone => "the old phone",
        }
    }

    /// "the backup's", or "the old phone's".
    pub fn its(self) -> &'static str {
        match self {
            Source::Backup => "the backup's",
            Source::OldPhone => "the old phone's",
        }
    }

    /// The phone the data goes to, as in "a restart of the phone": "the phone", or "the new
    /// phone".
    pub fn phone(self) -> &'static str {
        match self {
            Source::Backup => "the phone",
            Source::OldPhone => "the new phone",
        }
    }

    /// The same at the start of a sentence.
    pub fn phone_starts(self) -> &'static str {
        match self {
            Source::Backup => "The phone",
            Source::OldPhone => "The new phone",
        }
    }

    /// The job, as in "run the restore again".
    pub fn job(self) -> &'static str {
        match self {
            Source::Backup => "restore",
            Source::OldPhone => "move",
        }
    }

    /// What the job did to a file, as in "2 files restored".
    pub fn done(self) -> &'static str {
        match self {
            Source::Backup => "restored",
            Source::OldPhone => "moved",
        }
    }
}

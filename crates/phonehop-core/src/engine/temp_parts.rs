//! Parts that pass through this computer: a series is written when the new phone needs it, and
//! deleted right after.

use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};

use crate::category::phone_data::Copied;
use crate::engine::disk_free;
use crate::engine::job_run::megabytes;
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{DEFAULT_SPLIT_BYTES, PartSeriesWriter};
use crate::format::{BackupDir, PartInfo, Password};
use crate::journal::{Journal, Lock};
use crate::model::category::CategoryId;
use crate::model::phone::DeviceInfo;
use crate::model::source::Source;
use crate::stop::StopFlag;
use crate::time::now_secs;
use crate::{Error, Result, private};

/// A part that stands for a series that is read when it is needed.
pub(super) fn stand_in(series: &str, category: CategoryId, bytes: u64) -> Vec<PartInfo> {
    vec![PartInfo {
        path: String::new(),
        series: series.to_string(),
        category,
        sha256: String::new(),
        bytes,
        entries: 0,
        uncompressed_bytes: bytes,
    }]
}

/// Kept free on this computer beside what passes through.
pub const STAGING_RESERVE_BYTES: u64 = 100 * 1024 * 1024;

/// Why `bytes` of messages cannot pass through `folder`. None: there is room.
pub(super) fn no_room_for_messages(
    bytes: u64,
    folder: &Path,
    free_space: fn(&Path) -> Result<u64>,
) -> Result<Option<String>> {
    if bytes == 0 {
        return Ok(None);
    }
    let needed = bytes.saturating_add(STAGING_RESERVE_BYTES);
    let here = free_space(folder)?;
    Ok((needed > here).then(|| {
        format!(
            "this computer needs {} free in {} for the messages to pass through, and has {}",
            megabytes(needed),
            folder.display(),
            megabytes(here)
        )
    }))
}

pub(super) struct TempParts {
    dir: BackupDir,
    /// Removed at the end, whatever happens.
    folder: PathBuf,
    source: Source,
    /// Held as long as the folder is used.
    _lock: Option<Lock>,
}

impl TempParts {
    /// `folder` must not be there yet.
    pub fn create(
        folder: PathBuf,
        of: &DeviceInfo,
        source: Source,
        lock: Option<Lock>,
    ) -> Result<TempParts> {
        if let Some(parent) = folder.parent() {
            std::fs::create_dir_all(parent)?;
        }
        private::create_dir(&folder)?;
        // A random key, in memory only: what a crash leaves behind cannot be read. It is
        // strong by itself, so little stretching is needed.
        let identity = age::x25519::Identity::generate().to_string();
        let key = Password::new(age::secrecy::ExposeSecret::expose_secret(&identity));
        let dir = BackupDir::create(&folder, of, now_secs(), Some(key))?.with_work_factor(10);
        Ok(TempParts {
            dir,
            folder,
            source,
            _lock: lock,
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Writes the parts of one series with `read`.
    pub fn write(
        &self,
        series: &str,
        category: CategoryId,
        read: impl FnOnce(&mut PartSeriesWriter) -> Result<()>,
    ) -> Result<Vec<PartInfo>> {
        // Level 1: the parts live for seconds, and APKs are compressed already.
        let spec = self.dir.part_spec(series, category, 1, DEFAULT_SPLIT_BYTES);
        let mut w = PartSeriesWriter::new(spec).written_from(self.source);
        match read(&mut w) {
            Ok(()) => w.finish(),
            Err(e) => {
                w.abort();
                Err(e)
            }
        }
    }

    pub fn reader<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a> {
        self.dir.series(parts).read_from(self.source)
    }

    pub fn done_with(&self, parts: &[PartInfo]) {
        for p in parts {
            let _ = std::fs::remove_file(self.dir.root().join(&p.path));
        }
    }
}

impl Drop for TempParts {
    fn drop(&mut self) {
        // Nothing of it may stay: it only ever held what passed through.
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Series made from a source that has no parts of its own, each when the job needs it.
pub(super) struct PassThrough {
    journal: Journal,
    of: DeviceInfo,
    /// Made when the first series passes through.
    temp: OnceCell<TempParts>,
    warnings: RefCell<Vec<String>>,
    pub free_space: fn(&Path) -> Result<u64>,
}

impl PassThrough {
    /// `journal`: what passes through has its folder beside it.
    pub fn new(journal: &Journal, of: &DeviceInfo) -> PassThrough {
        PassThrough {
            journal: journal.clone(),
            of: of.clone(),
            temp: OnceCell::new(),
            warnings: RefCell::default(),
            free_space: disk_free,
        }
    }

    fn temp(&self) -> Result<&TempParts> {
        if let Some(temp) = self.temp.get() {
            return Ok(temp);
        }
        let (folder, lock) = self.journal.pass_through()?;
        let temp = TempParts::create(folder, &self.of, Source::Backup, Some(lock))?;
        Ok(self.temp.get_or_init(|| temp))
    }

    /// Without progress: it takes seconds, and writing to the phone counts the same entries.
    pub fn get(
        &self,
        planned: &[PartInfo],
        stop: &StopFlag,
        copy: impl FnOnce(CategoryId, &mut PartSeriesWriter) -> Result<Copied>,
    ) -> Result<Vec<PartInfo>> {
        let Some(first) = planned.first() else {
            return Ok(Vec::new());
        };
        self.warnings.borrow_mut().clear(); // an earlier try's
        let kind = first.category;
        let temp = self.temp()?;
        let bytes = planned.iter().map(|p| p.uncompressed_bytes).sum();
        if let Some(why) = no_room_for_messages(bytes, temp.folder(), self.free_space)? {
            return Err(Error::Usage(format!(
                "{why}. Make room, then run this again"
            )));
        }
        temp.write(&first.series, kind, |w| {
            w.stops_on(stop.clone());
            let copied = copy(kind, w)?;
            self.warnings.borrow_mut().extend(copied.warnings);
            Ok(())
        })
    }

    pub fn reader<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a> {
        let temp = self.temp.get().expect("`get` wrote these parts");
        temp.reader(parts)
    }

    pub fn done_with(&self, parts: &[PartInfo]) {
        if let Some(temp) = self.temp.get() {
            temp.done_with(parts);
        }
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings.take()
    }
}

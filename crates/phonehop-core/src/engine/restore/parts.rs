//! Where the restore steps get the parts of a series from: a backup folder, or in a
//! transfer the old phone, read into a temporary folder just before they are needed.

use crate::Result;
use crate::category::shared_storage::Entries;
use crate::format::part_reader::SeriesReader;
use crate::format::{BackupDir, PartInfo};
use crate::model::event::StepProgress;
use crate::model::source::Source;

pub(crate) trait Parts {
    /// The parts of one series, ready to read. `planned` are the plan's: a backup's own
    /// parts, or in a transfer one stand-in that says how much the old phone holds.
    /// `progress` is told what is read from a phone to get them.
    fn get(
        &self,
        planned: &[PartInfo],
        progress: &mut dyn FnMut(StepProgress),
    ) -> Result<Vec<PartInfo>>;
    /// Reads parts that `get` returned.
    fn reader<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a>;
    /// The parts that `get` returned are not needed any more.
    fn done_with(&self, parts: &[PartInfo]);
    /// What reading the last series from a phone had to say: files it could not read, say.
    fn warnings(&self) -> Vec<String>;
    /// How often each byte of an item is counted: once (backup → phone), or twice (old
    /// phone → computer → new phone).
    fn passes(&self) -> u64;
    /// The entries of a folder of shared storage: from the backup's parts, or straight from
    /// the old phone. Nothing passes through the computer's disk then.
    fn entries<'a>(&'a self, planned: &'a [PartInfo]) -> Entries<'a>;
    /// Where the parts come from, for the texts of the restore steps.
    fn source(&self) -> Source;
}

/// A finished backup: its parts stay where they are.
impl Parts for BackupDir {
    fn get(&self, planned: &[PartInfo], _: &mut dyn FnMut(StepProgress)) -> Result<Vec<PartInfo>> {
        Ok(planned.to_vec())
    }
    fn reader<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a> {
        self.series(parts)
    }
    fn done_with(&self, _: &[PartInfo]) {}
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }
    fn passes(&self) -> u64 {
        1
    }
    fn entries<'a>(&'a self, planned: &'a [PartInfo]) -> Entries<'a> {
        Entries::Backup(self.series(planned))
    }
    fn source(&self) -> Source {
        Source::Backup
    }
}

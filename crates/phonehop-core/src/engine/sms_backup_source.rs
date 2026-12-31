//! The files of SMS Backup & Restore as the source of a restore or an export. They have no parts:
//! each series is made from them when the job needs it.

use std::path::{Path, PathBuf};

use crate::category::phone_data::export::Names;
use crate::category::phone_data::from_sms_backup::{self, Survey};
use crate::category::shared_storage::Entries;
use crate::engine::restore::parts::Parts;
use crate::engine::temp_parts::{PassThrough, stand_in};
use crate::format::header::FORMAT_VERSION;
use crate::format::part_reader::SeriesReader;
use crate::format::{BackupOptions, CategoryRecord, Manifest, PartInfo};
use crate::journal::Journal;
use crate::model::capability::Reason;
use crate::model::category::CategoryId;
use crate::model::event::StepProgress;
use crate::model::phone::{DeviceInfo, RootMode};
use crate::model::source::Source;
use crate::sms_backup::{Found, Kind};
use crate::stop::StopFlag;
use crate::time::{utc_iso, utc_stamp};
use crate::{Error, Result};

pub struct SmsBackupSource {
    path: PathBuf,
    found: Found,
    survey: Survey,
    manifest: Manifest,
    stop: StopFlag,
    through: PassThrough,
}

fn kind_of(category: CategoryId) -> Option<Kind> {
    match category {
        CategoryId::Messages => Some(Kind::Messages),
        CategoryId::Calls => Some(Kind::Calls),
        _ => None,
    }
}

/// When the newest of the files was made, in seconds.
pub(super) fn made_at(found: &Found) -> Option<u64> {
    let newest = found.files.iter().filter_map(|f| f.head.made_at).max()?;
    u64::try_from(newest / 1000).ok()
}

impl SmsBackupSource {
    /// Reads all of the files once.
    pub(super) fn open(
        path: &Path,
        found: Found,
        journal: &Journal,
        stop: &StopFlag,
    ) -> Result<SmsBackupSource> {
        let survey = Survey::read(&found, stop)?;
        let manifest = manifest(&found, &survey);
        let through = PassThrough::new(journal, &manifest.source);
        Ok(SmsBackupSource {
            path: path.into(),
            found,
            survey,
            manifest,
            stop: stop.clone(),
            through,
        })
    }

    pub fn files(&self) -> &Found {
        &self.found
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// What stays behind, and why, and what comes once, before anything is copied.
    pub fn notes(&self) -> Vec<String> {
        let of = |category: CategoryId| {
            let left = kind_of(category).map(|k| self.survey.left(k));
            let left = left.unwrap_or_default().iter();
            let left = left.map(move |note| format!("{}: {note}.", category.label()));
            left.chain(self.again(category))
        };
        of(CategoryId::Messages)
            .chain(of(CategoryId::Calls))
            .collect()
    }

    /// How many of one kind the files repeat.
    pub(super) fn again(&self, category: CategoryId) -> Option<String> {
        let again = self.survey.again(kind_of(category)?)?;
        Some(format!("{}: {again}.", category.label()))
    }

    pub(super) fn unfinished(&self) -> &[String] {
        &self.survey.unfinished
    }

    pub(super) fn names(&self) -> Names {
        self.survey.names()
    }

    /// The same files have the same one, wherever they are.
    pub(super) fn id(&self) -> String {
        let all = self.found.files.iter().map(|f| {
            let head = &f.head;
            format!(
                "{:?}|{}|{:?}|{:?}",
                head.kind, head.set, head.made_at, head.count
            )
        });
        format!("sms|{}", all.collect::<Vec<_>>().join("|"))
    }

    /// For the folder of an export.
    pub(super) fn name(&self) -> String {
        match made_at(&self.found) {
            Some(at) => format!("SMS-Backup-Restore_{}Z", utc_stamp(at)),
            None => "SMS-Backup-Restore".into(),
        }
    }
}

/// What the manifest of a backup that phonehop made would say.
fn manifest(found: &Found, survey: &Survey) -> Manifest {
    let (mut categories, mut parts) = (Vec::new(), Vec::new());
    for category in CategoryId::ALL {
        let counted = kind_of(category).and_then(|k| survey.counted(k));
        let lacks = match (counted, category) {
            (Some(_), _) => None,
            (None, CategoryId::Messages) => Some(Reason::NoFileWithMessages),
            (None, CategoryId::Calls) => Some(Reason::NoFileWithCalls),
            (None, _) => Some(Reason::OnlyMessagesAndCalls),
        };
        if let Some(counted) = counted {
            parts.extend(stand_in(category.id(), category, counted.bytes));
        }
        let record = CategoryRecord::new(category, lacks.is_none(), lacks);
        let mut record = record.counting(counted.map(|c| c.all));
        record.picture_messages = counted.and_then(|c| c.pictures);
        categories.push(record);
    }
    let made_at = made_at(found).map(utc_iso);
    let newest = found.files.first();
    Manifest {
        format_version: FORMAT_VERSION,
        created_at: made_at.unwrap_or_else(|| "at an unknown time".into()),
        tool_version: crate::VERSION.into(),
        // The files do not say which phone they are from.
        source: DeviceInfo {
            serial: newest.map(|f| f.head.set.clone()).unwrap_or_default(),
            model: "(SMS Backup & Restore)".into(),
            manufacturer: "Android phone".into(),
            android_release: String::new(),
            sdk: 0,
            abi: String::new(),
            root: RootMode::None,
        },
        categories,
        parts,
        options: BackupOptions {
            compression_level: 0,
            excludes: Vec::new(),
        },
        apps: Vec::new(),
    }
}

impl Parts for SmsBackupSource {
    fn get(&self, planned: &[PartInfo], _: &mut dyn FnMut(StepProgress)) -> Result<Vec<PartInfo>> {
        self.through.get(planned, &self.stop, |category, w| {
            let kind = kind_of(category)
                .ok_or_else(|| Error::Usage(format!("{} is not in these files", category.id())))?;
            let (found, survey) = (&self.found, &self.survey);
            from_sms_backup::copy(kind, found, survey, w, &mut |_| {}, &self.stop)
        })
    }
    fn reader<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a> {
        self.through.reader(parts)
    }
    fn done_with(&self, parts: &[PartInfo]) {
        self.through.done_with(parts);
    }
    fn warnings(&self) -> Vec<String> {
        self.through.warnings()
    }
    fn passes(&self) -> u64 {
        1
    }
    /// Nothing of the storage is in these files, so no plan asks for it.
    fn entries<'a>(&'a self, planned: &'a [PartInfo]) -> Entries<'a> {
        Entries::Backup(self.through.reader(planned))
    }
    fn source(&self) -> Source {
        Source::Backup
    }
}

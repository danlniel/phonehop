//! The backup of an iPhone as the source of a restore or an export. It has no parts: each series
//! is made from it when the job needs it, and photos go straight from its files.

use std::cell::{OnceCell, RefCell};
use std::path::Path;

use crate::category::phone_data::from_iphone;
use crate::category::shared_storage::iphone::{self as photos, Photos};
use crate::category::shared_storage::{Entries, IphoneFolder};
use crate::engine::disk_free;
use crate::engine::restore::parts::Parts;
use crate::engine::temp_parts::{TempParts, no_room_for_messages, stand_in};
use crate::format::header::FORMAT_VERSION;
use crate::format::part_reader::SeriesReader;
use crate::format::{BackupOptions, CategoryRecord, Manifest, PartInfo, Password, SeriesKind};
use crate::iphone::{Facts, IphoneBackup};
use crate::journal::Journal;
use crate::local_time::Zone;
use crate::model::capability::Reason;
use crate::model::category::CategoryId;
use crate::model::event::StepProgress;
use crate::model::phone::{DeviceInfo, RootMode};
use crate::model::source::Source;
use crate::stop::StopFlag;
use crate::time::utc_iso;
use crate::{Error, Result};

/// Said before messages go to the phone.
pub(super) const IMESSAGE: &str = "Before you move the SIM: on the iPhone, open Settings > Apps > Messages and turn off iMessage, then Settings > Apps > FaceTime and turn off FaceTime. Otherwise texts from other iPhones may still go to the iPhone.";

pub struct IphoneSource {
    backup: IphoneBackup,
    folder: std::path::PathBuf,
    photos: Photos,
    manifest: Manifest,
    password: Option<Password>,
    /// The zone of this computer, for times that have none.
    here: String,
    journal: Journal,
    stop: StopFlag,
    /// Made when the first series passes through.
    temp: OnceCell<TempParts>,
    warnings: RefCell<Vec<String>>,
    free_space: fn(&Path) -> Result<u64>,
}

impl IphoneSource {
    pub(super) fn open(
        folder: &Path,
        password: Option<&Password>,
        hidden_photos: bool,
        journal: &Journal,
        stop: &StopFlag,
    ) -> Result<IphoneSource> {
        let backup = IphoneBackup::open(folder, password, stop)?;
        let here = Zone::of_this_computer().id().to_string();
        let photos = photos::list(&backup, hidden_photos)?;
        let manifest = manifest(&backup, &photos, &here)?;
        Ok(IphoneSource {
            backup,
            folder: folder.into(),
            photos,
            manifest,
            password: password.cloned(),
            here,
            journal: journal.clone(),
            stop: stop.clone(),
            temp: OnceCell::new(),
            warnings: RefCell::default(),
            free_space: disk_free,
        })
    }

    pub fn facts(&self) -> &Facts {
        self.backup.facts()
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn password(&self) -> Option<&Password> {
        self.password.as_ref()
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn photos(&self) -> &Photos {
        &self.photos
    }

    fn temp(&self) -> Result<&TempParts> {
        if let Some(temp) = self.temp.get() {
            return Ok(temp);
        }
        let (folder, lock) = self.journal.pass_through()?;
        let of = &self.manifest.source;
        let temp = TempParts::create(folder, of, Source::Backup, Some(lock))?;
        Ok(self.temp.get_or_init(|| temp))
    }
}

/// Why this backup has none of `category`.
fn missing(category: CategoryId, facts: &Facts, photos: &Photos) -> Reason {
    match category {
        CategoryId::Calls if !facts.encrypted => Reason::NeedsEncryptedIphoneBackup,
        CategoryId::Photos if photos.hidden > 0 => Reason::OnlyInTheHiddenAlbum,
        CategoryId::Photos if photos.in_icloud > 0 => Reason::OnlyInIcloud,
        _ => Reason::NotInIphoneBackup,
    }
}

/// What the manifest of a backup that phonehop made would say.
fn manifest(b: &IphoneBackup, photos: &Photos, here: &str) -> Result<Manifest> {
    let facts = b.facts();
    let (mut categories, mut parts) = (Vec::new(), Vec::new());
    for category in CategoryId::ALL {
        let mut lacks = None;
        let mut found = None;
        match category {
            CategoryId::Contacts
            | CategoryId::Calls
            | CategoryId::Calendar
            | CategoryId::Messages => {
                match from_iphone::count(category, b, here) {
                    Err(Error::Stopped) => return Err(Error::Stopped),
                    Ok(None) => lacks = Some(missing(category, facts, photos)),
                    // What is wrong with a damaged one is said when it is read.
                    counted => {
                        found = counted.ok().flatten();
                        let bytes = found.map_or(0, |c| c.bytes);
                        parts.extend(stand_in(category.id(), category, bytes));
                    }
                }
            }
            CategoryId::Photos => {
                for top in ["DCIM", "Pictures"] {
                    let folder = format!("{top}/");
                    let inside = photos.files.iter().filter(|p| p.to.starts_with(&folder));
                    let sizes: Vec<u64> = inside.map(|p| p.bytes).collect();
                    let files = sizes.len() as u64;
                    if files > 0 {
                        let bytes = sizes.into_iter().fold(0, u64::saturating_add);
                        let series = SeriesKind::of_folder(top).series();
                        let mut part = stand_in(&series, category, bytes);
                        part[0].entries = files;
                        parts.extend(part);
                    }
                }
                if photos.files.is_empty() {
                    lacks = Some(missing(category, facts, photos));
                }
            }
            _ => lacks = Some(Reason::NotOnAnIphone),
        }
        let record = CategoryRecord::new(category, lacks.is_none(), lacks);
        let mut record = record.counting(found.map(|c| c.all));
        record.picture_messages = found.and_then(|c| c.pictures);
        categories.push(record);
    }
    let made_at = facts.made_at.map(utc_iso);
    Ok(Manifest {
        format_version: FORMAT_VERSION,
        created_at: made_at.unwrap_or_else(|| "at an unknown time".into()),
        tool_version: crate::VERSION.into(),
        source: DeviceInfo {
            serial: facts.id.clone(),
            model: facts.model.clone(),
            manufacturer: "Apple".into(),
            android_release: facts.ios.clone(),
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
    })
}

impl Parts for IphoneSource {
    /// Without progress: it takes seconds, and writing to the phone counts the same entries.
    fn get(&self, planned: &[PartInfo], _: &mut dyn FnMut(StepProgress)) -> Result<Vec<PartInfo>> {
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
            w.stops_on(self.stop.clone());
            let copied = from_iphone::copy(kind, &self.backup, w, &mut |_| {}, &self.here)?;
            self.warnings.borrow_mut().extend(copied.warnings);
            Ok(())
        })
    }
    fn reader<'a>(&'a self, parts: &'a [PartInfo]) -> SeriesReader<'a> {
        let temp = self.temp.get().expect("`get` wrote these parts");
        temp.reader(parts)
    }
    fn done_with(&self, parts: &[PartInfo]) {
        if let Some(temp) = self.temp.get() {
            temp.done_with(parts);
        }
    }
    fn warnings(&self) -> Vec<String> {
        self.warnings.take()
    }
    fn passes(&self) -> u64 {
        1
    }
    fn entries<'a>(&'a self, planned: &'a [PartInfo]) -> Entries<'a> {
        let series = planned.first().map_or("", |p| p.series.as_str());
        Entries::Iphone(IphoneFolder {
            backup: &self.backup,
            photos: &self.photos.files,
            folder: SeriesKind::parse(series).folder().unwrap_or_default(),
        })
    }
    fn source(&self) -> Source {
        Source::Backup
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iphone::made_up::iphone;

    /// The files of messages can be many GB. Contacts and the others are small.
    #[test]
    fn messages_need_room_on_this_computer() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("iphone");
        std::fs::create_dir(&folder).unwrap();
        iphone(2, 1).write(&folder);
        let journal = Journal::new(tmp.path().join(".state"));
        let mut source =
            IphoneSource::open(&folder, None, false, &journal, &StopFlag::default()).unwrap();
        let m = source.manifest().clone();
        assert_eq!(m.picture_messages(), Some(1));
        source.free_space = |_| Ok(1000);
        let e = source.get(&m.parts_of("messages"), &mut |_| {});
        let why = e.unwrap_err().to_string();
        assert!(why.contains("for the messages to pass through"), "{why}");
        assert!(source.get(&m.parts_of("contacts"), &mut |_| {}).is_ok());
        source.free_space = |_| Ok(u64::MAX);
        assert!(source.get(&m.parts_of("messages"), &mut |_| {}).is_ok());
    }
}

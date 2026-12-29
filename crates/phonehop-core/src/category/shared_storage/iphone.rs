//! The photos and videos of an iPhone: which of them go to the phone, and under which names.
//! What the Photos app shows decides, not what lies in the folders: those also hold what was
//! deleted and what is hidden.

use std::collections::{HashMap, HashSet};

use crate::format::safe_path::safe_rel_path;
use crate::iphone::{CAMERA_ROLL, IphoneBackup};
use crate::plist::unix;
use crate::{Error, Result};

pub const LIBRARY: &str = "Media/PhotoData/Photos.sqlite";
/// Everything of the camera roll is in this folder of the backup.
const MEDIA: &str = "Media/";
/// The folders of hidden photos, of replaced ones, and of those that nobody can tell apart. A
/// `.nomedia` in each keeps them out of the gallery.
const HIDDEN: &str = "Pictures/iPhone hidden";
const ORIGINALS: &str = "Pictures/iPhone originals";
const UNSORTED: &str = "Pictures/iPhone unsorted";
const NO_MEDIA: &str = ".nomedia";
/// For photos that lie outside of `DCIM` on the iPhone, under a name that nobody knows.
const OTHERS: &str = "DCIM/iPhone";

/// How much of the stored name, such as `3F2A91C0-…`, goes into the name of a photo in `OTHERS`.
const STORED: usize = 8;
/// How many bytes of its first name do. Android takes names of 255 bytes, and the rest needs room.
const FIRST: usize = 200;

/// How many edited versions a photo can have: a picture, and its video.
const MOST_EDITS: usize = 4;

const LIVE: i64 = 2;
const NOT_KEPT_OF_A_BURST: i64 = 2;
/// Photos of other people: shared albums, and "Shared with You".
const OF_OTHERS: [i64; 2] = [4, 12];

/// One file for the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Photo {
    /// Its path in the camera roll of the backup. None: an empty file that phonehop adds.
    pub from: Option<String>,
    /// Below the shared storage of the phone: `DCIM/100APPLE/IMG_0001.HEIC`.
    pub to: String,
    /// Seconds since 1970: when it was taken. The gallery sorts by it.
    pub taken: u64,
    /// About how large it is.
    pub bytes: u64,
}

#[derive(Debug, Default)]
pub struct Photos {
    /// In the order of their names.
    pub files: Vec<Photo>,
    /// How many are in the Hidden album and were left out: the choice for it brings them.
    pub hidden: u64,
    /// How many are only in iCloud.
    pub in_icloud: u64,
    /// What people are told about.
    pub notes: Vec<String>,
}

#[derive(Default)]
struct Left {
    in_icloud: u64,
    in_icloud_bytes: u64,
    missing: u64,
    deleted: u64,
    hidden: u64,
    of_a_burst: u64,
    of_others: u64,
    edits: u64,
    originals: u64,
    /// Live Photos that came without what makes them live.
    videos: u64,
    unsafe_names: u64,
    /// Files, not photos: nobody knows what they are.
    unnamed: u64,
}

const ASSET: [&str; 13] = [
    "ZDIRECTORY",
    "ZFILENAME",
    "ZDATECREATED",
    "ZTRASHEDSTATE",
    "ZHIDDEN",
    "ZKINDSUBTYPE",
    "ZAVALANCHEPICKTYPE",
    "ZSAVEDASSETTYPE",
    "ZADJUSTMENTSSTATE",
    "ZHASADJUSTMENTS",
    "ZCLOUDLOCALSTATE",
    "ZADDITIONALATTRIBUTES",
    "ZUUID",
];

/// `IMG_0001.HEIC` is `IMG_0001` and `HEIC`.
fn cut(name: &str) -> (&str, &str) {
    name.rsplit_once('.').unwrap_or((name, ""))
}

/// `IMG_0001-3F2A91C0.HEIC`. Many photos can have the first name `IMG_0001.HEIC`, and the iPhone
/// never changes the stored one. So a photo has the same name in every backup, also when others
/// come and go, and a restore of a newer backup knows it again.
fn lasting_name(first: &str, stored: &str) -> String {
    let (stem, ending) = cut(first);
    let mut end = stem.len().min(FIRST);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let short: String = cut(stored).0.chars().take(STORED).collect();
    let name = format!("{}-{}", &stem[..end], short.to_uppercase());
    match ending {
        "" => name,
        ending => format!("{name}.{ending}"),
    }
}

/// As the Windows and the iPhone's own export call an edited photo: `IMG_E0001`.
fn edited(stem: &str) -> String {
    match stem.strip_prefix("IMG_") {
        Some(number) => format!("IMG_E{number}"),
        None => format!("{stem}_edited"),
    }
}

/// People never see these files: how a photo was edited, and lists of the iPhone's own.
fn is_media(path: &str) -> bool {
    let ending = cut(path).1.to_lowercase();
    !matches!(ending.as_str(), "aae" | "plist")
}

/// One of the files that a photo has, before the photo has a name that is free.
struct File {
    from: String,
    /// The folder on the phone.
    folder: String,
    ending: String,
    is_edit: bool,
}

impl File {
    fn path(&self, stem: &str) -> Result<String> {
        let name = match self.is_edit {
            true => edited(stem),
            false => stem.to_string(),
        };
        safe_rel_path(&match self.ending.as_str() {
            "" => format!("{}/{name}", self.folder),
            ending => format!("{}/{name}.{ending}", self.folder),
        })
    }
}

struct List<'a> {
    backup: &'a IphoneBackup,
    used: HashSet<String>,
    /// By a name that several photos have: the number that the next one tries first.
    next: HashMap<String, u64>,
    /// The paths in the backup, without their endings, of the photos that were left out: another
    /// file of such a photo, such as its video, is not counted again.
    counted: HashSet<String>,
    photos: Photos,
    left: Left,
}

impl List<'_> {
    fn new(backup: &IphoneBackup) -> List<'_> {
        List {
            backup,
            used: HashSet::new(),
            next: HashMap::new(),
            counted: HashSet::new(),
            photos: Photos::default(),
            left: Left::default(),
        }
    }

    fn has(&self, path: &str) -> bool {
        self.backup.has(CAMERA_ROLL, path)
    }

    /// One file that is a photo of its own.
    fn add(&mut self, from: String, to: &str, taken: u64) {
        let (folder, name) = to.rsplit_once('/').unwrap_or(("", to));
        let (stem, ending) = cut(name);
        let file = File {
            from,
            folder: folder.into(),
            ending: ending.into(),
            is_edit: false,
        };
        self.add_photo(vec![file], stem, taken);
    }

    /// All files of one photo: `a.heic` and `a.mov`, or `a-2.heic` and `a-2.mov` when another
    /// photo has one of the names. False: with a name that no phone would write.
    fn add_photo(&mut self, files: Vec<File>, stem: &str, taken: u64) -> bool {
        let Ok(names) = self.free_names(&files, stem) else {
            self.left.unsafe_names += 1;
            return false;
        };
        for (file, to) in files.into_iter().zip(names) {
            self.used.insert(to.to_lowercase());
            let bytes = self.backup.stored_bytes(CAMERA_ROLL, &file.from);
            self.photos.files.push(Photo {
                from: Some(file.from),
                to,
                taken,
                bytes: bytes.unwrap_or(0),
            });
        }
        true
    }

    /// Android has names with and without capitals for one file on some cards.
    fn free_names(&mut self, files: &[File], stem: &str) -> Result<Vec<String>> {
        let named = |stem: &str| {
            files
                .iter()
                .map(|f| f.path(stem))
                .collect::<Result<Vec<_>>>()
        };
        let used = &self.used;
        let are_free = |names: &[String]| names.iter().all(|n| !used.contains(&n.to_lowercase()));
        let names = named(stem)?;
        if are_free(&names) {
            return Ok(names);
        }
        let folder = files.first().map_or("", |f| f.folder.as_str());
        let several = format!("{folder}/{stem}").to_lowercase();
        let n = self.next.entry(several).or_insert(2);
        loop {
            let names = named(&format!("{stem}-{n}"))?;
            *n += 1;
            if are_free(&names) {
                return Ok(names);
            }
        }
    }

    /// This photo does not come, and is counted.
    fn leaves(&mut self, from: &str) {
        self.counted.insert(cut(from).0.to_string());
    }

    /// What lies in the folders beside the photos of the library: it could belong to a hidden
    /// photo, so it is only counted.
    fn count_the_unnamed(&mut self) -> Result<()> {
        let files = self.photos.files.iter();
        let copied: HashSet<&str> = files.filter_map(|p| p.from.as_deref()).collect();
        for path in self.backup.below(CAMERA_ROLL, &format!("{MEDIA}DCIM/")) {
            self.backup.look_for_a_stop()?;
            let is_known = copied.contains(path) || self.counted.contains(cut(path).0);
            self.left.unnamed += u64::from(is_media(path) && !is_known);
        }
        Ok(())
    }

    /// The video of a Live Photo lies beside it.
    fn video_of(&self, folder: &str, stem: &str) -> Option<String> {
        let names = ["MOV", "mov"].map(|e| format!("{MEDIA}{folder}/{stem}.{e}"));
        names.into_iter().find(|path| self.has(path))
    }

    /// What people made of a photo: `FullSizeRender.heic`, or `.mov` for a video.
    fn edit_of(&self, folder: &str, stem: &str) -> Vec<String> {
        let one = format!("{MEDIA}PhotoData/Mutations/{folder}/{stem}/Adjustments/FullSizeRender.");
        let all = self.backup.below(CAMERA_ROLL, &one);
        all.take(MOST_EDITS).map(str::to_string).collect()
    }
}

/// `hidden`: with the photos of the Hidden album.
pub fn list(b: &IphoneBackup, hidden: bool) -> Result<Photos> {
    let mut l = match from_library(b, hidden) {
        Ok(Some(l)) => l,
        Err(e @ Error::Stopped) => return Err(e),
        // Damaged, also in the middle, or of a layout that phonehop does not know.
        Ok(None) | Err(_) => without_library(b)?,
    };
    l.photos.files.sort_by(|a, b| a.to.cmp(&b.to));
    for folder in [HIDDEN, ORIGINALS, UNSORTED] {
        let inside = |p: &Photo| p.to.starts_with(folder);
        if let Some(at) = l.photos.files.iter().position(inside) {
            let to = format!("{folder}/{NO_MEDIA}");
            let taken = l.photos.files[at].taken;
            let none = Photo {
                from: None,
                to,
                taken,
                bytes: 0,
            };
            l.photos.files.insert(at, none);
        }
    }
    l.photos.notes.extend(l.left.notes());
    l.photos.hidden = l.left.hidden;
    l.photos.in_icloud = l.left.in_icloud;
    Ok(l.photos)
}

/// Everything of the camera folder. Without the library nobody knows what is hidden or was
/// deleted, so it goes where no gallery shows it, and people are told.
fn without_library(backup: &IphoneBackup) -> Result<List<'_>> {
    let mut l = List::new(backup);
    let place = format!("{MEDIA}DCIM/");
    for path in backup.below(CAMERA_ROLL, &place) {
        backup.look_for_a_stop()?;
        if is_media(path) {
            let taken = backup.modified(CAMERA_ROLL, path);
            let to = format!("{UNSORTED}/{}", &path[place.len()..]);
            l.add(path.into(), &to, taken);
        }
    }
    let unread = "the photo library of this iPhone backup could not be read";
    let all = match l.photos.files.len() {
        0 if !backup.has(CAMERA_ROLL, LIBRARY) => return Ok(l),
        0 => {
            l.photos.notes.push(unread.into());
            return Ok(l);
        }
        1 => "the only photo or video is".into(),
        n => format!("all {n} photos and videos are"),
    };
    l.photos.notes.push(format!("{unread}, so phonehop cannot tell hidden and recently deleted photos from the others: {all} in {UNSORTED}, which galleries do not show. Move the ones that you want to DCIM"));
    Ok(l)
}

/// None: the backup has no library.
fn from_library(b: &IphoneBackup, hidden: bool) -> Result<Option<List<'_>>> {
    let Some(d) = b.database("the photo library", CAMERA_ROLL, LIBRARY)? else {
        return Ok(None);
    };
    let mut l = List::new(b);
    // By the row of a photo's further columns: its first name, and its size.
    let mut more = HashMap::new();
    let wanted = ["ZORIGINALFILENAME", "ZORIGINALFILESIZE"];
    d.each("ZADDITIONALASSETATTRIBUTES", &wanted, |r| {
        let size = r.int("ZORIGINALFILESIZE").unwrap_or(0).max(0) as u64;
        more.insert(r.id, (r.text("ZORIGINALFILENAME"), size));
        Ok(())
    })?;
    // Its name before iOS 14.
    let table = match d.columns("ZASSET")?.is_empty() {
        true => "ZGENERICASSET",
        false => "ZASSET",
    };
    d.each_of_main(table, &ASSET, |r| {
        let n = |column: &str| r.int(column).unwrap_or(0);
        let (folder, name) = (r.text("ZDIRECTORY"), r.text("ZFILENAME"));
        let from = format!("{MEDIA}{folder}/{name}");
        let left = &mut l.left;
        let why = if n("ZTRASHEDSTATE") != 0 {
            Some(&mut left.deleted)
        } else if OF_OTHERS.contains(&n("ZSAVEDASSETTYPE")) {
            Some(&mut left.of_others)
        } else if n("ZAVALANCHEPICKTYPE") == NOT_KEPT_OF_A_BURST {
            Some(&mut left.of_a_burst)
        } else {
            None
        };
        if let Some(why) = why {
            *why += 1;
            l.leaves(&from);
            return Ok(());
        }
        let of_more = more.get(&n("ZADDITIONALATTRIBUTES"));
        let (first_name, size) = of_more.map_or(("", 0), |(name, size)| (name.as_str(), *size));
        let first_name = d.shared(first_name)?;
        let stem = cut(&name).0;
        let is_edited = n("ZADJUSTMENTSSTATE") != 0 || n("ZHASADJUSTMENTS") != 0;
        let edits = match is_edited {
            true => l.edit_of(&folder, stem),
            false => Vec::new(),
        };
        // With iCloud Photos an edit can be on the iPhone, and its original only in iCloud.
        let has_original = l.has(&from);
        if !has_original && edits.is_empty() {
            const ONLY_THERE: i64 = 1;
            if n("ZCLOUDLOCALSTATE") == ONLY_THERE {
                l.left.in_icloud += 1;
                l.left.in_icloud_bytes += size;
            } else {
                l.left.missing += 1;
            }
            l.leaves(&from);
            return Ok(());
        }
        // Counted only when the choice would bring it.
        let is_hidden = n("ZHIDDEN") != 0;
        if is_hidden && !hidden {
            l.left.hidden += 1;
            l.leaves(&from);
            return Ok(());
        }
        let taken = r.real("ZDATECREATED").and_then(unix);
        let taken = taken.and_then(|t| u64::try_from(t).ok());
        let taken = taken.unwrap_or_else(|| l.backup.modified(CAMERA_ROLL, &from));

        // Outside of DCIM a photo is named by a long number; people know its first name.
        let in_dcim = folder.starts_with("DCIM/");
        let is_name = !first_name.is_empty() && !first_name.contains(['/', '\\', '\0']);
        let (to_folder, to_name) = match (in_dcim, is_name) {
            (true, _) => (folder.as_str(), name.clone()),
            (false, true) => (OTHERS, lasting_name(&first_name, &name)),
            (false, false) => (OTHERS, name.clone()),
        };
        let below = to_folder.strip_prefix("DCIM/").unwrap_or(to_folder);
        let to_folder = match is_hidden {
            true => format!("{HIDDEN}/{below}"),
            false => to_folder.to_string(),
        };
        // The edit is what people see on the iPhone, so the original leaves the gallery.
        let originals = match edits.is_empty() || is_hidden {
            true => to_folder.clone(),
            false => format!("{ORIGINALS}/{below}"),
        };
        let (to_stem, ending) = cut(&to_name);
        let is_live = has_original && n("ZKINDSUBTYPE") == LIVE;
        let video = match is_live {
            true => l.video_of(&folder, stem),
            false => None,
        };
        l.left.edits += u64::from(is_edited && edits.is_empty());
        l.left.originals += u64::from(!has_original);
        l.left.videos += u64::from(is_live && video.is_none());
        let original = |from: String, ending: &str| File {
            from,
            folder: originals.clone(),
            ending: ending.into(),
            is_edit: false,
        };
        let mut files = Vec::new();
        if has_original {
            files.push(original(from.clone(), ending));
        }
        files.extend(video.map(|v| original(v, "MOV")));
        files.extend(edits.into_iter().map(|edit| File {
            ending: cut(&edit).1.to_uppercase(),
            from: edit,
            folder: to_folder.clone(),
            is_edit: true,
        }));
        if !l.add_photo(files, to_stem, taken) {
            l.leaves(&from);
        }
        Ok(())
    })?;
    l.count_the_unnamed()?;
    Ok(Some(l))
}

impl Left {
    fn notes(&self) -> Vec<String> {
        let photos = |n: u64| format!("{n} {}", if n == 1 { "photo" } else { "photos" });
        let gb = self.in_icloud_bytes as f64 / 1e9;
        let all = [
            (
                self.in_icloud,
                format!(
                    "only in iCloud, about {gb:.1} GB: on the iPhone, open Settings, your name, iCloud, Photos and choose Download and Keep Originals, then make a new backup"
                ),
            ),
            (
                self.missing,
                "in the library, but the file is not in the backup".into(),
            ),
            (self.deleted, "in Recently Deleted".into()),
            (
                self.hidden,
                "in the Hidden album: Android has no locked album".into(),
            ),
            (self.of_a_burst, "of a burst that you did not keep".into()),
            (
                self.of_others,
                "in shared albums or shared with you by others".into(),
            ),
            (
                self.unsafe_names,
                "with a name that no phone would write".into(),
            ),
        ];
        let left = all.into_iter().filter(|(n, _)| *n > 0);
        let mut notes: Vec<String> = left
            .map(|(n, why)| format!("left out: {} {why}", photos(n)))
            .collect();
        if self.edits > 0 {
            notes.push(format!(
                "{} came without what you changed: the backup has only the original",
                photos(self.edits)
            ));
        }
        if self.originals > 0 {
            notes.push(format!(
                "{} came only in the edited version: the original is not in the backup, often because it is only in iCloud",
                photos(self.originals)
            ));
        }
        if self.videos > 0 {
            let (photos, their) = match self.videos {
                1 => ("Live Photo came as a picture only", "its video is"),
                _ => ("Live Photos came as pictures only", "their videos are"),
            };
            notes.push(format!(
                "{} {photos}: {their} not in the backup",
                self.videos
            ));
        }
        if self.unnamed > 0 {
            let files = if self.unnamed == 1 { "file" } else { "files" };
            notes.push(format!(
                "left out: {} {files} in the photo folders that the photo library does not name, such as the RAW file of a photo",
                self.unnamed
            ));
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iphone::test_backup::TestBackup;

    const SQL: &str = "
        CREATE TABLE ZASSET (Z_PK INTEGER PRIMARY KEY, ZDIRECTORY VARCHAR, ZFILENAME VARCHAR, ZDATECREATED TIMESTAMP, ZTRASHEDSTATE INTEGER, ZHIDDEN INTEGER, ZKINDSUBTYPE INTEGER, ZAVALANCHEPICKTYPE INTEGER, ZSAVEDASSETTYPE INTEGER, ZADJUSTMENTSSTATE INTEGER, ZCLOUDLOCALSTATE INTEGER, ZADDITIONALATTRIBUTES INTEGER, ZUUID VARCHAR);
        CREATE TABLE ZADDITIONALASSETATTRIBUTES (Z_PK INTEGER PRIMARY KEY, ZORIGINALFILENAME VARCHAR, ZORIGINALFILESIZE INTEGER);
        INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES (1, 'IMG_0007.HEIC', 5000000000), (2, 'IMG_0007.HEIC', 1), (3, '../../evil.jpg', 1), (4, 'IMG_0013.JPG', 1);
        INSERT INTO ZASSET VALUES
            (1, 'DCIM/100APPLE', 'IMG_0001.HEIC', 800000000.5, 0, 0, 2, 0, 3, 0, 0, NULL, 'A'),
            (2, 'DCIM/100APPLE', 'IMG_0002.JPG', 800000001, 0, 0, 0, 0, 3, 1, 0, NULL, 'B'),
            (3, 'DCIM/100APPLE', 'IMG_0003.JPG', 800000002, 1, 0, 0, 0, 3, 0, 0, NULL, 'C'),
            (4, 'DCIM/100APPLE', 'IMG_0004.JPG', 800000003, 0, 1, 0, 0, 3, 0, 0, NULL, 'D'),
            (5, 'DCIM/100APPLE', 'IMG_0005.JPG', 800000004, 0, 0, 0, 2, 3, 0, 0, NULL, 'E'),
            (6, 'DCIM/100APPLE', 'IMG_0006.HEIC', 800000005, 0, 0, 0, 0, 3, 0, 1, 1, 'F'),
            (7, 'PhotoData/CPLAssets/group1', '11AA.HEIC', 800000006, 0, 0, 0, 0, 3, 0, 0, 1, 'G'),
            (8, 'PhotoData/CPLAssets/group1', '22BB.HEIC', 800000007, 0, 0, 0, 0, 3, 0, 0, 2, 'H'),
            (9, 'PhotoData/CPLAssets/group1', '33CC.JPG', 800000008, 0, 0, 0, 0, 3, 0, 0, 3, 'I'),
            (10, 'PhotoCloudSharingData/1', 'IMG_1.JPG', 800000009, 0, 0, 0, 0, 4, 0, 0, NULL, 'J'),
            (11, 'DCIM/../../..', 'IMG_9.JPG', 800000010, 0, 0, 0, 0, 3, 0, 0, NULL, 'K'),
            (12, 'DCIM/100APPLE', 'IMG_0012.JPG', NULL, 0, 0, 0, 0, 3, 1, 0, NULL, 'L'),
            (13, 'PhotoData/CPLAssets/group2', '44DD.JPG', 800000012, 0, 0, 0, 0, 6, 1, 1, 4, 'M');";

    fn backup() -> TestBackup {
        let files = [
            "DCIM/100APPLE/IMG_0001.HEIC",
            "DCIM/100APPLE/IMG_0001.MOV",
            "DCIM/100APPLE/IMG_0002.JPG",
            "DCIM/100APPLE/IMG_0002.AAE",
            "DCIM/100APPLE/IMG_0003.JPG",
            "DCIM/100APPLE/IMG_0004.JPG",
            "DCIM/100APPLE/IMG_0005.JPG",
            "DCIM/100APPLE/IMG_0012.JPG",
            "PhotoData/Mutations/DCIM/100APPLE/IMG_0002/Adjustments/FullSizeRender.jpg",
            "PhotoData/Mutations/DCIM/100APPLE/IMG_0002/Adjustments/Adjustments.plist",
            "PhotoData/Mutations/PhotoData/CPLAssets/group2/44DD/Adjustments/FullSizeRender.jpg",
            "PhotoData/CPLAssets/group1/11AA.HEIC",
            "PhotoData/CPLAssets/group1/22BB.HEIC",
            "PhotoData/CPLAssets/group1/33CC.JPG",
            "DCIM/../../../IMG_9.JPG",
        ];
        let add =
            |b: TestBackup, f: &str| b.file(CAMERA_ROLL, &format!("{MEDIA}{f}"), f.as_bytes(), 77);
        files.into_iter().fold(TestBackup::new(), add)
    }

    fn photos(b: TestBackup, hidden: bool) -> Photos {
        let tmp = tempfile::tempdir().unwrap();
        b.write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        list(&b, hidden).unwrap()
    }

    fn names(p: &Photos) -> Vec<&str> {
        p.files.iter().map(|f| f.to.as_str()).collect()
    }

    #[test]
    fn what_the_photos_app_shows() {
        let p = photos(backup().database(CAMERA_ROLL, LIBRARY, SQL), false);
        assert_eq!(
            names(&p),
            [
                "DCIM/100APPLE/IMG_0001.HEIC",
                "DCIM/100APPLE/IMG_0001.MOV",
                "DCIM/100APPLE/IMG_0012.JPG",
                "DCIM/100APPLE/IMG_E0002.JPG",
                "DCIM/iPhone/33CC.JPG",
                "DCIM/iPhone/IMG_0007-11AA.HEIC",
                "DCIM/iPhone/IMG_0007-22BB.HEIC",
                "DCIM/iPhone/IMG_E0013-44DD.JPG",
                "Pictures/iPhone originals/.nomedia",
                "Pictures/iPhone originals/100APPLE/IMG_0002.JPG",
            ]
        );
        assert_eq!((p.files[0].taken, p.files[2].taken), (1_778_307_200, 77));
        assert_eq!(p.hidden, 1);
        assert!(p.files.iter().all(|f| f.from.is_some() == (f.bytes > 0)));
        let notes = p.notes.join("\n");
        for note in [
            "left out: 1 photo only in iCloud, about 5.0 GB",
            "left out: 1 photo in Recently Deleted",
            "left out: 1 photo in the Hidden album",
            "left out: 1 photo of a burst",
            "left out: 1 photo in shared albums",
            "left out: 1 photo with a name",
            "1 photo came without what you changed",
            "1 photo came only in the edited version",
        ] {
            assert!(notes.contains(note), "{note}\n{notes}");
        }
        assert_eq!(p.notes.len(), 8);
    }

    #[test]
    fn hidden_ones_stay_out_of_the_gallery() {
        let p = photos(backup().database(CAMERA_ROLL, LIBRARY, SQL), true);
        let hidden: Vec<&str> = names(&p)
            .into_iter()
            .filter(|n| n.contains("hidden"))
            .collect();
        assert_eq!(
            hidden,
            [
                "Pictures/iPhone hidden/.nomedia",
                "Pictures/iPhone hidden/100APPLE/IMG_0004.JPG"
            ]
        );
        assert_eq!(p.hidden, 0, "none was left out");
    }

    /// The choice for the Hidden album brings only what is in the backup.
    #[test]
    fn a_hidden_photo_without_its_file_is_not_waiting_for_a_choice() {
        let sql = format!(
            "{SQL} INSERT INTO ZASSET (Z_PK, ZDIRECTORY, ZFILENAME, ZHIDDEN, ZCLOUDLOCALSTATE) VALUES (20, 'DCIM/100APPLE', 'IMG_0020.JPG', 1, 1);"
        );
        for hidden in [false, true] {
            let p = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), hidden);
            assert_eq!((p.hidden, p.in_icloud), (u64::from(!hidden), 2));
        }
    }

    /// Photos of the iCloud library with the first name `IMG_0007.HEIC`: their stored names, and
    /// `ZKINDSUBTYPE` and `ZADJUSTMENTSSTATE` of each.
    fn of_one_name(photos: &[(&str, i64, i64)], files: &[&str]) -> Photos {
        let mut sql = format!(
            "{SQL} INSERT INTO ZADDITIONALASSETATTRIBUTES VALUES (5, 'IMG_0007.HEIC', 1), (6, 'IMG_0007.MOV', 1);"
        );
        for (name, kind, edited) in photos {
            let first = if name.ends_with("MOV") { 6 } else { 5 };
            sql += &format!(
                "INSERT INTO ZASSET (ZDIRECTORY, ZFILENAME, ZKINDSUBTYPE, ZADJUSTMENTSSTATE, ZADDITIONALATTRIBUTES) VALUES ('{CLOUD}', '{name}', {kind}, {edited}, {first});"
            );
        }
        let b = files.iter().fold(backup(), |b, f| {
            b.file(CAMERA_ROLL, &format!("{MEDIA}{f}"), f.as_bytes(), 77)
        });
        photos_of(b, &sql)
    }

    const CLOUD: &str = "PhotoData/CPLAssets/group3";

    fn photos_of(b: TestBackup, sql: &str) -> Photos {
        photos(b.database(CAMERA_ROLL, LIBRARY, sql), false)
    }

    fn to<'a>(p: &'a Photos, from: &str) -> &'a str {
        let from = format!("{MEDIA}{from}");
        let file = p.files.iter().find(|f| f.from.as_ref() == Some(&from));
        file.unwrap_or_else(|| panic!("{from}")).to.as_str()
    }

    /// The video beside a photo has its name on the iPhone, and people look for it there. The
    /// stored name tells photos with one first name apart, in every backup in the same way.
    #[test]
    fn all_files_of_a_photo_get_the_same_name() {
        let live = format!("{CLOUD}/55ee01cd-1.HEIC");
        let video = format!("{CLOUD}/55ee01cd-1.MOV");
        let photo = format!("{CLOUD}/66FF01CD-1.HEIC");
        let edit = format!("PhotoData/Mutations/{CLOUD}/66FF01CD-1/Adjustments/FullSizeRender.jpg");
        let p = of_one_name(
            &[("55ee01cd-1.HEIC", LIVE, 0), ("66FF01CD-1.HEIC", 0, 1)],
            &[&live, &video, &photo, &edit],
        );
        assert_eq!(to(&p, &live), "DCIM/iPhone/IMG_0007-55EE01CD.HEIC");
        assert_eq!(to(&p, &video), "DCIM/iPhone/IMG_0007-55EE01CD.MOV");
        assert_eq!(
            to(&p, &photo),
            "Pictures/iPhone originals/iPhone/IMG_0007-66FF01CD.HEIC"
        );
        assert_eq!(to(&p, &edit), "DCIM/iPhone/IMG_E0007-66FF01CD.JPG");
    }

    /// Stored names that begin alike are rare. Then all files of the later photo get a number.
    #[test]
    fn all_files_of_a_photo_get_the_same_number() {
        let names = ["66FF01CD-1", "66FF01CD-2"];
        let original = |name: &str| format!("{CLOUD}/{name}.HEIC");
        let edit = |name: &str| {
            format!("PhotoData/Mutations/{CLOUD}/{name}/Adjustments/FullSizeRender.jpg")
        };
        let files = [
            original(names[0]),
            original(names[1]),
            edit(names[0]),
            edit(names[1]),
        ];
        let p = of_one_name(
            &[("66FF01CD-1.HEIC", 0, 1), ("66FF01CD-2.HEIC", 0, 1)],
            &files.each_ref().map(String::as_str),
        );
        for (name, number) in names.into_iter().zip(["", "-2"]) {
            let place = "Pictures/iPhone originals/iPhone/IMG_0007-66FF01CD";
            assert_eq!(to(&p, &original(name)), format!("{place}{number}.HEIC"));
            let place = "DCIM/iPhone/IMG_E0007-66FF01CD";
            assert_eq!(to(&p, &edit(name)), format!("{place}{number}.JPG"));
        }
    }

    /// The name of the picture is free, but both files must have one name.
    #[test]
    fn a_live_photo_leaves_a_name_of_which_only_the_video_is_taken() {
        let taken = format!("{CLOUD}/55EE01CD-1.MOV");
        let live = format!("{CLOUD}/55EE01CD-2.HEIC");
        let video = format!("{CLOUD}/55EE01CD-2.MOV");
        let p = of_one_name(
            &[("55EE01CD-1.MOV", 0, 0), ("55EE01CD-2.HEIC", LIVE, 0)],
            &[&taken, &live, &video],
        );
        assert_eq!(to(&p, &taken), "DCIM/iPhone/IMG_0007-55EE01CD.MOV");
        assert_eq!(to(&p, &live), "DCIM/iPhone/IMG_0007-55EE01CD-2.HEIC");
        assert_eq!(to(&p, &video), "DCIM/iPhone/IMG_0007-55EE01CD-2.MOV");
    }

    /// Android takes names of 255 bytes, and a first name can be that long already.
    #[test]
    fn a_long_first_name_leaves_room_for_the_rest() {
        let sql = format!(
            "{SQL} UPDATE ZADDITIONALASSETATTRIBUTES SET ZORIGINALFILENAME = '{}.JPG' WHERE Z_PK = 4;",
            "é".repeat(125)
        );
        let p = photos_of(backup(), &sql);
        let long = names(&p).into_iter().find(|n| n.contains('é')).unwrap();
        let name = long.strip_prefix("DCIM/iPhone/").unwrap();
        assert!(name.ends_with("é-44DD_edited.JPG"), "{name}");
        assert!((200..=255).contains(&name.len()), "{}", name.len());
    }

    /// Such as the RAW of a pair: the library names only the JPEG. It is not copied, because
    /// nobody can tell whether it belongs to a hidden photo.
    #[test]
    fn files_that_the_library_does_not_name_are_counted() {
        let more = [
            "DCIM/100APPLE/IMG_0002.DNG",
            "DCIM/100APPLE/IMG_0777.JPG",
            "DCIM/101APPLE/IMG_0001.MOV",
            // Of photos that were counted: deleted, hidden, of a burst.
            "DCIM/100APPLE/IMG_0003.MOV",
            "DCIM/100APPLE/IMG_0004.DNG",
            "DCIM/100APPLE/IMG_0005.mov",
            // Not photos.
            "DCIM/100APPLE/IMG_0778.AAE",
            "DCIM/.MISC/Info.plist",
        ];
        let add = |b: TestBackup, f: &&str| b.file(CAMERA_ROLL, &format!("{MEDIA}{f}"), b"x", 1);
        let with_more = || more.iter().fold(backup(), add);
        let told = |p: &Photos| -> Vec<String> {
            let all = p
                .notes
                .iter()
                .filter(|n| n.contains("library does not name"));
            all.cloned().collect()
        };
        let named = photos(backup().database(CAMERA_ROLL, LIBRARY, SQL), false);
        assert!(told(&named).is_empty(), "{:?}", named.notes);
        for hidden in [false, true] {
            let p = photos(with_more().database(CAMERA_ROLL, LIBRARY, SQL), hidden);
            // With the Hidden album, the other file of a hidden photo is one more.
            let n = 3 + u64::from(hidden);
            assert_eq!(
                told(&p),
                [format!(
                    "left out: {n} files in the photo folders that the photo library does not name, such as the RAW file of a photo"
                )]
            );
            assert_eq!(
                p.files.len(),
                named.files.len() + if hidden { 2 } else { 0 }
            );
        }
    }

    #[test]
    fn a_live_photo_without_its_video_is_counted() {
        let sql = format!("{SQL} UPDATE ZASSET SET ZKINDSUBTYPE = 2 WHERE Z_PK IN (3, 4, 6, 7);");
        let p = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), false);
        let told = "1 Live Photo came as a picture only: its video is not in the backup";
        assert!(p.notes.contains(&told.into()), "{:?}", p.notes);
    }

    #[test]
    fn an_older_iphone_calls_its_table_differently() {
        let sql = SQL
            .replace("ZASSET ", "ZGENERICASSET ")
            .replace("ZADJUSTMENTSSTATE", "ZHASADJUSTMENTS");
        let old = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), false);
        let new = photos(backup().database(CAMERA_ROLL, LIBRARY, SQL), false);
        assert_eq!(names(&old), names(&new));
    }

    /// Nobody knows which are hidden or deleted, so none may show in the gallery.
    #[test]
    fn without_a_library_everything_is_copied_out_of_the_gallery() {
        for hidden in [false, true] {
            let p = photos(backup(), hidden);
            assert_eq!(
                names(&p),
                [
                    "Pictures/iPhone unsorted/.nomedia",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0001.HEIC",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0001.MOV",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0002.JPG",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0003.JPG",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0004.JPG",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0005.JPG",
                    "Pictures/iPhone unsorted/100APPLE/IMG_0012.JPG",
                ]
            );
            assert_eq!(
                p.notes[0],
                "the photo library of this iPhone backup could not be read, so phonehop cannot tell hidden and recently deleted photos from the others: all 7 photos and videos are in Pictures/iPhone unsorted, which galleries do not show. Move the ones that you want to DCIM"
            );
        }
    }

    #[test]
    fn a_backup_without_photos_says_nothing_about_them() {
        let none = photos(TestBackup::new(), false);
        assert!(none.files.is_empty() && none.notes.is_empty(), "{none:?}");
        let library = TestBackup::new().file(CAMERA_ROLL, LIBRARY, b"damaged", 1);
        let damaged = photos(library, false);
        assert!(damaged.files.is_empty());
        assert_eq!(
            damaged.notes,
            ["the photo library of this iPhone backup could not be read"]
        );
    }

    /// Then the date of the file counts, as for a photo without one.
    #[test]
    fn a_photo_with_an_absurd_date_comes() {
        for date in ["1e300", "-1e300", "1e15"] {
            let sql = format!("{SQL} UPDATE ZASSET SET ZDATECREATED = {date} WHERE Z_PK = 1;");
            let p = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), false);
            assert_eq!(p.files[0].to, "DCIM/100APPLE/IMG_0001.HEIC");
            assert_eq!(p.files[0].taken, 77, "{date}");
        }
    }

    #[test]
    fn a_photo_without_its_file_is_counted() {
        let sql = format!(
            "{SQL} INSERT INTO ZASSET (Z_PK, ZDIRECTORY, ZFILENAME) VALUES (20, 'DCIM/100APPLE', 'IMG_0020.JPG');"
        );
        let p = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), false);
        let told = "left out: 1 photo in the library, but the file is not in the backup";
        assert!(p.notes.contains(&told.into()), "{:?}", p.notes);
    }

    /// Outside of DCIM the first names count, and thousands of photos can have the same.
    #[test]
    fn many_photos_with_one_name_are_named_soon() {
        const ALL: usize = 8000;
        let tmp = tempfile::tempdir().unwrap();
        TestBackup::new().write(tmp.path());
        let b = IphoneBackup::open(tmp.path(), None, &Default::default()).unwrap();
        let mut l = List::new(&b);
        let started = std::time::Instant::now();
        l.add("x".into(), "DCIM/iPhone/a-3.jpg", 1);
        for i in 0..ALL {
            let name = ["DCIM/iPhone/a.jpg", "DCIM/iPhone/A.jpg"][i % 2];
            l.add("x".into(), name, 1);
        }
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
        let names: Vec<&str> = l.photos.files.iter().map(|p| p.to.as_str()).collect();
        assert_eq!(
            names[..4],
            [
                "DCIM/iPhone/a-3.jpg",
                "DCIM/iPhone/a.jpg",
                "DCIM/iPhone/A-2.jpg",
                "DCIM/iPhone/a-4.jpg"
            ]
        );
        let different: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
        assert_eq!(different.len(), ALL + 1);
    }

    /// Each photo could name them all again.
    #[test]
    fn a_photo_has_few_edited_versions() {
        let place = format!("{MEDIA}PhotoData/Mutations/DCIM/100APPLE/IMG_0002/Adjustments");
        let more = (0..50).fold(backup(), |b, i| {
            b.file(CAMERA_ROLL, &format!("{place}/FullSizeRender.{i}"), b"x", 1)
        });
        let p = photos(more.database(CAMERA_ROLL, LIBRARY, SQL), false);
        let edits = names(&p).into_iter().filter(|n| n.contains("IMG_E0002"));
        assert_eq!(edits.count(), MOST_EDITS);
    }

    /// A small library could fill the memory with it.
    #[test]
    fn a_long_name_that_many_photos_share_is_damage() {
        let sql = format!(
            "{SQL} UPDATE ZADDITIONALASSETATTRIBUTES SET ZORIGINALFILENAME = '{}' WHERE Z_PK = 1; WITH RECURSIVE r(n) AS (SELECT 100 UNION ALL SELECT n + 1 FROM r LIMIT 200) INSERT INTO ZASSET (Z_PK, ZDIRECTORY, ZFILENAME, ZADDITIONALATTRIBUTES) SELECT n, 'PhotoData/CPLAssets/group1', '11AA.HEIC', 1 FROM r;",
            "x".repeat(1_000_000)
        );
        let p = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), false);
        assert_eq!(names(&p), names(&photos(backup(), false)));
    }

    #[test]
    fn a_stop_ends_the_list_without_a_library_too() {
        let tmp = tempfile::tempdir().unwrap();
        backup().write(tmp.path());
        let stop = crate::stop::StopFlag::default();
        let b = IphoneBackup::open(tmp.path(), None, &stop).unwrap();
        stop.stop();
        assert!(matches!(list(&b, false), Err(Error::Stopped)));
    }

    /// As an empty one, it would lose every photo without a word.
    #[test]
    fn a_library_without_its_table_cannot_be_read() {
        let sql = SQL.replace("ZASSET ", "ZASSETOFANEWERIOS ");
        let p = photos(backup().database(CAMERA_ROLL, LIBRARY, &sql), false);
        let without = photos(backup(), false);
        assert_eq!((p.files, p.notes), (without.files, without.notes));
    }

    /// What was read before the damage does not count: a photo would be there twice.
    #[test]
    fn a_library_that_is_damaged_in_the_middle_cannot_be_read() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(SQL).unwrap();
        let more = "WITH RECURSIVE r(n) AS (SELECT 100 UNION ALL SELECT n + 1 FROM r LIMIT 2000) INSERT INTO ZASSET (Z_PK, ZDIRECTORY, ZFILENAME) SELECT n, 'DCIM/100APPLE', 'IMG_' || n || '.JPG' FROM r";
        conn.execute(more, []).unwrap();
        let mut image = conn.serialize("main").unwrap().to_vec();
        let last = image.len() - 4096;
        image[last..].fill(0xff);
        let p = photos(backup().file(CAMERA_ROLL, LIBRARY, &image, 1), false);
        let without = photos(backup(), false);
        assert_eq!((p.files, p.notes), (without.files, without.notes));
    }
}

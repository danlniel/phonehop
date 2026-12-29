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
    unsafe_names: u64,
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

/// As the Windows and the iPhone's own export call an edited photo: `IMG_E0001`.
fn edited(stem: &str) -> String {
    match stem.strip_prefix("IMG_") {
        Some(number) => format!("IMG_E{number}"),
        None => format!("{stem}_edited"),
    }
}

struct List<'a> {
    backup: &'a IphoneBackup,
    used: HashSet<String>,
    /// By a name that several photos have: the number that the next one tries first.
    next: HashMap<String, u64>,
    photos: Photos,
    left: Left,
}

impl List<'_> {
    fn new(backup: &IphoneBackup) -> List<'_> {
        List {
            backup,
            used: HashSet::new(),
            next: HashMap::new(),
            photos: Photos::default(),
            left: Left::default(),
        }
    }

    fn has(&self, path: &str) -> bool {
        self.backup.has(CAMERA_ROLL, path)
    }

    /// Android has names with and without capitals for one file on some cards.
    fn add(&mut self, from: String, to: &str, taken: u64) {
        let Ok(to) = safe_rel_path(to) else {
            self.left.unsafe_names += 1;
            return;
        };
        let to = self.free_name(to);
        self.used.insert(to.to_lowercase());
        let bytes = self.backup.stored_bytes(CAMERA_ROLL, &from).unwrap_or(0);
        self.photos.files.push(Photo {
            from: Some(from),
            to,
            taken,
            bytes,
        });
    }

    /// `a.jpg`, or `a-2.jpg` when another photo has that name.
    fn free_name(&mut self, to: String) -> String {
        let small = to.to_lowercase();
        if !self.used.contains(&small) {
            return to;
        }
        let (stem, ending) = cut(&to);
        let n = self.next.entry(small).or_insert(2);
        loop {
            let name = format!("{stem}-{n}.{ending}");
            *n += 1;
            if !self.used.contains(&name.to_lowercase()) {
                return name;
            }
        }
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
        let is_media = !path.to_lowercase().ends_with(".aae");
        if is_media {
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
        if n("ZTRASHEDSTATE") != 0 {
            l.left.deleted += 1;
            return Ok(());
        }
        if OF_OTHERS.contains(&n("ZSAVEDASSETTYPE")) {
            l.left.of_others += 1;
            return Ok(());
        }
        if n("ZAVALANCHEPICKTYPE") == NOT_KEPT_OF_A_BURST {
            l.left.of_a_burst += 1;
            return Ok(());
        }
        let (folder, name) = (r.text("ZDIRECTORY"), r.text("ZFILENAME"));
        let from = format!("{MEDIA}{folder}/{name}");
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
            return Ok(());
        }
        // Counted only when the choice would bring it.
        let is_hidden = n("ZHIDDEN") != 0;
        if is_hidden && !hidden {
            l.left.hidden += 1;
            return Ok(());
        }
        let taken = r.real("ZDATECREATED").and_then(unix);
        let taken = taken.and_then(|t| u64::try_from(t).ok());
        let taken = taken.unwrap_or_else(|| l.backup.modified(CAMERA_ROLL, &from));

        // Outside of DCIM a photo is named by a long number; people know its first name.
        let in_dcim = folder.starts_with("DCIM/");
        let is_name = !first_name.is_empty() && !first_name.contains(['/', '\\', '\0']);
        let (to_folder, to_name) = match (in_dcim, is_name) {
            (true, _) => (folder.as_str(), name.as_str()),
            (false, true) => (OTHERS, first_name.as_str()),
            (false, false) => (OTHERS, name.as_str()),
        };
        let below = to_folder.strip_prefix("DCIM/").unwrap_or(to_folder);
        let to_folder = match is_hidden {
            true => format!("{HIDDEN}/{below}"),
            false => to_folder.to_string(),
        };
        let to_stem = cut(to_name).0;
        l.left.edits += u64::from(is_edited && edits.is_empty());
        l.left.originals += u64::from(!has_original);
        let mut files = Vec::new();
        if has_original {
            files.push((from, to_name.to_string()));
        }
        if has_original && n("ZKINDSUBTYPE") == LIVE {
            let video = l.video_of(&folder, stem);
            files.extend(video.map(|v| (v, format!("{to_stem}.MOV"))));
        }
        // The edit is what people see on the iPhone, so the original leaves the gallery.
        let originals = match edits.is_empty() || is_hidden {
            true => to_folder.clone(),
            false => format!("{ORIGINALS}/{below}"),
        };
        for (from, name) in files {
            l.add(from, &format!("{originals}/{name}"), taken);
        }
        for edit in edits {
            let ending = cut(&edit).1.to_uppercase();
            let to = format!("{to_folder}/{}.{ending}", edited(to_stem));
            l.add(edit, &to, taken);
        }
        Ok(())
    })?;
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
                "DCIM/iPhone/IMG_0007-2.HEIC",
                "DCIM/iPhone/IMG_0007.HEIC",
                "DCIM/iPhone/IMG_E0013.JPG",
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

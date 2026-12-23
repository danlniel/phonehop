//! App media: what apps keep in `Android/media`, each in a folder with its package name. Chat
//! apps have their photos, voice notes and chat backups there.
//!
//! adb's shell user may read and write there without root, unlike in `Android/data`: from
//! Android 11 on, MediaProvider lets it pass, and before that it is in the group that owns
//! the folder. A phone may still refuse, so the listing says whether it did.

use std::collections::BTreeMap;

use crate::category::phone_tar::is_going_away;
use crate::category::shared_storage::{
    LIST_FILES, TopFolder, measure, no_storage_yet, without_confirmation,
};
use crate::device::cmd::Cmd;
use crate::device::parse::{parse_ls, parse_stat_listing};
use crate::device::{Device, STORAGE_ROOT};
use crate::model::category::{APP_MEDIA_DIR, CategoryId};
use crate::{Error, Result};

/// What is in `Android/media`: one folder per app.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AppMedia {
    pub folders: Vec<TopFolder>,
    /// What the phone said about entries that it could not show.
    pub unseen: Option<String>,
}

enum Names {
    Listed(Vec<String>, Option<String>),
    Absent,
    Refused,
}

/// The names in a folder of shared storage. An empty folder shows nothing at all from Android
/// 11 on, so the phone has to confirm that this was the whole answer.
fn names_in(dev: &dyn Device, folder: &str) -> Result<Names> {
    let ls = Cmd::new("ls")
        .args(["-1a", &format!("{STORAGE_ROOT}/{folder}")])
        .confirmed();
    let out = dev.run(&ls)?;
    let text = out.text();
    if out.is_confirmed() {
        let names = parse_ls(without_confirmation(&text));
        return Ok(Names::Listed(names.unwrap_or_default(), None));
    }
    // A phone that restarts has no folders either.
    if out.code == 0 || is_going_away(dev, &out)? {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let names = parse_ls(&text).unwrap_or_default();
    let says = |why: &str| out.stderr.contains(why);
    if !names.is_empty() {
        let unseen = out.stderr.trim().to_string();
        Ok(Names::Listed(names, Some(unseen)))
    } else if says("No such file or directory") {
        Ok(Names::Absent)
    } else if says("Permission denied") || says("Operation not permitted") {
        Ok(Names::Refused)
    } else {
        Err(Error::Command {
            cmd: ls.render(),
            code: out.code,
            stderr: out.stderr,
        })
    }
}

/// The names in `Android/media`, most of them of apps, and what the phone could not show.
/// None when it does not let phonehop look into it.
fn names_in_media(dev: &dyn Device) -> Result<Option<(Vec<String>, Option<String>)>> {
    match names_in(dev, "Android")? {
        Names::Listed(names, unseen) => {
            if !names.iter().any(|n| n.eq_ignore_ascii_case("media")) {
                return Ok(unseen.is_none().then(Default::default));
            }
        }
        Names::Absent => return Err(no_storage_yet()),
        Names::Refused => return Ok(None),
    }
    Ok(match names_in(dev, APP_MEDIA_DIR)? {
        Names::Listed(names, unseen) => Some((names, unseen)),
        // From Android 11 on, a folder that is refused looks as if it was not there.
        Names::Absent | Names::Refused => None,
    })
}

fn folder(name: &str, bytes: u64) -> TopFolder {
    TopFolder {
        name: format!("{APP_MEDIA_DIR}/{name}"),
        category: CategoryId::AppMedia,
        bytes,
    }
}

/// The folders of `Android/media` and their sizes, without a list of the files: a chat app can
/// have 100,000 of them. Also folders without any file. None when the phone refuses.
pub fn measure_app_media(dev: &dyn Device) -> Result<Option<Vec<TopFolder>>> {
    let Some((names, _)) = names_in_media(dev)? else {
        return Ok(None);
    };
    let mut folders: Vec<TopFolder> = names.iter().map(|name| folder(name, 0)).collect();
    measure(dev, &mut folders)?;
    Ok(Some(folders))
}

/// The folders of `Android/media` that hold files, with their exact sizes. None when the phone
/// refuses.
pub fn list_app_media(dev: &dyn Device) -> Result<Option<AppMedia>> {
    let Some((mut names, unseen)) = names_in_media(dev)? else {
        return Ok(None);
    };
    if names.is_empty() {
        return Ok(Some(AppMedia::default()));
    }
    let root = format!("{STORAGE_ROOT}/{APP_MEDIA_DIR}");
    let find = Cmd::new("find").arg(&root).args(LIST_FILES).confirmed();
    let out = dev.run(&find)?;
    let whole = out.is_confirmed();
    if out.code == 0 && !whole {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
    // The confirmation would become a part of the last name.
    for file in parse_stat_listing(without_confirmation(&out.text())) {
        let below = file.path.strip_prefix(&root);
        let Some(rel) = below.and_then(|p| p.strip_prefix('/')) else {
            continue;
        };
        let name = rel.split('/').next().unwrap_or(rel);
        *sizes.entry(name.to_string()).or_default() += file.size;
    }
    // `ls` shows a name with a line break as two.
    let more: Vec<String> = sizes
        .keys()
        .filter(|n| !names.contains(n))
        .cloned()
        .collect();
    names.extend(more);
    // Android makes a folder for every app that asks for one; most of them stay empty. A list
    // with gaps cannot say which.
    let folders = names
        .iter()
        .filter(|name| !whole || sizes.contains_key(*name))
        .map(|name| folder(name, sizes.get(name).copied().unwrap_or(0)));
    Ok(Some(AppMedia {
        folders: folders.collect(),
        unseen,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::shared_storage::tests::R;
    use crate::fake_phone::FakeDevice;

    fn phone(sdk: u32) -> FakeDevice {
        let d = FakeDevice::android(sdk);
        d.put_file(&format!("{R}/Android/media/com.a.chat/x/1.jpg"), b"123", 1);
        d.put_file(&format!("{R}/Android/media/com.a.chat/2.jpg"), b"45", 1);
        d.put_file(&format!("{R}/Android/media/org.b/v.opus"), b"6", 1);
        d.put_dir(&format!("{R}/Android/media/com.empty/files"), 1);
        d.put_file(&format!("{R}/Android/data/com.a.chat/secret"), b"s", 1);
        d
    }

    fn found(d: &FakeDevice) -> Option<Vec<(String, u64)>> {
        let folders = list_app_media(d).unwrap()?.folders;
        assert!(folders.iter().all(|f| f.category == CategoryId::AppMedia));
        Some(folders.into_iter().map(|f| (f.name, f.bytes)).collect())
    }

    #[test]
    fn each_app_with_files_is_a_folder_with_its_size() {
        for sdk in [28, 34] {
            let want = [("Android/media/com.a.chat", 5), ("Android/media/org.b", 1)];
            assert_eq!(
                found(&phone(sdk)).unwrap(),
                want.map(|(n, b)| (n.to_string(), b)),
                "{sdk}"
            );
        }
    }

    #[test]
    fn no_folder_or_an_empty_one_is_no_app_media() {
        let d = FakeDevice::android(34);
        d.put_dir(&format!("{R}/Android/data"), 1);
        assert_eq!(found(&d), Some(vec![]), "no Android/media");
        d.put_dir(&format!("{R}/Android/media"), 1);
        assert_eq!(found(&d), Some(vec![]), "nothing in it");
    }

    /// Every phone has the folder `Android`, once its storage is there.
    #[test]
    fn a_storage_that_is_not_there_is_not_a_phone_without_app_media() {
        let d = phone(34);
        d.lock();
        let err = list_app_media(&d).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err:?}");
    }

    /// Android 11 and newer say that a folder is not there when they refuse it.
    #[test]
    fn a_phone_that_refuses_is_not_a_phone_without_app_media() {
        for why in ["Permission denied", "No such file or directory"] {
            let d = phone(34);
            let path = format!("{R}/Android/media");
            d.fail_next(&format!("ls -1a {path}"), 1, &format!("ls: {path}: {why}"));
            assert_eq!(found(&d), None, "{why}");
        }
    }

    /// Whatever its place in the phone's answer.
    #[test]
    fn a_file_beside_the_folders_is_app_media_too() {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/Android/media/backup.zip"), b"zip", 1);
        let want = vec![("Android/media/backup.zip".to_string(), 3)];
        assert_eq!(found(&d), Some(want));
    }

    /// `ls` shows such a name as two.
    #[test]
    fn a_folder_with_a_line_break_in_its_name_is_not_dropped() {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/Android/media/a\nb/1.jpg"), b"1", 1);
        d.put_file(&format!("{R}/Android/media/org.b/2.jpg"), b"22", 1);
        let names: Vec<String> = found(&d).unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["Android/media/org.b", "Android/media/a\nb"]);
    }

    /// The storage stopped after the phone had shown `Android`, as in a restart.
    #[test]
    fn a_storage_that_stops_is_not_a_phone_that_refuses() {
        let d = phone(34);
        let path = format!("{R}/Android/media");
        let says = format!("ls: {path}: No such file or directory");
        d.fail_next(&format!("ls -1a {path}"), 1, &says);
        d.has_no_storage_for(1);
        let err = list_app_media(&d).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err:?}");
    }

    /// `ls` names what it cannot look at, shows the rest and ends with 1.
    #[test]
    fn one_folder_the_phone_cannot_show_does_not_hide_the_others() {
        let d = phone(34);
        let path = format!("{R}/Android/media");
        let says = format!("ls: {path}/com.odd: Permission denied\n");
        d.answer_next(&format!("ls -1a {path}"), 1, "com.a.chat\norg.b\n", &says);
        let media = list_app_media(&d).unwrap().unwrap();
        assert_eq!(media.folders.len(), 2);
        assert!(media.unseen.unwrap().contains("com.odd"));
    }

    #[test]
    fn a_lost_answer_is_not_a_phone_without_app_media() {
        for command in ["ls -1a", "find"] {
            let d = phone(34);
            d.cut_next_answer_to(command, 0, 0);
            let err = list_app_media(&d).unwrap_err();
            assert!(matches!(err, Error::DeviceGone(_)), "{command}: {err:?}");
        }
    }

    /// A file that goes away while the phone lists them, or a folder it cannot open: nothing
    /// may be taken for empty then.
    #[test]
    fn a_list_with_gaps_keeps_every_folder() {
        let d = phone(34);
        d.fail_next("find", 1, "find: a.tmp: No such file or directory");
        assert_eq!(found(&d).unwrap().len(), 3);
    }
}

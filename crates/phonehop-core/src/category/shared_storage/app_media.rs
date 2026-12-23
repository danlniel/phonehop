//! App media: what apps keep in `Android/media`, each in a folder with its package name. Chat
//! apps have their photos, voice notes and chat backups there.
//!
//! adb's shell user may read and write there without root, unlike in `Android/data`: from
//! Android 11 on, MediaProvider lets it pass, and before that it is in the group that owns
//! the folder. A phone may still refuse, so the listing says whether it did.

use std::collections::BTreeMap;

use crate::category::shared_storage::{LIST_FILES, TopFolder, no_storage_yet};
use crate::device::cmd::{CONFIRMATION, Cmd};
use crate::device::parse::{parse_ls, parse_stat_listing};
use crate::device::{Device, STORAGE_ROOT};
use crate::model::category::{APP_MEDIA_DIR, CategoryId};
use crate::{Error, Result};

enum Names {
    Listed(Vec<String>),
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
    if out.is_confirmed() {
        let text = out.text();
        let names = text.trim_end_matches('\n').strip_suffix(CONFIRMATION);
        return Ok(Names::Listed(names.and_then(parse_ls).unwrap_or_default()));
    }
    if out.code == 0 {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let says = |why: &str| out.stderr.contains(why);
    if says("No such file or directory") {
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

/// The folders of `Android/media` that hold files, one per app, with their sizes. None when
/// the phone does not let phonehop look into it.
pub fn list_app_media(dev: &dyn Device) -> Result<Option<Vec<TopFolder>>> {
    let has_media = match names_in(dev, "Android")? {
        Names::Listed(names) => names.iter().any(|n| n.eq_ignore_ascii_case("media")),
        Names::Absent => return Err(no_storage_yet()),
        Names::Refused => return Ok(None),
    };
    if !has_media {
        return Ok(Some(Vec::new()));
    }
    let names = match names_in(dev, APP_MEDIA_DIR)? {
        Names::Listed(names) => names,
        // From Android 11 on, a folder that is refused looks as if it was not there.
        Names::Absent | Names::Refused => return Ok(None),
    };
    if names.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let root = format!("{STORAGE_ROOT}/{APP_MEDIA_DIR}");
    let find = Cmd::new("find").arg(&root).args(LIST_FILES).confirmed();
    let out = dev.run(&find)?;
    let whole = out.is_confirmed();
    if out.code == 0 && !whole {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
    for file in parse_stat_listing(&out.text()) {
        let below = file.path.strip_prefix(&root);
        let Some(rel) = below.and_then(|p| p.strip_prefix('/')) else {
            continue;
        };
        let app = rel.split('/').next().unwrap_or(rel);
        *sizes.entry(app.to_string()).or_default() += file.size;
    }
    // Android makes a folder for every app that asks for one; most of them stay empty. A list
    // with gaps cannot say which.
    let folders = names
        .into_iter()
        .filter(|name| !whole || sizes.contains_key(name))
        .map(|name| TopFolder {
            bytes: sizes.get(&name).copied().unwrap_or(0),
            name: format!("{APP_MEDIA_DIR}/{name}"),
            category: CategoryId::AppMedia,
        });
    Ok(Some(folders.collect()))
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
        let folders = list_app_media(d).unwrap()?;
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
        assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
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

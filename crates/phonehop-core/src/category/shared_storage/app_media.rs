//! App media: what apps keep in `Android/media`, each in a folder with its package name. Chat
//! apps have their photos, voice notes and chat backups there.
//!
//! adb's shell user may read and write there without root, unlike in `Android/data`: from
//! Android 11 on, MediaProvider lets it pass, and before that it is in the group that owns
//! the folder. A phone may still refuse, so the listing says whether it did.

use std::collections::BTreeMap;

use crate::category::phone_tar::is_going_away;
use crate::category::shared_storage::{LIST_FILES, TopFolder, measure, no_storage_yet};
use crate::device::cmd::Cmd;
use crate::device::parse::{parse_ls, parse_stat_listing};
use crate::device::{CmdOutput, Device, STORAGE_ROOT};
use crate::error::one_line;
use crate::model::category::{APP_MEDIA_DIR, CategoryId};
use crate::{Error, Result};

/// What is in `Android/media`: one folder per app.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AppMedia {
    pub folders: Vec<TopFolder>,
    /// What the phone said about entries that it could not show.
    pub unseen: Option<String>,
}

impl AppMedia {
    /// What to tell the user about entries that the phone could not show.
    pub fn gap(&self) -> Option<String> {
        let says = self.unseen.as_ref()?;
        Some(format!(
            "the phone could not show everything in Android/media: {says}"
        ))
    }
}

enum Names {
    Listed(Vec<String>, Option<String>),
    Absent,
    Refused,
}

/// What the phone answers to `cmd` and the exit code of `cmd`, for an answer that arrived
/// whole. An empty folder shows nothing at all from Android 11 on, and a command that failed
/// can still have listed all it could.
fn whole_answer(dev: &dyn Device, cmd: Cmd) -> Result<(String, CmdOutput)> {
    let cmd = cmd.end_marked();
    let mut out = dev.run(&cmd)?;
    if let Some((list, code)) = out.end_mark() {
        out.code = code;
        return Ok((list, out));
    }
    // adb before 35.0.1 lost the phone and did not say so.
    if out.code == 0 {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    Err(Error::Command {
        cmd: cmd.render(),
        code: out.code,
        stderr: out.stderr,
    })
}

/// The names in a folder of the phone.
fn names_in(dev: &dyn Device, folder: &str) -> Result<Names> {
    let ls = Cmd::new("ls").args(["-1a", folder]);
    let (list, out) = whole_answer(dev, ls.clone())?;
    let names = parse_ls(&list).unwrap_or_default();
    if out.code == 0 {
        return Ok(Names::Listed(names, None));
    }
    // A phone that restarts has no folders either.
    if is_going_away(dev, &out)? {
        return Err(Error::DeviceGone(dev.info().serial.clone()));
    }
    let says = |why: &str| out.stderr.contains(why);
    if !names.is_empty() {
        let unseen = one_line(&out.stderr);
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

/// The names in the folder `Android`. A storage can be without it, for example when the user
/// deleted it. So when it is missing, the other folders say whether the storage is there.
fn names_in_android(dev: &dyn Device) -> Result<Names> {
    let android = format!("{STORAGE_ROOT}/Android");
    let first = names_in(dev, &android)?;
    if !matches!(first, Names::Absent) {
        return Ok(first);
    }
    match names_in(dev, STORAGE_ROOT)? {
        Names::Listed(names, _) if names.is_empty() => Err(no_storage_yet()),
        Names::Listed(names, _) if names.iter().any(|n| n.eq_ignore_ascii_case("android")) => {
            // The storage had stopped for a moment. Or the phone hides the folder: from Android
            // 11 on, one that is refused looks as if it was not there.
            Ok(match names_in(dev, &android)? {
                Names::Absent => Names::Refused,
                now => now,
            })
        }
        Names::Listed(_, None) => Ok(Names::Absent),
        // `Android` may be what it could not show.
        Names::Listed(_, Some(_)) | Names::Refused => Ok(Names::Refused),
        Names::Absent => Err(no_storage_yet()),
    }
}

/// The names in `Android/media`, most of them of apps, and what the phone could not show.
/// None when it does not let phonehop look into it.
fn names_in_media(dev: &dyn Device) -> Result<Option<(Vec<String>, Option<String>)>> {
    match names_in_android(dev)? {
        Names::Listed(names, unseen) => {
            if !names.iter().any(|n| n.eq_ignore_ascii_case("media")) {
                return Ok(unseen.is_none().then(Default::default));
            }
        }
        Names::Absent => return Ok(Some(Default::default())),
        Names::Refused => return Ok(None),
    }
    Ok(
        match names_in(dev, &format!("{STORAGE_ROOT}/{APP_MEDIA_DIR}"))? {
            Names::Listed(names, unseen) => Some((names, unseen)),
            // From Android 11 on, a folder that is refused looks as if it was not there.
            Names::Absent | Names::Refused => None,
        },
    )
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
pub fn measure_app_media(dev: &dyn Device) -> Result<Option<AppMedia>> {
    let Some((names, unseen)) = names_in_media(dev)? else {
        return Ok(None);
    };
    let mut folders: Vec<TopFolder> = names.iter().map(|name| folder(name, 0)).collect();
    measure(dev, &mut folders)?;
    Ok(Some(AppMedia { folders, unseen }))
}

/// What one look at all files in `Android/media` found.
struct Look {
    /// Bytes by the name of the folder.
    sizes: BTreeMap<String, u64>,
    /// Without an error, but for files that were gone when `find` came to them.
    whole: bool,
    /// What `find` complained about, also about those; None when it saw everything.
    gaps: Option<String>,
}

impl Look {
    fn at_files(dev: &dyn Device) -> Result<Look> {
        let root = format!("{STORAGE_ROOT}/{APP_MEDIA_DIR}");
        let find = Cmd::new("find").arg(&root).args(LIST_FILES);
        let (list, out) = whole_answer(dev, find)?;
        if out.code != 0 && is_going_away(dev, &out)? {
            return Err(Error::DeviceGone(dev.info().serial.clone()));
        }
        // An app deleted a file while `find` listed the folder: `find` went on to its end.
        let gone = |line: &str| line.ends_with("No such file or directory");
        let only_gone = !out.stderr.trim().is_empty() && out.stderr.lines().all(gone);
        let whole = out.code == 0 || (out.code == 1 && only_gone && !list.is_empty());
        let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
        for file in parse_stat_listing(&list) {
            let below = file.path.strip_prefix(&root);
            let Some(rel) = below.and_then(|p| p.strip_prefix('/')) else {
                continue;
            };
            let name = rel.split('/').next().unwrap_or(rel);
            *sizes.entry(name.to_string()).or_default() += file.size;
        }
        Ok(Look {
            sizes,
            whole,
            gaps: (out.code != 0).then_some(out.stderr),
        })
    }

    /// `name` has no files here, but `find` missed something there: a storage that stopped for
    /// a moment looks the same as an app that was removed.
    fn may_hide(&self, name: &str) -> bool {
        let folder = format!("{STORAGE_ROOT}/{APP_MEDIA_DIR}/{name}");
        let missed = self
            .gaps
            .as_ref()
            .is_some_and(|says| says.contains(&folder));
        self.whole && missed && !self.sizes.contains_key(name)
    }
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
    let mut look = Look::at_files(dev)?;
    if names.iter().any(|name| look.may_hide(name)) {
        // Once more, as `find` does for a restore: only what both looks miss is not there.
        let first = std::mem::replace(&mut look, Look::at_files(dev)?);
        if look.gaps.is_some() {
            for (name, bytes) in first.sizes {
                let seen = look.sizes.entry(name).or_default();
                *seen = bytes.max(*seen);
            }
        }
    }
    let Look { sizes, whole, .. } = look;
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
    use crate::test_support::without_android;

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

    /// The storage shows other folders, so it is there, and the phone is not locked.
    #[test]
    fn a_storage_without_android_has_no_app_media() {
        for sdk in [28, 34] {
            let d = FakeDevice::android(sdk);
            d.put_file(&format!("{R}/DCIM/a.jpg"), b"a", 1);
            let d = without_android(d);
            assert_eq!(found(&d), Some(vec![]), "{sdk}");
            let measured = measure_app_media(&d).unwrap();
            assert_eq!(measured, Some(AppMedia::default()), "{sdk}");
        }
    }

    /// The storage stopped for a moment, and was back when phonehop asked whether the phone can
    /// be used. A backup without the chat photos would not say that they are missing.
    #[test]
    fn android_that_is_missing_for_a_moment_is_looked_at_again() {
        for sdk in [28, 34] {
            let d = phone(sdk);
            let want = found(&d);
            let says = format!("ls: {R}/Android: No such file or directory");
            d.fail_next(&format!("ls -1a {R}/Android;"), 1, &says);
            assert_eq!(found(&d), want, "{sdk}");
        }
    }

    /// It shows `Android`, and then says that it is not there, as with `Android/media`.
    #[test]
    fn a_phone_that_hides_android_refuses() {
        for (code, says) in [
            (0, String::new()),
            (1, format!("ls: {R}/Android: Permission denied\n")),
        ] {
            let d = phone(34);
            d.put_file(&format!("{R}/DCIM/a.jpg"), b"a", 1);
            let d = without_android(d);
            let names = if code == 0 {
                "Android\nDCIM\n"
            } else {
                "DCIM\n"
            };
            d.answer_next(&format!("ls -1a {R};"), code, names, &says);
            assert_eq!(found(&d), None, "{says}");
        }
    }

    /// Not even one folder: that is no storage of a phone that is ready.
    #[test]
    fn a_storage_without_any_folder_is_not_ready() {
        let d = without_android(FakeDevice::android(28));
        let err = list_app_media(&d).unwrap_err();
        assert!(matches!(err, Error::PhoneNotReady(_)), "{err:?}");
        // From Android 11 on, `ls` shows nothing at all then, as if its answer was lost.
        let d = without_android(FakeDevice::android(34));
        let err = list_app_media(&d).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err:?}");
    }

    /// A locked phone does not show the folder `Android` either.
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

    /// A chat app works on while phonehop looks: that is no gap in the list, and the folders
    /// that hold nothing stay out of it.
    #[test]
    fn a_file_that_vanishes_meanwhile_is_no_gap() {
        let d = phone(34);
        d.put_dir(&format!("{R}/Android/media/com.empty"), 1);
        let thumb = format!("{R}/Android/media/com.a.chat/.thumb.jpg");
        d.put_file(&thumb, b"t", 1);
        let before = found(&d).unwrap();
        d.vanishes_while_listed(&thumb);
        let names = |found: &[(String, u64)]| found.iter().map(|f| f.0.clone()).collect::<Vec<_>>();
        assert_eq!(names(&found(&d).unwrap()), names(&before));
        assert!(d.file(&thumb).is_none(), "it did not vanish");
        // It has other files, so nothing can be hidden: a second list of a chat app takes long.
        let looks = d.log().iter().filter(|c| c.starts_with("find")).count();
        assert_eq!(looks, 2, "one for each `found`");
    }

    /// `ls` showed the app's folder, then the storage stopped for a moment: `find` calls the
    /// folder missing, or all that is in it. The backup would not have the app, and not say so.
    #[test]
    fn an_app_that_is_missing_for_a_moment_is_not_left_out() {
        for missing in ["org.b", "org.b/v.opus", "org.b/files"] {
            let d = phone(34);
            let want = found(&d);
            let list = format!("3 1 {R}/Android/media/com.a.chat/x/1.jpg\n");
            let says = format!("find: {R}/Android/media/{missing}: No such file or directory\n");
            d.answer_next("find", 1, &list, &says);
            assert_eq!(found(&d), want, "{missing}");
        }
    }

    /// The second look has gaps, too, or meets a folder that it may not read: what one of them
    /// saw is there.
    #[test]
    fn an_app_that_one_of_two_looks_saw_is_not_left_out() {
        let says = |name: &str, why: &str| format!("find: {R}/Android/media/{name}: {why}\n");
        let gone = "No such file or directory";
        // `ls` shows a name with a line break as two, so only a list of files has it.
        let odd = "Android/media/a\nb";
        for why in [gone, "Permission denied"] {
            let d = phone(34);
            let mut want = found(&d).unwrap();
            want.push((odd.into(), 2));
            let list = format!("2 1 {R}/{odd}/z.opus\n");
            let missed = says("com.a.chat", gone) + &says("org.b", gone);
            d.answer_next("find", 1, &list, &missed);
            d.find_also_says(&says("com.odd", why));
            let got = found(&d).unwrap();
            let lost: Vec<_> = want.iter().filter(|w| !got.contains(w)).collect();
            assert!(lost.is_empty(), "{why}: {lost:?} not in {got:?}");
        }
    }

    /// An app that was removed while phonehop looked has nothing to copy, and that is no error.
    #[test]
    fn an_app_removed_meanwhile_is_left_out() {
        let d = phone(34);
        let want = found(&d);
        let path = format!("{R}/Android/media");
        d.answer_next(
            &format!("ls -1a {path}"),
            0,
            "com.a.chat\norg.b\norg.gone\n",
            "",
        );
        d.find_also_says(&format!(
            "find: {path}/org.gone: No such file or directory\n"
        ));
        assert_eq!(found(&d), want);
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

    /// The storage stops while `find` works: it shows what it had, and calls the rest missing.
    #[test]
    fn a_storage_that_stops_during_the_list_is_a_lost_phone() {
        let d = phone(34);
        let list = format!("1 1 {R}/Android/media/com.a.chat/1.jpg\n");
        let says = format!("find: {R}/Android/media/org.b: No such file or directory\n");
        d.answer_next("find", 1, &list, &says);
        d.has_no_storage_for(1);
        let err = list_app_media(&d).unwrap_err();
        assert!(matches!(err, Error::DeviceGone(_)), "{err:?}");
    }
}

//! What phonehop writes on the computer is for its owner only: a backup without a password
//! has the photos, and the state folder has the file names of an encrypted one.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::engine::{run_backup, run_restore};
use crate::fake_phone::FakeDevice;
use crate::format::Password;
use crate::model::event::Event;
use crate::test_support::{backup_of, job, restore_job, source_phone};

/// Files and folders that other users of the computer can open: a file below a folder they
/// cannot enter does not count.
fn open_to_others(path: &Path) -> Vec<String> {
    let meta = std::fs::metadata(path).unwrap();
    if meta.permissions().mode() & 0o077 == 0 {
        return Vec::new();
    }
    vec![path.display().to_string()]
}

#[test]
fn only_the_owner_can_open_a_backup_and_the_state_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let dev = source_phone();
    // The folder the user picked is the user's: whoever can open it still can.
    let dest = tmp.path().join("backups");
    std::fs::create_dir(&dest).unwrap();
    std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut j = job(&dev, &dest);
    j.journal = crate::journal::Journal::new(tmp.path().join("new/state"));
    let (dir, _) = run_backup(j, &mut |_: &Event| {}).unwrap();
    assert_eq!(open_to_others(&dir), Vec::<String>::new());
    let state = tmp.path().join("new/state");
    assert_eq!(open_to_others(&state), Vec::<String>::new());
    assert_ne!(open_to_others(&dest), Vec::<String>::new());
}

/// Versions up to 0.2.0 made a state folder that others can enter.
#[test]
fn in_an_older_state_folder_the_files_are_private() {
    let tmp = tempfile::tempdir().unwrap();
    let backup = backup_of(&source_phone(), tmp.path(), Some("pw"));
    let state = tmp.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
    let target = FakeDevice::android(34).with_serial("NEW01");
    // In a.jpg: a restore log is made when a file goes out.
    target.cut_next_restore_after(3 * 512 + 3);
    target.stay_gone();
    let mut j = restore_job(&target, &backup, None);
    j.password = Some(Password::new("pw"));
    j.journal = crate::journal::Journal::new(&state);
    let report = run_restore(j, &mut |_: &Event| {}).unwrap();
    assert!(report.stopped.is_some(), "{report:?}");
    let files: Vec<_> = std::fs::read_dir(&state)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let log = |p: &std::path::PathBuf| p.extension().is_some_and(|x| x == "log");
    assert!(files.iter().any(log), "a restore log: {files:?}");
    assert!(files.iter().any(|p| p.ends_with("journal.json")));
    for path in &files {
        assert_eq!(open_to_others(path), Vec::<String>::new());
    }
}

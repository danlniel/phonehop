//! Fake phone: its files, and the commands that list and measure them. `tar` is in tar.rs.

use std::collections::BTreeMap;

use super::tree::{Last, NOT_FOUND, Node};
use super::{FakeDevice, packages};
use crate::category::app_data::READ_LINKS_SCRIPT;
use crate::category::phone_tar::{CAN_OPEN_SCRIPT, READ_SIZES_SCRIPT};
use crate::checksum::sha256;
use crate::device::parse::STAT_FORMAT;
use crate::device::{CmdOutput, STORAGE_ROOT};

impl FakeDevice {
    pub fn put_dir(&self, path: &str, mtime: u64) {
        self.insert(path, Node::Dir { mtime });
    }
    pub fn put_file(&self, path: &str, data: &[u8], mtime: u64) {
        self.insert(
            path,
            Node::File {
                data: data.to_vec(),
                mtime,
            },
        );
    }
    pub fn put_link(&self, path: &str, target: &str) {
        self.insert(
            path,
            Node::Link {
                target: target.into(),
                mtime: 1_500_000_000,
            },
        );
    }
    /// The file with exactly this name (the phone itself may find it by another case).
    pub fn file(&self, path: &str) -> Option<(Vec<u8>, u64)> {
        match self.state.lock().unwrap().fs.get(path) {
            Some(Node::File { data, mtime }) => Some((data.clone(), *mtime)),
            _ => None,
        }
    }
    /// Where the link with exactly this name leads.
    pub fn link(&self, path: &str) -> Option<String> {
        match self.state.lock().unwrap().fs.get(path) {
            Some(Node::Link { target, .. }) => Some(target.clone()),
            _ => None,
        }
    }
    /// Is there something with exactly this name?
    pub fn exists(&self, path: &str) -> bool {
        self.state.lock().unwrap().fs.get(path).is_some()
    }
    pub(super) fn takes_no_new_files(&self) -> bool {
        self.state.lock().unwrap().faults.no_media_for > 0
    }

    fn is_locked(&self) -> bool {
        self.state.lock().unwrap().fs.locked
    }

    /// One look at the shared storage, which may have stopped.
    fn storage_is_gone(&self) -> bool {
        let looks = &mut self.state.lock().unwrap().faults.no_storage_for;
        let gone = *looks > 0;
        *looks = looks.saturating_sub(1);
        gone
    }

    pub fn set_free_kb(&self, kb: u64) {
        self.state.lock().unwrap().free_kb = kb;
    }

    /// A fake phone whose shared storage holds the files of a host folder:
    /// `<dir>/<rel>` becomes `/storage/emulated/0/<rel>`, with its mtime.
    pub fn from_dir(dir: &std::path::Path, sdk: u32) -> std::io::Result<FakeDevice> {
        fn walk(
            d: &FakeDevice,
            base: &std::path::Path,
            cur: &std::path::Path,
        ) -> std::io::Result<()> {
            for e in std::fs::read_dir(cur)? {
                let p = e?.path();
                let rel = p
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                let target = format!("{STORAGE_ROOT}/{rel}");
                let mtime = std::fs::metadata(&p)?
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if p.is_dir() {
                    d.put_dir(&target, mtime);
                    walk(d, base, &p)?;
                } else {
                    d.put_file(&target, &std::fs::read(&p)?, mtime);
                }
            }
            Ok(())
        }
        let d = FakeDevice::android(sdk);
        walk(&d, dir, dir)?;
        Ok(d)
    }

    /// Writes the fake phone's shared storage into a host folder (the reverse of `from_dir`).
    pub fn dump_to_dir(&self, dir: &std::path::Path) -> std::io::Result<()> {
        let prefix = format!("{STORAGE_ROOT}/");
        let st = self.state.lock().unwrap();
        for (path, node) in st.fs.iter() {
            let Some(rel) = path.strip_prefix(&prefix) else {
                continue;
            };
            let out = dir.join(rel);
            match node {
                Node::Dir { .. } => std::fs::create_dir_all(&out)?,
                Node::File { data, mtime } => {
                    std::fs::create_dir_all(out.parent().unwrap())?;
                    std::fs::write(&out, data)?;
                    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(*mtime);
                    std::fs::File::options()
                        .write(true)
                        .open(&out)?
                        .set_modified(t)?;
                }
                Node::Link { .. } => {}
            }
        }
        Ok(())
    }

    fn insert(&self, path: &str, node: Node) {
        if let Err(why) = self.state.lock().unwrap().fs.put(path, node) {
            panic!("a phone cannot have {path}: {why}");
        }
    }

    /// `path` and every path below it.
    pub(super) fn paths_under(&self, path: &str) -> Vec<String> {
        let st = self.state.lock().unwrap();
        st.fs.under(path).map(|(p, _)| p.clone()).collect()
    }

    /// `rm -f`: false for a folder, which stays.
    pub(super) fn remove_file(&self, path: &str) -> bool {
        let mut st = self.state.lock().unwrap();
        let Some(place) = st.fs.walk(path, Last::Keep).ok().filter(|p| p.missing == 0) else {
            return true;
        };
        if matches!(st.fs.get(&place.path), Some(Node::Dir { .. })) {
            return false;
        }
        st.fs.remove(&place.path);
        true
    }

    /// Removes `path` and everything under it.
    pub(super) fn remove_tree(&self, path: &str) {
        let mut st = self.state.lock().unwrap();
        if let Ok(place) = st.fs.walk(path, Last::Keep) {
            st.fs.remove(&place.path);
        }
    }
}

/// The bytes in `find -size +N`, read like toybox does: hex after `0x`, and blocks of 512 when
/// the last character is a digit. Android 9 knows the units `c`, `w` and `b`, but takes them
/// for something behind the number, and gives up.
fn more_bytes_than(size: &str, sdk: u32) -> Result<u64, String> {
    let number = size.strip_prefix('+').expect("only + is needed so far");
    let bad = || format!("find: not integer: {number}\n");
    let value = |digits: &str, base| u64::from_str_radix(digits, base).map_err(|_| bad());
    if let Some(hex) = number.strip_prefix("0x") {
        let in_blocks = number.ends_with(|c: char| c.is_ascii_digit());
        return Ok(value(hex, 16)? * if in_blocks { 512 } else { 1 });
    }
    for (unit, bytes) in [("c", 1), ("w", 2), ("b", 512)] {
        if let Some(digits) = number.strip_suffix(unit) {
            let known = if sdk < 29 { Err(bad()) } else { Ok(bytes) };
            return Ok(value(digits, 10)? * known?);
        }
    }
    Ok(value(number, 10)? * 512)
}

fn missing(program: &str, path: &str, why: &str) -> CmdOutput {
    FakeDevice::out(1, "", &format!("{program}: {path}: {why}\n"))
}

pub(super) fn run(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        // Before the first unlock the storage is an empty folder that nobody may write to
        // (Android 17 emulator with a PIN, 2026-12-23).
        ["ls", "-1a", STORAGE_ROOT] if dev.storage_is_gone() => {
            missing("ls", STORAGE_ROOT, "Transport endpoint is not connected")
        }
        ["ls", "-1a", STORAGE_ROOT] if dev.is_locked() => FakeDevice::out(0, ".\n..\n", ""),
        ["find", STORAGE_ROOT, "-mindepth", ..] if dev.storage_is_gone() => {
            missing("find", STORAGE_ROOT, "Transport endpoint is not connected")
        }
        ["find", STORAGE_ROOT, "-mindepth", ..] if dev.is_locked() => FakeDevice::out(0, "", ""),
        ["du", "-s", "-k", STORAGE_ROOT] if dev.is_locked() => {
            FakeDevice::out(0, format!("0\t{STORAGE_ROOT}\n"), "")
        }
        ["df", "-k", STORAGE_ROOT] if dev.is_locked() => FakeDevice::out(
            0,
            "Filesystem 1K-blocks Used Available Use% Mounted on\ntmpfs 2004252 0 2004252 0% /storage\n",
            "",
        ),
        ["sha256sum", path] => match dev.file(path) {
            Some((data, _)) => FakeDevice::out(0, format!("{}  {path}\n", sha256(&data)), ""),
            None => missing("sha256sum", path, NOT_FOUND),
        },
        ["mkdir", "-p", dir] if dev.is_locked() && dir.starts_with(STORAGE_ROOT) => {
            missing("mkdir", dir, "Permission denied")
        }
        ["ls", "-1a", dir] => {
            let st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("ls", dir, why)),
            };
            let below = format!("{real}/");
            // Recorded: Android 9 shows both for the shared storage, 12 to 17 do not (since 11
            // the storage is Android's own file system).
            let dots = dev.info.sdk < 30 || !dir.starts_with(STORAGE_ROOT);
            let mut s = String::from(if dots { ".\n..\n" } else { "" });
            for (p, _) in st.fs.under(&real) {
                if let Some(name) = p.strip_prefix(&below).filter(|n| !n.contains('/')) {
                    s.push_str(name);
                    s.push('\n');
                }
            }
            FakeDevice::out(0, s, "")
        }
        ["find", dir, "-mindepth", "1", "-maxdepth", "1", "-print0"] => {
            let st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("find", dir, why)),
            };
            let below = format!("{real}/");
            let names = st
                .fs
                .under(&real)
                .filter_map(|(p, _)| p.strip_prefix(&below));
            let names = names.filter(|n| !n.contains('/'));
            FakeDevice::out(
                0,
                names.map(|n| format!("{dir}/{n}\0")).collect::<String>(),
                "",
            )
        }
        // A path that is not there is an error; the others are still measured.
        ["du", "-s", "-k", paths @ ..] => {
            let st = dev.state.lock().unwrap();
            let (mut s, mut errors) = (String::new(), String::new());
            for p in paths {
                let real = match st.fs.look(p) {
                    Ok((real, _)) => real,
                    Err(why) => {
                        errors.push_str(&format!("du: {p}: {why}\n"));
                        continue;
                    }
                };
                let bytes: u64 = st
                    .fs
                    .under(&real)
                    .map(|(_, n)| match n {
                        Node::File { data, .. } => data.len() as u64,
                        _ => 0,
                    })
                    .sum();
                s.push_str(&format!("{}\t{p}\n", bytes.div_ceil(1024)));
            }
            FakeDevice::out(i32::from(!errors.is_empty()), s, &errors)
        }
        ["df", "-k", path] => {
            let st = dev.state.lock().unwrap();
            FakeDevice::out(
                0,
                format!(
                    "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/fuse 64000000 1000 {} 1% {path}\n",
                    st.free_kb
                ),
                "",
            )
        }
        [
            "find",
            dir,
            "-type",
            "f",
            "-exec",
            "stat",
            "-c",
            STAT_FORMAT,
            "{}",
            "+",
        ] => {
            let mut st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("find", dir, why)),
            };
            let vanishes = st
                .faults
                .vanishes
                .take_if(|p| p.starts_with(&format!("{real}/")));
            let gone_after = st
                .faults
                .gone_after_listing
                .take_if(|p| p.starts_with(&format!("{real}/")));
            let also = st.faults.find_says.take();
            let mut s = String::new();
            for (p, n) in st.fs.under(&real) {
                if let Node::File { data, mtime } = n {
                    if vanishes.as_ref() == Some(p) {
                        continue;
                    }
                    // `find` prints the folder as it was asked for, and adb hands over a
                    // name that is no valid text changed.
                    let below = shown_name(&p[real.len()..], p, &st.faults.raw_names);
                    let size = st.faults.old_sizes.get(p).copied();
                    let size = size.unwrap_or(data.len() as u64);
                    s.push_str(&format!("{size} {mtime} {dir}{below}//\n"));
                }
            }
            if let Some(gone) = gone_after {
                st.fs.remove(&gone);
            }
            let mut why = String::new();
            if let Some(gone) = vanishes {
                st.fs.remove(&gone);
                why.push_str(&format!("stat: '{gone}': No such file or directory\n"));
            }
            why.push_str(&also.unwrap_or_default());
            FakeDevice::out(i32::from(!why.is_empty()), s, &why)
        }
        [
            "find",
            dir,
            "-type",
            "l",
            "-size",
            size,
            "-exec",
            "sh",
            "-c",
            script,
            "sh",
            "{}",
            "+",
        ] if *script == READ_LINKS_SCRIPT => {
            let more_than = match more_bytes_than(size, dev.info.sdk) {
                Ok(bytes) => bytes,
                Err(why) => return Some(FakeDevice::out(1, "", &why)),
            };
            let mut st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("find", dir, why)),
            };
            let mut links = String::new();
            let mut gone = Vec::new();
            for (path, node) in st.fs.under(&real) {
                if let Node::Link { target, mtime } = node {
                    if target.len() as u64 > more_than {
                        let below = &path[real.len()..];
                        links.push_str(&format!("{mtime}\0{dir}{below}\0"));
                        // `find` goes on with the next batch of links after a script that failed.
                        if st.faults.vanishing_links.contains(path) {
                            gone.push(path.clone());
                        } else {
                            links.push_str(&format!("{target}\0\0"));
                        }
                    }
                }
            }
            for path in &gone {
                st.fs.remove(path);
            }
            FakeDevice::out(i32::from(!gone.is_empty()), links, "")
        }
        ["find", dir, "-type", "d", "-print0"] => {
            let st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("find", dir, why)),
            };
            let folders = st
                .fs
                .under(&real)
                .filter(|(_, n)| matches!(n, Node::Dir { .. }));
            let paths = folders.map(|(p, _)| format!("{dir}{}\0", &p[real.len()..]));
            FakeDevice::out(0, paths.collect::<String>(), "")
        }
        ["sh", "-c", script, "sh", files @ ..] if *script == READ_SIZES_SCRIPT => {
            let st = dev.state.lock().unwrap();
            let sizes = files.iter().map(|path| match st.fs.look(path) {
                Ok((_, Node::File { data, .. })) => format!("{}\n", data.len()),
                _ => "missing\n".into(),
            });
            FakeDevice::out(0, sizes.collect::<String>(), "")
        }
        ["sh", "-c", script, "sh", folder, files @ ..] if *script == CAN_OPEN_SCRIPT => {
            let st = dev.state.lock().unwrap();
            let opens = files.iter().map(|path| {
                let path = format!("{folder}/{}", path.trim_start_matches("./"));
                match st.fs.look(&path) {
                    Ok((real, Node::File { .. })) if !st.faults.unopenable.contains(&real) => {
                        "yes\n"
                    }
                    _ => "no\n",
                }
            });
            FakeDevice::out(0, opens.collect::<String>(), "")
        }
        ["mkdir", "-p", dir] if dev.takes_no_new_files() && dir.starts_with(STORAGE_ROOT) => {
            missing("mkdir", dir, "Operation not permitted")
        }
        ["mkdir", "-p", dir] => {
            let made = {
                let mut st = dev.state.lock().unwrap();
                match st.fs.look(dir) {
                    Ok((_, Node::Dir { .. })) => Ok(()),
                    Ok(_) => Err("File exists"),
                    Err(NOT_FOUND) => st.fs.put(dir, Node::Dir { mtime: 0 }),
                    Err(why) => Err(why),
                }
            };
            if let Err(why) = made {
                return Some(missing("mkdir", dir, why));
            }
            packages::after_mkdir(dev, dir);
            FakeDevice::out(0, "", "")
        }
        _ => return None,
    };
    Some(out)
}

/// `below`, the end of `path`, as adb hands it over: each name that is no valid text (see
/// `FakeDevice::name_is_no_text`) with its bytes read as text.
fn shown_name(below: &str, path: &str, raw_names: &BTreeMap<String, Vec<u8>>) -> String {
    let start = path.len() - below.len();
    let mut shown = String::new();
    let mut at = start;
    for (i, name) in below.split('/').enumerate() {
        if i > 0 {
            shown.push('/');
            at += 1;
        }
        at += name.len();
        match raw_names.get(&path[..at]) {
            Some(raw) => shown.push_str(&String::from_utf8_lossy(raw)),
            None => shown.push_str(name),
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;
    use crate::device::cmd::Cmd;
    use crate::model::phone::RootMode;

    const R: &str = "/storage/emulated/0";

    #[test]
    fn ls_du_df_and_listing() {
        let d = FakeDevice::android(34);
        d.put_file(
            &format!("{R}/DCIM/Camera/a.jpg"),
            &[0u8; 2048],
            1_600_000_000,
        );
        d.put_file(&format!("{R}/Download/b c.pdf"), b"pdf", 1_600_000_001);
        let ls = d.run(&Cmd::new("ls").args(["-1a", R])).unwrap().text();
        assert_eq!(ls, "Android\nDCIM\nDownload\n");
        let ls = Cmd::new("ls").args(["-1a", R]);
        let old = FakeDevice::android(28).run(&ls).unwrap().text();
        assert_eq!(old, ".\n..\nAndroid\n");
        let du = d
            .run(&Cmd::new("du").args(["-s", "-k", &format!("{R}/DCIM")]))
            .unwrap()
            .text();
        assert_eq!(du, format!("2\t{R}/DCIM\n"));
        d.set_free_kb(5000);
        let df = d.run(&Cmd::new("df").args(["-k", R])).unwrap().text();
        assert!(df.lines().nth(1).unwrap().contains(" 5000 "));
        let find = Cmd::new("find").args([
            &format!("{R}/Download"),
            "-type",
            "f",
            "-exec",
            "stat",
            "-c",
            STAT_FORMAT,
            "{}",
            "+",
        ]);
        assert_eq!(
            d.run(&find).unwrap().text(),
            format!("3 1600000001 {R}/Download/b c.pdf//\n")
        );
    }

    #[test]
    fn find_reads_a_size_the_way_its_android_version_does() {
        for sdk in [28, 29] {
            let d = FakeDevice::android(sdk).with_root(RootMode::Adbd);
            for bytes in [95, 96, 99, 100, 512, 513] {
                d.put_link(&format!("/data/l/{bytes}"), &"t".repeat(bytes));
            }
            let found = |size: &str| {
                let args = ["/data/l", "-type", "l", "-size", size, "-exec", "sh", "-c"];
                let find = Cmd::new("find").args(args);
                let out = d
                    .run(&find.args([READ_LINKS_SCRIPT, "sh", "{}", "+"]))
                    .unwrap();
                (out.code, out.text().matches("/data/l/").count(), out.stderr)
            };
            assert_eq!(found("+0x5f"), (0, 5, String::new()), "{sdk}");
            assert_eq!(found("+1"), (0, 1, String::new()), "{sdk}");
            for (size, count) in [("+99c", 3), ("+48w", 4), ("+1b", 1)] {
                let want = if sdk == 28 {
                    (1, 0, format!("find: not integer: {}\n", &size[1..]))
                } else {
                    (0, count, String::new())
                };
                assert_eq!(found(size), want, "{sdk}");
            }
        }
    }

    #[test]
    fn a_missing_path_is_an_error_and_the_others_are_still_measured() {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{R}/DCIM/a.jpg"), &[0u8; 2048], 1);
        let run = |program: &str, args: &[&str]| {
            d.run(&Cmd::new(program).args(args.iter().copied()))
                .unwrap()
        };
        let (dcim, none) = (format!("{R}/DCIM"), format!("{R}/None"));
        let out = run("du", &["-s", "-k", &none, &dcim]);
        assert_eq!((out.code, out.text()), (1, format!("2\t{dcim}\n")));
        assert!(out.stderr.contains(&format!("{none}: No such file")));
        assert_eq!(run("ls", &["-1a", &none]).code, 1);
        // The folder is found whatever its case; `ls` shows the names as they were written.
        let out = run("ls", &["-1a", &format!("{R}/dcim")]);
        assert_eq!((out.code, out.text().as_str()), (0, "a.jpg\n"));
        assert_eq!(run("mkdir", &["-p", &format!("{dcim}/A.jpg")]).code, 1);
        assert_eq!(run("mkdir", &["-p", &format!("{dcim}/b/c")]).code, 0);
        assert!(d.exists(&format!("{dcim}/b/c")));
    }

    #[test]
    fn host_dir_round_trip() {
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("DCIM/Camera")).unwrap();
        let f = src.path().join("DCIM/Camera/a.jpg");
        std::fs::write(&f, b"a").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();
        let d = FakeDevice::from_dir(src.path(), 34).unwrap();
        assert_eq!(
            d.file(&format!("{R}/DCIM/Camera/a.jpg")),
            Some((b"a".to_vec(), 1_600_000_000))
        );
        let out = tempfile::tempdir().unwrap();
        d.dump_to_dir(out.path()).unwrap();
        let m = std::fs::metadata(out.path().join("DCIM/Camera/a.jpg"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            m.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            1_600_000_000
        );
    }
}

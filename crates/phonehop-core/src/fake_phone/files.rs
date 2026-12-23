//! Fake phone: its files, and the commands that list and measure them. `tar` is in tar.rs.

use super::tree::{Last, NOT_FOUND, Node};
use super::{FakeDevice, packages};
use crate::category::phone_tar::READ_SIZES_SCRIPT;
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
                mtime: 0,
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

    /// Removes `path` and everything under it.
    pub(super) fn remove_tree(&self, path: &str) {
        let mut st = self.state.lock().unwrap();
        if let Ok(place) = st.fs.walk(path, Last::Keep) {
            st.fs.remove(&place.path);
        }
    }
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
        ["du", "-s", "-k", STORAGE_ROOT] if dev.is_locked() => {
            FakeDevice::out(0, format!("0\t{STORAGE_ROOT}\n"), "")
        }
        ["df", "-k", STORAGE_ROOT] if dev.is_locked() => FakeDevice::out(
            0,
            "Filesystem 1K-blocks Used Available Use% Mounted on\ntmpfs 2004252 0 2004252 0% /storage\n",
            "",
        ),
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
            "%s %Y %n",
            "{}",
            "+",
        ] => {
            let st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("find", dir, why)),
            };
            let mut s = String::new();
            for (p, n) in st.fs.under(&real) {
                if let Node::File { data, mtime } = n {
                    // `find` prints the folder as it was asked for.
                    let below = &p[real.len()..];
                    let size = st.faults.old_sizes.get(p).copied();
                    let size = size.unwrap_or(data.len() as u64);
                    s.push_str(&format!("{size} {mtime} {dir}{below}\n"));
                }
            }
            FakeDevice::out(0, s, "")
        }
        ["find", dir, "-type", "d"] => {
            let st = dev.state.lock().unwrap();
            let real = match st.fs.look(dir) {
                Ok((real, _)) => real,
                Err(why) => return Some(missing("find", dir, why)),
            };
            let folders = st
                .fs
                .under(&real)
                .filter(|(_, n)| matches!(n, Node::Dir { .. }));
            let lines = folders.map(|(p, _)| format!("{dir}{}\n", &p[real.len()..]));
            FakeDevice::out(0, lines.collect::<String>(), "")
        }
        ["sh", "-c", script, "sh", files @ ..] if *script == READ_SIZES_SCRIPT => {
            let st = dev.state.lock().unwrap();
            let sizes = files.iter().map(|path| match st.fs.look(path) {
                Ok((_, Node::File { data, .. })) => format!("{}\n", data.len()),
                _ => "missing\n".into(),
            });
            FakeDevice::out(0, sizes.collect::<String>(), "")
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;
    use crate::device::cmd::Cmd;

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
            "%s %Y %n",
            "{}",
            "+",
        ]);
        assert_eq!(
            d.run(&find).unwrap().text(),
            format!("3 1600000001 {R}/Download/b c.pdf\n")
        );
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

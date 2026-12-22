//! Fake phone: its files, and the commands that list, measure, pack and unpack them.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use super::{FakeDevice, packages};
use crate::device::{CmdOutput, STORAGE_ROOT, SinkStream, SourceStream};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Dir { mtime: u64 },
    File { data: Vec<u8>, mtime: u64 },
    Link { target: String, mtime: u64 },
}

/// mtime of a file tar was still writing when the stream broke (tar sets the real one last).
pub const PARTIAL_MTIME: u64 = 1_900_000_000;

fn parent(p: &str) -> Option<&str> {
    p.rfind('/').filter(|&i| i > 0).map(|i| &p[..i])
}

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
    pub fn file(&self, path: &str) -> Option<(Vec<u8>, u64)> {
        match self.state.lock().unwrap().fs.get(path) {
            Some(Node::File { data, mtime }) => Some((data.clone(), *mtime)),
            _ => None,
        }
    }
    pub fn exists(&self, path: &str) -> bool {
        self.state.lock().unwrap().fs.contains_key(path)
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
        for (path, node) in &st.fs {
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
        let mut st = self.state.lock().unwrap();
        let mut p = path;
        while let Some(par) = parent(p) {
            st.fs
                .entry(par.to_string())
                .or_insert(Node::Dir { mtime: 0 });
            p = par;
        }
        st.fs.insert(path.to_string(), node);
    }

    fn under<'a>(fs: &'a BTreeMap<String, Node>, base: &str) -> Vec<(&'a String, &'a Node)> {
        let prefix = format!("{base}/");
        fs.iter()
            .filter(|(p, _)| p.as_str() == base || p.starts_with(&prefix))
            .collect()
    }

    /// `path` and every path below it.
    pub(super) fn paths_under(&self, path: &str) -> Vec<String> {
        let st = self.state.lock().unwrap();
        Self::under(&st.fs, path)
            .into_iter()
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// Removes `path` and everything under it.
    pub(super) fn remove_tree(&self, path: &str) {
        let prefix = format!("{path}/");
        self.state
            .lock()
            .unwrap()
            .fs
            .retain(|p, _| p != path && !p.starts_with(&prefix));
    }

    /// Like toybox `tar -c -C root names…`: entry names keep a leading `./` if the name has
    /// one. Missing names are left out; the bool says whether one was missing.
    fn tar_names(&self, root: &str, names: &[&str], skips: &[String]) -> (Vec<u8>, bool) {
        let st = self.state.lock().unwrap();
        let mut b = tar::Builder::new(Vec::new());
        let mut missing = false;
        for name in names {
            let (dot, name) = match name.strip_prefix("./") {
                Some(n) => ("./", n),
                None => ("", *name),
            };
            let base = format!("{root}/{name}");
            if !st.fs.contains_key(&base) {
                missing = true;
                continue;
            }
            for (path, node) in Self::under(&st.fs, &base) {
                let rel = format!("{dot}{}", &path[root.len() + 1..]);
                let rel = rel.as_str();
                if skips.iter().any(|s| match s.strip_suffix("/*") {
                    Some(dir) => rel.starts_with(&format!("{dir}/")),
                    None => rel == s || rel.starts_with(&format!("{s}/")),
                }) {
                    continue;
                }
                let mut h = tar::Header::new_gnu();
                match node {
                    Node::Dir { mtime } => {
                        h.set_entry_type(tar::EntryType::Directory);
                        h.set_size(0);
                        h.set_mode(0o771);
                        h.set_mtime(*mtime);
                        b.append_data(&mut h, rel, std::io::empty()).unwrap();
                    }
                    Node::File { data, mtime } => {
                        h.set_entry_type(tar::EntryType::Regular);
                        h.set_size(data.len() as u64);
                        h.set_mode(0o660);
                        h.set_mtime(*mtime);
                        b.append_data(&mut h, rel, data.as_slice()).unwrap();
                    }
                    Node::Link { target, mtime } => {
                        h.set_entry_type(tar::EntryType::Symlink);
                        h.set_size(0);
                        h.set_mode(0o777);
                        h.set_mtime(*mtime);
                        b.append_link(&mut h, rel, target).unwrap();
                    }
                }
            }
        }
        (b.into_inner().unwrap(), missing)
    }

    fn untar(&self, root: &str, bytes: Vec<u8>) -> CmdOutput {
        let mut ar = tar::Archive::new(Cursor::new(bytes));
        let entries = match ar.entries() {
            Ok(e) => e,
            Err(e) => return Self::out(1, "", &e.to_string()),
        };
        for entry in entries {
            let mut e = match entry {
                Ok(e) => e,
                Err(e) => return Self::out(1, "", &e.to_string()),
            };
            let rel = e
                .path()
                .unwrap()
                .to_string_lossy()
                .trim_end_matches('/')
                .to_string();
            let full = format!("{root}/{rel}");
            let mtime = e.header().mtime().unwrap_or(0);
            match e.header().entry_type() {
                tar::EntryType::Directory => self.put_dir(&full, mtime),
                tar::EntryType::Symlink => {
                    let t = e
                        .link_name()
                        .unwrap()
                        .unwrap()
                        .to_string_lossy()
                        .to_string();
                    self.insert(&full, Node::Link { target: t, mtime });
                }
                _ => {
                    let mut data = Vec::new();
                    e.read_to_end(&mut data).unwrap();
                    if (data.len() as u64) < e.size() {
                        // Input ended inside this file: tar leaves it cut short, stamped "now".
                        self.put_file(&full, &data, PARTIAL_MTIME);
                        return Self::out(1, "", "tar: short read");
                    }
                    self.put_file(&full, &data, mtime);
                }
            }
        }
        Self::out(0, "", "")
    }
}

pub(super) fn run(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        ["ls", "-1a", dir] => {
            let st = dev.state.lock().unwrap();
            if !st.fs.contains_key(*dir) {
                return Some(FakeDevice::out(1, "", "No such file or directory"));
            }
            let prefix = format!("{dir}/");
            let mut s = String::from(".\n..\n");
            for p in st.fs.keys() {
                if let Some(rest) = p.strip_prefix(&prefix) {
                    if !rest.contains('/') {
                        s.push_str(rest);
                        s.push('\n');
                    }
                }
            }
            FakeDevice::out(0, s, "")
        }
        ["du", "-s", "-k", paths @ ..] => {
            let st = dev.state.lock().unwrap();
            let mut s = String::new();
            for p in paths {
                let bytes: u64 = FakeDevice::under(&st.fs, p)
                    .iter()
                    .map(|(_, n)| match n {
                        Node::File { data, .. } => data.len() as u64,
                        _ => 0,
                    })
                    .sum();
                s.push_str(&format!("{}\t{p}\n", bytes.div_ceil(1024)));
            }
            FakeDevice::out(0, s, "")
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
            if !st.fs.contains_key(*dir) {
                return Some(FakeDevice::out(1, "", "No such file or directory"));
            }
            let mut s = String::new();
            for (p, n) in FakeDevice::under(&st.fs, dir) {
                if let Node::File { data, mtime } = n {
                    s.push_str(&format!("{} {mtime} {p}\n", data.len()));
                }
            }
            FakeDevice::out(0, s, "")
        }
        ["mkdir", "-p", dir] => {
            dev.put_dir(dir, 0);
            packages::after_mkdir(dev, dir);
            FakeDevice::out(0, "", "")
        }
        _ => return None,
    };
    Some(out)
}

/// `tar -c`.
pub(super) fn read_stream(dev: &FakeDevice, a: &[&str]) -> Box<dyn SourceStream> {
    let (a, skips) = take_excludes(a);
    if !skips.is_empty() && dev.state.lock().unwrap().faults.no_tar_exclude {
        return Box::new(FakeSource {
            data: Cursor::new(Vec::new()),
            code: 1,
        });
    }
    let tar_exit = dev.state.lock().unwrap().faults.tar_exit;
    let (bytes, code) = match a.as_slice() {
        // Real tar reads an operand starting with `-` as options and fails.
        ["tar", "-c", "-f", "-", "-C", _, names @ ..]
            if names.iter().any(|n| n.starts_with('-')) =>
        {
            (Vec::new(), 1)
        }
        ["tar", "-c", "-f", "-", "-C", root, names @ ..] if !names.is_empty() => {
            let (bytes, missing) = dev.tar_names(root, names, &skips);
            (bytes, if missing { 2 } else { tar_exit })
        }
        _ => (Vec::new(), 127),
    };
    Box::new(FakeSource {
        data: Cursor::new(bytes),
        code,
    })
}

/// `tar -x`, and a command nobody knows.
pub(super) fn write_stream(dev: &FakeDevice, a: &[&str]) -> Box<dyn SinkStream> {
    let root = match a {
        ["tar", "-x", "-f", "-", "-C", root] => Some(root.to_string()),
        _ => None,
    };
    let (cut_at, exit) = {
        let mut st = dev.state.lock().unwrap();
        (
            st.faults.cut_restore_after.pop_front(),
            st.faults.restore_exit.take(),
        )
    };
    Box::new(FakeSink {
        dev: dev.clone(),
        root,
        buf: Vec::new(),
        cut_at,
        cut: false,
        exit,
    })
}

/// Splits `--exclude PATTERN` pairs off a tar command. Phones match the pattern anchored,
/// with everything below it (toybox 0.8.12 and 0.8.14, checked 2026-12-22). `[ab]` there
/// also matches other names, so an unescaped wildcard in a test is a bug.
fn take_excludes<'a>(argv: &[&'a str]) -> (Vec<&'a str>, Vec<String>) {
    let (mut rest, mut skips) = (Vec::new(), Vec::new());
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        if argv[0] != "tar" || *a != "--exclude" {
            rest.push(*a);
            continue;
        }
        let mut literal = String::new();
        let mut chars = it.next().expect("--exclude needs a pattern").chars();
        while let Some(c) = chars.next() {
            match c {
                // A closing `/*` is everything below the folder, dot files too, not the folder.
                '*' if literal.ends_with('/') && chars.as_str().is_empty() => literal.push(c),
                '\\' => literal.extend(chars.next()),
                '*' | '?' | '[' => panic!("a wildcard was sent to the phone's tar: {argv:?}"),
                c => literal.push(c),
            }
        }
        skips.push(literal);
    }
    (rest, skips)
}

struct FakeSource {
    data: Cursor<Vec<u8>>,
    code: i32,
}

impl Read for FakeSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.data.read(buf)
    }
}

impl SourceStream for FakeSource {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        Ok(FakeDevice::out(
            self.code,
            "",
            if self.code == 0 { "" } else { "tar: failed" },
        ))
    }
}

struct FakeSink {
    dev: FakeDevice,
    root: Option<String>,
    buf: Vec<u8>,
    cut_at: Option<usize>,
    cut: bool,
    exit: Option<i32>,
}

impl Write for FakeSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if let Some(limit) = self.cut_at {
            let room = limit.saturating_sub(self.buf.len());
            if room == 0 {
                self.cut = true;
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            let n = room.min(b.len());
            self.buf.extend_from_slice(&b[..n]);
            return Ok(n);
        }
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for FakeSink {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        if self.cut {
            let exit = self.exit;
            if let Some(root) = &self.root {
                self.dev.untar(root, self.buf);
            }
            // With `fail_next_restore_exit` too, tar itself gave up mid-file: the phone stays.
            if let Some(code) = exit {
                return Ok(FakeDevice::out(code, "", "tar: write error"));
            }
            return Err(Error::DeviceGone(self.dev.info.serial.clone()));
        }
        match &self.root {
            Some(root) => {
                let mut out = self.dev.untar(root, self.buf);
                if let Some(code) = self.exit {
                    out.code = code;
                    out.stderr = "tar: had errors".into();
                }
                Ok(out)
            }
            None => Ok(FakeDevice::out(127, "", "fake: unknown command")),
        }
    }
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
        assert_eq!(ls, ".\n..\nDCIM\nDownload\n");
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
    fn tar_create_then_extract_keeps_content_and_mtime() {
        let src = FakeDevice::android(34);
        src.put_file(&format!("{R}/DCIM/x/y.jpg"), b"jpeg", 1_577_934_245);
        let mut s = src
            .read_stream(&Cmd::new("tar").args(["-c", "-f", "-", "-C", R, "DCIM"]))
            .unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        assert_eq!(s.finish().unwrap().code, 0);

        let dst = FakeDevice::android(34);
        let mut w = dst
            .write_stream(&Cmd::new("tar").args(["-x", "-f", "-", "-C", R]))
            .unwrap();
        w.write_all(&bytes).unwrap();
        assert_eq!(w.finish().unwrap().code, 0);
        assert_eq!(
            dst.file(&format!("{R}/DCIM/x/y.jpg")),
            Some((b"jpeg".to_vec(), 1_577_934_245))
        );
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

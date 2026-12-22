//! In-memory phone for tests. Interprets the exact commands phonehop sends.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, Device, STORAGE_ROOT, SinkStream, SourceStream};
use crate::model::phone::{DeviceInfo, RootMode};
use crate::{Error, Result};

mod packages;
mod system;

pub use packages::{FakeApp, apk_dir};
pub use system::FakeWifi;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Dir { mtime: u64 },
    File { data: Vec<u8>, mtime: u64 },
    Link { target: String, mtime: u64 },
}

#[derive(Debug)]
struct State {
    fs: BTreeMap<String, Node>,
    log: Vec<String>,
    free_kb: u64,
    gone_for: u32,
    stream_gone_for: u32,
    /// (command line, how often the phone is gone when it is sent)
    gone_on: Option<(String, u32)>,
    cut_restore_after: std::collections::VecDeque<usize>,
    restore_exit: Option<i32>,
    fail_next_run: Option<(i32, String)>,
    stays_gone: bool,
    /// An old toybox: its tar does not know `--exclude`.
    no_tar_exclude: bool,
    /// Exit code of every `tar -c` that finds its folder.
    tar_exit: i32,
    sys: system::SysState,
    pkg: packages::PkgState,
}

#[derive(Debug, Clone)]
pub struct FakeDevice {
    info: DeviceInfo,
    state: Arc<Mutex<State>>,
}

fn release_for(sdk: u32) -> &'static str {
    match sdk {
        28 => "9",
        29 => "10",
        30 => "11",
        31 | 32 => "12",
        33 => "13",
        34 => "14",
        35 => "15",
        _ => "16",
    }
}

/// mtime of a file tar was still writing when the stream broke (tar sets the real one last).
pub const PARTIAL_MTIME: u64 = 1_900_000_000;

fn parent(p: &str) -> Option<&str> {
    p.rfind('/').filter(|&i| i > 0).map(|i| &p[..i])
}

impl FakeDevice {
    pub fn android(sdk: u32) -> Self {
        let info = DeviceInfo {
            serial: "FAKE01".into(),
            model: "Pixel 7".into(),
            manufacturer: "Google".into(),
            android_release: release_for(sdk).into(),
            sdk,
            abi: "arm64-v8a".into(),
            root: RootMode::None,
        };
        let d = FakeDevice {
            info,
            state: Arc::new(Mutex::new(State {
                fs: BTreeMap::new(),
                log: Vec::new(),
                free_kb: 50_000_000,
                gone_for: 0,
                stream_gone_for: 0,
                gone_on: None,
                cut_restore_after: Default::default(),
                restore_exit: None,
                fail_next_run: None,
                stays_gone: false,
                no_tar_exclude: false,
                tar_exit: 0,
                sys: Default::default(),
                pkg: Default::default(),
            })),
        };
        d.put_dir(STORAGE_ROOT, 0);
        d
    }

    pub fn with_root(mut self, mode: RootMode) -> Self {
        self.info.root = mode;
        self
    }

    pub fn with_serial(mut self, serial: &str) -> Self {
        self.info.serial = serial.into();
        self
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
    pub fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }
    /// Behaves like a phone whose tar has no `--exclude`.
    pub fn no_tar_exclude(&self) {
        self.state.lock().unwrap().no_tar_exclude = true;
    }
    pub fn set_tar_exit(&self, code: i32) {
        self.state.lock().unwrap().tar_exit = code;
    }
    pub fn set_free_kb(&self, kb: u64) {
        self.state.lock().unwrap().free_kb = kb;
    }
    pub fn disconnect_next(&self, calls: u32) {
        self.state.lock().unwrap().gone_for = calls;
    }
    /// Like `disconnect_next`, but only streams fail (short commands still work).
    pub fn disconnect_next_stream(&self, streams: u32) {
        self.state.lock().unwrap().stream_gone_for = streams;
    }

    /// The phone is gone the next `times` times exactly this command is sent.
    pub fn disconnect_on(&self, command: &str, times: u32) {
        self.state.lock().unwrap().gone_on = Some((command.into(), times));
    }

    /// After a disconnect the phone does not come back within the wait.
    pub fn stay_gone(&self) {
        self.state.lock().unwrap().stays_gone = true;
    }

    /// The phone is back (after `stay_gone` / a disconnect).
    pub fn come_back(&self) {
        let mut st = self.state.lock().unwrap();
        st.stays_gone = false;
        st.gone_for = 0;
        st.stream_gone_for = 0;
    }

    /// The next short command fails with this exit code and stderr, and prints nothing.
    pub fn fail_next_run(&self, code: i32, stderr: &str) {
        self.state.lock().unwrap().fail_next_run = Some((code, stderr.into()));
    }

    /// The next `tar -x` stream takes `bytes` bytes, then the phone drops off: tar has
    /// extracted what arrived, and a file it was writing stays behind, cut short.
    /// Calls queue up: the second one applies to the stream after.
    pub fn cut_next_restore_after(&self, bytes: usize) {
        self.state
            .lock()
            .unwrap()
            .cut_restore_after
            .push_back(bytes);
    }

    /// The next `tar -x` extracts everything, then exits with `code` (like a bad entry).
    /// Together with `cut_next_restore_after`, tar stops at that byte (the file it was
    /// writing stays cut short) and exits with `code`; the phone stays connected.
    pub fn fail_next_restore_exit(&self, code: i32) {
        self.state.lock().unwrap().restore_exit = Some(code);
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

    fn enter_stream(&self, cmd: &Cmd) -> Result<()> {
        {
            let mut st = self.state.lock().unwrap();
            if st.stream_gone_for > 0 {
                st.stream_gone_for -= 1;
                st.log.push(cmd.render_for(self.info.root));
                return Err(Error::DeviceGone(self.info.serial.clone()));
            }
        }
        self.enter(cmd)
    }

    /// Records the command and simulates a disconnect if one is pending.
    fn enter(&self, cmd: &Cmd) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        let line = cmd.render_for(self.info.root);
        st.log.push(line.clone());
        if let Some((on, times)) = st.gone_on.as_mut() {
            if *on == line && *times > 0 {
                *times -= 1;
                return Err(Error::DeviceGone(self.info.serial.clone()));
            }
        }
        if st.gone_for > 0 {
            st.gone_for -= 1;
            return Err(Error::DeviceGone(self.info.serial.clone()));
        }
        Ok(())
    }

    fn out(code: i32, stdout: impl Into<Vec<u8>>, stderr: &str) -> CmdOutput {
        CmdOutput {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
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

    fn getprop(&self) -> String {
        let i = &self.info;
        format!(
            "[ro.product.model]: [{}]\n[ro.product.manufacturer]: [{}]\n[ro.build.version.release]: [{}]\n[ro.build.version.sdk]: [{}]\n[ro.product.cpu.abi]: [{}]\n",
            i.model, i.manufacturer, i.android_release, i.sdk, i.abi
        )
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

impl Device for FakeDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn run(&self, cmd: &Cmd) -> Result<CmdOutput> {
        self.enter(cmd)?;
        if let Some((code, stderr)) = self.state.lock().unwrap().fail_next_run.take() {
            return Ok(Self::out(code, "", &stderr));
        }
        if cmd.is_root() && self.info.root == RootMode::None {
            return Ok(Self::out(1, "", "su: not found"));
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        if a.starts_with(&["pm", "install-commit"]) {
            self.commit_wait()?;
        }
        let out = match a.as_slice() {
            ["getprop"] => Self::out(0, self.getprop(), ""),
            ["id"] if self.info.root == RootMode::Adbd => {
                Self::out(0, "uid=0(root) gid=0(root)\n", "")
            }
            ["id"] => Self::out(0, "uid=2000(shell) gid=2000(shell)\n", ""),
            ["ls", "-1a", dir] => {
                let st = self.state.lock().unwrap();
                if !st.fs.contains_key(*dir) {
                    return Ok(Self::out(1, "", "No such file or directory"));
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
                Self::out(0, s, "")
            }
            ["du", "-s", "-k", paths @ ..] => {
                let st = self.state.lock().unwrap();
                let mut s = String::new();
                for p in paths {
                    let bytes: u64 = Self::under(&st.fs, p)
                        .iter()
                        .map(|(_, n)| match n {
                            Node::File { data, .. } => data.len() as u64,
                            _ => 0,
                        })
                        .sum();
                    s.push_str(&format!("{}\t{p}\n", bytes.div_ceil(1024)));
                }
                Self::out(0, s, "")
            }
            ["df", "-k", path] => {
                let st = self.state.lock().unwrap();
                Self::out(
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
                let st = self.state.lock().unwrap();
                if !st.fs.contains_key(*dir) {
                    return Ok(Self::out(1, "", "No such file or directory"));
                }
                let mut s = String::new();
                for (p, n) in Self::under(&st.fs, dir) {
                    if let Node::File { data, mtime } = n {
                        s.push_str(&format!("{} {mtime} {p}\n", data.len()));
                    }
                }
                Self::out(0, s, "")
            }
            ["mkdir", "-p", dir] => {
                self.put_dir(dir, 0);
                packages::after_mkdir(self, dir);
                Self::out(0, "", "")
            }
            // Spike 2026-12-21: API 28 throws for scan_volume but still exits 0; 29/30 untested.
            // `content` reports the error with System.err + printStackTrace, so it lands on stderr.
            ["content", "call", ..] if self.info.sdk < 31 => Self::out(
                0,
                "",
                "Error while accessing provider:media\njava.lang.UnsupportedOperationException: Unsupported call: scan_volume\n",
            ),
            ["content", "call", ..] | ["am", "broadcast", ..] | ["sh", "-c", _] => {
                Self::out(0, "", "")
            }
            _ => match system::run(self, cmd, &a).or_else(|| packages::run(self, cmd, &a)) {
                Some(o) => o,
                None => Self::out(127, "", "fake: unknown command"),
            },
        };
        Ok(out)
    }

    fn read_stream(&self, cmd: &Cmd) -> Result<Box<dyn SourceStream>> {
        self.enter_stream(cmd)?;
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        let (a, skips) = take_excludes(&a);
        if !skips.is_empty() && self.state.lock().unwrap().no_tar_exclude {
            return Ok(Box::new(FakeSource {
                data: Cursor::new(Vec::new()),
                code: 1,
            }));
        }
        let tar_exit = self.state.lock().unwrap().tar_exit;
        let (bytes, code) = match a.as_slice() {
            // Real tar reads an operand starting with `-` as options and fails.
            ["tar", "-c", "-f", "-", "-C", _, names @ ..]
                if names.iter().any(|n| n.starts_with('-')) =>
            {
                (Vec::new(), 1)
            }
            ["tar", "-c", "-f", "-", "-C", root, names @ ..] if !names.is_empty() => {
                let (bytes, missing) = self.tar_names(root, names, &skips);
                (bytes, if missing { 2 } else { tar_exit })
            }
            _ => (Vec::new(), 127),
        };
        Ok(Box::new(FakeSource {
            data: Cursor::new(bytes),
            code,
        }))
    }

    fn write_stream(&self, cmd: &Cmd) -> Result<Box<dyn SinkStream>> {
        self.enter_stream(cmd)?;
        if cmd.is_root() && self.info.root == RootMode::None {
            return Err(Error::Command {
                cmd: cmd.render(),
                code: 1,
                stderr: "su: not found".into(),
            });
        }
        let a: Vec<&str> = cmd.argv().iter().map(String::as_str).collect();
        if let Some(sink) =
            system::write_stream(self, &a).or_else(|| packages::write_stream(self, &a))
        {
            return Ok(sink);
        }
        let root = match a.as_slice() {
            ["tar", "-x", "-f", "-", "-C", root] => Some(root.to_string()),
            _ => None,
        };
        let (cut_at, exit) = {
            let mut st = self.state.lock().unwrap();
            (st.cut_restore_after.pop_front(), st.restore_exit.take())
        };
        Ok(Box::new(FakeSink {
            dev: self.clone(),
            root,
            buf: Vec::new(),
            cut_at,
            cut: false,
            exit,
        }))
    }

    fn wait_until_back(&self, _timeout: Duration) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.stays_gone {
            return Err(Error::DeviceGone(self.info.serial.clone()));
        }
        st.gone_for = 0;
        Ok(())
    }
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
    use crate::device::cmd::Cmd;
    use crate::model::phone::RootMode;
    use std::io::{Read, Write};

    const R: &str = "/storage/emulated/0";

    #[test]
    fn getprop_and_id() {
        let d = FakeDevice::android(34);
        let out = d.run(&Cmd::new("getprop")).unwrap().text();
        assert!(out.contains("[ro.build.version.sdk]: [34]"));
        assert!(d.run(&Cmd::new("id")).unwrap().text().contains("uid=2000"));
        let d = FakeDevice::android(34).with_root(RootMode::Adbd);
        assert!(d.run(&Cmd::new("id")).unwrap().text().contains("uid=0"));
    }

    #[test]
    fn a_cut_restore_with_an_exit_code_fails_and_the_phone_stays() {
        let d = FakeDevice::android(34);
        d.put_dir(&format!("{R}/DCIM"), 1);
        let mut tar = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(2_000);
        h.set_mode(0o660);
        h.set_mtime(5);
        tar.append_data(&mut h, "DCIM/a.jpg", [3u8; 2_000].as_slice())
            .unwrap();
        let bytes = tar.into_inner().unwrap();
        d.cut_next_restore_after(512 + 1_000);
        d.fail_next_restore_exit(2);
        let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", R]);
        let mut s = d.write_stream(&cmd).unwrap();
        assert!(s.write_all(&bytes).is_err());
        let out = s.finish().unwrap();
        assert_eq!(out.code, 2);
        assert_eq!(d.file(&format!("{R}/DCIM/a.jpg")).unwrap().0.len(), 1_000);
        assert!(d.run(&Cmd::new("id")).is_ok());
    }

    #[test]
    fn root_command_fails_without_root() {
        let d = FakeDevice::android(34);
        assert_ne!(
            d.run(&Cmd::new("ls").args(["-1a", "/data"]).root())
                .unwrap()
                .code,
            0
        );
    }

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
    fn disconnect_then_back() {
        let d = FakeDevice::android(34);
        d.disconnect_next(1);
        assert!(matches!(
            d.run(&Cmd::new("id")),
            Err(crate::Error::DeviceGone(_))
        ));
        d.wait_until_back(std::time::Duration::from_secs(1))
            .unwrap();
        assert!(d.run(&Cmd::new("id")).is_ok());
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

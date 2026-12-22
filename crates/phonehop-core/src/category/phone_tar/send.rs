//! Sends a backup's entries to the phone's `tar -x`.

use std::collections::HashMap;
use std::io::{self, Read, Write};

use crate::device::cmd::Cmd;
use crate::device::root_shell::root_cmd;
use crate::device::storage::storage_key;
use crate::device::{CmdOutput, Device, SinkStream};
use crate::format::tar_entry::{EntryKind, EntryMeta, append_entry};
use crate::time::utc_iso;
use crate::{Error, Result};

const BLOCK: usize = 512;

/// The longest name and the longest path that Android takes.
const MAX_NAME: usize = 255;
const MAX_PATH: usize = 4_095;

/// `tar` on Android 9 and 10 keeps a size in 32 bits with a sign.
const TOO_LARGE_FOR_OLD_TAR: u64 = 1 << 31;

/// Writes stdin to the file $1 in the folder $2, with the time $3 and, unless it is empty,
/// the mode $4.
pub const WRITE_ONE_SCRIPT: &str = "mkdir -p \"$2\" && cat > \"$1\" && touch -d \"$3\" \"$1\" && { [ -z \"$4\" ] || chmod \"$4\" \"$1\"; }";

/// Where a `Sender` writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Shared storage, as the shell user.
    SharedStorage,
    /// A folder where every byte of a name counts, as root.
    AppFolder,
    /// An app's folder in shared storage, as root.
    AppFolderInSharedStorage,
}

impl Target {
    fn needs_root(self) -> bool {
        self != Target::SharedStorage
    }

    fn folds_names(self) -> bool {
        self != Target::AppFolder
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    Folder,
    File,
    Link,
}

/// Sends entries to one folder of the phone.
///
/// When the phone's tar cannot use an entry it often leaves the entry's data unread and takes
/// it for the next header. So a hand-made backup could hide entries in a file's data, past
/// every check of paths, and an honest one would lose the rest of its folder. Two things
/// prevent that: `refuses` finds the entries that do not fit, and data that looks like a
/// header never goes to tar at all.
///
/// tar starts with the first entry: from Android 11 on it refuses an archive without any.
pub struct Sender<'a> {
    dev: &'a dyn Device,
    folder: String,
    target: Target,
    tar: Option<tar::Builder<Box<dyn SinkStream>>>,
    /// Everything sent, by the name as the phone compares it, and the folders above it.
    sent: HashMap<String, (String, Sent)>,
    /// Files of this size or more do not go through tar.
    too_large: u64,
}

/// Takes a stream's place in a `tar::Builder`, which writes the end of an archive when it is
/// dropped. After a file cut short, these zeros would be the rest of its data.
struct Closed;

impl Write for Closed {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SinkStream for Closed {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        Err(Error::Format("the stream is closed".into()))
    }
}

/// Exactly `left` more bytes. A backup whose file ends before that must not go on with the
/// next entry: the phone would take it for this file's data.
struct Exactly<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Exactly<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = usize::try_from(self.left).map_or(buf.len(), |left| left.min(buf.len()));
        if most == 0 {
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..most])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// Could a tar take this block for a header? Any that does compares this sum; what else
/// they look at differs.
fn sum_of_a_header(block: &[u8; BLOCK]) -> bool {
    let field = String::from_utf8_lossy(&block[148..156]).to_string();
    let field = field.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{b}');
    let (sign, digits) = match field.strip_prefix('-') {
        Some(digits) => (-1, digits),
        None => (1, field.strip_prefix('+').unwrap_or(field)),
    };
    let digits: String = digits.chars().take_while(|c| c.is_digit(8)).collect();
    let Ok(said) = i64::from_str_radix(&digits, 8) else {
        return false;
    };
    // toybox leaves out the last 12 bytes, others do not. Bytes are signed on some phones.
    let sum = |end: usize, byte: fn(u8) -> i64| -> i64 {
        let summed = block[..148].iter().chain(&block[156..end]);
        8 * i64::from(b' ') + summed.map(|b| byte(*b)).sum::<i64>()
    };
    [500, BLOCK].iter().any(|end| {
        let sums = [sum(*end, i64::from), sum(*end, |b| i64::from(b as i8))];
        sums.contains(&(sign * said))
    })
}

/// Would a tar that comes upon this data find an entry in it? One block that starts with a
/// zero passes for the first half of the end mark; tar stops at the second one, and at a
/// block that is no header.
fn looks_like_an_archive(start: &[u8]) -> bool {
    let block = |n: usize| {
        let mut block = [0; BLOCK];
        let data = start.get(n * BLOCK..).unwrap_or_default();
        let len = data.len().min(BLOCK);
        block[..len].copy_from_slice(&data[..len]);
        block
    };
    let (first, second) = (block(0), block(1));
    if first[0] == 0 {
        second[0] != 0 && sum_of_a_header(&second)
    } else {
        sum_of_a_header(&first)
    }
}

/// `key` up to each of its slashes, the shortest first.
fn above(key: &str) -> impl DoubleEndedIterator<Item = &str> {
    key.match_indices('/').map(|(i, _)| &key[..i])
}

impl<'a> Sender<'a> {
    pub fn new(dev: &'a dyn Device, folder: &str, target: Target) -> Self {
        Sender {
            dev,
            folder: folder.to_string(),
            target,
            tar: None,
            sent: HashMap::new(),
            too_large: if dev.info().sdk < 30 {
                TOO_LARGE_FOR_OLD_TAR
            } else {
                u64::MAX
            },
        }
    }

    /// A path below the folder as the phone compares it.
    pub fn key(&self, path: &str) -> String {
        if self.target.folds_names() {
            storage_key(path, self.dev.info().sdk)
        } else {
            path.to_string()
        }
    }

    /// Why the phone cannot take this entry after those sent before; None when it can. A
    /// backup that contradicts itself is an error: phonehop never writes one.
    pub fn refuses(&self, path: &str, is_folder: bool) -> Result<Option<String>> {
        let full = self.folder.len() + 1 + path.len();
        if full > MAX_PATH || path.split('/').any(|name| name.len() > MAX_NAME) {
            return Ok(Some("its name is too long for Android".into()));
        }
        let key = self.key(path);
        let blocked = above(&key)
            .filter_map(|k| self.sent.get(k))
            .find(|(_, sent)| *sent != Sent::Folder)
            .or_else(|| {
                self.sent
                    .get(&key)
                    .filter(|(_, sent)| !(is_folder && *sent == Sent::Folder))
            });
        match blocked {
            None => Ok(None),
            Some((_, Sent::Link)) => Ok(Some("it would go through a link".into())),
            Some((other, _)) => {
                let same_name = path == other
                    || path.starts_with(&format!("{other}/"))
                    || other.starts_with(&format!("{path}/"));
                if same_name {
                    return Err(Error::Format(format!(
                        "{path} does not fit with {other}, which is in this backup, too"
                    )));
                }
                Ok(Some(format!(
                    "for this phone its name is the same as {other}"
                )))
            }
        }
    }

    /// Sends one entry. After an error nothing more can be sent.
    pub fn send(&mut self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        let is_folder = entry.kind == EntryKind::Dir;
        if let Some(why) = self.refuses(&entry.path, is_folder)? {
            return Err(Error::Format(format!("{}: {why}", entry.path)));
        }
        let kind = match entry.kind {
            EntryKind::Dir => Sent::Folder,
            EntryKind::File { .. } => Sent::File,
            EntryKind::Symlink { .. } => Sent::Link,
        };
        let key = self.key(&entry.path);
        for (key, path) in above(&key).zip(above(&entry.path)) {
            if !self.sent.contains_key(key) {
                let folder = (path.to_string(), Sent::Folder);
                self.sent.insert(key.to_string(), folder);
            }
        }
        self.sent.insert(key, (entry.path.clone(), kind));

        let size = entry.kind.file_size().unwrap_or(0);
        let mut data = Exactly {
            inner: data,
            left: size,
        };
        let mut start = Vec::new();
        data.by_ref()
            .take(2 * BLOCK as u64)
            .read_to_end(&mut start)
            .map_err(|e| self.stop(e.into()))?;
        let alone = size >= self.too_large || looks_like_an_archive(&start);
        let mut data = start.as_slice().chain(data);
        if alone {
            self.write_alone(entry, &mut data)
        } else {
            self.write_to_tar(entry, &mut data)
        }
    }

    fn write_to_tar(&mut self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        let tar = match &mut self.tar {
            Some(tar) => tar,
            None => {
                let cmd = self.tar_cmd().confirmed();
                self.tar
                    .insert(tar::Builder::new(self.dev.write_stream(&cmd)?))
            }
        };
        append_entry(tar, entry, data)
            .map(|_| ())
            .map_err(|e| self.stop(e.into()))
    }

    /// Writes a file with its own command, between two tars.
    fn write_alone(&mut self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        self.end_tar()?;
        let file = format!("{}/{}", self.folder, entry.path);
        let (folder, _) = file.rsplit_once('/').expect("the folder is above it");
        let mode = if self.target.needs_root() {
            format!("{:o}", entry.mode & 0o7777)
        } else {
            String::new()
        };
        let time = utc_iso(entry.mtime);
        let args = ["-c", WRITE_ONE_SCRIPT, "sh", &file, folder, &time, &mode];
        let mut cmd = Cmd::new("sh").args(args);
        if self.target.needs_root() {
            cmd = cmd.root();
        }
        let mut sink = self.dev.write_stream(&cmd.clone().confirmed())?;
        let sent = io::copy(data, &mut sink).map(|_| ()).map_err(Error::from);
        self.judge(sent, sink, format!("cat > {file}"))
    }

    fn tar_cmd(&self) -> Cmd {
        let args = ["-x", "-f", "-", "-C", &self.folder];
        if self.target.needs_root() {
            root_cmd("tar", &args)
        } else {
            Cmd::new("tar").args(args)
        }
    }

    /// Ends the archive, if one was started, and waits until the phone confirms it.
    pub fn finish(mut self) -> Result<()> {
        self.end_tar()
    }

    fn end_tar(&mut self) -> Result<()> {
        let Some(mut tar) = self.tar.take() else {
            return Ok(());
        };
        let sent = tar.finish().map_err(Error::from);
        let sink = std::mem::replace(tar.get_mut(), Box::new(Closed));
        self.judge(sent, sink, self.tar_cmd().render())
    }

    /// Ends the stream after an entry that was not sent whole. The error is the phone's own,
    /// if it has one.
    fn stop(&mut self, e: Error) -> Error {
        let Some(mut tar) = self.tar.take() else {
            return e;
        };
        let sink = std::mem::replace(tar.get_mut(), Box::new(Closed));
        match self.judge(Err(e), sink, self.tar_cmd().render()) {
            Err(e) => e,
            Ok(()) => unreachable!("an error stays an error"),
        }
    }

    /// Ends a command that reads what was `sent`. The phone's own answer says more than our
    /// failed write: a lost phone or a full disk both reach us as a broken pipe first. adb
    /// before 35.0.1 ends with 0 when it lost the phone, so only what the phone confirms is
    /// there. `cmd` names the command in the error.
    fn judge(&self, sent: Result<()>, sink: Box<dyn SinkStream>, cmd: String) -> Result<()> {
        match (sent, sink.finish()) {
            (_, Err(e @ Error::DeviceGone(_))) => Err(e),
            (sent, Ok(out))
                if out.code != 0 && sent.as_ref().err().is_none_or(Error::is_broken_pipe) =>
            {
                Err(Error::Command {
                    cmd,
                    code: out.code,
                    stderr: out.stderr,
                })
            }
            (Err(e), Ok(out)) if out.is_confirmed() => Err(e),
            (Err(e), _) if !e.is_broken_pipe() => Err(e),
            (_, Err(e)) => Err(e),
            (Ok(()), Ok(out)) if out.is_confirmed() => Ok(()),
            (_, Ok(_)) => Err(Error::DeviceGone(self.dev.info().serial.clone())),
        }
    }
}

impl Drop for Sender<'_> {
    /// Whoever sends the entries stopped before the end, for a reason of its own.
    fn drop(&mut self) {
        if let Some(mut tar) = self.tar.take() {
            let sink = std::mem::replace(tar.get_mut(), Box::new(Closed));
            let _ = sink.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::STORAGE_ROOT as R;
    use crate::fake_phone::FakeDevice;
    use crate::model::phone::RootMode;

    const APP: &str = "/data/data/com.x";
    const SDKS: [u32; 5] = [28, 29, 30, 31, 34];

    fn file(path: &str, size: usize) -> EntryMeta {
        EntryMeta {
            path: path.into(),
            mtime: 1_600_000_001,
            mode: 0o640,
            kind: EntryKind::File { size: size as u64 },
        }
    }

    fn rooted(sdk: u32) -> FakeDevice {
        let d = FakeDevice::android(sdk).with_root(RootMode::Su);
        d.put_dir(APP, 1);
        d
    }

    /// The header of a file `evil` of 4 bytes, and its data.
    fn hidden_entry() -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(4);
        h.set_mode(0o600);
        b.append_data(&mut h, "evil", &b"evil"[..]).unwrap();
        b.into_inner().unwrap()
    }

    fn with_sum(mut data: Vec<u8>, change: impl Fn(&mut [u8])) -> Vec<u8> {
        change(&mut data[..500]);
        data[148..156].fill(b' ');
        let sum: u32 = data[..500].iter().map(|b| u32::from(*b)).sum();
        data[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        data
    }

    /// What an attacker could put at the start of a file's data.
    fn hidden_entries() -> Vec<Vec<u8>> {
        let plain = hidden_entry();
        // tar takes a block that starts with a zero for half of the end mark.
        let mut after_a_blank = vec![0; BLOCK];
        after_a_blank[1] = 7;
        after_a_blank.extend_from_slice(&plain);
        // Android 11+ also takes headers without "ustar", as the oldest tar wrote them.
        let without_magic = with_sum(plain.clone(), |h| h[257..265].fill(0));
        // toybox does not sum up the last 12 bytes.
        let mut odd_end = with_sum(plain.clone(), |_| {});
        odd_end[500..512].fill(1);
        let mut spaced = plain.clone();
        let sum = tar::Header::from_byte_slice(&plain[..BLOCK])
            .cksum()
            .unwrap();
        spaced[148..156].copy_from_slice(format!(" +{sum:05o}\0").as_bytes());
        vec![plain, after_a_blank, without_magic, odd_end, spaced]
    }

    #[test]
    fn entries_hidden_in_data_are_found_and_ordinary_data_is_not() {
        for (i, data) in hidden_entries().iter().enumerate() {
            assert!(looks_like_an_archive(data), "{i}");
        }
        let noise = crate::atomic_file::noise(1_024);
        let mut jpeg = noise.clone();
        jpeg[..4].copy_from_slice(b"\xff\xd8\xff\xe0");
        let blanks = [vec![0; 1_024], hidden_entry()].concat();
        for data in [
            &b""[..],
            b"x",
            &[0; 700],
            &[b'0'; 1_024],
            &noise,
            &jpeg,
            &blanks,
        ] {
            assert!(
                !looks_like_an_archive(data),
                "{:?}",
                &data[..data.len().min(8)]
            );
        }
    }

    /// Something on the phone is in the way that the listing did not show.
    #[test]
    fn data_that_tar_leaves_unread_is_never_taken_for_entries() {
        for sdk in SDKS {
            for (i, data) in hidden_entries().iter().enumerate() {
                for (folder, target) in [(R, Target::SharedStorage), (APP, Target::AppFolder)] {
                    let d = rooted(sdk);
                    d.put_file(&format!("{folder}/f"), b"mine", 1);
                    d.put_file(&format!("{folder}/g/mine"), b"mine", 1);
                    for path in ["f/x/y", "g"] {
                        let mut s = Sender::new(&d, folder, target);
                        s.send(&file("a", 1), &mut &b"a"[..]).unwrap();
                        let sent = s.send(&file(path, data.len()), &mut data.as_slice());
                        assert!(sent.is_err(), "{sdk} {i} {path}");
                        drop(s);
                        assert!(!d.exists(&format!("{folder}/evil")), "{sdk} {i} {path}");
                        assert!(d.exists(&format!("{folder}/a")), "{sdk} {i} {path}");
                    }
                    assert!(d.exists(&format!("{folder}/f")), "{sdk} {i}");
                    assert!(d.exists(&format!("{folder}/g/mine")), "{sdk} {i}");
                }
            }
        }
    }

    #[test]
    fn a_tar_file_and_a_file_too_large_for_tar_arrive_whole() {
        let archive = hidden_entry();
        let large = crate::atomic_file::noise(5_000);
        for sdk in SDKS {
            for (folder, target) in [(R, Target::SharedStorage), (APP, Target::AppFolder)] {
                let d = rooted(sdk);
                d.tar_miscounts_from(4_096);
                let mut s = Sender::new(&d, folder, target);
                if sdk < 30 {
                    assert_eq!(s.too_large, 1 << 31);
                    s.too_large = 4_096;
                }
                let files = [
                    ("sub/a.jpg", vec![1; 700]),
                    ("sub/it's $HOME.tar", archive.clone()),
                    ("sub/b.jpg", vec![2; 600]),
                    ("new/dir/large.mp4", large.clone()),
                    ("z.jpg", Vec::new()),
                ];
                for (path, data) in &files {
                    s.send(&file(path, data.len()), &mut data.as_slice())
                        .unwrap();
                }
                s.finish().unwrap();
                for (path, data) in &files {
                    let there = d.file(&format!("{folder}/{path}"));
                    assert!(there == Some((data.clone(), 1_600_000_001)), "{sdk} {path}");
                }
                let log = d.log();
                let alone = log.iter().filter(|c| c.contains("cat > ")).count();
                assert_eq!(alone, if sdk < 30 { 2 } else { 1 }, "{sdk}: {log:?}");
                assert!(log.iter().all(|c| c.contains("&& echo @ok")), "{log:?}");
            }
        }
    }

    #[test]
    fn a_file_written_alone_that_breaks_off_is_an_error() {
        let data = hidden_entry();
        for lost_silently in [true, false] {
            let d = rooted(34);
            let mut s = Sender::new(&d, R, Target::SharedStorage);
            if lost_silently {
                d.lose_next_restore_after(700);
            } else {
                d.cut_next_restore_after(700);
            }
            let r = s.send(&file("x.tar", data.len()), &mut data.as_slice());
            assert!(matches!(r, Err(Error::DeviceGone(_))), "{r:?}");
        }
        let d = rooted(34);
        d.end_next_restore_after(700, 1);
        let mut s = Sender::new(&d, R, Target::SharedStorage);
        let r = s.send(&file("x.tar", data.len()), &mut data.as_slice());
        assert!(matches!(r, Err(Error::Command { code: 1, .. })), "{r:?}");
    }

    /// Gives `left` bytes, then fails or ends.
    struct BreaksOff {
        left: usize,
        fails: bool,
    }

    impl Read for BreaksOff {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.left == 0 && self.fails {
                return Err(io::Error::other("the drive is gone"));
            }
            let n = self.left.min(buf.len());
            buf[..n].fill(7);
            self.left -= n;
            Ok(n)
        }
    }

    /// Zeros would fill up the file on the phone: right size, right date, wrong content. On
    /// Android 9 and 10 they could also end where tar waits for more for ever.
    #[test]
    fn a_file_whose_data_breaks_off_never_looks_whole() {
        for sdk in SDKS {
            for size in [900, 1_100, 1_500, 5_000, 100_000] {
                for left in [0, 100, 512, size - 1] {
                    for fails in [true, false] {
                        let d = FakeDevice::android(sdk);
                        let mut s = Sender::new(&d, R, Target::SharedStorage);
                        s.send(&file("a", 1), &mut &b"a"[..]).unwrap();
                        let r = s.send(&file("b", size), &mut BreaksOff { left, fails });
                        let error = r.unwrap_err().to_string();
                        let own = if fails {
                            "the drive is gone"
                        } else {
                            "end of file"
                        };
                        assert!(error.contains(own), "{error}");
                        drop(s);
                        assert!(d.exists(&format!("{R}/a")));
                        let b = d.file(&format!("{R}/b"));
                        assert!(
                            b.is_none_or(
                                |(data, mtime)| data.len() < size && mtime != 1_600_000_001
                            ),
                            "{sdk} {size} {left}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_sender_that_is_dropped_ends_its_stream() {
        for sdk in SDKS {
            let d = FakeDevice::android(sdk);
            let mut s = Sender::new(&d, R, Target::SharedStorage);
            s.send(&file("a.jpg", 300), &mut &[1; 300][..]).unwrap();
            drop(s);
            assert!(d.exists(&format!("{R}/a.jpg")), "{sdk}");
        }
    }

    #[test]
    fn entries_that_do_not_fit_together_are_refused() {
        let refuses = |target: Target, sent: &str, path: &str, is_folder: bool| {
            let d = rooted(34);
            let folder = if target == Target::AppFolder { APP } else { R };
            let mut s = Sender::new(&d, folder, target);
            s.send(&file(sent, 1), &mut &b"1"[..]).unwrap();
            s.refuses(path, is_folder)
        };
        for target in [Target::SharedStorage, Target::AppFolder] {
            for (sent, path, is_folder) in [
                ("f", "f/x", false),
                ("f", "f/x/y", true),
                ("f/x", "f", false),
                ("f", "f", false),
                ("f", "f", true),
            ] {
                let r = refuses(target, sent, path, is_folder);
                assert!(matches!(r, Err(Error::Format(_))), "{sent} {path}: {r:?}");
            }
            for (sent, path, is_folder) in [("f/x", "f", true), ("f", "fx", false)] {
                let r = refuses(target, sent, path, is_folder);
                assert!(matches!(r, Ok(None)), "{sent} {path}: {r:?}");
            }
        }
        // Two files on the old phone, one on this one: the first stays.
        for (sent, path, names) in [
            ("F", "f/x", "F"),
            ("F/x", "f", "F"),
            ("Ä.jpg", "ä.JPG", "Ä.jpg"),
        ] {
            let why = refuses(Target::SharedStorage, sent, path, false).unwrap();
            assert!(why.is_some_and(|w| w.ends_with(names)), "{sent} {path}");
            let why = refuses(Target::AppFolder, sent, path, false).unwrap();
            assert_eq!(why, None, "{sent} {path}");
        }
        for path in ["n".repeat(256), "d/".repeat(2_100)] {
            let why = refuses(Target::AppFolder, "f", &path, false).unwrap();
            assert!(why.is_some_and(|w| w.contains("too long")));
        }
    }
}

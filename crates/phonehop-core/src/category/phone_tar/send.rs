//! Sends a backup's entries to the phone's `tar -x`.

use std::collections::HashMap;
use std::io::{self, Read, Write};

use crate::category::phone_tar::copy::is_going_away;
use crate::category::phone_tar::names::same_name_as;
use crate::device::cmd::Cmd;
use crate::device::root_shell::root_cmd;
use crate::device::storage::storage_key;
use crate::device::{CmdOutput, Device, SinkStream};
use crate::format::tar_entry::{
    EntryKind, EntryMeta, append_entry, append_ustar_entry, fits_in_ustar,
};
use crate::model::source::Source;
use crate::time::utc_iso;
use crate::{Error, Result};

const BLOCK: usize = 512;

/// How much of a file `may_hide_entries` has to see.
const START: usize = 3 * BLOCK;

/// The longest name and the longest path that Android takes.
const MAX_NAME: usize = 255;
const MAX_PATH: usize = 4_095;

/// `tar` on Android 9 and 10 keeps a size in 32 bits with a sign.
const TOO_LARGE_FOR_OLD_TAR: u64 = 1 << 31;

/// Writes stdin to the file $1 in the folder $2, with the time $3 and, unless it is empty,
/// the mode $4.
pub const WRITE_ONE_SCRIPT: &str = "mkdir -p \"$2\" && cat > \"$1\" && touch -d \"$3\" \"$1\" && { [ -z \"$4\" ] || chmod \"$4\" \"$1\"; }";

/// Makes the folder $1 with the mode $2, unless that is empty.
pub const MAKE_FOLDER_SCRIPT: &str = "mkdir -p \"$1\" && { [ -z \"$2\" ] || chmod \"$2\" \"$1\"; }";

/// Makes the link $1 to $3 in the folder $2.
pub const MAKE_LINK_SCRIPT: &str = "mkdir -p \"$2\" && rm -f \"$1\" && ln -s -- \"$3\" \"$1\"";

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
enum Accepted {
    Folder,
    File,
    Link,
}

/// Sends entries to one folder of the phone.
///
/// When the phone's tar cannot use an entry it often leaves the entry's data unread and takes
/// it for the next header. So a hand-made backup could hide entries in a file's data, past
/// every check of paths, and an honest one would lose the rest of its folder. Two things
/// prevent that: `accept` finds the entries that do not fit, and data that could pass for a
/// header never goes to tar at all.
///
/// tar starts with the first entry: from Android 11 on it refuses an archive without any.
pub struct Sender<'a> {
    dev: &'a dyn Device,
    folder: String,
    target: Target,
    tar: Option<tar::Builder<Box<dyn SinkStream>>>,
    /// The entries so far and the folders above them, by the name as the phone compares it: each
    /// with the name it has where it comes from.
    accepted: HashMap<String, (String, Accepted)>,
    /// The entry that was accepted last, until it is sent.
    next: Option<String>,
    /// Files of this size or more do not go through tar.
    too_large: u64,
    /// `tar` on Android 9 and 10 reads a name that has a record of its own with one `read`. If
    /// only a part of it is there yet, it goes on in the wrong place, and ends with 0 before
    /// the end. So such names must not go through it.
    needs_short_names: bool,
    /// Where the entries come from, for the reasons it gives.
    source: Source,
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

/// Could a tar take the block that starts with these bytes for a header? The rest of it, if
/// there is any, is in the next entry's header. The rules of all Android versions together:
/// - a magic, or from Android 11 on a zero in its place;
/// - the sum of the bytes as an octal number, for which later versions may also read on into
///   the next field. toybox leaves out the last 12 bytes, others do not, and bytes are signed
///   on some phones.
fn could_be_a_header(known: &[u8]) -> bool {
    let mut block = [0; BLOCK];
    block[..known.len()].copy_from_slice(known);
    if known.len() > 257 && block[257] != 0 && !block[257..].starts_with(b"ustar") {
        return false;
    }
    let field: Vec<char> = block[148..].iter().map(|b| char::from(*b)).collect();
    let blanks = |c: &&char| c.is_ascii_whitespace() || **c == '\u{b}';
    let field = &field[field.iter().take_while(blanks).count()..];
    let (sign, field) = match field.first() {
        Some('-') => (-1, &field[1..]),
        Some('+') => (1, &field[1..]),
        _ => (1, field),
    };
    let mut said = vec![0i64];
    for digit in field.iter().map_while(|c| c.to_digit(8)).take(8) {
        said.push(said[said.len() - 1] * 8 + i64::from(digit));
    }
    if known.len() < BLOCK {
        return said.len() > 1;
    }
    let sum = |end: usize, byte: fn(u8) -> i64| -> i64 {
        let summed = block[..148].iter().chain(&block[156..end]);
        8 * i64::from(b' ') + summed.map(|b| byte(*b)).sum::<i64>()
    };
    [500, BLOCK].iter().any(|end| {
        let sums = [sum(*end, i64::from), sum(*end, |b| i64::from(b as i8))];
        said.iter().any(|n| sums.contains(&(sign * n)))
    })
}

/// Would a tar that leaves the data of this file unread find an entry in it? `start` holds
/// its first bytes, `START` of them if it has as many.
///
/// Android 9 and 10 go on with the first byte. Later versions skip as many bytes as fill up
/// the last block, and so also read what follows this entry. A block that starts with a zero
/// passes for half of the end mark, and tar goes on with the second one. It stops at the
/// second half of the mark, and at a block that is no header.
fn may_hide_entries(start: &[u8], size: u64) -> bool {
    let padding = (BLOCK - (size % BLOCK as u64) as usize) % BLOCK;
    let mut stream = start.to_vec();
    if start.len() as u64 == size {
        stream.resize(start.len() + padding, 0);
    }
    let block = |at: usize| {
        let rest = stream.get(at..).unwrap_or_default();
        &rest[..rest.len().min(BLOCK)]
    };
    [0, padding].into_iter().any(|at| {
        let (first, second) = (block(at), block(at + BLOCK));
        match (first.first(), second.first()) {
            (None, _) => false,
            (Some(0), Some(0)) => false,
            (Some(0), Some(_)) => could_be_a_header(second),
            // The second one starts in the header of the next entry: with `at` 0 at its first
            // byte, as it should. Otherwise in its middle, and for a file of up to 256 bytes
            // in the last half, where our headers have only zeros in the place of a sum.
            (Some(0), None) => at > 0 && size > 256,
            (Some(_), _) => could_be_a_header(first),
        }
    })
}

/// `key` up to each of its slashes, the shortest first.
fn above(key: &str) -> impl DoubleEndedIterator<Item = &str> {
    key.match_indices('/').map(|(i, _)| &key[..i])
}

impl<'a> Sender<'a> {
    pub fn new(dev: &'a dyn Device, folder: &str, target: Target, source: Source) -> Self {
        Sender {
            dev,
            folder: folder.to_string(),
            target,
            tar: None,
            accepted: HashMap::new(),
            next: None,
            too_large: if dev.info().sdk < 30 {
                TOO_LARGE_FOR_OLD_TAR
            } else {
                u64::MAX
            },
            needs_short_names: dev.info().sdk < 30,
            source,
        }
    }

    /// Where the entries come from.
    pub fn source(&self) -> Source {
        self.source
    }

    /// A path below the folder as the phone compares it.
    pub fn key(&self, path: &str) -> String {
        if self.target.folds_names() {
            storage_key(path, self.dev.info().sdk)
        } else {
            path.to_string()
        }
    }

    /// The next entry of the backup: why the phone cannot have it together with those before
    /// it; None when it can. Never an error: by now the app's old data may be gone. An honest
    /// backup can hold a name twice, when two names on the phone were no valid text. Ask for
    /// every entry, also for one that is then not sent because the phone has it: a later one
    /// could take its place.
    pub fn accept(&mut self, path: &str, kind: &EntryKind) -> Option<String> {
        self.accept_as(path, path, kind)
    }

    /// The same for an entry that is `from` where it comes from, and gets another name here.
    pub fn accept_as(&mut self, path: &str, from: &str, kind: &EntryKind) -> Option<String> {
        let full = self.folder.len() + 1 + path.len();
        if full > MAX_PATH || path.split('/').any(|name| name.len() > MAX_NAME) {
            return Some("its name is too long for Android".into());
        }
        let key = self.key(path);
        let is_folder = *kind == EntryKind::Dir;
        let blocked = above(&key)
            .filter_map(|k| self.accepted.get(k))
            .find(|(_, before)| *before != Accepted::Folder)
            .or_else(|| {
                self.accepted
                    .get(&key)
                    .filter(|(_, before)| !(is_folder && *before == Accepted::Folder))
            });
        match blocked {
            None => {}
            Some((_, Accepted::Link)) => return Some("it would go through a link".into()),
            Some((other, _)) if from == other => {
                return Some(format!(
                    "{} has this name twice, and the first one counts",
                    self.source.the()
                ));
            }
            Some((other, _)) => {
                return Some(if from.starts_with(&format!("{other}/")) {
                    format!("{} has {other} as a file", self.source.the())
                } else {
                    self.same_name(from, other)
                });
            }
        }
        for (key, from) in above(&key).zip(above(from)) {
            if !self.accepted.contains_key(key) {
                let folder = (from.to_string(), Accepted::Folder);
                self.accepted.insert(key.to_string(), folder);
            }
        }
        let kind = match kind {
            EntryKind::Dir => Accepted::Folder,
            EntryKind::File { .. } => Accepted::File,
            EntryKind::Symlink { .. } => Accepted::Link,
        };
        self.accepted.insert(key, (from.to_string(), kind));
        self.next = Some(path.to_string());
        None
    }

    /// Why `from` cannot come beside `other`: they would be one on the phone. Both are the names
    /// where they come from.
    pub fn same_name(&self, from: &str, other: &str) -> String {
        let (key, others) = (self.key(from), self.key(other));
        if key == others || key.starts_with(&format!("{others}/")) {
            return same_name_as(from, other);
        }
        // One of them has a new name here, which is the other's.
        format!(
            "on {} it would have the same name as {other}, which {} has, too",
            self.source.phone(),
            self.source.the()
        )
    }

    /// Sends one entry, usually the one just accepted. After an error nothing more can be sent.
    pub fn send(&mut self, entry: &EntryMeta, data: &mut dyn Read) -> Result<()> {
        if self.next.take().as_ref() != Some(&entry.path) {
            if let Some(why) = self.accept(&entry.path, &entry.kind) {
                return Err(Error::Format(format!("{}: {why}", entry.path)));
            }
        }
        let size = entry.kind.file_size().unwrap_or(0);
        let mut data = Exactly {
            inner: data,
            left: size,
        };
        let mut start = Vec::new();
        data.by_ref()
            .take(START as u64)
            .read_to_end(&mut start)
            .map_err(|e| self.stop(e.into()))?;
        let alone = size >= self.too_large
            || may_hide_entries(&start, size)
            || self.needs_short_names && !fits_in_ustar(entry);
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
        let appended = if self.needs_short_names {
            append_ustar_entry(tar, entry, data)
        } else {
            append_entry(tar, entry, data)
        };
        appended.map(|_| ()).map_err(|e| self.stop(e.into()))
    }

    /// Writes an entry with its own command, between two tars.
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
        let args = match &entry.kind {
            EntryKind::File { .. } => vec![WRITE_ONE_SCRIPT, "sh", &file, folder, &time, &mode],
            // Its date changes anyway as soon as something is put into it.
            EntryKind::Dir => vec![MAKE_FOLDER_SCRIPT, "sh", &file, &mode],
            EntryKind::Symlink { target } => vec![MAKE_LINK_SCRIPT, "sh", &file, folder, target],
        };
        let mut cmd = Cmd::new("sh").arg("-c").args(args);
        if self.target.needs_root() {
            cmd = cmd.root();
        }
        let mut sink = self.dev.write_stream(&cmd.clone().confirmed())?;
        let sent = io::copy(data, &mut sink).map(|_| ()).map_err(Error::from);
        self.judge(sent, sink, format!("write {file}"))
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
        let ended = sink.finish().and_then(|out| {
            if out.code != 0 && is_going_away(self.dev, &out)? {
                Err(Error::DeviceGone(self.dev.info().serial.clone()))
            } else {
                Ok(out)
            }
        });
        match (sent, ended) {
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
        // `sscanf("%8o")` does not count blanks: the number goes on into the type.
        let mut wide = without_magic.clone();
        wide[156] = b'0';
        for filler in 1..=8 {
            wide[330] = filler;
            wide = with_sum(wide, |_| {});
            let sum = tar::Header::from_byte_slice(&wide[..BLOCK])
                .cksum()
                .unwrap();
            if sum % 8 == 0 {
                wide[148..156].copy_from_slice(format!("{:>8o}", sum / 8).as_bytes());
                break;
            }
        }
        vec![plain, after_a_blank, without_magic, odd_end, spaced, wide]
    }

    /// The bytes tar gets for one entry, up to the end of `data`.
    fn raw(entry: &EntryMeta, data: &[u8]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        append_entry(&mut b, entry, &mut &data[..]).unwrap();
        std::mem::take(b.get_mut())
    }

    /// From Android 11 on, tar leaves out as many bytes as fill up the last block before it
    /// looks for a header, also when it did not read the data. So a header hides there.
    fn behind_the_padding(hidden: &[u8]) -> Vec<Vec<u8>> {
        [1, 12, 200, 511]
            .map(|pad| {
                let mut data = [vec![b'x'; pad], hidden.to_vec()].concat();
                data.resize(data.len().next_multiple_of(BLOCK) + 2 * BLOCK - pad, 0);
                data
            })
            .to_vec()
    }

    /// The same with a file of less than a block: the header goes on in the next entry's.
    fn into_the_next_header(size: usize, next: &EntryMeta) -> Vec<u8> {
        let (pad, inside) = (BLOCK - size, 2 * size - BLOCK);
        let mut block = hidden_entry()[..inside].to_vec();
        block.resize(size, 0);
        block.extend_from_slice(&raw(next, b"")[..pad]);
        let block = with_sum(block, |_| {});
        [&vec![b'x'; pad][..], &block[..inside]].concat()
    }

    /// The whole header is in the link that comes next: the file only has a zero where tar
    /// looks first, which it takes for half of the end mark.
    fn in_the_next_link(size: usize) -> (Vec<u8>, EntryMeta) {
        let at = BLOCK - size; // where in the link's header tar looks
        for date in 0..64 {
            let mut said = 0u32;
            for _ in 0..20 {
                let fields =
                    format!("0000644 0000000 0000000 00000000000 {date:011o} {said:07o} 0");
                let link = EntryMeta {
                    path: format!("{}evil", "n".repeat(at)),
                    mtime: 1,
                    mode: 0o777,
                    kind: EntryKind::Symlink {
                        target: "m".repeat(at + 100 - 157) + &fields,
                    },
                };
                let block = [&raw(&link, b"")[at..], &vec![0; at][..]].concat();
                let summed = block[..148].iter().chain(&block[156..500]);
                let sum = 256 + summed.map(|b| u32::from(*b)).sum::<u32>();
                if sum == said {
                    return (vec![0; size], link);
                }
                said = sum;
            }
        }
        panic!("no such link for {size}");
    }

    #[test]
    fn entries_hidden_in_data_are_found_and_ordinary_data_is_not() {
        let found = |data: &[u8]| {
            let start = &data[..data.len().min(START)];
            may_hide_entries(start, data.len() as u64)
        };
        for (i, hidden) in hidden_entries().iter().enumerate() {
            assert!(found(hidden), "{i}");
            for data in behind_the_padding(hidden) {
                assert!(found(&data), "{i} {}", data.len());
            }
        }
        for size in [340, 400, 450, 511] {
            assert!(found(&into_the_next_header(size, &file("b", 0))), "{size}");
            assert!(found(&vec![0; size]), "{size}");
        }
        // An x86 phone adds up signed bytes, and before Android 11 no number was a zero.
        let mut signed = [0; BLOCK];
        signed[..5].copy_from_slice(b"evil1");
        signed[257..262].copy_from_slice(b"ustar");
        let mut sum: i64 = 256 + signed.iter().map(|b| i64::from(*b)).sum::<i64>();
        for byte in &mut signed[270..] {
            let step = sum.min(128);
            *byte = (256 - step) as u8;
            sum -= step;
        }
        assert!(found(&signed));
        let noise = crate::atomic_file::noise(1_300);
        let text = b"There are 0 or 007 files here. ".repeat(50);
        let blanks = [vec![0; 1_024], hidden_entry()].concat();
        for size in [1, 100, 256, 300, 511, 512, 513, 700, 1_024, 1_100, 1_300] {
            assert!(!found(&noise[..size]), "{size}");
            assert!(!found(&text[..size]), "{size}");
            assert!(!found(&[b'0'; 1_300][..size]), "{size}");
        }
        for data in [&b""[..], &[0; 100], &[0; 700], &[0; 5_000], &blanks] {
            assert!(!found(data), "{}", data.len());
        }
    }

    /// Something on the phone is in the way that the listing did not show.
    #[test]
    fn data_that_tar_leaves_unread_is_never_taken_for_entries() {
        let mut attacks: Vec<(Vec<u8>, EntryMeta)> = Vec::new();
        for hidden in hidden_entries() {
            let mut all = behind_the_padding(&hidden);
            // One byte more: only a tar that goes on with the first byte finds it now. That is
            // the one of Android 9 and 10, which wants a magic.
            let header = if hidden[0] == 0 { BLOCK } else { 0 };
            if hidden[header + 257..].starts_with(b"ustar") {
                all.push([hidden.as_slice(), b"x"].concat());
            }
            all.push(hidden);
            attacks.extend(all.into_iter().map(|data| (data, file("z", 0))));
        }
        for size in [340, 400, 450, 511] {
            attacks.push((into_the_next_header(size, &file("b", 0)), file("b", 0)));
        }
        for size in [420, 440, 455] {
            attacks.push(in_the_next_link(size));
        }
        let mut worked = std::collections::BTreeSet::new();
        for sdk in SDKS {
            for (i, (data, next)) in attacks.iter().enumerate() {
                for (folder, target) in [(R, Target::SharedStorage), (APP, Target::AppFolder)] {
                    for path in ["f/x/y", "g"] {
                        let phone = || {
                            let d = rooted(sdk);
                            d.put_file(&format!("{folder}/f"), b"mine", 1);
                            d.put_file(&format!("{folder}/g/mine"), b"mine", 1);
                            d
                        };
                        let evil = |d: &FakeDevice| d.exists(&format!("{folder}/evil"));
                        let bad = file(path, data.len());

                        // What tar does with it, to be sure that this is an attack.
                        let d = phone();
                        let cmd = root_cmd("tar", &["-x", "-f", "-", "-C", folder]);
                        let mut sink = d.write_stream(&cmd).unwrap();
                        let mut archive = [raw(&file("a", 0), b""), raw(&bad, data)].concat();
                        archive.resize(archive.len().next_multiple_of(BLOCK), 0);
                        archive.extend_from_slice(&raw(next, b""));
                        archive.extend_from_slice(&[0; 1_024]);
                        sink.write_all(&archive).unwrap();
                        sink.finish().unwrap();
                        if evil(&d) {
                            worked.insert(i);
                        }

                        let d = phone();
                        let mut s = Sender::new(&d, folder, target, Source::Backup);
                        s.send(&file("a", 1), &mut &b"a"[..]).unwrap();
                        let sent = s
                            .send(&bad, &mut data.as_slice())
                            .and_then(|()| s.send(next, &mut io::empty()));
                        assert!(sent.is_err() || s.finish().is_err(), "{sdk} {i} {path}");
                        assert!(!evil(&d), "{sdk} {i} {path}");
                        assert!(d.exists(&format!("{folder}/a")), "{sdk} {i} {path}");
                        assert!(d.exists(&format!("{folder}/f")), "{sdk} {i}");
                        assert!(d.exists(&format!("{folder}/g/mine")), "{sdk} {i}");
                    }
                }
            }
        }
        assert_eq!(worked.len(), attacks.len(), "{worked:?}");
    }

    #[test]
    fn a_tar_file_and_a_file_too_large_for_tar_arrive_whole() {
        let archive = hidden_entry();
        let large = crate::atomic_file::noise(5_000);
        for sdk in SDKS {
            for (folder, target) in [(R, Target::SharedStorage), (APP, Target::AppFolder)] {
                let d = rooted(sdk);
                d.tar_miscounts_from(4_096);
                let mut s = Sender::new(&d, folder, target, Source::Backup);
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

    /// tar on Android 9 and 10 reads a long name with a single `read`. When only a part of it
    /// is there yet, it loses its place in the archive, and ends as if all was well.
    #[test]
    fn long_names_arrive_on_every_android() {
        let part = |c: &str, len: usize| c.repeat(len);
        let a_file = |path: String| file(&path, 3);
        let a_folder = |path: String| EntryMeta {
            kind: EntryKind::Dir,
            ..file(&path, 0)
        };
        let a_link = |path: String, target: String| EntryMeta {
            kind: EntryKind::Symlink { target },
            ..file(&path, 0)
        };
        for sdk in SDKS {
            for (folder, target) in [(R, Target::SharedStorage), (APP, Target::AppFolder)] {
                let mut entries = vec![
                    a_file("a.jpg".into()),
                    a_file(part("b", 100)),
                    a_file(part("c", 101)),
                    a_folder(format!("{}/{}", part("d", 60), part("e", 60))),
                    a_file(format!("{0}/{1}/{1}", part("d", 60), part("e", 60))),
                    // The longest name for one header, and two that are one byte longer.
                    a_file(format!("{}/{}", part("f", 154), part("g", 100))),
                    a_file(format!("{}/{}", part("f", 155), part("g", 100))),
                    a_file(format!("{}/{}", part("f", 154), part("g", 101))),
                    a_folder(part("h", 200)),
                    a_file(format!("{0}/{0}/{0}", part("h", 200))),
                    a_file("ü".repeat(127)),
                ];
                if target == Target::AppFolder {
                    entries.push(a_link("short".into(), part("i", 100)));
                    entries.push(a_link("to a long name".into(), part("i", 101)));
                    entries.push(a_link(part("k", 101), "a.jpg".into()));
                }
                entries.push(a_file("z.jpg".into()));
                let d = rooted(sdk);
                d.long_names_arrive_in_pieces();
                let mut s = Sender::new(&d, folder, target, Source::Backup);
                for e in &entries {
                    s.send(e, &mut &b"abc"[..e.kind.file_size().unwrap_or(0) as usize])
                        .unwrap();
                }
                s.finish().unwrap();
                for e in &entries {
                    let path = format!("{folder}/{}", e.path);
                    let there = match &e.kind {
                        EntryKind::File { .. } => {
                            d.file(&path) == Some((b"abc".to_vec(), 1_600_000_001))
                        }
                        EntryKind::Dir => d.exists(&path),
                        EntryKind::Symlink { target } => d.link(&path).as_ref() == Some(target),
                    };
                    assert!(there, "{sdk} {target:?}: {}", e.path);
                }
                // Most long names fit into one header, so tar can still take them.
                let tars = d.log().iter().filter(|c| c.contains("tar -x")).count();
                let alone = d.log().len() - tars;
                let expected = match (sdk < 30, target) {
                    (false, _) => 0,
                    (true, Target::AppFolder) => 8,
                    (true, _) => 6,
                };
                assert_eq!(alone, expected, "{sdk} {target:?}: {:#?}", d.log());
            }
        }
    }

    /// chmod would take more than nine bits for something else, or refuse them.
    #[test]
    fn what_is_written_alone_gets_only_the_permissions_of_its_mode() {
        let d = rooted(29);
        let mut s = Sender::new(&d, APP, Target::AppFolder, Source::Backup);
        for (path, mode, kind) in [
            ("a", 0o100_640, EntryKind::File { size: 1 }),
            ("b", 0o040_751, EntryKind::Dir),
        ] {
            let path = path.repeat(200);
            let entry = EntryMeta {
                mode,
                kind,
                ..file(&path, 1)
            };
            s.send(&entry, &mut &b"1"[..]).unwrap();
        }
        s.finish().unwrap();
        let log = d.log();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].contains(" 640 &&"), "{}", log[0]);
        assert!(log[1].contains(" 751 &&"), "{}", log[1]);
    }

    #[test]
    fn a_file_written_alone_that_breaks_off_is_an_error() {
        let data = hidden_entry();
        for lost_silently in [true, false] {
            let d = rooted(34);
            let mut s = Sender::new(&d, R, Target::SharedStorage, Source::Backup);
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
        let mut s = Sender::new(&d, R, Target::SharedStorage, Source::Backup);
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
                        let mut s = Sender::new(&d, R, Target::SharedStorage, Source::Backup);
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
            let mut s = Sender::new(&d, R, Target::SharedStorage, Source::Backup);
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
            let mut s = Sender::new(&d, folder, target, Source::Backup);
            s.send(&file(sent, 1), &mut &b"1"[..]).unwrap();
            let kind = if is_folder {
                EntryKind::Dir
            } else {
                EntryKind::File { size: 1 }
            };
            s.accept(path, &kind)
        };
        for target in [Target::SharedStorage, Target::AppFolder] {
            for (sent, path, is_folder, says) in [
                ("f", "f/x", false, "has f as a file"),
                ("f", "f/x/y", true, "has f as a file"),
                ("f/x", "f", false, "twice"),
                ("f", "f", false, "twice"),
                ("f", "f", true, "twice"),
            ] {
                let why = refuses(target, sent, path, is_folder).unwrap();
                assert!(why.contains(says), "{sent} {path}: {why}");
            }
            for (sent, path, is_folder) in [("f/x", "f", true), ("f", "fx", false)] {
                let why = refuses(target, sent, path, is_folder);
                assert_eq!(why, None, "{sent} {path}");
            }
        }
        // Two files on the old phone, one on this one: the first stays.
        for (sent, path, names) in [
            ("F", "f/x", "F"),
            ("F/x", "f", "F"),
            ("Ä.jpg", "ä.JPG", "Ä.jpg"),
        ] {
            let why = refuses(Target::SharedStorage, sent, path, false);
            assert!(why.is_some_and(|w| w.ends_with(names)), "{sent} {path}");
            let why = refuses(Target::AppFolder, sent, path, false);
            assert_eq!(why, None, "{sent} {path}");
        }
        for path in ["n".repeat(256), "d/".repeat(2_100)] {
            let why = refuses(Target::AppFolder, "f", &path, false);
            assert!(why.is_some_and(|w| w.contains("too long")));
        }
    }
}

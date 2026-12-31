//! Fake phone: its `tar`, which clashes, miscounts and gives up like the real one.
//!
//! What it does with an entry that does not fit follows the source of toybox `tar` in Android
//! 9, 10, 11, 12, 13, 14 and 16. `real_device_tar_does_what_the_fakes_does` compares both.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};

use super::FakeDevice;
use super::faults::{Cut, End};
use super::tree::{Last, Node, Tree};
use crate::category::phone_tar::{MAKE_FOLDER_SCRIPT, MAKE_LINK_SCRIPT, WRITE_ONE_SCRIPT};
use crate::device::cmd::CONFIRMATION;
use crate::device::{CmdOutput, STORAGE_ROOT, SinkStream, SourceStream};
use crate::{Error, Result};

/// mtime of a file tar was still writing when the stream broke (tar sets the real one last).
pub const PARTIAL_MTIME: u64 = 1_900_000_000;

const BLOCK: usize = 512;

/// `tar` on Android 9 and 10 keeps a size in 32 bits with a sign: this is the first one it
/// gets wrong.
pub(super) const INT_LIMIT: u64 = 1 << 31;

/// Like toybox `tar -c -C root names…`: entry names keep a leading `./` if the name has one.
/// Names that are missing and files in `unopenable` are left out; the errors name them.
fn create(
    fs: &Tree,
    root: &str,
    names: &[&str],
    skips: &[String],
    unopenable: &BTreeSet<String>,
    raw_names: &BTreeMap<String, Vec<u8>>,
    sdk: u32,
) -> (Vec<u8>, Vec<String>) {
    let old = sdk < 30;
    let mut b = tar::Builder::new(Vec::new());
    let mut errors = Vec::new();
    for name in names {
        let Some(base) = fs
            .walk(&format!("{root}/{name}"), Last::Keep)
            .ok()
            .filter(|place| place.missing == 0)
            .map(|place| place.path)
        else {
            errors.push(format!("tar: {name}: No such file or directory"));
            continue;
        };
        for (path, node) in fs.under(&base) {
            let rel = format!("{name}{}", &path[base.len()..]);
            let rel = rel.as_str();
            if skips.iter().any(|s| match s.strip_suffix("/*") {
                Some(dir) => rel.starts_with(&format!("{dir}/")),
                None => rel == s || rel.starts_with(&format!("{s}/")),
            }) {
                continue;
            }
            let folder = unopenable
                .iter()
                .find(|u| path.starts_with(&format!("{u}/")));
            if folder.is_some() {
                continue;
            }
            let mut h = tar::Header::new_gnu();
            if let Some(raw) = raw_path(path, rel, raw_names) {
                let (kind, data, mtime) = match node {
                    Node::Dir { mtime } => (tar::EntryType::Directory, &[][..], mtime),
                    Node::File { data, mtime } => (tar::EntryType::Regular, &data[..], mtime),
                    Node::Link { .. } => panic!("not needed so far"),
                };
                h.as_old_mut().name[..raw.len()].copy_from_slice(&raw);
                h.set_entry_type(kind);
                h.set_size(data.len() as u64);
                h.set_mode(0o660);
                h.set_mtime(*mtime);
                h.set_cksum();
                b.append(&h, data).unwrap();
                continue;
            }
            match node {
                Node::Dir { mtime } => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_size(0);
                    h.set_mode(0o771);
                    h.set_mtime(*mtime);
                    b.append_data(&mut h, rel, std::io::empty()).unwrap();
                    if unopenable.contains(path) {
                        let no = if sdk < 29 { "No " } else { "" };
                        errors.push(format!("tar: {no}{rel}: Permission denied"));
                    }
                }
                Node::File { data, mtime } => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_size(data.len() as u64);
                    h.set_mode(0o660);
                    h.set_mtime(*mtime);
                    if unopenable.contains(path) {
                        errors.push(format!("tar: can't open '{rel}': Permission denied"));
                        if old {
                            h.set_path(rel).unwrap();
                            h.set_cksum();
                            b.get_mut().extend_from_slice(h.as_bytes());
                        }
                        continue;
                    }
                    b.append_data(&mut h, rel, data.as_slice()).unwrap();
                }
                Node::Link { target, .. } if old && target.len() >= 100 => {
                    // It ends right here, without the end of the archive.
                    let archive = b.get_ref().clone();
                    errors.push(format!("tar: '{target}' > 100 bytes"));
                    return (archive, errors);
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
    (b.into_inner().unwrap(), errors)
}

/// `rel`, which is the end of `path`, with the real bytes of its names; None when all of them
/// are text.
fn raw_path(path: &str, rel: &str, raw_names: &BTreeMap<String, Vec<u8>>) -> Option<Vec<u8>> {
    let mut found = false;
    let mut at = path.len() - rel.trim_start_matches("./").len();
    let mut raw = b"./".to_vec();
    for name in path[at..].split('/') {
        if raw.len() > 2 {
            raw.push(b'/');
            at += 1;
        }
        at += name.len();
        let real = raw_names.get(&path[..at]);
        found |= real.is_some();
        raw.extend_from_slice(real.map_or(name.as_bytes(), Vec::as_slice));
    }
    found.then_some(raw)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    HardLink,
    Link,
    Dir,
    /// Devices and pipes. phonehop never sends one; here they always fail.
    Special,
}

/// Why tar ends before the end of the archive.
enum Stop {
    /// It says so and exits with 1.
    Error(&'static str),
    /// It waits for bytes that do not come. Android 9 and 10 do this when the input ends in the
    /// zeros that fill up a file's last block (`tar_skip` in its source).
    Never,
}

impl From<&'static str> for Stop {
    fn from(why: &'static str) -> Stop {
        Stop::Error(why)
    }
}

/// What became of an entry's data. Data that nobody read is taken for the next header.
#[derive(PartialEq, Eq)]
enum Data {
    Read,
    Unread,
}

/// A running `tar -x`.
struct Extract<'a> {
    /// The phone's clock: the date of a file this tar was still writing.
    now: u64,
    fs: &'a mut Tree,
    sdk: u32,
    /// See `FakeDevice::tar_miscounts_from`.
    int_limit: u64,
    /// See `FakeDevice::long_names_arrive_in_pieces`.
    names_in_pieces: bool,
    /// See `checks_names`.
    checks_names: bool,
    /// The folder of `-C`.
    root: String,
    input: &'a [u8],
    at: usize,
    /// Where Android 9 and 10 think they are: a size they take for negative moves them back.
    count: i64,
    errors: Vec<String>,
}

fn name_in(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).to_string()
}

/// Does the old tar fail to read this size? It reads block by block, and takes a last block
/// of less than nothing for a very large one. (By chance it does not notice −1.)
fn misread(understood: i64) -> bool {
    (1 - BLOCK as i64..-1).contains(&understood)
}

/// Would this phone's tar take the block for a header? The sum leaves out the last 12 bytes.
/// Android 9 and 10 want "ustar" and a number in the 8 bytes for the sum. Later versions also
/// take a header without a magic, and read the number with `sscanf("%8o")`: it does not count
/// the blanks before the number, so that can go on into the next field.
fn is_header(block: &[u8], old: bool) -> bool {
    let summed = block[..148].iter().chain(&block[156..500]);
    let sum = 8 * i64::from(b' ') + summed.map(|b| i64::from(*b)).sum::<i64>();
    let magic = block[257..].starts_with(b"ustar");
    if !(magic || !old && block[257] == 0) || !old && !b"0 ".contains(&block[148]) {
        return false;
    }
    let field = if old { &block[148..156] } else { &block[148..] };
    let blanks = field.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let plus = usize::from(field.get(blanks) == Some(&b'+'));
    let number = field[blanks..].iter().take(8).skip(plus);
    let number = number.take_while(|b| (b'0'..b'8').contains(*b));
    let said = number.fold(0, |n, b| n * 8 + i64::from(b - b'0'));
    said == sum && (old || said != 0)
}

/// The `path=` of a pax header: records of `LEN NAME=VALUE\n`.
fn pax_path(mut records: &[u8]) -> Option<String> {
    while !records.is_empty() {
        let space = records.iter().position(|b| *b == b' ')?;
        let len: usize = std::str::from_utf8(&records[..space]).ok()?.parse().ok()?;
        let record = records.get(space + 1..len.checked_sub(1)?)?;
        if let Some(path) = record.strip_prefix(b"path=") {
            return Some(String::from_utf8_lossy(path).to_string());
        }
        records = &records[len..];
    }
    None
}

impl Extract<'_> {
    /// Android 9 and 10.
    fn old(&self) -> bool {
        self.sdk < 30
    }

    /// The size this phone's tar understands. It can be negative.
    fn understood(&self, size: u64) -> i64 {
        if !self.old() {
            return size as i64;
        }
        let low = (size % (2 * self.int_limit)) as i64;
        if low >= self.int_limit as i64 {
            low - 2 * self.int_limit as i64
        } else {
            low
        }
    }

    /// The next `size` bytes; fewer when the input ends before.
    fn take(&mut self, size: u64) -> &[u8] {
        let from = self.at;
        let left = self.input.len() - from;
        self.at += usize::try_from(size).map_or(left, |n| n.min(left));
        self.count += (self.at - from) as i64;
        &self.input[from..self.at]
    }

    /// Reads over `size` bytes.
    fn skip(&mut self, size: u64) -> std::result::Result<(), Stop> {
        if self.take(size).len() as u64 == size {
            Ok(())
        } else if self.old() {
            Err(Stop::Never)
        } else {
            Err(Stop::Error("EOF"))
        }
    }

    /// To the end of the archive; an Err ends tar at once.
    fn run(&mut self) -> std::result::Result<(), Stop> {
        let (mut long_name, mut long_link) = (None, None);
        let (mut size, mut blank) = (0u64, false);
        loop {
            // The old tar counts the bytes it read; the new one goes by the last header's
            // size, whether it read that data or not.
            let read = if self.old() { self.count } else { size as i64 };
            // After a negative count this is more than one block.
            let pad = match read % BLOCK as i64 {
                0 => 0,
                rest => BLOCK as i64 - rest,
            };
            self.skip(pad as u64)?;
            let first = self.at == 0;
            let block = self.take(BLOCK as u64).to_vec();
            if first && !self.old() && (block.len() < BLOCK || !is_header(&block, false)) {
                return Err("Not tar".into()); // an archive without entries, too
            }
            match block.len() {
                0 if self.old() => return Err("read error".into()),
                0 => return Ok(()),
                BLOCK => {}
                _ if self.old() => return Err("invalid tar format".into()),
                _ => return Err("short header".into()),
            }
            if block[0] == 0 {
                if blank {
                    return Ok(());
                }
                (blank, size) = (true, 0);
                continue;
            }
            if !is_header(&block, self.old()) {
                return Err(Stop::Error(if self.old() {
                    "invalid tar format"
                } else {
                    "bad header"
                }));
            }
            if !self.old() {
                blank = false;
            }
            let header = tar::Header::from_byte_slice(&block);
            if self.old() && block[124] & 0x80 != 0 {
                return Err("invalid param".into()); // a size of 8 GiB or more is not in octal
            }
            let understood = self.understood(header.entry_size().map_err(|_| "bad header")?);
            // Nothing is copied for a negative size.
            size = understood.max(0) as u64;
            let kind = match block[156] {
                b'L' | b'K' | b'x' => {
                    let data = self.take(size).to_vec();
                    if (data.len() as u64) < size {
                        return Err("short read".into());
                    }
                    if self.old() && self.names_in_pieces && block[156] != b'x' && size > 0 {
                        self.at -= 1; // it counts the byte that it did not get
                    }
                    match block[156] {
                        b'L' => long_name = Some(name_in(&data)),
                        b'K' => long_link = Some(name_in(&data)),
                        // Android 11 ignores this path, a mistake of its own. phonehop never
                        // sends one, so the fake does not tell the versions apart.
                        _ => long_name = pax_path(&data).or(long_name),
                    }
                    continue;
                }
                0 | b'0' | b'7' => Kind::File,
                b'1' => Kind::HardLink,
                b'2' => Kind::Link,
                b'5' => Kind::Dir,
                b'3' | b'4' | b'6' => Kind::Special,
                _ => {
                    self.skip(size)?;
                    continue;
                }
            };
            if !self.old() && kind != Kind::File {
                size = 0;
            }
            let name = long_name.take().unwrap_or_else(|| {
                let (prefix, name) = (name_in(&block[345..500]), name_in(&block[..100]));
                if block[257..].starts_with(b"ustar\0") && !prefix.is_empty() {
                    format!("{prefix}/{name}")
                } else {
                    name
                }
            });
            let link = long_link
                .take()
                .unwrap_or_else(|| name_in(&block[157..257]));
            let mtime = header.mtime().unwrap_or(0);
            if self.old() && block[345] != 0 && name.len() > 255 {
                return Err("filename too long".into());
            }
            let name = name.trim_end_matches('/');
            if self.extract(kind, name, &link, understood, mtime)? == Data::Read {
                let whole = self.take(size).len() as u64 == size;
                self.count += understood.min(0);
                if !whole || misread(understood) {
                    return Err("short read".into());
                }
            }
        }
    }

    fn error(&mut self, name: &str, why: &str) {
        self.errors.push(format!("tar: {name}: {why}"));
    }

    fn extract(
        &mut self,
        kind: Kind,
        name: &str,
        link: &str,
        understood: i64,
        mtime: u64,
    ) -> std::result::Result<Data, &'static str> {
        let size = understood.max(0) as u64;
        let full = format!("{}/{name}", self.root);
        let (above, last) = full.rsplit_once('/').expect("root is absolute");
        if self.old() {
            if name.contains("/../") || name.ends_with("/..") {
                self.error(name, "drop"); // but it goes on, and writes the file
            }
            // A folder that cannot be made ends the entry, and nobody reads its data. A file
            // right above it is not noticed here (`mkdir` says "exists"), only below.
            if self.fs.walk(above, Last::Follow).is_err() {
                self.error(name, "not created");
                return Ok(Data::Unread);
            }
        } else {
            let end = if kind == Kind::Dir {
                Last::Keep
            } else {
                Last::Follow
            };
            let inside = format!("{}/", self.root);
            match self.fs.walk(&full, end) {
                Err(_) => {
                    self.error(name, "bad symlink");
                    return Ok(Data::Read);
                }
                Ok(place) if !format!("{}/", place.path).starts_with(&inside) => {
                    self.error(name, "not under the folder");
                    return Ok(Data::Read);
                }
                Ok(place) if kind == Kind::Dir => {
                    if !matches!(self.fs.get(&place.path), None | Some(Node::Dir { .. })) {
                        self.fs.remove(&place.path);
                    }
                }
                Ok(_) => {}
            }
        }
        match self.fs.below_a_dead_link(&full) {
            None => {}
            Some(1) => {
                self.error(name, "can't create");
                return Ok(Data::Read);
            }
            Some(_) => {
                self.error(name, "can't mkdir");
                return Ok(Data::Unread);
            }
        }
        let Ok(place) = self.fs.walk(&full, Last::Keep) else {
            self.error(name, "can't open");
            return Ok(Data::Read);
        };
        let existing = self.fs.get(&place.path);
        if kind == Kind::Dir {
            // `mkdir` on a name that is taken fails, and that is not looked at.
            if matches!(existing, None | Some(Node::Dir { .. })) {
                let _ = self.fs.put(&full, Node::Dir { mtime });
            }
            return Ok(Data::Read);
        }
        match existing {
            None => {}
            Some(Node::Dir { .. }) => {
                let empty = self.fs.under(&place.path).count() == 1;
                if self.old() {
                    self.error(name, "can't open");
                    return Ok(Data::Read);
                }
                if self.sdk < 31 || !empty {
                    self.error(name, "can't remove");
                    return Ok(Data::Unread);
                }
                self.fs.remove(&place.path);
            }
            Some(_) => self.fs.remove(&place.path),
        }
        if kind == Kind::File && self.checks_names && has_an_odd_name(&full) {
            self.error(name, NOT_PERMITTED);
            return Ok(Data::Read);
        }
        let node = match kind {
            Kind::File => {
                let left = &self.input[self.at..];
                let mut data = left[..left.len().min(size as usize)].to_vec();
                // Input that ends inside a file leaves it cut short, stamped "now".
                let whole = data.len() as u64 == size && !misread(understood);
                if !whole && self.old() {
                    data.truncate(data.len() / BLOCK * BLOCK); // it writes block by block
                }
                let mtime = if whole { mtime } else { self.now };
                Node::File { data, mtime }
            }
            Kind::Link => Node::Link {
                target: link.to_string(),
                mtime,
            },
            Kind::HardLink => match self.fs.look(&format!("{}/{link}", self.root)) {
                Ok((_, node @ Node::File { .. })) => node.clone(),
                _ => {
                    self.error(name, "can't link");
                    return Ok(Data::Read);
                }
            },
            Kind::Dir | Kind::Special => {
                self.error(name, "can't create");
                return Ok(Data::Read);
            }
        };
        // A new file has the name that was sent, also when it took another one's place.
        let above = self.fs.walk(above, Last::Follow).expect("walked before");
        self.fs
            .put(&format!("{}/{last}", above.path), node)
            .map_err(|_| "can't create")?;
        Ok(Data::Read)
    }
}

const NOT_PERMITTED: &str = "Operation not permitted";

/// From Android 11 on, Android's media storage makes the new files of the shared storage. What
/// is written below `/data/media` goes past it.
fn checks_names(dev: &FakeDevice, path: &str) -> bool {
    dev.info.sdk >= 30 && path.starts_with(STORAGE_ROOT)
}

/// Does this path have a character that Android's `FileUtils.sanitizePath` changes?
fn has_an_odd_name(path: &str) -> bool {
    let odd = |c: char| matches!(c, '\0'..='\x1f' | '\x7f') || "\"*:<>?\\|".contains(c);
    path.contains(odd)
}

/// `tar -x`. None: it would never end.
fn extract(dev: &FakeDevice, root: &str, input: &[u8]) -> Option<CmdOutput> {
    let checks_names = checks_names(dev, root);
    let mut st = dev.state.lock().unwrap();
    let int_limit = st.faults.tar_int_limit.unwrap_or(INT_LIMIT);
    let names_in_pieces = st.faults.names_in_pieces;
    let root = match st.fs.look(root) {
        Ok((real, Node::Dir { .. })) => real,
        other => {
            let why = other.err().unwrap_or(super::tree::NOT_A_FOLDER);
            let why = format!("tar: chdir '{root}': {why}\n");
            return Some(FakeDevice::out(1, "", &why));
        }
    };
    let now = PARTIAL_MTIME + st.faults.clock_ahead;
    let mut tar = Extract {
        now,
        fs: &mut st.fs,
        sdk: dev.info.sdk,
        int_limit,
        names_in_pieces,
        checks_names,
        root,
        input,
        at: 0,
        count: 0,
        errors: Vec::new(),
    };
    match tar.run() {
        Ok(()) => {}
        Err(Stop::Error(why)) => tar.errors.push(format!("tar: {why}")),
        Err(Stop::Never) => return None,
    }
    let code = i32::from(!tar.errors.is_empty());
    Some(FakeDevice::out(code, "", &tar.errors.join("\n")))
}

/// `tar -c`.
pub(super) fn read_stream(dev: &FakeDevice, a: &[&str]) -> Box<dyn SourceStream> {
    let change = dev.state.lock().unwrap().faults.app_change.take();
    match change {
        Some((package, true)) => dev.update_in_a_new_folder(&package),
        Some((package, false)) => dev.uninstall_app(&package),
        None => {}
    }
    let (a, skips) = take_excludes(a);
    let mut st = dev.state.lock().unwrap();
    let cut = st.faults.backup_cuts.pop_front();
    let mut errors = Vec::new();
    let mut unopenable = st.faults.unopenable.clone();
    // Android 17 emulator, 2026-12-23. Before Android 11 it is no FUSE file system.
    let storage_stopped = if dev.info.sdk < 30 {
        super::tree::NOT_FOUND
    } else {
        "Transport endpoint is not connected"
    };
    let stop = st.faults.storage_stop.take();
    if let Some(stop) = stop {
        let files = st.fs.look(STORAGE_ROOT).into_iter().flat_map(|(real, _)| {
            let all = st.fs.under(&real);
            let files = all.filter(|(_, node)| matches!(node, Node::File { .. }));
            files.map(|(path, _)| path.to_string()).collect::<Vec<_>>()
        });
        unopenable.extend(files.skip(stop.files));
        st.faults.no_storage_for = stop.looks;
        st.sys.framework_running &= !stop.restart;
    } else if st.faults.no_storage_for > 0 && a.get(5) == Some(&STORAGE_ROOT) {
        return Box::new(FakeSource {
            dev: dev.clone(),
            data: Cursor::new(Vec::new()),
            code: 1,
            errors: vec![format!("tar: chdir '{STORAGE_ROOT}': {storage_stopped}")],
            lost: None,
        });
    }
    let (mut bytes, mut code) = match a.as_slice() {
        _ if !skips.is_empty() && st.faults.no_tar_exclude => (Vec::new(), 1),
        // Real tar reads an operand starting with `-` as options and fails.
        ["tar", "-c", "-f", "-", "-C", _, names @ ..]
            if names.iter().any(|n| n.starts_with('-')) =>
        {
            (Vec::new(), 1)
        }
        // The folder itself is there before the first unlock, but what is in it is not.
        ["tar", "-c", "-f", "-", "-C", STORAGE_ROOT, ..] if st.fs.locked => (vec![0; 2 * BLOCK], 1),
        ["tar", "-c", "-f", "-", "-C", root, names @ ..] if !names.is_empty() => {
            if st.fs.look(root).is_ok() {
                let bytes;
                let raw = &st.faults.raw_names;
                (bytes, errors) =
                    create(&st.fs, root, names, &skips, &unopenable, raw, dev.info.sdk);
                if stop.is_some() {
                    for e in &mut errors {
                        *e = e.replace("Permission denied", storage_stopped);
                    }
                }
                let code = if errors.is_empty() {
                    st.faults.tar_exit
                } else {
                    1
                };
                (bytes, code)
            } else {
                (Vec::new(), 1)
            }
        }
        _ => (Vec::new(), 127),
    };
    let mut entries = tar::Archive::new(&bytes[..]);
    if let Ok(entries) = entries.entries() {
        st.data_read += entries.map_while(|e| e.ok()).map(|e| e.size()).sum::<u64>();
    }
    let mut lost = None;
    if let Some(cut) = cut {
        bytes.truncate(cut.after);
        match cut.end {
            End::Exit(with) => code = with,
            End::Gone | End::Unnoticed | End::Restart => lost = Some(dev.info.serial.clone()),
        }
    }
    Box::new(FakeSource {
        dev: dev.clone(),
        data: Cursor::new(bytes),
        code,
        errors,
        lost,
    })
}

/// `tar -x`, one file written by its own command, and a command nobody knows.
pub(super) fn write_stream(dev: &FakeDevice, a: &[&str], confirmed: bool) -> Box<dyn SinkStream> {
    let job = match a {
        ["tar", "-x", "-f", "-", "-C", root] => Ok(Job::Extract(root.to_string())),
        ["sh", "-c", script, "sh", path, folder, time, _mode] if *script == WRITE_ONE_SCRIPT => {
            Ok(Job::WriteOne {
                path: path.to_string(),
                folder: folder.to_string(),
                mtime: seconds(time),
            })
        }
        ["sh", "-c", script, "sh", path, _mode] if *script == MAKE_FOLDER_SCRIPT => {
            Ok(Job::MakeFolder(path.to_string()))
        }
        ["sh", "-c", script, "sh", path, folder, target] if *script == MAKE_LINK_SCRIPT => {
            Ok(Job::MakeLink {
                path: path.to_string(),
                folder: folder.to_string(),
                target: target.to_string(),
            })
        }
        _ => Err((127, "fake: unknown command")),
    };
    let faults = &mut dev.state.lock().unwrap().faults;
    Box::new(FakeSink {
        dev: dev.clone(),
        job,
        confirmed,
        buf: Vec::new(),
        cut: faults.restore_cuts.pop_front(),
        broken: false,
        exit: faults.restore_exit.take(),
    })
}

/// `2026-12-21T14:30:00Z` as seconds. Every Android's `touch -d` reads this form.
fn seconds(time: &str) -> u64 {
    let mut n = time
        .strip_suffix('Z')
        .expect("in UTC")
        .split(['-', 'T', ':'])
        .map(|n| n.parse::<u64>().expect("a number"));
    let mut next = || n.next().expect("six numbers");
    let (y, m, d) = (next(), next(), next());
    let leap = |y: u64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let months = [
        31,
        28 + u64::from(leap(y)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let years: u64 = (1970..y).map(|y| 365 + u64::from(leap(y))).sum();
    let days = years + months[..m as usize - 1].iter().sum::<u64>() + d - 1;
    ((days * 24 + next()) * 60 + next()) * 60 + next()
}

/// `mkdir -p`.
fn make_folder(fs: &mut Tree, folder: &str) -> std::result::Result<(), &'static str> {
    match fs.look(folder) {
        Ok((_, Node::Dir { .. })) => Ok(()),
        Ok(_) => Err("File exists"),
        Err(super::tree::NOT_FOUND) => fs.put(folder, Node::Dir { mtime: 0 }),
        Err(why) => Err(why),
    }
}

fn done(path: &str, result: std::result::Result<(), &'static str>) -> CmdOutput {
    match result {
        Ok(()) => FakeDevice::out(0, "", ""),
        Err(why) => FakeDevice::out(1, "", &format!("sh: {path}: {why}")),
    }
}

/// `mkdir -p`, `rm -f` and `ln -s`.
fn make_link(dev: &FakeDevice, path: &str, folder: &str, target: &str) -> CmdOutput {
    let fs = &mut dev.state.lock().unwrap().fs;
    let made = make_folder(fs, folder).and_then(|()| {
        if let Some(Node::Dir { .. }) = fs.get(path) {
            return Err("Is a directory");
        }
        fs.remove(path);
        let target = target.to_string();
        fs.put(path, Node::Link { target, mtime: 0 })
    });
    done(path, made)
}

/// `cat` into one file. A file that did not arrive whole keeps the time of the last write.
fn write_one(dev: &FakeDevice, path: &str, folder: &str, data: &[u8], mtime: u64) -> CmdOutput {
    let fs = &mut dev.state.lock().unwrap().fs;
    let made = make_folder(fs, folder);
    let there = fs.look(path).ok().map(|(real, node)| (real, node.clone()));
    let refused = there.is_none() && checks_names(dev, path) && has_an_odd_name(path);
    let written = made.and_then(|()| match there {
        _ if refused => Err(NOT_PERMITTED),
        Some((_, Node::Dir { .. })) => Err("Is a directory"),
        // An existing file keeps its name; only its content changes.
        there => {
            let path = there.map_or(path.to_string(), |(real, _)| real);
            let data = data.to_vec();
            fs.put(&path, Node::File { data, mtime })
        }
    });
    done(path, written)
}

/// A `tar -c` that the phone refuses to run.
pub(super) fn no_source(dev: &FakeDevice) -> Box<dyn SourceStream> {
    Box::new(FakeSource {
        dev: dev.clone(),
        data: Cursor::new(Vec::new()),
        code: 1,
        errors: Vec::new(),
        lost: None,
    })
}

/// A command that the phone refuses to run, and that does not read its input.
pub(super) fn no_sink(dev: &FakeDevice, why: &'static str) -> Box<dyn SinkStream> {
    Box::new(FakeSink {
        dev: dev.clone(),
        job: Err((1, why)),
        confirmed: false,
        buf: Vec::new(),
        cut: None,
        broken: false,
        exit: None,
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
    dev: FakeDevice,
    data: Cursor<Vec<u8>>,
    code: i32,
    errors: Vec<String>,
    /// The serial of the phone, if it went away.
    lost: Option<String>,
}

impl Read for FakeSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.data.read(buf)
    }
}

impl SourceStream for FakeSource {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        let killed = {
            let faults = &mut self.dev.state.lock().unwrap().faults;
            std::mem::take(&mut faults.killed_at_tar_end)
        };
        assert!(!killed, "phonehop was killed");
        if let Some(serial) = self.lost {
            return Err(Error::DeviceGone(serial));
        }
        let stderr = match (self.code, self.errors.as_slice()) {
            (0 | 129.., []) => String::new(), // all well, or killed
            (_, []) => "tar: failed".into(),
            (_, errors) => errors.join("\n"),
        };
        Ok(FakeDevice::out(self.code, "", &stderr))
    }

    /// adb is stopped: killed, but what tar said until then has mostly arrived. A phone that
    /// went away is named.
    fn abandon(self: Box<Self>) -> Result<CmdOutput> {
        if let Some(serial) = self.lost {
            return Err(Error::DeviceGone(serial));
        }
        let silent = self.dev.state.lock().unwrap().faults.killed_adb_is_silent;
        let said = if silent {
            String::new()
        } else {
            self.errors.join("\n")
        };
        Ok(FakeDevice::out(-1, "", &said))
    }
}

enum Job {
    /// `tar -x` in this folder.
    Extract(String),
    WriteOne {
        path: String,
        folder: String,
        mtime: u64,
    },
    MakeFolder(String),
    MakeLink {
        path: String,
        folder: String,
        target: String,
    },
}

struct FakeSink {
    dev: FakeDevice,
    /// What to do with the input, or why nothing runs: exit code and stderr.
    job: std::result::Result<Job, (i32, &'static str)>,
    /// See `Cmd::confirmed`.
    confirmed: bool,
    /// What reached the phone.
    buf: Vec<u8>,
    cut: Option<Cut>,
    /// The cut was reached, and the writer was told.
    broken: bool,
    exit: Option<i32>,
}

impl Write for FakeSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let room = self
            .cut
            .map_or(b.len(), |cut| cut.after.saturating_sub(self.buf.len()));
        let n = room.min(b.len());
        self.buf.extend_from_slice(&b[..n]);
        if self.cut.is_some_and(|cut| cut.end == End::Unnoticed) {
            return Ok(b.len());
        }
        if n == 0 && !b.is_empty() {
            self.broken = true;
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for FakeSink {
    fn finish(self: Box<Self>) -> Result<CmdOutput> {
        let lost = matches!(self.cut, Some(cut) if self.broken || cut.end == End::Unnoticed);
        let refuses = self.dev.takes_no_new_files();
        let out = match &self.job {
            Ok(Job::Extract(at) | Job::WriteOne { path: at, .. })
                if refuses && at.starts_with(STORAGE_ROOT) =>
            {
                let why = "tar: a new file: Operation not permitted\ntar: had errors\n";
                Some(FakeDevice::out(1, "", why))
            }
            Ok(Job::Extract(root)) => extract(&self.dev, root, &self.buf),
            Ok(Job::WriteOne {
                path,
                folder,
                mtime,
            }) => {
                let mtime = if lost { self.dev.phone_now() } else { *mtime };
                Some(write_one(&self.dev, path, folder, &self.buf, mtime))
            }
            Ok(Job::MakeFolder(path)) => {
                let made = make_folder(&mut self.dev.state.lock().unwrap().fs, path);
                Some(done(path, made))
            }
            Ok(Job::MakeLink {
                path,
                folder,
                target,
            }) => Some(make_link(&self.dev, path, folder, target)),
            Err((code, why)) => return Ok(FakeDevice::out(*code, "", why)),
        };
        match self.cut.map(|cut| cut.end) {
            Some(End::Gone) if self.broken => {
                return Err(Error::DeviceGone(self.dev.info.serial.clone()));
            }
            Some(End::Exit(code)) if self.broken => {
                return Ok(FakeDevice::out(code, "", "tar: write error"));
            }
            Some(End::Restart) if self.broken => {
                let st = &mut *self.dev.state.lock().unwrap();
                st.faults.no_storage_for = u32::MAX;
                st.sys.framework_running = false;
                return Ok(FakeDevice::out(1, "", "tar: write error"));
            }
            Some(End::Unnoticed) => return Ok(FakeDevice::out(0, "", "")),
            _ => {}
        }
        let mut out = out.expect(
            "the archive ended in the zeros after a file: tar on Android 9 and 10 would wait for ever",
        );
        if let Some(code) = self.exit {
            out.code = code;
            out.stderr = "tar: had errors".into();
        }
        self.dev.empty_files(|faults| &mut faults.emptied);
        self.dev.grow_files();
        if self.confirmed && out.code == 0 {
            out.stdout = format!("{CONFIRMATION}\n").into_bytes();
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;
    use crate::device::cmd::Cmd;
    use crate::model::phone::RootMode;
    use std::collections::BTreeMap;

    const R: &str = "/storage/emulated/0";
    /// Names in app data are compared byte for byte.
    const APP: &str = "/data/data/com.x";
    const OLD: [u32; 2] = [28, 29];
    const NEW: [u32; 3] = [30, 31, 34];

    /// One raw entry: names and sizes a well-behaved tar library refuses to write.
    fn entry(kind: tar::EntryType, name: &str, link: &str, size: u64, data: &[u8]) -> Vec<u8> {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_mode(if kind.is_dir() { 0o771 } else { 0o660 });
        h.set_mtime(5);
        h.set_size(size);
        let old = h.as_old_mut();
        old.name[..name.len()].copy_from_slice(name.as_bytes());
        old.linkname[..link.len()].copy_from_slice(link.as_bytes());
        h.set_cksum();
        let mut v = h.as_bytes().to_vec();
        v.extend_from_slice(data);
        v.resize(v.len().next_multiple_of(512), 0);
        v
    }
    fn file(name: &str, data: &[u8]) -> Vec<u8> {
        entry(tar::EntryType::Regular, name, "", data.len() as u64, data)
    }
    fn dir(name: &str) -> Vec<u8> {
        entry(tar::EntryType::Directory, name, "", 0, b"")
    }
    fn link(name: &str, target: &str) -> Vec<u8> {
        entry(tar::EntryType::Symlink, name, target, 0, b"")
    }
    /// A complete archive.
    fn archive(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut v = entries.concat();
        v.resize(v.len() + 1024, 0);
        v
    }

    fn phone(sdk: u32) -> FakeDevice {
        let d = FakeDevice::android(sdk).with_root(RootMode::Adbd);
        d.put_dir(APP, 0);
        d
    }

    fn send(d: &FakeDevice, root: &str, bytes: &[u8]) -> CmdOutput {
        let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", root]);
        let mut s = d.write_stream(&cmd).unwrap();
        s.write_all(bytes).unwrap();
        s.finish().unwrap()
    }

    fn text(d: &FakeDevice, path: &str) -> Option<String> {
        d.file(path)
            .map(|(data, _)| String::from_utf8_lossy(&data).to_string())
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
    fn data_below_a_file_is_read_as_headers_on_android_9_and_10() {
        let inner = file("evil", b"evil");
        let tar = archive(&[file("f", b"1"), file("f/x/y", &inner), file("g", b"22")]);
        for sdk in OLD {
            let d = phone(sdk);
            assert_eq!(send(&d, APP, &tar).code, 1);
            assert_eq!(text(&d, &format!("{APP}/evil")).unwrap(), "evil", "{sdk}");
        }
        for sdk in NEW {
            let d = phone(sdk);
            assert_eq!(send(&d, APP, &tar).code, 1);
            assert!(!d.exists(&format!("{APP}/evil")), "{sdk}");
            assert_eq!(text(&d, &format!("{APP}/g")).unwrap(), "22", "{sdk}");
            assert_eq!(text(&d, &format!("{APP}/f")).unwrap(), "1", "{sdk}");
        }
    }

    #[test]
    fn a_file_right_below_a_file_is_only_left_out() {
        let inner = file("evil", b"evil");
        let tar = archive(&[file("f", b"1"), file("f/x", &inner), file("g", b"22")]);
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            assert_eq!(send(&d, APP, &tar).code, 1);
            assert!(!d.exists(&format!("{APP}/evil")), "{sdk}");
            assert!(!d.exists(&format!("{APP}/f/x")), "{sdk}");
            assert_eq!(text(&d, &format!("{APP}/g")).unwrap(), "22", "{sdk}");
        }
    }

    #[test]
    fn a_file_where_the_phone_has_a_full_folder_derails_android_11_and_later() {
        let inner = file("evil", b"evil");
        let tar = archive(&[file("plan", &inner), file("g", b"22")]);
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            d.put_file(&format!("{APP}/plan/a.txt"), b"mine", 1);
            assert_eq!(send(&d, APP, &tar).code, 1);
            assert_eq!(text(&d, &format!("{APP}/plan/a.txt")).unwrap(), "mine");
            assert_eq!(d.exists(&format!("{APP}/evil")), sdk >= 30, "{sdk}");
        }
    }

    /// `MediaProvider.insertFileIfNecessaryForFuse` compares the whole path of a new file with a
    /// cleaned one; a new folder is not looked at. Below `/data/media` nothing is.
    #[test]
    fn a_new_file_in_shared_storage_has_no_odd_name_from_android_11_on() {
        let odd = [
            "a:b", "a?b", "a\"b", "a*b", "a<b", "a>b", "a|b", "a\\b", "a\nb", "a\u{7f}b",
        ];
        for name in odd {
            let tar = archive(&[
                dir(&format!("DCIM/{name}/")),
                file(&format!("DCIM/{name}/in.jpg"), b"1"),
                file(&format!("DCIM/{name}.jpg"), b"22"),
                file("DCIM/last \u{85}.jpg ", b"333"),
            ]);
            for sdk in OLD.into_iter().chain(NEW) {
                let d = phone(sdk);
                d.put_file(&format!("{STORAGE_ROOT}/DCIM/{name}.jpg"), b"mine", 1);
                let out = send(&d, STORAGE_ROOT, &tar);
                let at = |rel: &str| text(&d, &format!("{STORAGE_ROOT}/DCIM/{rel}"));
                assert_eq!(out.code, i32::from(sdk >= 30), "{name:?} {sdk}: {out:?}");
                assert!(
                    d.exists(&format!("{STORAGE_ROOT}/DCIM/{name}")),
                    "{name:?} {sdk}"
                );
                assert_eq!(at("last \u{85}.jpg ").unwrap(), "333", "{name:?} {sdk}");
                // Tar deletes what is there, and is refused then.
                let there = [at(&format!("{name}/in.jpg")), at(&format!("{name}.jpg"))];
                let want = [Some("1".to_string()), Some("22".to_string())];
                let want = if sdk < 30 { want } else { [None, None] };
                assert_eq!(there, want, "{name:?} {sdk}");

                assert_eq!(send(&d, APP, &tar).code, 0, "{name:?} {sdk}");
            }
        }
    }

    #[test]
    fn an_empty_folder_gives_way_to_a_file_from_android_12_on() {
        let tar = archive(&[file("plan", b"text")]);
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            d.put_dir(&format!("{APP}/plan"), 1);
            let code = send(&d, APP, &tar).code;
            let written = text(&d, &format!("{APP}/plan")).is_some();
            assert_eq!((code, written), (i32::from(sdk < 31), sdk >= 31), "{sdk}");
        }
    }

    #[test]
    fn a_folder_takes_the_place_of_a_file_from_android_11_on() {
        let tar = archive(&[dir("plan/"), file("plan/a.txt", b"new")]);
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            d.put_file(&format!("{APP}/plan"), b"mine", 1);
            let code = send(&d, APP, &tar).code;
            assert_eq!(code, i32::from(sdk < 30), "{sdk}");
            let kept = text(&d, &format!("{APP}/plan")).is_some();
            assert_eq!(kept, sdk < 30, "{sdk}");
            assert_eq!(d.exists(&format!("{APP}/plan/a.txt")), sdk >= 30, "{sdk}");
        }
    }

    #[test]
    fn sizes_from_2_gib_on_are_miscounted_on_android_9_and_10() {
        let inner = file("evil", b"evil");
        let huge = entry(tar::EntryType::Regular, "v.mp4", "", 3 << 30, &inner);
        for sdk in OLD {
            let d = phone(sdk);
            assert_eq!(send(&d, APP, &archive(std::slice::from_ref(&huge))).code, 1);
            assert_eq!(text(&d, &format!("{APP}/v.mp4")).unwrap(), "", "{sdk}");
            assert!(d.exists(&format!("{APP}/evil")), "{sdk}");
            // It also loses count of where it is, and misses what comes next
            // without a word.
            let d = phone(sdk);
            let odd = entry(
                tar::EntryType::Regular,
                "v.mp4",
                "",
                (2 << 30) + 100,
                &inner,
            );
            assert_eq!(send(&d, APP, &archive(&[odd, file("next", b"n")])).code, 0);
            assert!(!d.exists(&format!("{APP}/next")), "{sdk}");
            // Zeros look like the end of the archive: nothing says that `next` is lost.
            let d = phone(sdk);
            let zeros = entry(tar::EntryType::Regular, "v.mp4", "", 3 << 30, &[0; 2_048]);
            assert_eq!(
                send(&d, APP, &archive(&[zeros, file("next", b"n")])).code,
                0
            );
            assert!(!d.exists(&format!("{APP}/next")), "{sdk}");
        }
        // From 4 GiB on only the low 32 bits count.
        let wrapped = entry(tar::EntryType::Regular, "v.mp4", "", (4 << 30) + 3, b"abc");
        let d = phone(29);
        assert_eq!(send(&d, APP, &archive(&[wrapped])).code, 0);
        assert_eq!(text(&d, &format!("{APP}/v.mp4")).unwrap(), "abc");
        for sdk in NEW {
            let d = phone(sdk);
            assert_eq!(send(&d, APP, &archive(std::slice::from_ref(&huge))).code, 1);
            assert!(!d.exists(&format!("{APP}/evil")), "{sdk}");
        }
    }

    #[test]
    fn names_and_links_out_of_the_folder_work_only_on_android_9_and_10() {
        let out = "/data/data/other";
        let tar = archive(&[
            file("../other/a", b"a"),
            link("l", out),
            file("l/b", b"b"),
            file("in", b"in"),
        ]);
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            d.put_dir(out, 0);
            let code = send(&d, APP, &tar).code;
            assert_eq!(code, i32::from(sdk >= 30), "{sdk}");
            assert_eq!(d.exists(&format!("{out}/a")), sdk < 30, "{sdk}");
            assert_eq!(d.exists(&format!("{out}/b")), sdk < 30, "{sdk}");
            assert!(d.exists(&format!("{APP}/in")), "{sdk}");
        }
    }

    #[test]
    fn a_name_with_dots_in_the_middle_is_written_and_reported_on_android_9_and_10() {
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            let tar = archive(&[dir("a"), file("a/../b", b"b")]);
            assert_eq!(send(&d, APP, &tar).code, i32::from(sdk < 30), "{sdk}");
            assert_eq!(text(&d, &format!("{APP}/b")).unwrap(), "b", "{sdk}");
        }
    }

    #[test]
    fn a_hard_link_gets_the_data_of_its_target() {
        let hard = entry(tar::EntryType::Link, "b", "a", 0, b"");
        let lost = entry(tar::EntryType::Link, "c", "nothing", 0, b"");
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            let tar = archive(&[file("a", b"data"), hard.clone()]);
            assert_eq!(send(&d, APP, &tar).code, 0);
            assert_eq!(text(&d, &format!("{APP}/b")).unwrap(), "data");
            assert_eq!(send(&d, APP, &archive(std::slice::from_ref(&lost))).code, 1);
            assert!(!d.exists(&format!("{APP}/c")));
        }
    }

    #[test]
    fn an_archive_without_its_end_is_complete_for_android_11_and_later() {
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            let code = send(&d, APP, &file("a", b"data")).code;
            assert_eq!(code, i32::from(sdk < 30), "{sdk}");
            assert!(d.exists(&format!("{APP}/a")));
        }
    }

    #[test]
    fn an_archive_without_entries_is_refused_from_android_11_on() {
        for sdk in OLD.into_iter().chain(NEW) {
            let empty = archive(&[]);
            let out = send(&phone(sdk), APP, &empty);
            assert_eq!(out.code, i32::from(sdk >= 30), "{sdk}");
            assert_eq!(out.stderr.contains("Not tar"), sdk >= 30, "{sdk}");
            assert_eq!(send(&phone(sdk), APP, b"").code, 1, "{sdk}");
        }
    }

    #[test]
    fn a_file_cut_short_has_whole_blocks_on_android_9_and_10() {
        let tar = archive(&[file("f", &[b'f'; 5_000])]);
        for sdk in OLD.into_iter().chain(NEW) {
            let d = phone(sdk);
            assert_eq!(send(&d, APP, &tar[..512 + 700]).code, 1);
            let len = d.file(&format!("{APP}/f")).unwrap().0.len();
            assert_eq!(len, if sdk < 30 { 512 } else { 700 }, "{sdk}");
        }
    }

    #[test]
    fn an_archive_cut_in_the_padding_after_a_file() {
        let tar = archive(&[file("f", &[b'f'; 5_000])]);
        let cut = 512 + 5_050;
        for sdk in OLD.into_iter().chain(NEW) {
            // When the phone is lost, its tar is gone too.
            let d = phone(sdk);
            d.cut_next_restore_after(cut);
            let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", APP]);
            let mut s = d.write_stream(&cmd).unwrap();
            assert!(s.write_all(&tar).is_err());
            assert!(matches!(s.finish(), Err(Error::DeviceGone(_))), "{sdk}");
            assert_eq!(d.file(&format!("{APP}/f")).unwrap().0.len(), 5_000);
        }
        for sdk in NEW {
            assert_eq!(send(&phone(sdk), APP, &tar[..cut]).code, 1, "{sdk}");
        }
    }

    #[test]
    #[should_panic(expected = "would wait for ever")]
    fn a_tar_that_never_ends_stops_the_test() {
        let tar = archive(&[file("f", &[b'f'; 5_000])]);
        send(&phone(29), APP, &tar[..512 + 5_000]);
    }

    #[test]
    fn nothing_is_made_below_a_link_that_leads_nowhere() {
        for sdk in OLD.into_iter().chain(NEW) {
            for name in ["l/x", "l/y/x"] {
                let d = phone(sdk);
                d.put_link(&format!("{APP}/l"), "nowhere");
                let tar = archive(&[file(name, b"x"), file("after", b"a")]);
                assert_eq!(send(&d, APP, &tar).code, 1, "{sdk} {name}");
                assert!(!d.exists(&format!("{APP}/nowhere")), "{sdk} {name}");
            }
        }
    }

    #[test]
    fn root_is_needed_to_read_as_root() {
        let d = FakeDevice::android(34);
        d.put_file(&format!("{APP}/f"), b"x", 1);
        let cmd = Cmd::new("tar").args(["-c", "-f", "-", "-C", APP, "f"]);
        let mut s = d.read_stream(&cmd.root()).unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        assert_eq!((bytes.len(), s.finish().unwrap().code), (0, 1));
    }

    #[test]
    fn a_missing_folder_is_an_error_both_ways() {
        let d = phone(34);
        let out = send(&d, "/data/data/none", &archive(&[file("a", b"a")]));
        assert_eq!(out.code, 1);
        assert!(!d.exists("/data/data/none/a"));
        let cmd = Cmd::new("tar").args(["-c", "-f", "-", "-C", "/data/data/none", "./a"]);
        let mut s = d.read_stream(&cmd).unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        assert_eq!((bytes.len(), s.finish().unwrap().code), (0, 1));
    }

    #[test]
    fn shared_storage_has_one_file_per_name_whatever_its_case() {
        for (sdk, on_phone, sent, same) in [
            (29, "Report.pdf", "report.PDF", true),
            (34, "Report.pdf", "report.PDF", true),
            // Android 11+: the kernel compares decomposed, case-folded names.
            (34, "Cafe\u{301}.pdf", "Caf\u{e9}.pdf", true),
            (34, "STRASSE.pdf", "Stra\u{df}e.pdf", true),
            (29, "Cafe\u{301}.pdf", "Caf\u{e9}.pdf", false),
        ] {
            let d = phone(sdk);
            d.put_file(&format!("{R}/Download/{on_phone}"), b"mine", 1);
            let tar = archive(&[file(&format!("download/{sent}"), b"theirs")]);
            assert_eq!(send(&d, R, &tar).code, 0);
            assert_eq!(d.exists(&format!("{R}/Download/{on_phone}")), !same);
            assert_eq!(text(&d, &format!("{R}/Download/{sent}")).unwrap(), "theirs");
        }
        let d = phone(34);
        d.put_file(&format!("{APP}/A"), b"mine", 1);
        send(&d, APP, &archive(&[file("a", b"theirs")]));
        assert_eq!(text(&d, &format!("{APP}/A")).unwrap(), "mine");
        assert_eq!(text(&d, &format!("{APP}/a")).unwrap(), "theirs");
    }

    /// Everything below `root`, as the phone's own `tar -c` sends it: name → what it is.
    fn tree(d: &dyn Device, root: &str) -> BTreeMap<String, String> {
        let cmd = Cmd::new("tar").args(["-c", "-f", "-", "-C", root, "."]);
        let mut s = d.read_stream(&cmd).unwrap();
        let mut bytes = Vec::new();
        s.read_to_end(&mut bytes).unwrap();
        assert_eq!(s.finish().unwrap().code, 0, "{root}");
        let (mut found, mut hard) = (BTreeMap::new(), Vec::new());
        for e in tar::Archive::new(bytes.as_slice()).entries().unwrap() {
            let mut e = e.unwrap();
            let name = |p: std::borrow::Cow<std::path::Path>| {
                let p = p.to_string_lossy().to_string();
                p.trim_start_matches("./").trim_end_matches('/').to_string()
            };
            let path = name(e.path().unwrap());
            let link = e.link_name().unwrap();
            let what = match e.header().entry_type() {
                tar::EntryType::Directory => "folder".to_string(),
                tar::EntryType::Symlink => format!("link to {}", link.unwrap().display()),
                tar::EntryType::Link => {
                    hard.push((path, name(link.unwrap())));
                    continue;
                }
                _ => {
                    let mut data = Vec::new();
                    e.read_to_end(&mut data).unwrap();
                    let start = String::from_utf8_lossy(&data[..data.len().min(12)]).to_string();
                    format!("file, {} bytes: {start:?}", data.len())
                }
            };
            found.insert(path, what);
        }
        for (path, target) in hard {
            let what = found[&target].clone();
            found.insert(path, what);
        }
        found
    }

    /// (name, the entries the phone already has, what `tar -x` gets in the folder `in`)
    type HardCase = (&'static str, Vec<Vec<u8>>, Vec<u8>);

    fn hard_cases() -> Vec<HardCase> {
        let planted = file("planted", b"p");
        let after = || file("after", b"a");
        let complete = archive(&[file("f", &[b'f'; 5_000]), after()]);
        let mut long = tar::Builder::new(Vec::new());
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o660);
        long.append_data(&mut h, format!("{}/f", "n".repeat(150)), &b"l"[..])
            .unwrap();
        vec![
            (
                "data below a file",
                vec![],
                archive(&[file("f", b"x"), file("f/x/y", &planted), after()]),
            ),
            (
                "a file right below a file",
                vec![],
                archive(&[file("f", b"x"), file("f/x", &planted), after()]),
            ),
            (
                "a file onto a full folder",
                vec![dir("in/d"), file("in/d/own", b"o")],
                archive(&[file("d", &planted), after()]),
            ),
            (
                "a file onto an empty folder",
                vec![dir("in/d")],
                archive(&[file("d", &planted), after()]),
            ),
            (
                "a folder onto a file",
                vec![file("in/f", b"own")],
                archive(&[dir("f"), file("f/x", b"x"), after()]),
            ),
            (
                "a file onto a file",
                vec![file("in/f", b"own, longer")],
                archive(&[file("f", b"new")]),
            ),
            (
                "a file onto a link",
                vec![file("in/t", b"own"), link("in/l", "t")],
                archive(&[file("l", b"new"), after()]),
            ),
            (
                "a link onto a file",
                vec![file("in/f", b"own")],
                archive(&[link("f", "after"), after()]),
            ),
            (
                "a name out of the folder",
                vec![],
                archive(&[file("../out", b"o"), after()]),
            ),
            (
                "a link out of the folder",
                vec![dir("outside")],
                archive(&[link("l", "../outside"), file("l/x", &planted), after()]),
            ),
            (
                "a link inside the folder",
                vec![],
                archive(&[dir("d"), link("l", "d"), file("l/x", b"x"), after()]),
            ),
            (
                "hard links",
                vec![],
                archive(&[
                    file("f", b"x"),
                    entry(tar::EntryType::Link, "h", "f", 0, b""),
                    entry(tar::EntryType::Link, "none", "not there", 0, b""),
                    after(),
                ]),
            ),
            (
                "a size of 2 GiB",
                vec![],
                archive(&[entry(tar::EntryType::Regular, "f", "", 1 << 31, &planted)]),
            ),
            (
                "a size of 4 GiB and 5 bytes",
                vec![],
                archive(&[
                    entry(tar::EntryType::Regular, "f", "", (1 << 32) + 5, b"12345"),
                    after(),
                ]),
            ),
            ("a long name", vec![], long.into_inner().unwrap()),
            ("cut in a header", vec![], complete[..300].to_vec()),
            ("cut in a file", vec![], complete[..512 + 700].to_vec()),
            (
                "cut between files",
                vec![],
                complete[..512 + 5_120].to_vec(),
            ),
            (
                "cut in the end",
                vec![],
                complete[..complete.len() - 600].to_vec(),
            ),
            ("nothing at all", vec![], vec![]),
        ]
    }

    /// The fake is worth something only if it is as strict as a phone.
    #[test]
    #[ignore = "needs an emulator with adb root: set PHONEHOP_TEST_SERIAL"]
    fn real_device_tar_does_what_the_fakes_does() {
        let serial = std::env::var("PHONEHOP_TEST_SERIAL").expect("PHONEHOP_TEST_SERIAL");
        let adb = std::env::var("PHONEHOP_ADB").unwrap_or_else(|_| "adb".into());
        let real = crate::device::adb::Adb::new(adb.into())
            .open(&serial)
            .unwrap();
        let fake = FakeDevice::android(real.info().sdk);
        let phones: [&dyn Device; 2] = [&real, &fake];
        let run = |d: &dyn Device, program: &str, args: &[&str]| {
            d.run(&Cmd::new(program).args(args.iter().copied()))
                .unwrap()
        };
        let send = |d: &dyn Device, root: &str, bytes: &[u8]| {
            let cmd = Cmd::new("tar").args(["-x", "-f", "-", "-C", root]);
            let mut s = d.write_stream(&cmd).unwrap();
            let _ = s.write_all(bytes); // a tar that gave up does not read the rest
            s.finish().unwrap()
        };
        let mut differences = Vec::new();
        let mut compare = |name: &str, results: Vec<(bool, BTreeMap<String, String>)>| {
            if results[0] != results[1] {
                differences.push(format!(
                    "{name}:\n  phone {:?}\n  fake  {:?}",
                    results[0], results[1]
                ));
            }
        };

        let base = "/data/local/tmp/phonehop-tar";
        run(&real, "rm", &["-rf", base]);
        for (n, (name, before, sent)) in hard_cases().into_iter().enumerate() {
            let root = format!("{base}/{n}");
            let results = phones.map(|d| {
                assert_eq!(run(d, "mkdir", &["-p", &format!("{root}/in")]).code, 0);
                assert_eq!(send(d, &root, &archive(&before)).code, 0, "{name}");
                let out = send(d, &format!("{root}/in"), &sent);
                (out.code == 0, tree(d, &root))
            });
            compare(name, results.into());
        }
        run(&real, "rm", &["-rf", base]);

        let base = format!("{R}/Download/phonehop-tar");
        run(&real, "rm", &["-rf", &base]);
        let mut folds = false;
        for (n, (first, second)) in [
            ("a.txt", "A.TXT"),
            ("é.txt", "É.txt"),
            ("é.txt", "e\u{301}.txt"),
            ("weiß.txt", "WEISS.txt"),
            ("ς.txt", "σ.txt"),
        ]
        .into_iter()
        .enumerate()
        {
            let root = format!("{base}/{n}");
            let results = phones.map(|d| {
                assert_eq!(run(d, "mkdir", &["-p", &root]).code, 0);
                let sent = archive(&[file(first, b"first"), file(second, b"second")]);
                (send(d, &root, &sent).code == 0, tree(d, &root))
            });
            if n == 0 {
                // Not every emulator image has a shared storage like a phone's.
                folds = results[0].1.len() == 2; // the folder and one file
                println!("shared storage ignores case: {folds}");
            }
            if folds {
                compare(&format!("{first} and {second}"), results.into());
            }
        }
        run(&real, "rm", &["-rf", &base]);
        assert!(differences.is_empty(), "\n{}", differences.join("\n"));
    }
}

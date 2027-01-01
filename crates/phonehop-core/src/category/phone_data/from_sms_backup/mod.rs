//! Messages and calls from the files of SMS Backup & Restore, as phonehop writes those of a phone:
//! a restore and an export see no difference.
//!
//! Most people have many files, and each holds nearly all of the one before. So every file is read
//! once to choose the entries that come (`Survey::read`), and a second time to write them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::Hash;

use sha2::{Digest, Sha256};

use crate::category::phone_data::converted::{Counted, note};
use crate::category::phone_data::export::Names;
use crate::category::phone_data::people::Numbers;
use crate::category::phone_data::{Copied, Count, keys};
use crate::format::part_writer::PartSeriesWriter;
use crate::sms_backup::records::{Ended, MOST_PIECES, Record};
use crate::sms_backup::{BackupFile, Found, Kind, MOST_FILES};
use crate::stop::StopFlag;
use crate::{Error, Result};

mod calls;
mod messages;

/// More entries than any phone has. Each takes some memory, and a file can be made to have many.
const MOST_ENTRIES: usize = 5_000_000;
/// More people than anybody writes with.
const MOST_NAMES: usize = 100_000;
const MOST_OWN_NUMBERS: usize = 100;
/// Backups times the people in each: a file for every night of some years.
const MOST_WRITERS: usize = 2_000_000;
/// People with the same last digits, who got the same words in the same moment.
const MOST_ALIKE: usize = 10;
/// Android's largest date, near enough: the year 9999.
const LAST_DATE: i64 = 253_402_300_799_999;
/// In milliseconds, this is a day in 1973; in seconds, the year 5138.
const SECONDS_END: i64 = 100_000_000_000;
/// Longer than any number or address of a mail.
const MOST_IN_AN_ADDRESS: usize = 320;
const MOST_IN_A_NAME: usize = 200;
/// In an address of several people.
const BETWEEN_PEOPLE: char = '~';
/// What the app writes for a number that is not in the contacts.
const NO_NAME: &str = "(Unknown)";

type Key = [u8; 16];

/// By the content alone, so that the same entry in two files is one.
fn key(kind: &str, fields: &[&[u8]]) -> Key {
    let mut hash = Sha256::new();
    for field in [kind.as_bytes()].iter().chain(fields) {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field);
    }
    let mut key = Key::default();
    key.copy_from_slice(&hash.finalize()[..16]);
    key
}

/// How many files stay behind although their message comes: those that are not in the backup,
/// the damaged ones, and those that are too large.
type FilesLeft<N> = [N; 3];

/// An entry as it is judged at the first reading.
struct Judged<W> {
    key: Key,
    /// Why it stays behind. None: it comes.
    why: Option<W>,
    /// Of its files. Of two entries with one key, the one with more bytes comes.
    bytes: u64,
    /// It becomes an MMS.
    picture: bool,
    files_left: FilesLeft<u16>,
}

/// Numbers as they are written, each once: an entry keeps only the place of its own. Those of
/// several people are one text, as the app writes them: `+49170…~+49171…`.
#[derive(Debug, Default)]
struct Spellings {
    places: HashMap<String, u32>,
    all: Vec<String>,
    bytes: usize,
}

impl Spellings {
    /// None: there are too many to keep.
    fn place(&mut self, who: &str) -> Option<u32> {
        if let Some(place) = self.places.get(who) {
            return Some(*place);
        }
        let bytes = self.bytes + who.len();
        let has_room = self.all.len() < MOST_NAMES && bytes <= MOST_NAMES * MOST_IN_AN_ADDRESS;
        let place = u32::try_from(self.all.len()).ok().filter(|_| has_room)?;
        self.bytes = bytes;
        self.places.insert(who.into(), place);
        self.all.push(who.into());
        Some(place)
    }

    fn are_one(&self, a: u32, b: u32) -> bool {
        let of = |place: u32| self.all[place as usize].as_str();
        a == b || are_the_same_people(of(a), of(b))
    }
}

/// The entries of one kind, by their places in the files.
struct Choice<W> {
    seen: HashMap<Key, (u64, Option<u32>, Judged<W>)>,
    read: u64,
    spellings: Spellings,
    /// Of messages that are only files: what each would be in a backup without them, and its
    /// people.
    only_files: HashSet<(Key, Option<u32>)>,
}

impl<W> Default for Choice<W> {
    fn default() -> Self {
        Choice {
            seen: HashMap::new(),
            read: 0,
            spellings: Spellings::default(),
            only_files: HashSet::new(),
        }
    }
}

/// What was chosen of one kind.
#[derive(Debug, Default)]
struct Chosen {
    /// The places of what comes, in order.
    places: Vec<u64>,
    counted: Counted,
    /// How many entries were there again.
    again: u64,
    files_left: FilesLeft<u64>,
}

impl<W: Copy + Eq + Hash + Ord> Choice<W> {
    /// A key has only the end of a number, because one number has several spellings. Of several
    /// people with that end, each has a key of its own. This one gives that of `who`.
    fn key_of(&self, of_all: Key, who: &str, spelling: Option<u32>) -> Key {
        if let Some(spelling) = spelling {
            let mut next = of_all;
            for _ in 0..MOST_ALIKE {
                match self.seen.get(&next) {
                    Some((_, Some(there), _)) if !self.spellings.are_one(spelling, *there) => {
                        next = key("next", &[&next]);
                    }
                    _ => return next,
                }
            }
        }
        // Too many to hold against each other: only the same spelling is the same number.
        key("exactly", &[&of_all, who.as_bytes()])
    }

    /// `key`: the one that a message of `who` with nothing but files has in a backup without them.
    fn has_only_files(&mut self, key: Key, who: &str) {
        let entry = match self.spellings.place(who) {
            Some(spelling) => (key, Some(spelling)),
            None => (self.key_of(key, who, None), None),
        };
        self.only_files.insert(entry);
    }

    /// `who`: the number, or those of several people, as they are written.
    fn add(&mut self, mut entry: Judged<W>, who: &str) -> Result<()> {
        let at = self.read;
        self.read += 1;
        let spelling = self.spellings.place(who);
        entry.key = self.key_of(entry.key, who, spelling);
        if let Some((place, _, there)) = self.seen.get_mut(&entry.key) {
            if entry.why.is_none() && (there.why.is_some() || entry.bytes > there.bytes) {
                (*place, *there) = (at, entry);
            }
            return Ok(());
        }
        if self.seen.len() == MOST_ENTRIES {
            return Err(Error::Format(format!(
                "there are more than {MOST_ENTRIES} messages or calls in these files"
            )));
        }
        self.seen.insert(entry.key, (at, spelling, entry));
        Ok(())
    }

    fn end(self) -> (Chosen, BTreeMap<W, u64>) {
        let without_files = self
            .only_files
            .iter()
            .map(|(key, spelling)| match spelling {
                Some(place) => {
                    let who = &self.spellings.all[*place as usize];
                    self.key_of(*key, who, Some(*place))
                }
                None => *key,
            });
        let without_files: HashSet<Key> = without_files.collect();
        let (mut chosen, mut left) = (Chosen::default(), BTreeMap::new());
        chosen.again = self.read - self.seen.len() as u64;
        let mut pictures = 0;
        for (place, _, entry) in self.seen.into_values() {
            // Another file has it, with its files.
            if entry.why.is_some() && without_files.contains(&entry.key) {
                chosen.again += 1;
                continue;
            }
            if let Some(why) = entry.why {
                *left.entry(why).or_default() += 1;
                continue;
            }
            chosen.places.push(place);
            pictures += u64::from(entry.picture);
            for (all, n) in chosen.files_left.iter_mut().zip(entry.files_left) {
                *all += u64::from(n);
            }
            chosen.counted.bytes = chosen.counted.bytes.saturating_add(entry.bytes);
        }
        chosen.places.sort_unstable();
        chosen.counted.all = chosen.places.len() as u64;
        chosen.counted.pictures = Some(pictures);
        (chosen, left)
    }
}

/// Which of the entries, one after the other, was chosen.
struct Places<'a> {
    chosen: std::iter::Peekable<std::slice::Iter<'a, u64>>,
    at: u64,
}

impl<'a> Places<'a> {
    fn of(chosen: &'a Chosen) -> Self {
        Places {
            chosen: chosen.places.iter().peekable(),
            at: 0,
        }
    }

    fn next_comes(&mut self) -> bool {
        let at = self.at;
        self.at += 1;
        self.chosen.next_if_eq(&&at).is_some()
    }
}

/// Whether each number of one side is there on the other side.
fn are_the_same_people(a: &str, b: &str) -> bool {
    if !a.contains(BETWEEN_PEOPLE) && !b.contains(BETWEEN_PEOPLE) {
        return keys::same_number(a, b);
    }
    let of = |all: &str| {
        let mut numbers = Numbers::default();
        for who in all.split(BETWEEN_PEOPLE) {
            numbers.add(who, MOST_PIECES);
        }
        numbers
    };
    let (of_a, of_b) = (of(a), of(b));
    of_a.all().all(|who| of_b.has(who)) && of_b.all().all(|who| of_a.has(who))
}

/// Who is who, for the whole of the files.
#[derive(Debug, Default)]
struct Known {
    /// The app writes a name beside each number.
    names: BTreeMap<String, String>,
    /// One for each backup.
    phones: Vec<Phone>,
    /// The numbers of all that are one phone.
    one_phone: Option<Numbers>,
    /// Who has a conversation alone with the phone. So none of these is a guess that is right.
    others: Numbers,
    writers: Writers,
}

/// The phone that a backup was made of.
#[derive(Debug, Default)]
struct Phone {
    own: Numbers,
    /// The same, as far as a received message or a former SIM lets one guess.
    perhaps_own: Numbers,
    /// Of `Known::one_phone`.
    is_the_one: bool,
}

/// Who has a conversation alone with the phone of a backup, or wrote a message in it.
#[derive(Debug, Default)]
struct Writers {
    people: Spellings,
    /// A backup, and the place of somebody.
    of: HashSet<(usize, u32)>,
    /// Not all of them are here.
    too_many: bool,
}

impl Writers {
    fn add(&mut self, backup: usize, who: &str) {
        match self.people.place(who) {
            Some(place) if self.of.len() < MOST_WRITERS => {
                self.of.insert((backup, place));
            }
            _ => self.too_many = true,
        }
    }

    /// Each backup in which one of these numbers is such a person, and who of them is.
    fn among(&self, numbers: &Numbers, stop: &StopFlag) -> Result<HashMap<usize, Numbers>> {
        let mut places = HashSet::new();
        for (place, who) in (0_u32..).zip(&self.people.all) {
            stop.look()?;
            if numbers.has(who) {
                places.insert(place);
            }
        }
        let mut found: HashMap<usize, Numbers> = HashMap::new();
        for (backup, place) in self.of.iter().filter(|(_, who)| places.contains(who)) {
            let who = &self.people.all[*place as usize];
            found.entry(*backup).or_default().add(who, MOST_NAMES);
        }
        Ok(found)
    }
}

impl Known {
    fn talks_alone(&mut self, backup: usize, who: &str) {
        self.others.add(who, MOST_NAMES);
        self.wrote(backup, who);
    }

    /// A message in this backup.
    fn wrote(&mut self, backup: usize, who: &str) {
        self.writers.add(backup, who);
    }

    /// The phone of this backup.
    fn phone(&mut self, backup: usize) -> &mut Phone {
        if self.phones.len() <= backup {
            self.phones.resize_with(backup + 1, Phone::default);
        }
        &mut self.phones[backup]
    }

    /// After the last entry: which guesses are right, and whether all backups are of one phone.
    fn settle(&mut self, stop: &StopFlag) -> Result<()> {
        let mut guesses = Numbers::default();
        for guess in self.phones.iter().flat_map(|p| p.perhaps_own.all()) {
            guesses.add(guess, usize::MAX);
        }
        // Who wrote to a phone is not its owner. When not all who wrote are known, no guess is
        // safe: one member too many is better than one missing.
        let wrote = self.writers.among(&guesses, stop)?;
        for (backup, phone) in self.phones.iter_mut().enumerate() {
            let wrote = wrote.get(&backup);
            for (_, guess) in std::mem::take(&mut phone.perhaps_own).0 {
                stop.look()?;
                let may_have_written =
                    self.writers.too_many || wrote.is_some_and(|all| all.has(&guess));
                if !may_have_written && !self.others.has(&guess) {
                    phone.own.add(&guess, 2 * MOST_OWN_NUMBERS);
                }
            }
        }
        // Two people can keep their files in one folder, and one of them is no owner in the files
        // of the other. Those of one person have a number in common. Then they help each other:
        // the file of one night can have too little to say whose it is.
        let mut with_numbers = self.phones.iter().filter(|p| !p.own.0.is_empty());
        let Some(first) = with_numbers.next() else {
            return Ok(());
        };
        let mut in_all: Vec<&str> = first.own.all().collect();
        for phone in with_numbers {
            stop.look()?;
            in_all.retain(|who| phone.own.has(who));
        }
        if in_all.is_empty() {
            return Ok(());
        }
        let mut all = Numbers::default();
        for who in self.phones.iter().flat_map(|p| p.own.all()) {
            all.add(who, 2 * MOST_OWN_NUMBERS);
        }
        // A backup without a number can be of somebody else, whose phone never says its own. If
        // the owner of the others writes to that phone, everybody stays in its groups: one
        // member too many is better than one missing. One case is left, and nothing in the files
        // tells it: the owner of the others is only a silent member of a group there.
        let of_somebody_else = self.writers.among(&all, stop)?;
        for (backup, phone) in self.phones.iter_mut().enumerate() {
            let may_be = !self.writers.too_many && !of_somebody_else.contains_key(&backup);
            phone.is_the_one = may_be || !phone.own.0.is_empty();
        }
        self.one_phone = Some(all);
        Ok(())
    }

    /// The numbers of the phone that this backup is of.
    fn own(&self, backup: usize) -> &Numbers {
        let phone = &self.phones[backup];
        let all = self.one_phone.as_ref().filter(|_| phone.is_the_one);
        all.unwrap_or(&phone.own)
    }

    fn name(&mut self, number: Option<&str>, name: Option<&str>) {
        // A name for no number would be the name of every hidden caller.
        let number = number.and_then(address);
        let (Some(number), Some(name)) = (number, name.and_then(visible_name)) else {
            return;
        };
        // The newest file comes first, and its name stays.
        if self.names.len() < MOST_NAMES && !self.names.contains_key(number) {
            self.names.insert(number.into(), name.into());
        }
    }
}

/// The numbers of a phone's owner, as the messages of one backup tell them, by the rule of the
/// files. phonehop's own backups need them too: Android may list an RCS group under its own name,
/// and then its people are those in the addresses of its messages, the owner among them.
#[derive(Debug, Default)]
pub(super) struct Owner(Known);

impl Owner {
    /// Somebody who has a conversation alone with the phone: never taken for its owner.
    pub(super) fn talks_alone(&mut self, who: &str) {
        self.0.talks_alone(0, who);
    }

    /// A picture message: `listed` is the people of its conversation, `people` its addresses,
    /// each with its type.
    pub(super) fn message(&mut self, of_box: Option<i64>, listed: &[&str], people: &[(&str, i64)]) {
        messages::learn(&mut self.0, 0, of_box, listed, people);
    }

    /// A number that the phone gives as its own.
    pub(super) fn is(&mut self, who: &str) {
        self.0.phone(0).own.add(who, MOST_OWN_NUMBERS);
    }

    /// A number that was the phone's own once: a guess, as a received message lets one make.
    pub(super) fn may_be(&mut self, who: &str) {
        self.0.phone(0).perhaps_own.add(who, MOST_OWN_NUMBERS);
    }

    pub(super) fn numbers(mut self, stop: &StopFlag) -> Result<Numbers> {
        self.0.phone(0);
        self.0.settle(stop)?;
        Ok(self.0.own(0).clone())
    }
}

/// A name that people can read.
fn visible_name(raw: &str) -> Option<&str> {
    let name = raw.trim();
    (!name.is_empty() && name != NO_NAME && name.len() <= MOST_IN_A_NAME).then_some(name)
}

/// What the first reading found in a file.
#[derive(Debug)]
struct Seen {
    /// The app writes one kind into a file; people have put both into one by hand.
    kinds: BTreeSet<Kind>,
    ended: Ended,
    /// Which backup it is of: the app gives all files of one backup the same name for it, and a
    /// file without that name is one of its own.
    backup: usize,
}

/// What is in the files, and what of it comes.
#[derive(Debug, Default)]
pub struct Survey {
    /// None: no file has any of this kind.
    messages: Option<Chosen>,
    calls: Option<Chosen>,
    messages_left: Vec<String>,
    calls_left: Vec<String>,
    messages_again: Option<String>,
    calls_again: Option<String>,
    files: Vec<Seen>,
    known: Known,
    /// Files that may not hold everything, each with what is wrong.
    pub unfinished: Vec<String>,
}

impl Survey {
    pub fn read(found: &Found, stop: &StopFlag) -> Result<Survey> {
        let mut survey = Survey::default();
        let (mut texts, mut calls) = (Choice::default(), Choice::default());
        let mut broken = BTreeMap::new();
        let (mut backups, mut sets) = (0, HashMap::new());
        for file in &found.files {
            let set = Some(file.head.set.as_str()).filter(|set| !set.is_empty());
            let backup = match set.and_then(|set| sets.get(set)) {
                Some(there) => *there,
                None => {
                    sets.extend(set.map(|set| (set, backups)));
                    backups += 1;
                    backups - 1
                }
            };
            let known = &mut survey.known;
            known.phone(backup);
            let mut kinds = BTreeSet::from([file.head.kind]);
            let ended = file.each(false, stop, &mut |record| {
                kinds.insert(record.kind());
                match &record {
                    Record::Call(call) => calls.add(calls::judge(call, known), calls::who(call)),
                    Record::Text(text) => {
                        let judged = messages::judge_text(text, known, backup);
                        texts.add(judged, messages::who(text))
                    }
                    Record::Message(message) => {
                        let judged = messages::judge(message, known, backup);
                        let who = messages::who_is_in(message);
                        if judged.why.is_none() {
                            if let Some(key) = messages::key_without_files(message) {
                                texts.has_only_files(key, &who);
                            }
                        }
                        texts.add(judged, &who)
                    }
                }
            })?;
            survey.files.push(Seen {
                kinds,
                ended,
                backup,
            });
            if file.xml_files > 1 {
                let (name, n) = (file.name(), file.xml_files);
                survey.unfinished.push(format!(
                    "{name} has {n} XML files, and only the first one was read: unpack it into a folder"
                ));
            }
            *broken.entry(file.head.kind).or_insert(0) += ended.broken;
            // The app says first how many there are, and then writes them.
            let said = ended.said;
            let has = ended.entries + ended.broken;
            if !ended.whole {
                let name = file.name();
                survey
                    .unfinished
                    .push(format!("{name} ends in the middle or is damaged"));
            } else if has < said {
                let name = file.name();
                let lacks = format!("{name} says that it has {said} entries, and has {has}");
                survey.unfinished.push(lacks);
            }
        }
        survey.known.settle(stop)?;
        if found.more {
            survey.unfinished.push(format!(
                "there are more than {MOST_FILES} files, and only the last ones by name were read"
            ));
        }
        for (name, why) in &found.unreadable {
            survey.unfinished.push(format!("{name}: {}", why.message()));
        }
        let of = |kind| {
            let damaged = broken.get(&kind).copied().unwrap_or(0);
            let damaged = note(
                damaged,
                ["entry", "entries"],
                "that nobody can read (damaged)",
            );
            damaged.map(|d| format!("left out: {d}"))
        };
        let has = |kind| survey.files.iter().any(|f| f.kinds.contains(&kind));
        let (has_messages, has_calls) = (has(Kind::Messages), has(Kind::Calls));
        if has_messages {
            let (chosen, left) = texts.end();
            survey.messages_left = messages::notes(&left);
            survey.messages_left.extend(of(Kind::Messages));
            survey.messages_again = again(chosen.again, ["message", "messages"]);
            survey
                .messages_left
                .extend(messages::notes_on_files(chosen.files_left));
            survey.messages = Some(chosen);
        }
        if has_calls {
            let (mut chosen, left) = calls.end();
            chosen.counted.pictures = None;
            survey.calls_left = calls::notes(&left);
            survey.calls_left.extend(of(Kind::Calls));
            survey.calls_again = again(chosen.again, ["call", "calls"]);
            survey.calls = Some(chosen);
        }
        Ok(survey)
    }

    fn of(&self, kind: Kind) -> Option<&Chosen> {
        match kind {
            Kind::Messages => self.messages.as_ref(),
            Kind::Calls => self.calls.as_ref(),
        }
    }

    /// How many `copy` will write. None: no file has any of this kind.
    pub fn counted(&self, kind: Kind) -> Option<Counted> {
        self.of(kind).map(|chosen| chosen.counted)
    }

    /// What of one kind stays behind, and why.
    pub fn left(&self, kind: Kind) -> &[String] {
        match kind {
            Kind::Messages => &self.messages_left,
            Kind::Calls => &self.calls_left,
        }
    }

    /// How many of one kind the files repeat. Nothing is missing then: most people have many files,
    /// and each repeats the one before.
    pub fn again(&self, kind: Kind) -> Option<&str> {
        match kind {
            Kind::Messages => self.messages_again.as_deref(),
            Kind::Calls => self.calls_again.as_deref(),
        }
    }

    /// The names beside the numbers, for the pages of an export.
    pub fn names(&self) -> Names {
        let mut names = Names::default();
        for (number, name) in &self.known.names {
            names.know(number, name);
        }
        names
    }
}

fn again(n: u64, one_and_many: [&str; 2]) -> Option<String> {
    note(
        n,
        one_and_many,
        "that the files have more than once came once",
    )
}

type Each<'a> = dyn FnMut(Record) -> Result<()> + 'a;

/// Puts everything of one kind into its series.
pub fn copy(
    kind: Kind,
    found: &Found,
    survey: &Survey,
    w: &mut PartSeriesWriter,
    count: &mut Count,
    stop: &StopFlag,
) -> Result<Copied> {
    let Some(chosen) = survey.of(kind) else {
        return Ok(Copied::default());
    };
    let files = found.files.iter().zip(&survey.files);
    let files = files.filter(|(_, seen)| seen.kinds.contains(&kind));
    // Only an entry of this kind has a place among them. One more or less in a file, and the
    // places of all after it are those of other entries.
    let mut places = Places::of(chosen);
    let read = |file: &BackupFile, before: &Ended, each: &mut Each| match file.each(
        kind == Kind::Messages,
        stop,
        each,
    )? == *before
    {
        true => Ok(()),
        false => Err(file.has_changed()),
    };
    match kind {
        Kind::Calls => {
            let mut to = calls::Writer::new(w, count);
            for (file, seen) in files {
                read(file, &seen.ended, &mut |record| match record {
                    Record::Call(call) if places.next_comes() => to.add(&call),
                    _ => Ok(()),
                })?;
            }
            to.end(survey.calls_left.clone())
        }
        Kind::Messages => {
            let mut to = messages::Writer::new(w, count);
            for (file, seen) in files {
                let own = survey.known.own(seen.backup);
                read(file, &seen.ended, &mut |record| match record {
                    Record::Text(text) if places.next_comes() => to.text(&text),
                    Record::Message(message) if places.next_comes() => to.message(message, own),
                    _ => Ok(()),
                })?;
            }
            to.end(survey.messages_left.clone())
        }
    }
}

/// Milliseconds since 1970, if it is a date at all.
fn millis(date: Option<i64>) -> Option<i64> {
    date.filter(|at| (1..=LAST_DATE).contains(at))
}

/// Android keeps the time of an MMS in seconds; the app writes milliseconds, and sometimes not.
fn seconds(date: Option<i64>) -> Option<i64> {
    let at = millis(date)?;
    Some(if at < SECONDS_END { at } else { at / 1000 })
}

/// One address, if it can be one.
fn address(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    (!raw.is_empty() && raw.len() <= MOST_IN_AN_ADDRESS).then_some(raw)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::model::category::CategoryId;
    use crate::sms_backup::{look, made_up};
    use crate::test_support::{Written, written_by};

    /// What comes from these files: each a name and its text.
    pub fn come(kind: Kind, files: &[(&str, &str)]) -> (Survey, Copied, Written) {
        let tmp = tempfile::tempdir().unwrap();
        for (name, xml) in files {
            std::fs::write(tmp.path().join(name), xml).unwrap();
        }
        let (found, stop) = (look(tmp.path()).unwrap().unwrap(), StopFlag::default());
        let survey = Survey::read(&found, &stop).unwrap();
        let category = match kind {
            Kind::Messages => CategoryId::Messages,
            Kind::Calls => CategoryId::Calls,
        };
        let copy = |w: &mut PartSeriesWriter| copy(kind, &found, &survey, w, &mut |_| {}, &stop);
        let (copied, written) = written_by(category, copy).unwrap();
        let said = survey.counted(kind).unwrap_or_default();
        assert_eq!(said.all, copied.count, "what is said before is what comes");
        assert_eq!(said.pictures, copied.picture_messages);
        assert_eq!(
            survey.left(kind),
            copied.warnings,
            "so is what stays behind"
        );
        (survey, copied, written)
    }

    fn made_at(xml: &str, at: i64) -> String {
        xml.replace(
            "backup_date=\"1767232800000\"",
            &format!("backup_date=\"{at}\""),
        )
    }

    pub fn lines(files: &[(String, Vec<u8>)]) -> Vec<Value> {
        let texts = files.iter().filter(|(name, _)| name.ends_with(".jsonl"));
        let lines = texts.flat_map(|(_, data)| data.split(|b| *b == b'\n'));
        let lines = lines.filter(|l| !l.is_empty());
        lines.map(|l| serde_json::from_slice(l).unwrap()).collect()
    }

    #[test]
    fn a_made_up_backup_has_what_it_says() {
        let (texts, calls) = (made_up::messages(40, 10), made_up::calls(30));
        let files = [("sms.xml", texts.as_str()), ("calls.xml", calls.as_str())];
        let (survey, copied, written) = come(Kind::Messages, &files);
        assert_eq!((copied.count, copied.picture_messages), (50, Some(10)));
        assert!(copied.warnings.is_empty() && survey.unfinished.is_empty());
        assert_eq!(survey.names().who("+1 555 000 0007"), "Person 0007 Example");
        assert!(written.contains(&("mms/000003/1.png".into(), made_up::picture(3))));
        let (_, copied, _) = come(Kind::Calls, &files);
        assert_eq!((copied.count, copied.picture_messages), (30, None));
        assert!(copied.warnings.is_empty());
    }

    /// Each night the app writes all there is into a new file.
    #[test]
    fn what_many_files_have_comes_once() {
        let of = |n: usize, at: i64| made_at(&made_up::messages(n, n), at);
        let (old, new) = (of(3, 1000), of(5, 2000));
        // In the newer file the first text was read, and one that is only in the older was deleted.
        let old = old.replacen("read=\"1\"", "read=\"0\"", 1);
        let gone = "<sms address=\"5\" date=\"7\" type=\"1\" body=\"gone\"/></smses>";
        let old = old.replace("</smses>", gone);
        let (survey, copied, written) = come(Kind::Messages, &[("a.xml", &old), ("b.xml", &new)]);
        assert_eq!((copied.count, copied.picture_messages), (11, Some(5)));
        assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);
        assert_eq!(
            survey.again(Kind::Messages),
            Some("6 messages that the files have more than once came once")
        );
        let texts = lines(&written);
        assert_eq!(texts.len(), 6);
        assert!(texts.iter().all(|t| t["read"] == 1), "{texts:?}");
        assert!(texts.iter().any(|t| t["body"] == "gone"));
    }

    /// Without all of them, nobody knows whether the owner is one of them.
    #[test]
    fn with_too_many_people_everybody_stays() {
        for (people, takes) in [(10, true), (MOST_NAMES + 1, false)] {
            let mut known = Known::default();
            known.phone(0).own.add("+49305550111", MOST_OWN_NUMBERS);
            known.phone(1);
            (0..people).for_each(|n| known.wrote(1, &format!("+1555{n:07}")));
            known.settle(&StopFlag::default()).unwrap();
            assert!(known.own(0).has("030 5550111"));
            assert_eq!(known.own(1).has("030 5550111"), takes, "{people}");
        }
    }

    /// Without all who wrote, nobody knows whether a guess at the owner is one of them.
    #[test]
    fn with_too_many_people_nobody_is_guessed_to_be_the_owner() {
        for (people, takes) in [(10, true), (MOST_NAMES + 1, false)] {
            let mut known = Known::default();
            let guesses = &mut known.phone(0).perhaps_own;
            guesses.add("+49305550111", MOST_OWN_NUMBERS);
            (0..people).for_each(|n| known.wrote(0, &format!("+1555{n:07}")));
            known.settle(&StopFlag::default()).unwrap();
            assert_eq!(known.own(0).has("030 5550111"), takes, "{people}");
        }
    }

    /// The app can leave the pictures out, and then the newest file has none.
    #[test]
    fn the_file_with_the_pictures_wins() {
        let with = made_up::messages(0, 2);
        let mut without = String::new();
        for (i, piece) in with.split(" data=\"").enumerate() {
            without += if i == 0 {
                piece
            } else {
                piece.split_once('"').unwrap().1
            };
        }
        assert!(with.contains("data=") && !without.contains("data="));
        let (with, without) = (made_at(&with, 1000), made_at(&without, 2000));
        let (_, copied, written) = come(Kind::Messages, &[("a.xml", &with), ("b.xml", &without)]);
        assert_eq!(copied.count, 2);
        let pictures = written.iter().filter(|(name, _)| name.ends_with(".png"));
        assert_eq!(pictures.count(), 2);
        assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);

        let (_, copied, written) = come(Kind::Messages, &[("b.xml", &without)]);
        assert_eq!(
            (copied.count, written.len()),
            (2, 2),
            "the words come all the same"
        );
        assert!(copied.warnings[0].starts_with("left out: 2 files of messages not in the backup"));
    }

    /// The same without words and without an id: nothing but its files says which one it is.
    #[test]
    fn a_picture_that_another_file_has_is_not_missed() {
        let of = |data: &str, at: i64| {
            format!(
                "<smses backup_date='{at}'><mms date='1000' msg_box='1' address='5'><part ct='image/png' {data}/><part ct='image/png' {data}/></mms></smses>"
            )
        };
        let (with, without) = (of("data='Zm9v'", 1000), of("", 2000));
        for files in [
            [("a.xml", &*with), ("b.xml", &*without)],
            [("a.xml", &*without), ("b.xml", &*with)],
        ] {
            let (survey, copied, written) = come(Kind::Messages, &files);
            assert_eq!((copied.count, written.len()), (1, 3));
            assert!(copied.warnings.is_empty(), "{:?}", copied.warnings);
            let again = survey.again(Kind::Messages).unwrap();
            assert!(again.starts_with("1 message that"), "{again}");
        }
        // One that no file has is missed as before: somebody else's of the same second.
        let other = without.replace("address='5'", "address='6'");
        let (_, copied, _) = come(Kind::Messages, &[("a.xml", &with), ("b.xml", &other)]);
        let warning = copied.warnings.concat();
        assert_eq!(copied.count, 1);
        assert!(
            warning.starts_with("left out: 1 message of files only"),
            "{warning:?}"
        );
    }

    /// The old phone wrote `0170 …`, the new one `+49 170 …`. Somebody else can have the same
    /// last digits, and got the same words in the same moment.
    #[test]
    fn two_spellings_of_a_number_are_one_and_two_numbers_are_two() {
        let file = |at: i64, numbers: &[&str]| {
            let mut texts = format!("<smses backup_date='{at}'>");
            let mut calls = format!("<calls backup_date='{at}'>");
            for who in numbers {
                texts += &format!("<sms address='{who}' date='7' type='2' body='Happy new year'/>");
                calls += &format!("<call number='{who}' date='7' type='3' duration='0'/>");
            }
            (texts + "</smses>", calls + "</calls>")
        };
        let of = |older: &[&str], newer: &[&str]| {
            let (a, b) = (file(1000, older), file(2000, newer));
            let texts = [("a.xml", &*a.0), ("b.xml", &*b.0)];
            let calls = [("c.xml", &*a.1), ("d.xml", &*b.1)];
            let numbers = |kind, files: &[(&str, &str)], column: &str| -> Vec<String> {
                let all = lines(&come(kind, files).2);
                all.iter()
                    .map(|l| l[column].as_str().unwrap().to_string())
                    .collect()
            };
            let of_texts = numbers(Kind::Messages, &texts, "address");
            assert_eq!(of_texts, numbers(Kind::Calls, &calls, "number"));
            of_texts
        };
        let (one, home, other) = ("+49 170 5551234", "0170/5551234", "+49 160 5551234");
        assert_eq!(of(&[home], &[one]), [one]);
        assert_eq!(of(&[one], &[home]), [home]);
        assert_eq!(of(&[one, other], &[one, other]), [one, other]);
        assert_eq!(of(&[home, other], &[other, one]), [other, one]);
        assert_eq!(of(&["Bank"], &["BANK", "Bench"]), ["BANK", "Bench"]);
        // More of them than anybody knows: each spelling still comes once.
        let many: Vec<String> = (100..150).map(|n| format!("+49 {n} 5551234")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(of(&many, &many), many);
    }

    #[test]
    fn files_that_may_not_hold_everything_are_named() {
        let whole = made_up::messages(4, 0);
        let cut = whole.split_at(whole.len() - 30).0;
        let fewer = whole.replace("count=\"4\"", "count=\"9\"");
        let unfinished = |xml: &str| come(Kind::Messages, &[("a.xml", xml)]).0.unfinished;
        assert!(unfinished(&whole).is_empty());
        assert_eq!(unfinished(cut), ["a.xml ends in the middle or is damaged"]);
        assert_eq!(
            unfinished(&fewer),
            ["a.xml says that it has 9 entries, and has 4"]
        );
        // Damage that makes a tag of another name: no reader can tell it from a new kind of entry.
        let other = whole.replacen("<sms ", "<smq ", 1);
        assert_eq!(
            unfinished(&other),
            ["a.xml says that it has 4 entries, and has 3"]
        );
        let broken = whole.replacen("Person 0001 Example\"", "", 1);
        let (survey, copied, _) = come(Kind::Messages, &[("a.xml", &broken)]);
        assert!(survey.unfinished.is_empty());
        assert_eq!(
            copied.warnings,
            ["left out: 1 entry that nobody can read (damaged)"]
        );
    }

    /// Nobody but a person makes such a file: the app has one for each kind.
    #[test]
    fn a_file_with_both_kinds_mixes_up_nothing() {
        let entries = |xml: &str| {
            let (from, to) = (xml.find("  <").unwrap(), xml.rfind("</").unwrap());
            xml[from..to].to_string()
        };
        let calls = made_up::calls(3);
        let mixed = made_up::messages(4, 0).replacen("  <sms", &(entries(&calls) + "  <sms"), 1);
        let more = made_up::calls(5);
        let files = [("a.xml", mixed.as_str()), ("b.xml", more.as_str())];
        let (_, copied, written) = come(Kind::Messages, &files);
        assert_eq!(copied.count, 4);
        let bodies: Vec<Value> = lines(&written).iter().map(|t| t["body"].clone()).collect();
        assert!(
            bodies
                .iter()
                .all(|b| b.as_str().unwrap().starts_with("Text "))
        );
        let (_, copied, written) = come(Kind::Calls, &files);
        assert_eq!(copied.count, 5);
        let dates: BTreeSet<i64> = lines(&written)
            .iter()
            .map(|c| c["date"].as_i64().unwrap())
            .collect();
        assert_eq!(dates.len(), 5, "each call once");
        // And without a file of calls, its calls come all the same.
        let (survey, copied, _) = come(Kind::Calls, &files[..1]);
        assert_eq!((copied.count, survey.unfinished.len()), (3, 0));
    }

    /// `cat sms.xml calls.xml`: all of both come, and the file is whole.
    #[test]
    fn joined_files_are_read_to_the_end() {
        let (texts, calls) = (made_up::messages(4, 1), made_up::calls(3));
        let joined = format!("{texts}\n{calls}");
        let (survey, copied, _) = come(Kind::Messages, &[("all.xml", &joined)]);
        assert_eq!((copied.count, survey.unfinished.len()), (5, 0));
        let (survey, copied, _) = come(Kind::Calls, &[("all.xml", &joined)]);
        assert_eq!((copied.count, survey.unfinished.len()), (3, 0));

        let other = "<smses count='2'><sms address='5' date='7' type='1' body='a'/><sms address='5' date='8' type='1' body='b'/></smses>";
        let joined = format!("{texts}{other}");
        let (survey, copied, _) = come(Kind::Messages, &[("all.xml", &joined)]);
        assert_eq!((copied.count, survey.unfinished.len()), (7, 0));

        // Each of them says how many it has, and each of them needs its end.
        let fewer = joined.replace("count='2'", "count='3'");
        let unfinished = |xml: &str| come(Kind::Messages, &[("all.xml", xml)]).0.unfinished;
        assert_eq!(
            unfinished(&fewer),
            ["all.xml says that it has 8 entries, and has 7"]
        );
        let cut = "all.xml ends in the middle or is damaged";
        assert_eq!(unfinished(&joined[..joined.len() - 1]), [cut]);
        let first_is_cut = joined.replacen("</smses>", "", 1);
        assert_eq!(unfinished(&first_is_cut), [cut]);
    }

    #[test]
    fn a_zip_file_with_several_xml_files_is_named() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, xml) in [
            ("sms-1.xml", made_up::messages(2, 0)),
            ("calls-1.xml", made_up::calls(2)),
        ] {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(name, options).unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        let zip = zip.finish().unwrap().into_inner();
        std::fs::write(tmp.path().join("both.xml.zip"), zip).unwrap();
        let found = look(tmp.path()).unwrap().unwrap();
        let survey = Survey::read(&found, &StopFlag::default()).unwrap();
        assert_eq!(survey.counted(Kind::Messages).unwrap().all, 2);
        assert_eq!(
            survey.unfinished,
            [
                "both.xml.zip has 2 XML files, and only the first one was read: unpack it into a folder"
            ]
        );
    }

    /// Android's own writer closes an empty tag like that.
    #[test]
    fn a_first_tag_without_entries_may_close_itself() {
        let none = "<?xml version='1.0'?><calls count=\"0\" backup_date=\"1000\" />";
        let (survey, copied, _) = come(Kind::Calls, &[("calls.xml", none)]);
        assert_eq!(survey.counted(Kind::Calls), Some(Counted::default()));
        assert_eq!((copied.count, survey.unfinished.len()), (0, 0));
        let joined = format!("{none}{}", made_up::messages(2, 0));
        let (survey, copied, _) = come(Kind::Messages, &[("all.xml", &joined)]);
        assert_eq!((copied.count, survey.unfinished.len()), (2, 0));
    }

    /// One wrong byte, anywhere: what does not come is named or counted. Words can change, and
    /// nobody can see that.
    #[test]
    fn no_damage_loses_an_entry_without_a_word() {
        const WRONG: &[u8; 13] = b"<\"x>&/!?- \0\xff'";
        let whole = made_up::messages(1, 1).into_bytes();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("a.xml");
        for at in 0..whole.len() {
            let (mut xml, wrong) = (whole.clone(), WRONG[at % WRONG.len()]);
            xml[at] = wrong;
            let what = format!("byte {at} as {:?}", char::from(wrong));
            std::fs::write(&path, &xml).unwrap();
            // Without its first tag, it is no file of the app, and that is said.
            let Ok(Some(found)) = look(&path) else {
                continue;
            };
            let stop = StopFlag::default();
            let survey = match Survey::read(&found, &stop) {
                Ok(survey) => survey,
                Err(e) => {
                    assert!(e.to_string().contains("a.xml: "), "{what}: {e}");
                    continue;
                }
            };
            let all = |kind| survey.counted(kind).unwrap_or_default().all;
            let comes = all(Kind::Messages);
            let said = !survey.unfinished.is_empty() || !survey.messages_left.is_empty();
            assert!(comes == 2 || said, "{what}: {comes} come");
            // The second reading finds the same. It waits for the disk, so not every time.
            if at % 20 != 0 {
                continue;
            }
            let copy = |w: &mut PartSeriesWriter| {
                copy(Kind::Messages, &found, &survey, w, &mut |_| {}, &stop)
            };
            let (copied, _) = written_by(CategoryId::Messages, copy).unwrap();
            assert_eq!(copied.count, comes, "{what}");
        }
    }

    /// The same beside a good file of another night, where a file without its first tag could be
    /// taken for one of another program. By its name, and by the remark that the app writes.
    #[test]
    fn no_damage_hides_a_file_among_others() {
        const WRONG: &[u8; 13] = b"<\"x>&/!?- \0\xff'";
        let whole = made_up::messages(1, 0).into_bytes();
        let first_tag_ends = made_up::messages(0, 0).len() - "</smses>".len();
        for name in ["sms-2.xml", "calls-2.xml.zip", "copy.xml"] {
            let tmp = tempfile::tempdir().unwrap();
            let good = "<smses count='1'><sms address='7' date='1' type='1' body='a'/></smses>";
            std::fs::write(tmp.path().join("sms-1.xml"), good).unwrap();
            let mut damaged: Vec<Vec<u8>> = Vec::new();
            for at in 0..first_tag_ends {
                let mut xml = whole.clone();
                xml[at] = WRONG[at % WRONG.len()];
                damaged.push(xml);
                // A name of the app is enough. The remark ends at some 130 bytes.
                if name != "copy.xml" || at > 140 {
                    damaged.push(whole[..at].to_vec());
                }
            }
            for xml in damaged {
                std::fs::write(tmp.path().join(name), &xml).unwrap();
                let found = look(tmp.path()).unwrap().unwrap();
                let survey = Survey::read(&found, &StopFlag::default());
                let Ok(survey) = survey else {
                    continue; // it is named: see above
                };
                let comes = survey.counted(Kind::Messages).unwrap().all;
                let said = survey.unfinished.join("; ") + &survey.messages_left.join("; ");
                let xml = String::from_utf8_lossy(&xml);
                assert!(comes == 2 || !said.is_empty(), "{name}: {xml}");
            }
        }
    }

    #[test]
    fn a_kind_without_a_file_is_not_there() {
        let calls = made_up::calls(1);
        let (survey, copied, written) = come(Kind::Messages, &[("c.xml", &calls)]);
        assert_eq!(survey.counted(Kind::Messages), None);
        assert_eq!((copied, written.len()), (Copied::default(), 0));
        let none = "<calls count='0'></calls>";
        let (survey, copied, _) = come(Kind::Calls, &[("c.xml", none)]);
        assert_eq!(survey.counted(Kind::Calls), Some(Counted::default()));
        assert_eq!(copied.count, 0);
    }

    /// Else every hidden caller would have this name.
    #[test]
    fn a_name_without_a_number_is_nobodys() {
        for number in ["", " ", "-1", "-2", "-3"] {
            let call = format!(
                "<calls count=\"1\"><call number=\"{number}\" date=\"7\" type=\"1\" contact_name=\"Ada\"/></calls>"
            );
            let (survey, _, _) = come(Kind::Calls, &[("c.xml", &call)]);
            assert!(survey.known.names.is_empty(), "{number:?}");
        }
        let text = "<smses count=\"1\"><sms address=\" \" date=\"7\" type=\"1\" body=\"a\" contact_name=\"Ada\"/></smses>";
        let (survey, _, _) = come(Kind::Messages, &[("s.xml", text)]);
        assert!(survey.known.names.is_empty());
    }

    /// A sync program or the app itself writes over the newest file while it is read again. The
    /// older one has the same entries, so their places alone would say that nothing is missing.
    #[test]
    fn a_file_that_changes_while_it_is_read_ends_the_job() {
        use std::io::{Seek, SeekFrom, Write};
        for keeps_its_time in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let (path, xml) = (tmp.path().join("sms-2.xml"), made_up::messages(2000, 0));
            std::fs::write(&path, &xml).unwrap();
            std::fs::write(tmp.path().join("sms-1.xml"), made_at(&xml, 1000)).unwrap();
            let (found, stop) = (look(tmp.path()).unwrap().unwrap(), StopFlag::default());
            let survey = Survey::read(&found, &stop).unwrap();
            let time = std::fs::metadata(&path).unwrap().modified().unwrap();
            let write_over = |n: u64| {
                if n != 1 {
                    return;
                }
                let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                let at = xml.len() / 10 * 9;
                file.seek(SeekFrom::Start(at as u64)).unwrap();
                file.write_all(&vec![b' '; xml.len() - at - 10]).unwrap();
                if keeps_its_time {
                    file.set_modified(time).unwrap();
                }
            };
            let copied = written_by(CategoryId::Messages, |w| {
                copy(
                    Kind::Messages,
                    &found,
                    &survey,
                    w,
                    &mut { write_over },
                    &stop,
                )
            });
            let why = copied.map(|(copied, _)| copied.count).unwrap_err();
            let why = why.to_string();
            assert!(why.contains("sms-2.xml has changed since"), "{why}");
        }
    }

    /// Contacts without a visible name are no contacts either.
    #[test]
    fn a_name_of_blanks_is_none() {
        let named = |name: &str| {
            let text = format!(
                "<smses><sms address='5' date='7' type='1' body='a' contact_name='{name}'/></smses>"
            );
            come(Kind::Messages, &[("s.xml", &text)]).0.known.names
        };
        for blank in ["  ", "&#10;&#9;", "\u{a0}"] {
            assert!(named(blank).is_empty(), "{blank:?}");
        }
        assert_eq!(named(" Ada ")["5"], "Ada");
    }

    /// Each guess is held against all people, and there can be many of both.
    #[test]
    fn a_stop_ends_what_comes_after_the_first_reading() {
        let stop = StopFlag::default();
        stop.stop();
        let mut guesses = Known::default();
        guesses.phone(0).perhaps_own.add("+15550000001", 1);
        assert!(matches!(guesses.settle(&stop), Err(Error::Stopped)));
        let mut backups = Known::default();
        for n in 0..2 {
            backups.phone(n).own.add("+15550000001", 1);
        }
        assert!(matches!(backups.settle(&stop), Err(Error::Stopped)));
        assert!(backups.settle(&StopFlag::default()).is_ok());
    }

    #[test]
    fn a_stop_ends_both_readings() {
        let tmp = tempfile::tempdir().unwrap();
        made_up::write(tmp.path(), 3, 3).unwrap();
        let (found, stop) = (look(tmp.path()).unwrap().unwrap(), StopFlag::default());
        let survey = Survey::read(&found, &stop).unwrap();
        stop.stop();
        assert!(matches!(Survey::read(&found, &stop), Err(Error::Stopped)));
        let copied = written_by(CategoryId::Messages, |w| {
            copy(Kind::Messages, &found, &survey, w, &mut |_| {}, &stop)
        });
        assert!(matches!(copied, Err(Error::Stopped)));
    }
}

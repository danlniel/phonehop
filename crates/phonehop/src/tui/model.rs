//! The terminal UI's state. Pure: keys, worker messages and the time in; commands for the
//! worker out. It draws nothing (see `view`) and talks to no phone (see `worker`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use phonehop_core::device::parse::ListedDevice;
use phonehop_core::engine::{Event, ItemReport, Outcome, Report};
use phonehop_core::format::Password;
use phonehop_core::model::capability::{Availability, CategoryState, Reason};
use phonehop_core::model::category::{CategoryId, not_copied_in_two};

/// A key that was pressed. The key loop passes presses only: no releases, no repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Esc,
    Tab,
    Backspace,
    /// Ctrl-C.
    Interrupt,
    Char(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Backup,
    Restore,
    Transfer,
}

/// What the user can pick from, read by the worker.
#[derive(Debug, Clone, Default)]
pub struct Offer {
    /// "Google Pixel 7 (Android 14)"; for a move both phones, old to new.
    pub title: String,
    pub rows: Vec<Row>,
    pub apps: Vec<Pick>,
    /// Top-level folders, and each app's folder in `Android/media`.
    pub folders: Vec<Pick>,
    /// Said first on Confirm. For a restore, what `phonehop restore` adds to its question: a
    /// backup without a password (someone may have replaced one made with a password), and
    /// what an incomplete backup lacks.
    pub warnings: Vec<String>,
    /// Said on Confirm after what to keep in mind, plainly: they ask for nothing. What the wait
    /// before a move found out, such as a phone that does not say its lock state.
    pub notes: Vec<String>,
    /// New contacts on the phone that is written go to an account, such as Google (Android 16+).
    pub contacts_to_account: bool,
    /// Said when there are so many picture messages that they take a while.
    pub slow_messages: Option<String>,
    /// The reading of the typed password that opened the backup (`Spec::open_with`).
    pub password: Option<Password>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub state: CategoryState,
    /// Size and counts of an available row.
    pub note: String,
    /// Ticked. `App` sets it when the offer arrives: every available row but device IDs.
    pub on: bool,
}

/// One app (name: the package) or one folder. All are on when the offer arrives.
#[derive(Debug, Clone)]
pub struct Pick {
    pub name: String,
    pub note: String,
    pub on: bool,
}

/// Everything a job needs, as picked.
#[derive(Debug, Clone)]
pub struct Spec {
    pub kind: Kind,
    /// The phone of a backup or restore; the old phone of a move.
    pub phone: String,
    /// The new phone of a move.
    pub new_phone: String,
    /// The backup to restore.
    pub backup: PathBuf,
    /// Where a backup, or the copy a move keeps, is saved.
    pub save_to: PathBuf,
    pub keep_copy: bool,
    pub encrypt: bool,
    /// The password of a new backup; for a restore, the one that opened the backup.
    pub password: Option<Password>,
    /// The readings of the password typed for an existing backup, the most likely first: those
    /// that `phonehop restore` tries.
    pub open_with: Vec<Password>,
    pub only: Vec<CategoryId>,
    /// None: every app.
    pub apps: Option<Vec<String>>,
    /// Folders switched off: a restore skips them, a backup or move leaves them out.
    pub skip_folders: Vec<String>,
    pub excludes: Vec<String>,
    pub level: i32,
    pub overwrite: bool,
    pub pause_play_protect: bool,
    pub replace_app_data: bool,
    pub restart_for_device_id: bool,
    pub contacts_to_google: bool,
}

impl Spec {
    pub(super) fn new(kind: Kind, save_to: PathBuf) -> Self {
        Spec {
            kind,
            phone: String::new(),
            new_phone: String::new(),
            backup: PathBuf::new(),
            save_to,
            keep_copy: false,
            encrypt: true,
            password: None,
            open_with: Vec::new(),
            only: Vec::new(),
            apps: None,
            skip_folders: Vec::new(),
            excludes: Vec::new(),
            level: 3,
            overwrite: false,
            pause_play_protect: true,
            replace_app_data: false,
            restart_for_device_id: false,
            contacts_to_google: false,
        }
    }

    /// Writes a backup folder that may need a password.
    pub fn saves(&self) -> bool {
        self.kind == Kind::Backup || self.keep_copy
    }

    /// Writes to a phone.
    pub fn writes(&self) -> bool {
        self.kind != Kind::Backup
    }
}

/// What the worker is asked to do.
#[derive(Debug)]
pub enum Command {
    ListPhones,
    /// Read what `spec`'s phones and backup have to offer.
    Load(Box<Spec>),
    Start(Box<Spec>),
    /// Finish the current file, then end the job.
    Stop,
    /// Leave. While a job runs this is the hard way out: the next run cleans up.
    Quit,
}

/// What the worker says.
#[derive(Debug)]
pub enum Message {
    Phones(Result<Vec<ListedDevice>, String>),
    Loaded(Result<Offer, LoadError>),
    Job(Event),
    Ended(Result<Vec<Report>, String>),
}

#[derive(Debug)]
pub enum LoadError {
    /// The backup is encrypted; `wrong`: the password given does not open it.
    NeedsPassword {
        wrong: bool,
    },
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    BackupPath,
    OpenPassword,
    SaveTo,
    Excludes,
    NewPassword,
    RepeatPassword,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    What,
    Apps,
    Folders,
    Options,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::What, Tab::Apps, Tab::Folders, Tab::Options];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opt {
    SaveTo,
    KeepCopy,
    Encrypt,
    Level,
    Excludes,
    Overwrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    PlayProtect,
    AppData,
    DeviceId,
    ContactsToGoogle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Home,
    /// Pick a phone; `new`: the new phone of a move.
    Phone {
        new: bool,
    },
    Text(Ask),
    /// Waiting for the worker.
    Busy(&'static str),
    Choose(Tab),
    Confirm,
    Running,
    Done,
}

/// Speed and time left are said once this much time has passed…
pub const ENOUGH_TIME: Duration = Duration::from_secs(10);
/// …and this share of the bytes is done.
pub const ENOUGH_PERCENT: u64 = 1;
/// After this long without data, the screen says so.
pub const QUIET_AFTER: Duration = Duration::from_secs(30);
/// Enter on Confirm counts only this long after Confirm appeared, and after an Enter that did
/// not count: a held Enter must not start the job. Its repeats look like presses, and the first
/// one comes after the system's delay: 0.6 s on KDE, 0.66 s on X11, up to 1 s on Windows.
pub const READ_CONFIRM: Duration = Duration::from_millis(1200);
/// What an Enter on Confirm that did not count says.
pub const READ_FIRST: &str = "Read this first, then press Enter again.";

/// Items whose data is not in the job's bytes: permissions, Wi-Fi networks, device IDs, and
/// contacts, calls, events and messages, which are counted.
fn without_data(item: &str) -> bool {
    let category = item.split(':').next().and_then(CategoryId::from_id);
    category.is_some_and(|c| {
        matches!(
            c,
            CategoryId::Permissions | CategoryId::Wifi | CategoryId::DeviceId
        ) || CategoryId::PHONE_DATA.contains(&c)
    })
}

/// How far the running job is. The times are those of `App::tick`.
#[derive(Debug, Default)]
pub struct Progress {
    pub job: String,
    pub items: usize,
    pub finished: usize,
    pub total_bytes: u64,
    /// Bytes of the items that are finished.
    pub past_bytes: u64,
    pub item: String,
    pub item_done: u64,
    pub item_total: u64,
    /// How many contacts, calls, events or messages of the item are done, of how many.
    pub counted: Option<(u64, u64)>,
    /// The job has sent `Finished`.
    pub ended: bool,
    /// The items of the job that have not finished yet.
    pub unfinished: Vec<String>,
    /// The last lines worth reading: notices, waits, failures.
    pub log: Vec<String>,
    since: Option<Instant>,
    last_data: Option<Instant>,
}

impl Progress {
    pub fn done_bytes(&self) -> u64 {
        let done = self.past_bytes + self.item_done.min(self.item_total);
        done.min(self.total_bytes)
    }

    /// 0 to 100. It stays at 99 until the job has finished: its last steps take time too.
    pub fn percent(&self) -> u64 {
        if self.ended {
            return 100;
        }
        if self.data_done() {
            return 99;
        }
        let share = (self.done_bytes() * 100).checked_div(self.total_bytes);
        share.unwrap_or_else(|| self.percent_of_items()).min(99)
    }

    /// For a job without bytes, such as one of contacts and messages: by items, and by the
    /// counts within one.
    fn percent_of_items(&self) -> u64 {
        let (done, total) = self.counted.unwrap_or((0, 1));
        let of_item = (done * 100).checked_div(total).unwrap_or(0).min(100);
        (self.finished as u64 * 100 + of_item) / (self.items as u64).max(1)
    }

    /// The job had data to move, and none is left: the items still to come move none. An
    /// item that was skipped never brings the data it was counted with.
    fn data_done(&self) -> bool {
        self.total_bytes > 0
            && (self.done_bytes() >= self.total_bytes
                || self.unfinished.iter().all(|i| without_data(i)))
    }

    /// The number of the item that runs now, from 1.
    pub fn current(&self) -> usize {
        (self.finished + 1).min(self.items)
    }

    /// How long the job has run, once that and the bytes done are enough to guess from.
    fn enough(&self, now: Instant) -> Option<Duration> {
        let took = now.checked_duration_since(self.since?)?;
        let done = self.done_bytes();
        let enough =
            took >= ENOUGH_TIME && done > 0 && done * 100 >= self.total_bytes * ENOUGH_PERCENT;
        enough.then_some(took)
    }

    /// Bytes a second.
    pub fn rate(&self, now: Instant) -> Option<u64> {
        let took = self.enough(now)?;
        let rate = u128::from(self.done_bytes()) * 1000 / took.as_millis().max(1);
        u64::try_from(rate).ok().filter(|r| *r > 0)
    }

    pub fn left(&self, now: Instant) -> Option<Duration> {
        let rate = self.rate(now)?;
        let left = self.total_bytes - self.done_bytes();
        Some(Duration::from_secs(left.div_ceil(rate)))
    }

    /// What the job does while the bar waits at 99 %: None before that.
    pub fn last_steps(&self) -> Option<String> {
        let all_finished = self.items > 0 && self.unfinished.is_empty();
        if self.ended || self.job.is_empty() || !(self.data_done() || all_finished) {
            return None;
        }
        Some(if !self.unfinished.is_empty() {
            format!("Last steps: {}", self.unfinished.join(", "))
        } else if self.job == "backup" {
            "Last step: saving the list of what the backup holds".into()
        } else {
            "Last step: tidying up".into()
        })
    }

    /// How long no data has come, from `QUIET_AFTER` on.
    pub fn quiet(&self, now: Instant) -> Option<Duration> {
        let quiet = now.checked_duration_since(self.last_data?)?;
        (quiet >= QUIET_AFTER).then_some(quiet)
    }
}

pub struct App {
    pub screen: Screen,
    /// The selected line. On Confirm and Done it also scrolls the text.
    pub cursor: usize,
    pub phones: Vec<ListedDevice>,
    pub spec: Spec,
    pub offer: Offer,
    pub advanced: bool,
    /// What is typed on a `Text` screen.
    pub input: String,
    first_password: String,
    /// Why the last key did nothing, or what went wrong.
    pub error: Option<String>,
    pub progress: Progress,
    /// "Stop after this file?" is on the screen.
    pub asking_stop: bool,
    /// The job was asked to stop after the current file.
    pub stopping: bool,
    /// The list of keys is on the screen, scrolled to this line.
    pub help: Option<usize>,
    /// One per job, as each job finishes: a move that keeps a copy runs two.
    pub reports: Vec<Report>,
    /// The job ended with an error, which `error` says until the next key.
    pub failed: bool,
    /// The backup folder the job wrote, as its `Finished` says.
    pub saved_in: Option<String>,
    /// The time of the last `tick`.
    pub now: Instant,
    save_to: PathBuf,
    changed: bool,
    /// Since then no key on this screen was an Enter that did not count.
    quiet_since: Instant,
    /// The window is smaller than the screen needs, which then only asks for a bigger one.
    pub small: bool,
}

pub const HOME: [(&str, Option<Kind>); 4] = [
    ("Back up a phone", Some(Kind::Backup)),
    ("Restore a backup to a phone", Some(Kind::Restore)),
    ("Move to a new phone", Some(Kind::Transfer)),
    ("Quit", None),
];

const LOG_LINES: usize = 200;

impl App {
    pub fn new(phones: Vec<ListedDevice>, save_to: PathBuf) -> Self {
        App {
            screen: Screen::Home,
            cursor: 0,
            phones,
            spec: Spec::new(Kind::Backup, save_to.clone()),
            offer: Offer::default(),
            advanced: false,
            input: String::new(),
            first_password: String::new(),
            error: None,
            progress: Progress::default(),
            asking_stop: false,
            stopping: false,
            help: None,
            reports: Vec::new(),
            failed: false,
            saved_in: None,
            now: Instant::now(),
            save_to,
            changed: false,
            quiet_since: Instant::now(),
            small: false,
        }
    }

    /// The time, for speed, time left and silence. The key loop calls it before each frame.
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
    }

    /// The screen is another one since the last call: keys pressed before it was drawn are
    /// meant for the old one (a held Enter must not run through to the start).
    pub fn take_screen_change(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn go(&mut self, screen: Screen) {
        self.screen = screen;
        self.cursor = 0;
        self.help = None;
        self.changed = true;
        self.quiet_since = self.now;
    }

    fn ask(&mut self, what: Ask, value: String) {
        self.input = value;
        self.go(Screen::Text(what));
    }

    pub fn ready_phones(&self) -> Vec<&ListedDevice> {
        self.phones
            .iter()
            .filter(|p| p.state == "device")
            .filter(|p| self.screen != Screen::Phone { new: true } || p.serial != self.spec.phone)
            .collect()
    }

    pub fn tabs(&self) -> Vec<Tab> {
        if !self.advanced {
            return vec![Tab::What];
        }
        Tab::ALL
            .into_iter()
            .filter(|t| match t {
                Tab::Apps => !self.offer.apps.is_empty(),
                Tab::Folders => !self.offer.folders.is_empty(),
                _ => true,
            })
            .collect()
    }

    pub fn options(&self) -> Vec<Opt> {
        let s = &self.spec;
        let mut v = Vec::new();
        if s.kind == Kind::Transfer {
            v.push(Opt::KeepCopy);
        }
        if s.saves() {
            v.extend([Opt::SaveTo, Opt::Encrypt, Opt::Level]);
        }
        if s.kind != Kind::Restore {
            v.push(Opt::Excludes);
        }
        if s.writes() {
            v.push(Opt::Overwrite);
        }
        v
    }

    /// A row's state as the user can pick it: logins and passwords only go into a backup
    /// with a password.
    pub fn availability(&self, r: &Row) -> Availability {
        let s = &self.spec;
        if r.state.availability.is_available()
            && s.saves()
            && !s.encrypt
            && r.state.category.holds_secrets()
        {
            return Availability::Locked(Reason::NeedsPassword);
        }
        r.state.availability
    }

    pub fn picked(&self, c: CategoryId) -> bool {
        self.offer
            .rows
            .iter()
            .any(|r| r.on && r.state.category == c)
    }

    /// App data goes to the phone: picked and agreed to. Without the consent the job leaves it
    /// out (as the CLI does when nobody answers its question).
    fn moves_app_data(&self) -> bool {
        self.picked(CategoryId::AppData) && self.spec.replace_app_data
    }

    /// The phone would put the restored contacts into an account, which uploads them.
    fn asks_about_contacts(&self) -> bool {
        self.picked(CategoryId::Contacts) && self.offer.contacts_to_account
    }

    /// What has to be agreed to before this job starts.
    pub fn consents(&self) -> Vec<Consent> {
        let mut v = Vec::new();
        if self.spec.writes() {
            if self.picked(CategoryId::Apps) {
                v.push(Consent::PlayProtect);
            }
            if self.picked(CategoryId::AppData) {
                v.push(Consent::AppData);
            }
            if self.picked(CategoryId::DeviceId) {
                v.push(Consent::DeviceId);
            }
            if self.asks_about_contacts() {
                v.push(Consent::ContactsToGoogle);
            }
        }
        v
    }

    /// How many lines of the current screen the cursor can be on.
    fn rows(&self) -> usize {
        match self.screen {
            Screen::Home => HOME.len(),
            Screen::Phone { .. } => self.ready_phones().len(),
            Screen::Choose(Tab::What) => self.offer.rows.len(),
            Screen::Choose(Tab::Apps) => self.offer.apps.len(),
            Screen::Choose(Tab::Folders) => self.offer.folders.len(),
            Screen::Choose(Tab::Options) => self.options().len(),
            Screen::Confirm => self.consents().len() + self.confirm_lines().len(),
            Screen::Done => self.summary().len(),
            Screen::Text(_) | Screen::Busy(_) | Screen::Running => 0,
        }
    }

    pub fn key(&mut self, key: Key) -> Option<Command> {
        if key == Key::Interrupt {
            return self.interrupt();
        }
        if self.small {
            return self.key_in_small_window(key);
        }
        if let Some(top) = self.help {
            match key {
                Key::Up => self.help = Some(top.saturating_sub(1)),
                Key::Down => self.help = Some((top + 1).min(self.key_help().len() - 1)),
                _ => {
                    self.help = None;
                    self.changed = true;
                }
            }
            return None;
        }
        if self.asking_stop {
            return self.stop_answer(key);
        }
        self.error = None;
        match key {
            Key::Up => self.cursor = self.cursor.saturating_sub(1),
            Key::Down => self.cursor = (self.cursor + 1).min(self.rows().saturating_sub(1)),
            Key::Char('?') if !matches!(self.screen, Screen::Text(_)) => {
                self.help = Some(0);
                self.changed = true;
            }
            _ => {
                return match self.screen.clone() {
                    Screen::Home => self.home(key),
                    Screen::Phone { new } => self.phone(key, new),
                    Screen::Text(ask) => self.text(key, ask),
                    Screen::Busy(_) => (key == Key::Char('q')).then_some(Command::Quit),
                    Screen::Choose(tab) => self.choose(key, tab),
                    Screen::Confirm => self.confirm(key),
                    Screen::Running => {
                        if matches!(key, Key::Char('q') | Key::Esc) && !self.stopping {
                            self.asking_stop = true;
                            self.changed = true;
                        }
                        None
                    }
                    Screen::Done => match key {
                        Key::Enter | Key::Esc => {
                            self.go(Screen::Home);
                            Some(Command::ListPhones)
                        }
                        Key::Char('q') => Some(Command::Quit),
                        _ => None,
                    },
                };
            }
        }
        None
    }

    /// The screen only asks for a bigger window: only `q` acts, where it leaves. In a field
    /// it is a letter, and in a job it asks what nobody can read; Ctrl-C works everywhere.
    fn key_in_small_window(&mut self, key: Key) -> Option<Command> {
        let leaves = !matches!(self.screen, Screen::Text(_) | Screen::Running);
        (key == Key::Char('q') && leaves).then_some(Command::Quit)
    }

    /// Ctrl-C: outside a job it leaves; in a job it stops after the current file, and only
    /// while it stops does it leave at once.
    fn interrupt(&mut self) -> Option<Command> {
        if self.screen == Screen::Running && !self.stopping {
            return self.stop();
        }
        Some(Command::Quit)
    }

    fn stop(&mut self) -> Option<Command> {
        self.asking_stop = false;
        self.stopping = true;
        self.changed = true;
        Some(Command::Stop)
    }

    fn stop_answer(&mut self, key: Key) -> Option<Command> {
        match key {
            Key::Char('y' | 'Y') => self.stop(),
            Key::Char('n' | 'N') | Key::Esc => {
                self.asking_stop = false;
                self.changed = true;
                None
            }
            _ => None,
        }
    }

    pub fn stop_question(&self) -> &'static str {
        match self.spec.kind {
            Kind::Backup => "Stop after this file? What is saved so far stays.",
            Kind::Restore => "Stop after this file? What is restored so far stays.",
            Kind::Transfer => "Stop after this file? What has been moved stays.",
        }
    }

    fn home(&mut self, key: Key) -> Option<Command> {
        match key {
            Key::Enter => match HOME[self.cursor].1 {
                None => Some(Command::Quit),
                Some(kind) => self.begin(kind),
            },
            Key::Char('r') => Some(Command::ListPhones),
            Key::Char('q') => Some(Command::Quit),
            _ => None,
        }
    }

    fn begin(&mut self, kind: Kind) -> Option<Command> {
        let ready: Vec<String> = self
            .ready_phones()
            .iter()
            .map(|p| p.serial.clone())
            .collect();
        let needed = if kind == Kind::Transfer { 2 } else { 1 };
        if ready.len() < needed {
            self.error = Some(if self.phones.iter().any(|p| p.state == "unauthorized") {
                "Unlock the phone and tap 'Allow' on the USB debugging prompt, then press r.".into()
            } else if needed == 2 {
                "Plug in both phones with USB debugging on, then press r.".into()
            } else {
                "No phone is ready. Turn on USB debugging, plug it in, tap 'Allow', then press r."
                    .to_string()
            });
            return None;
        }
        self.spec = Spec::new(kind, self.save_to.clone());
        self.advanced = false;
        if ready.len() == 1 {
            self.spec.phone = ready[0].clone();
            return self.after_phones();
        }
        self.go(Screen::Phone { new: false });
        None
    }

    fn phone(&mut self, key: Key, new: bool) -> Option<Command> {
        match key {
            Key::Esc => {
                self.go(Screen::Home);
                None
            }
            Key::Char('q') => Some(Command::Quit),
            Key::Enter => {
                let serial = self.ready_phones().get(self.cursor)?.serial.clone();
                if new {
                    self.spec.new_phone = serial;
                    return self.after_phones();
                }
                self.spec.phone = serial;
                if self.spec.kind != Kind::Transfer {
                    return self.after_phones();
                }
                self.go(Screen::Phone { new: true });
                // With two phones the other one is the new one.
                let rest: Vec<String> = self
                    .ready_phones()
                    .iter()
                    .map(|p| p.serial.clone())
                    .collect();
                if let [only] = rest.as_slice() {
                    self.spec.new_phone = only.clone();
                    return self.after_phones();
                }
                None
            }
            _ => None,
        }
    }

    fn after_phones(&mut self) -> Option<Command> {
        if self.spec.kind == Kind::Restore {
            self.ask(Ask::BackupPath, String::new());
            return None;
        }
        self.load()
    }

    fn load(&mut self) -> Option<Command> {
        // A move waits for both phones first, as the move itself does.
        self.go(Screen::Busy(if self.spec.kind == Kind::Transfer {
            "Getting both phones ready"
        } else {
            "Reading what is there"
        }));
        Some(Command::Load(Box::new(self.spec.clone())))
    }

    fn text(&mut self, key: Key, ask: Ask) -> Option<Command> {
        match key {
            Key::Char(c) => {
                self.input.push(c);
                None
            }
            Key::Backspace => {
                self.input.pop();
                None
            }
            Key::Esc => {
                self.input.clear();
                self.go(match ask {
                    Ask::BackupPath | Ask::OpenPassword => Screen::Home,
                    Ask::SaveTo | Ask::Excludes => Screen::Choose(Tab::Options),
                    Ask::NewPassword | Ask::RepeatPassword => Screen::Choose(Tab::What),
                });
                None
            }
            Key::Enter => {
                let text = std::mem::take(&mut self.input);
                self.answered(ask, text)
            }
            _ => None,
        }
    }

    fn answered(&mut self, ask: Ask, text: String) -> Option<Command> {
        match ask {
            Ask::BackupPath if text.trim().is_empty() => None,
            Ask::BackupPath => {
                self.spec.backup = PathBuf::from(unquote(&text));
                self.load()
            }
            Ask::OpenPassword => {
                let readings = crate::password::readings(&text).into_iter();
                self.spec.open_with = readings.map(Password::new).collect();
                self.load()
            }
            Ask::SaveTo => {
                if !text.trim().is_empty() {
                    self.spec.save_to = PathBuf::from(unquote(&text));
                }
                self.go(Screen::Choose(Tab::Options));
                None
            }
            Ask::Excludes => {
                self.spec.excludes = text
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                self.go(Screen::Choose(Tab::Options));
                None
            }
            Ask::NewPassword if text.is_empty() => {
                self.error = Some(
                    "Type a password, or press Esc, then a, and turn it off in Options.".into(),
                );
                None
            }
            Ask::NewPassword => {
                self.first_password = text;
                self.ask(Ask::RepeatPassword, String::new());
                None
            }
            Ask::RepeatPassword => {
                let first = std::mem::take(&mut self.first_password);
                if text == first {
                    self.spec.password = Some(Password::new(text));
                    self.go(Screen::Confirm);
                } else {
                    self.ask(Ask::NewPassword, String::new());
                    self.error = Some("The passwords don't match. Type it again.".into());
                }
                None
            }
        }
    }

    fn choose(&mut self, key: Key, tab: Tab) -> Option<Command> {
        match key {
            Key::Esc => self.go(Screen::Home),
            Key::Char('q') => return Some(Command::Quit),
            Key::Char('a') => {
                self.advanced = !self.advanced;
                self.go(Screen::Choose(Tab::What));
            }
            Key::Tab => {
                let tabs = self.tabs();
                let at = tabs.iter().position(|t| *t == tab).unwrap_or(0);
                self.go(Screen::Choose(tabs[(at + 1) % tabs.len()]));
            }
            Key::Char(' ') => self.toggle(tab),
            Key::Char('n') if matches!(tab, Tab::Apps | Tab::Folders) => {
                let list = if tab == Tab::Apps {
                    &mut self.offer.apps
                } else {
                    &mut self.offer.folders
                };
                let on = !list.iter().any(|p| p.on);
                list.iter_mut().for_each(|p| p.on = on);
            }
            Key::Left | Key::Right if tab == Tab::Options => {
                if self.options().get(self.cursor) == Some(&Opt::Level) {
                    let step = if key == Key::Left { -1 } else { 1 };
                    self.spec.level = (self.spec.level + step).clamp(1, 19);
                }
            }
            Key::Enter => return self.chosen(),
            _ => {}
        }
        None
    }

    fn toggle(&mut self, tab: Tab) {
        let at = self.cursor;
        match tab {
            Tab::What => {
                let Some(row) = self.offer.rows.get(at) else {
                    return;
                };
                match self.availability(row).reason() {
                    Some(why) => self.error = Some(why.message().into()),
                    None => self.offer.rows[at].on ^= true,
                }
            }
            Tab::Apps => {
                if let Some(p) = self.offer.apps.get_mut(at) {
                    p.on = !p.on;
                }
            }
            Tab::Folders => {
                if let Some(p) = self.offer.folders.get_mut(at) {
                    p.on = !p.on;
                }
            }
            Tab::Options => match self.options().get(at) {
                Some(Opt::KeepCopy) => self.spec.keep_copy = !self.spec.keep_copy,
                Some(Opt::Encrypt) => self.spec.encrypt = !self.spec.encrypt,
                Some(Opt::Overwrite) => self.spec.overwrite = !self.spec.overwrite,
                Some(Opt::SaveTo) => self.ask(Ask::SaveTo, self.spec.save_to.display().to_string()),
                Some(Opt::Excludes) => self.ask(Ask::Excludes, self.spec.excludes.join(", ")),
                Some(Opt::Level) | None => {}
            },
        }
        // Turning the password off unticks what holds logins and passwords.
        let locked: Vec<bool> = self
            .offer
            .rows
            .iter()
            .map(|r| !self.availability(r).is_available())
            .collect();
        for (r, locked) in self.offer.rows.iter_mut().zip(locked) {
            r.on &= !locked;
        }
    }

    fn chosen(&mut self) -> Option<Command> {
        let only: Vec<CategoryId> = self
            .offer
            .rows
            .iter()
            .filter(|r| r.on)
            .map(|r| r.state.category)
            .collect();
        if only.is_empty() {
            self.error = Some("Nothing is picked. Press Space on a row to pick it.".into());
            return None;
        }
        self.spec.only = only;
        let on: Vec<String> = names(&self.offer.apps, true);
        self.spec.apps = (on.len() < self.offer.apps.len()).then_some(on);
        self.spec.skip_folders = names(&self.offer.folders, false);
        if self.spec.saves() && self.spec.encrypt {
            self.ask(Ask::NewPassword, String::new());
        } else {
            if self.spec.saves() {
                self.spec.password = None;
            }
            self.go(Screen::Confirm);
        }
        None
    }

    fn confirm(&mut self, key: Key) -> Option<Command> {
        match key {
            Key::Esc => {
                self.go(Screen::Choose(Tab::What));
                None
            }
            Key::Char('q') => Some(Command::Quit),
            Key::Char(' ') => {
                match self.consents().get(self.cursor)? {
                    Consent::PlayProtect => {
                        self.spec.pause_play_protect = !self.spec.pause_play_protect
                    }
                    Consent::AppData => self.spec.replace_app_data = !self.spec.replace_app_data,
                    Consent::DeviceId => {
                        self.spec.restart_for_device_id = !self.spec.restart_for_device_id
                    }
                    Consent::ContactsToGoogle => {
                        self.spec.contacts_to_google = !self.spec.contacts_to_google
                    }
                }
                None
            }
            Key::Enter if self.now.saturating_duration_since(self.quiet_since) < READ_CONFIRM => {
                self.quiet_since = self.now;
                self.error = Some(READ_FIRST.into());
                None
            }
            Key::Enter => {
                self.progress = Progress {
                    last_data: Some(self.now),
                    ..Progress::default()
                };
                self.reports.clear();
                self.failed = false;
                self.saved_in = None;
                self.stopping = false;
                self.go(Screen::Running);
                Some(Command::Start(Box::new(self.spec.clone())))
            }
            _ => None,
        }
    }

    pub fn message(&mut self, m: Message) {
        match m {
            Message::Phones(Ok(p)) => {
                self.phones = p;
                self.cursor = self.cursor.min(self.rows().saturating_sub(1));
            }
            Message::Phones(Err(e)) => self.error = Some(e),
            Message::Loaded(Ok(offer)) => {
                self.offer = offer;
                if let Some(p) = self.offer.password.take() {
                    self.spec.password = Some(p);
                }
                for r in &mut self.offer.rows {
                    let c = r.state.category;
                    r.on = r.state.availability.is_available() && c.default_selected();
                }
                let picks = self.offer.apps.iter_mut().chain(&mut self.offer.folders);
                picks.for_each(|p| p.on = true);
                self.go(Screen::Choose(Tab::What));
            }
            Message::Loaded(Err(LoadError::NeedsPassword { wrong })) => {
                self.ask(Ask::OpenPassword, String::new());
                if wrong {
                    self.error = Some("Wrong password. Try again.".into());
                }
            }
            Message::Loaded(Err(LoadError::Other(e))) => {
                self.go(Screen::Home);
                self.error = Some(e);
            }
            Message::Job(e) => self.event(e),
            Message::Ended(r) => {
                match r {
                    Ok(reports) => self.reports = reports,
                    // A move that keeps a copy can fail after its backup: that one stays.
                    Err(e) => {
                        self.error = Some(e);
                        self.failed = true;
                    }
                }
                self.asking_stop = false;
                self.stopping = false;
                self.go(Screen::Done);
            }
        }
    }

    fn event(&mut self, e: Event) {
        let now = self.now;
        let p = &mut self.progress;
        match e {
            Event::Started {
                job,
                items,
                total_bytes,
                ..
            } => {
                let log = std::mem::take(&mut p.log);
                *p = Progress {
                    items: items.len(),
                    unfinished: items,
                    total_bytes,
                    job,
                    log,
                    since: Some(now),
                    last_data: Some(now),
                    ..Progress::default()
                };
            }
            Event::ItemStarted { item, bytes_total } => {
                p.item = item;
                p.item_done = 0;
                p.item_total = bytes_total;
                p.counted = None;
                p.last_data = Some(now);
            }
            Event::Progress {
                bytes_done,
                bytes_total,
                ..
            } => {
                p.item_done = bytes_done;
                p.item_total = bytes_total;
                p.last_data = Some(now);
            }
            Event::Counted { done, total, .. } => {
                p.counted = Some((done, total));
                p.last_data = Some(now);
            }
            Event::Waiting { reason } => p.log.push(reason),
            Event::Notice { message } => p.log.push(message),
            Event::ItemFinished { report } => {
                p.finished = (p.finished + 1).min(p.items);
                p.unfinished.retain(|i| *i != report.item);
                if report.item == p.item {
                    p.past_bytes += p.item_total;
                    p.item_done = 0;
                    p.item_total = 0;
                    p.counted = None;
                }
                if let Outcome::Failed { error } = &report.outcome {
                    p.log.push(format!("{}: {error}", report.item));
                }
                p.last_data = Some(now);
            }
            Event::Finished { report, backup, .. } => {
                p.ended = true;
                self.reports.push(report);
                if backup.is_some() {
                    self.saved_in = backup;
                }
            }
        }
        let p = &mut self.progress;
        let extra = p.log.len().saturating_sub(LOG_LINES);
        p.log.drain(..extra);
    }

    /// Every key of the screen, with what it does (`?`).
    pub fn key_help(&self) -> Vec<(&'static str, &'static str)> {
        if self.asking_stop {
            return vec![
                ("y", "yes, stop after this file"),
                ("n  Esc", "no, go on"),
                ("Ctrl-C", "stop after this file"),
            ];
        }
        let mut v = Vec::new();
        match self.screen {
            Screen::Home => v.extend([
                ("↑ ↓", "move"),
                ("Enter", "pick"),
                ("r", "look for phones again"),
                ("q", "quit"),
            ]),
            Screen::Phone { .. } => v.extend([
                ("↑ ↓", "move"),
                ("Enter", "pick this phone"),
                ("Esc", "back"),
                ("q", "quit"),
            ]),
            Screen::Text(_) => v.extend([
                ("Enter", "done"),
                ("Backspace", "delete the last character"),
                ("Esc", "back"),
            ]),
            Screen::Busy(_) => v.push(("q", "quit")),
            Screen::Choose(tab) => {
                v.push(("↑ ↓", "move"));
                v.push((
                    "Space",
                    match tab {
                        Tab::What => "pick or unpick; on a locked row: why",
                        Tab::Apps | Tab::Folders => "on or off",
                        Tab::Options => "change",
                    },
                ));
                if matches!(tab, Tab::Apps | Tab::Folders) {
                    v.push(("n", "all on, or all off"));
                }
                if tab == Tab::Options {
                    v.push(("← →", "compression level"));
                }
                if self.advanced {
                    v.push(("Tab", "next page"));
                }
                let a = if self.advanced {
                    "fewer choices"
                } else {
                    "more choices"
                };
                v.extend([
                    ("Enter", "go on"),
                    ("a", a),
                    ("Esc", "back to the start"),
                    ("q", "quit"),
                ]);
            }
            Screen::Confirm => {
                v.push(("↑ ↓", "move, scroll"));
                if !self.consents().is_empty() {
                    v.push(("Space", "agree or not"));
                }
                v.extend([("Enter", "start"), ("Esc", "back"), ("q", "quit")]);
            }
            Screen::Running if self.stopping => {}
            Screen::Running => v.push(("q  Esc", "stop after this file (asks first)")),
            Screen::Done => v.extend([
                ("↑ ↓", "scroll"),
                ("Enter", "back to the start"),
                ("q", "quit"),
            ]),
        }
        if !matches!(self.screen, Screen::Text(_)) {
            v.push(("?", "show these keys; any key hides them"));
        }
        let ctrl_c = match self.screen {
            Screen::Running if self.stopping => "leave at once; the next run cleans up",
            Screen::Running => "stop after this file; once more: leave at once",
            _ => "quit",
        };
        v.push(("Ctrl-C", ctrl_c));
        v
    }

    /// What this job leaves behind and why: locked rows, rows left out, and what phonehop
    /// never copies.
    pub fn staying_behind(&self) -> Vec<String> {
        let head = match self.spec.kind {
            Kind::Backup => "Not in this backup:",
            Kind::Restore => "Not restored:",
            Kind::Transfer => "Not moved:",
        };
        let mut v = vec![head.to_string()];
        for r in &self.offer.rows {
            let why = match self.availability(r).reason() {
                // The sentence below names them.
                Some(Reason::NotYetSupported) => continue,
                Some(why) => why.message(),
                None if !r.on => "left out",
                None => continue,
            };
            v.push(format!("{}: {why}", r.state.category.label()));
        }
        v.extend(not_copied_in_two());
        v
    }

    /// What to keep in mind during a move and after it (spec §8.3 "Before").
    fn move_warnings(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.spec.kind != Kind::Transfer {
            return v;
        }
        let (apps, data) = (self.picked(CategoryId::Apps), self.moves_app_data());
        if apps || data || self.picked(CategoryId::AppMedia) {
            v.push("Don't open the moved apps until phonehop is done.".into());
        }
        v.push("Leave the computer on and plugged in until phonehop is done.".into());
        v.push("Keep the old phone until you have checked the new one.".into());
        if apps && !data {
            v.push("Apps come without their logins: sign in again on the new phone.".into());
        }
        v
    }

    /// The text of Confirm, below its consents. It starts with the offer's warnings and, for a
    /// move, with what to keep in mind: they must be in sight in a small window too. The
    /// offer's notes come after them.
    pub fn confirm_lines(&self) -> Vec<String> {
        let s = &self.spec;
        let mut v = self.offer.warnings.clone();
        v.extend(self.move_warnings());
        if s.writes() && self.asks_about_contacts() {
            v.push(if s.contacts_to_google {
                "Contacts go to the account that the phone uses for new ones, such as Google. That uploads them.".into()
            } else {
                "No contact is added: the phone would upload them to an account, such as Google. Agree above to put them there.".into()
            });
        }
        v.extend(self.offer.notes.iter().cloned());
        if !v.is_empty() {
            v.push(String::new());
        }
        let labels: Vec<&str> = s.only.iter().map(|c| c.label()).collect();
        v.push(format!("What: {}", labels.join(", ")));
        if let Some(a) = &s.apps {
            v.push(format!("Apps: {} of {}", a.len(), self.offer.apps.len()));
            if self.picked(CategoryId::AppMedia) {
                v.push("App media only of the picked apps".into());
            }
        }
        if !s.skip_folders.is_empty() {
            v.push(format!("Not these folders: {}", s.skip_folders.join(", ")));
        }
        if !s.excludes.is_empty() {
            v.push(format!("Skip paths: {}", s.excludes.join(", ")));
        }
        if s.saves() {
            let how = if s.encrypt {
                "with a password"
            } else {
                "WITHOUT a password: anyone with the files can read them"
            };
            v.push(format!("Saved in {}, {how}", s.save_to.display()));
        }
        if s.writes() {
            v.push(if s.overwrite {
                "Files the phone already has will be REPLACED".into()
            } else {
                "Files the phone already has are kept".into()
            });
            if self.picked(CategoryId::Messages) {
                v.push("Messages: your messaging app stays the default. Nothing is sent.".into());
                v.extend(self.offer.slow_messages.clone());
            }
        }
        v.push(String::new());
        v.extend(self.staying_behind());
        v
    }

    /// The text of Done: counts per category, then everything skipped, failed or worth a
    /// note, what stayed behind, and after a move what to do now.
    pub fn summary(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.reports.is_empty() {
            return v;
        }
        for r in &self.reports {
            if self.reports.len() > 1 || self.spec.keep_copy {
                v.push(format!("{}:", r.job));
            }
            for c in CategoryId::ALL {
                let of: Vec<&ItemReport> = r.items.iter().filter(|i| i.category == c).collect();
                if of.is_empty() {
                    continue;
                }
                let n = |f: fn(&Outcome) -> bool| of.iter().filter(|i| f(&i.outcome)).count();
                v.push(format!(
                    "{}: {} done, {} skipped, {} failed",
                    c.label(),
                    n(|o| matches!(o, Outcome::Done { .. })),
                    n(|o| matches!(o, Outcome::Skipped { .. })),
                    n(|o| matches!(o, Outcome::Failed { .. })),
                ));
            }
            let not_reached: Vec<&ItemReport> = r
                .not_done()
                .filter(|i| matches!(i.outcome, Outcome::Skipped { .. }))
                .collect();
            for i in &r.items {
                match &i.outcome {
                    Outcome::Failed { error } => v.push(format!("FAILED {}: {error}", i.item)),
                    Outcome::Skipped { .. } if not_reached.contains(&i) => {}
                    Outcome::Skipped { reason } => v.push(format!("skipped {}: {reason}", i.item)),
                    Outcome::Done { .. } => {}
                }
                v.extend(i.warnings.iter().map(|w| format!("note {}: {w}", i.item)));
            }
            if !not_reached.is_empty() {
                v.push(format!("Not reached: {} items", not_reached.len()));
            }
            if let Some(why) = &r.stopped {
                v.push(format!("Stopped early: {why}. Run it again to go on."));
            }
        }
        if let Some(folder) = &self.saved_in {
            v.push(format!("Backup in: {folder}"));
        }
        v.push(String::new());
        v.extend(self.staying_behind());
        let now = self.what_to_do_now();
        if !now.is_empty() {
            v.push(String::new());
            v.push("What to do now:".into());
            v.extend(now);
        }
        v
    }

    fn what_to_do_now(&self) -> Vec<String> {
        let mut v = Vec::new();
        // Not when only the backup of a kept copy ran: nothing came to the new phone.
        let mut wrote = self.reports.iter().filter(|r| r.job != "backup").peekable();
        if wrote.peek().is_none() {
            return v;
        }
        let messages = wrote.flat_map(|r| &r.items).any(|i| {
            i.category == CategoryId::Messages && matches!(i.outcome, Outcome::Done { .. })
        });
        if messages {
            v.push("Open your messaging app. If the old messages do not show yet, close it and open it again.".into());
        }
        if self.spec.kind == Kind::Transfer {
            let (apps, data) = (self.picked(CategoryId::Apps), self.moves_app_data());
            if apps {
                v.push(if data {
                    "Sign in to the apps that ask for it.".into()
                } else {
                    "Sign in to your apps.".into()
                });
                v.push("If an app asks for Google Play, install it from there.".into());
                v.push("Move two-step login codes with that app's own export.".into());
            }
            if data || self.picked(CategoryId::AppMedia) {
                v.push("Open your chat app and check the chats.".into());
            }
            v.push("Keep the old phone until all this works.".into());
            if data {
                v.push("Don't use the moved apps on both phones.".into());
            }
        }
        v
    }
}

fn names(list: &[Pick], on: bool) -> Vec<String> {
    list.iter()
        .filter(|p| p.on == on)
        .map(|p| p.name.clone())
        .collect()
}

/// A path dragged into a terminal often arrives in quotes or with escaped spaces.
fn unquote(s: &str) -> String {
    let s = s.trim();
    let inner = ['\'', '"']
        .into_iter()
        .find_map(|q| s.strip_prefix(q)?.strip_suffix(q));
    match inner {
        Some(i) => i.to_string(),
        None if cfg!(windows) => s.to_string(),
        None => s.replace("\\ ", " "),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn listed(serial: &str, state: &str) -> ListedDevice {
        ListedDevice {
            serial: serial.into(),
            state: state.into(),
            model: Some(format!("Model {serial}")),
        }
    }

    pub fn app(serials: &[&str]) -> App {
        App::new(
            serials.iter().map(|s| listed(s, "device")).collect(),
            PathBuf::from("backups"),
        )
    }

    /// A row as the worker sends it. `on` is left to `App`.
    pub fn row(category: CategoryId, availability: Availability, note: &str) -> Row {
        Row {
            state: CategoryState {
                category,
                availability,
            },
            note: note.into(),
            on: false,
        }
    }

    pub fn offer() -> Offer {
        let pick = |name: &str| Pick {
            name: name.into(),
            note: "1.0 MB".into(),
            on: false,
        };
        Offer {
            title: "Google Pixel 7 (Android 14)".into(),
            rows: vec![
                row(CategoryId::Photos, Availability::Available, "1.2 GB"),
                row(CategoryId::AppMedia, Availability::Available, "300.0 MB"),
                row(CategoryId::Apps, Availability::Available, "2 apps, 80.0 MB"),
                row(
                    CategoryId::AppData,
                    Availability::Locked(Reason::NeedsRootHere),
                    "",
                ),
            ],
            apps: vec![pick("com.a.one"), pick("com.b.two")],
            folders: vec![
                pick("DCIM"),
                pick("Movies"),
                pick("Android/media/com.a.one"),
            ],
            warnings: vec![],
            notes: vec![],
            contacts_to_account: false,
            slow_messages: None,
            password: None,
        }
    }

    /// Keys from text: `\n` Enter, `\t` Tab, `^` up, `v` down, `<` Esc, `>` right. Somebody
    /// reads Confirm for two seconds before pressing Enter there.
    pub fn keys(a: &mut App, text: &str) -> Option<Command> {
        let mut last = None;
        for c in text.chars() {
            if c == '\n' && a.screen == Screen::Confirm {
                a.tick(a.now + Duration::from_secs(2));
            }
            last = a.key(match c {
                '\n' => Key::Enter,
                '\t' => Key::Tab,
                '^' => Key::Up,
                'v' => Key::Down,
                '<' => Key::Esc,
                '>' => Key::Right,
                c => Key::Char(c),
            });
        }
        last
    }

    fn started(c: Option<Command>) -> Spec {
        match c {
            Some(Command::Start(s)) => *s,
            other => panic!("{other:?}"),
        }
    }

    pub fn choosing() -> App {
        let mut a = app(&["A"]);
        keys(&mut a, "\n");
        a.message(Message::Loaded(Ok(offer())));
        a
    }

    /// A move from A to B that has just started.
    pub fn running() -> App {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        a.message(Message::Loaded(Ok(offer())));
        keys(&mut a, "\n\n");
        assert_eq!(a.screen, Screen::Running);
        a
    }

    pub fn job(a: &mut App, e: Event) {
        a.message(Message::Job(e));
    }

    pub fn item(name: &str, category: CategoryId, outcome: Outcome) -> ItemReport {
        ItemReport {
            item: name.into(),
            category,
            outcome,
            warnings: vec![],
        }
    }

    pub fn done() -> Outcome {
        Outcome::Done {
            detail: "ok".into(),
        }
    }

    pub fn report(job: &str, items: Vec<ItemReport>) -> Report {
        Report {
            job: job.into(),
            device: "d".into(),
            started_at: "a".into(),
            finished_at: "b".into(),
            stopped: None,
            items,
        }
    }

    fn on(a: &App) -> Vec<CategoryId> {
        let on = a.offer.rows.iter().filter(|r| r.on);
        on.map(|r| r.state.category).collect()
    }

    fn has(lines: &[String], want: &str) -> bool {
        lines.iter().any(|l| l == want)
    }

    #[test]
    fn easy_backup_is_enter_password_enter() {
        let mut a = app(&["A"]);
        let c = keys(&mut a, "\n");
        assert!(
            matches!(&c, Some(Command::Load(s)) if s.phone == "A" && s.kind == Kind::Backup),
            "{c:?}"
        );
        a.message(Message::Loaded(Ok(offer())));
        keys(&mut a, "\npw\npw\n");
        assert_eq!(a.screen, Screen::Confirm);
        let s = started(keys(&mut a, "\n"));
        let easy = [CategoryId::Photos, CategoryId::AppMedia, CategoryId::Apps];
        assert_eq!(s.only, easy);
        assert!(s.password.is_some() && s.apps.is_none() && s.skip_folders.is_empty());
    }

    #[test]
    fn app_media_is_ticked_like_the_others_and_device_id_is_not() {
        let mut a = app(&["A"]);
        keys(&mut a, "\n");
        let mut o = offer();
        o.rows
            .push(row(CategoryId::DeviceId, Availability::Available, ""));
        o.rows.iter_mut().for_each(|r| r.on = true);
        a.message(Message::Loaded(Ok(o)));
        let easy = [CategoryId::Photos, CategoryId::AppMedia, CategoryId::Apps];
        assert_eq!(on(&a), easy, "a locked row is never ticked");
        keys(&mut a, "vvvv ");
        assert!(a.offer.rows[4].on, "device IDs can be picked by hand");
        // Each app's media is a folder of its own in the Folders tab.
        keys(&mut a, "a\t\tvv \npw\npw\n");
        let s = started(keys(&mut a, "\n"));
        assert_eq!(s.skip_folders, ["Android/media/com.a.one"]);
        assert!(s.only.contains(&CategoryId::AppMedia) && s.only.contains(&CategoryId::DeviceId));
    }

    #[test]
    fn passwords_must_match() {
        let mut a = choosing();
        keys(&mut a, "\none\ntwo\n");
        assert_eq!(a.screen, Screen::Text(Ask::NewPassword));
        assert!(a.error.as_deref().unwrap().contains("don't match"));
        keys(&mut a, "\n");
        assert!(a.error.is_some(), "an empty password is not taken for none");
    }

    #[test]
    fn a_locked_row_says_why_and_stays_off() {
        let mut a = choosing();
        keys(&mut a, "vvv ");
        assert_eq!(a.error.as_deref(), Some("Needs a rooted phone"));
        assert!(!a.offer.rows[3].on);
    }

    #[test]
    fn advanced_picks_apps_folders_and_options() {
        let mut a = choosing();
        assert_eq!(a.tabs(), [Tab::What], "easy mode has one page");
        // Apps: the second one off. Folders: the second one off. Options (save to, encrypt,
        // level, excludes): no encryption, level up twice, two paths to skip.
        keys(&mut a, "a\tv \tv \tv v>>v ");
        assert_eq!(a.screen, Screen::Text(Ask::Excludes));
        keys(&mut a, "*.iso, tmp\n");
        let s = started(keys(&mut a, "\n\n"));
        assert_eq!(s.apps, Some(vec!["com.a.one".to_string()]));
        assert_eq!(s.skip_folders, ["Movies"]);
        assert_eq!(s.excludes, ["*.iso", "tmp"]);
        assert_eq!((s.level, s.encrypt, s.password.is_none()), (5, false, true));
    }

    #[test]
    fn picked_apps_also_pick_the_app_media() {
        let mut a = choosing();
        keys(&mut a, "a\tv \npw\npw\n");
        assert_eq!(a.screen, Screen::Confirm);
        let lines = a.confirm_lines();
        assert!(has(&lines, "Apps: 1 of 2"), "{lines:#?}");
        assert!(
            has(&lines, "App media only of the picked apps"),
            "{lines:#?}"
        );
        let mut a = choosing();
        keys(&mut a, "\npw\npw\n");
        assert!(!a.confirm_lines().iter().any(|l| l.contains("picked apps")));
    }

    #[test]
    fn a_held_enter_does_not_start_the_job() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut a = choosing();
        a.tick(t0);
        keys(&mut a, "\npw\npw");
        a.key(Key::Enter);
        assert_eq!(a.screen, Screen::Confirm);
        for at in [100, 400, 800, 1200] {
            a.tick(t0 + ms(at));
            assert!(a.key(Key::Enter).is_none(), "the same Enter, held: {at} ms");
        }
        a.tick(t0 + ms(2300));
        assert!(a.key(Key::Enter).is_none(), "only 1.1 s after the last one");
        a.tick(t0 + ms(3700));
        assert!(matches!(a.key(Key::Enter), Some(Command::Start(_))));
    }

    /// Below the smallest window the screen only asks for a bigger one: no key but those that
    /// leave may act on what nobody can see.
    #[test]
    fn a_window_too_small_takes_only_the_keys_that_leave() {
        let mut a = app(&["A"]);
        a.small = true;
        for k in [Key::Down, Key::Enter, Key::Char('r'), Key::Char('?')] {
            assert!(a.key(k).is_none(), "{k:?}");
            assert_eq!(
                (a.screen.clone(), a.cursor, a.help),
                (Screen::Home, 0, None)
            );
        }
        assert!(matches!(a.key(Key::Char('q')), Some(Command::Quit)));
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Quit)));

        // A `q` is no letter typed into a field nobody sees.
        a.small = false;
        keys(&mut a, "v\n");
        a.small = true;
        assert!(matches!(a.screen, Screen::Text(_)), "{:?}", a.screen);
        assert!(a.key(Key::Char('q')).is_none());
        assert_eq!(a.input, "");

        // While a job runs, Ctrl-C stops it as always; `q` would ask what nobody can read.
        let mut a = running();
        a.small = true;
        assert!(a.key(Key::Char('q')).is_none());
        assert!(!a.asking_stop);
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Stop)));
        a.small = false;
        assert!(a.key(Key::Char('q')).is_none());
        assert!(!a.asking_stop, "stopping already");
    }

    /// An Enter that does not count says why, in one line; the next key takes it away.
    #[test]
    fn a_refused_enter_says_why() {
        let t0 = Instant::now();
        let mut a = choosing();
        a.tick(t0);
        keys(&mut a, "\npw\npw");
        a.key(Key::Enter);
        assert_eq!(a.screen, Screen::Confirm);
        assert_eq!(a.error, None);
        a.tick(t0 + Duration::from_millis(300));
        assert!(a.key(Key::Enter).is_none());
        assert_eq!(a.error.as_deref(), Some(READ_FIRST));
        a.key(Key::Down);
        assert_eq!(a.error, None);
    }

    /// A held key repeats only after the system's delay: 0.6 s on KDE, 0.66 s on X11, up to
    /// 1 s on Windows. That first repeat must not count as a new Enter either.
    #[test]
    fn a_held_enter_with_a_slow_repeat_does_not_start_the_job() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut a = choosing();
        a.tick(t0);
        keys(&mut a, "\npw\npw");
        a.key(Key::Enter);
        assert_eq!(a.screen, Screen::Confirm);
        for at in (1000..1600).step_by(33) {
            a.tick(t0 + ms(at));
            assert!(a.key(Key::Enter).is_none(), "the same Enter, held: {at} ms");
        }
        a.tick(t0 + ms(1600 + 1300));
        assert!(matches!(a.key(Key::Enter), Some(Command::Start(_))));
    }

    #[test]
    fn without_a_password_secrets_cannot_be_picked() {
        let mut a = app(&["A"]);
        keys(&mut a, "\n");
        let mut o = offer();
        o.rows[3].state.availability = Availability::Available;
        a.message(Message::Loaded(Ok(o)));
        assert!(a.offer.rows[3].on);
        keys(&mut a, "a\t\t\tv ");
        assert!(!a.offer.rows[3].on);
        let locked = Availability::Locked(Reason::NeedsPassword);
        assert_eq!(a.availability(&a.offer.rows[3]), locked);
        keys(&mut a, "\tvvv ");
        assert_eq!(a.error.as_deref(), Some(Reason::NeedsPassword.message()));
        assert!(!a.offer.rows[3].on);
    }

    #[test]
    fn a_move_asks_for_the_old_phone_and_for_consent() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n");
        assert_eq!(a.screen, Screen::Phone { new: false });
        let c = keys(&mut a, "v\n");
        assert!(
            matches!(&c, Some(Command::Load(s)) if s.phone == "B" && s.new_phone == "A"),
            "with two phones the other one is the new one: {c:?}"
        );
        let mut o = offer();
        o.rows[3].state.availability = Availability::Available;
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        assert_eq!(a.screen, Screen::Confirm, "no copy is kept, so no password");
        assert_eq!(a.consents(), [Consent::PlayProtect, Consent::AppData]);
        let s = started(keys(&mut a, "v \n"));
        assert_eq!(s.kind, Kind::Transfer);
        assert!(s.replace_app_data && s.pause_play_protect && !s.restart_for_device_id);
        assert!(!s.keep_copy && s.password.is_none());
    }

    #[test]
    fn a_move_that_keeps_a_copy_asks_for_its_password() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        a.message(Message::Loaded(Ok(offer())));
        assert_eq!(a.options(), [Opt::KeepCopy, Opt::Excludes, Opt::Overwrite]);
        keys(&mut a, "a\t\t\t ");
        let with_copy = [
            Opt::KeepCopy,
            Opt::SaveTo,
            Opt::Encrypt,
            Opt::Level,
            Opt::Excludes,
            Opt::Overwrite,
        ];
        assert_eq!(a.options(), with_copy);
        keys(&mut a, "vvvvv \npw\npw\n");
        assert_eq!(a.screen, Screen::Confirm);
        let s = started(keys(&mut a, "\n"));
        assert!(s.keep_copy && s.overwrite && s.password.is_some());
        assert_eq!((s.phone.as_str(), s.new_phone.as_str()), ("A", "B"));
    }

    #[test]
    fn a_move_needs_two_ready_phones() {
        let mut a = app(&["A"]);
        a.phones.push(listed("B", "unauthorized"));
        assert!(keys(&mut a, "vv\n").is_none());
        assert_eq!(a.screen, Screen::Home);
        assert!(a.error.as_deref().unwrap().contains("Allow"));
    }

    #[test]
    fn restore_asks_for_the_password_when_the_backup_needs_one() {
        let mut a = app(&["A"]);
        keys(&mut a, "v\n");
        for c in "'/tmp/my bac'".chars() {
            a.key(Key::Char(c));
        }
        let c = a.key(Key::Enter);
        assert!(
            matches!(&c, Some(Command::Load(s)) if s.backup.as_os_str() == "/tmp/my bac"),
            "{c:?}"
        );
        a.message(Message::Loaded(Err(LoadError::NeedsPassword {
            wrong: false,
        })));
        assert_eq!(a.screen, Screen::Text(Ask::OpenPassword));
        // "x", then with a byte order mark: the readings that `phonehop restore` tries.
        let c = keys(&mut a, "x\n");
        assert!(
            matches!(&c, Some(Command::Load(s)) if s.open_with.len() == 2),
            "{c:?}"
        );
        a.message(Message::Loaded(Err(LoadError::NeedsPassword {
            wrong: true,
        })));
        assert!(a.error.as_deref().unwrap().contains("Wrong password"));
    }

    #[test]
    fn a_restore_can_skip_folders_and_replace_files() {
        let mut a = app(&["A"]);
        keys(&mut a, "v\n");
        for c in "/b".chars() {
            a.key(Key::Char(c));
        }
        a.key(Key::Enter);
        a.message(Message::Loaded(Ok(offer())));
        assert_eq!(a.options(), [Opt::Overwrite]);
        keys(&mut a, "a\t\t \t \n");
        assert_eq!(
            a.screen,
            Screen::Confirm,
            "a restore saves nothing: no password"
        );
        let s = started(keys(&mut a, " \n"));
        assert_eq!(
            (s.kind, s.backup.as_os_str()),
            (Kind::Restore, "/b".as_ref())
        );
        assert_eq!(s.skip_folders, ["DCIM"]);
        assert!(s.overwrite && !s.pause_play_protect);
    }

    #[test]
    fn a_restore_confirm_starts_with_what_the_backup_warns_about() {
        let mut a = app(&["A"]);
        keys(&mut a, "v\n");
        for c in "/b".chars() {
            a.key(Key::Char(c));
        }
        a.key(Key::Enter);
        let warnings = [
            "This backup is NOT encrypted.",
            "This backup stopped before it finished.",
        ];
        let mut o = offer();
        o.warnings = warnings.map(String::from).to_vec();
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        assert_eq!(a.screen, Screen::Confirm);
        let lines = a.confirm_lines();
        assert_eq!(lines[..3], [warnings[0], warnings[1], ""], "{lines:#?}");
        assert!(lines[3].starts_with("What: "), "{lines:#?}");
        // They come with the offer: the next job's offer brings its own.
        keys(&mut a, "<<\n");
        a.message(Message::Loaded(Ok(offer())));
        keys(&mut a, "\npw\npw\n");
        assert_eq!(a.screen, Screen::Confirm);
        let lines = a.confirm_lines();
        assert!(lines[0].starts_with("What: "), "{lines:#?}");
    }

    #[test]
    fn q_asks_before_it_stops_and_then_does_not_quit() {
        let mut a = running();
        assert!(keys(&mut a, "q").is_none());
        assert!(a.asking_stop);
        let question = "Stop after this file? What has been moved stays.";
        assert_eq!(a.stop_question(), question);
        assert!(keys(&mut a, "qqq").is_none(), "a held q only asks");
        assert!(keys(&mut a, "n").is_none());
        assert!(!a.asking_stop && !a.stopping);
        keys(&mut a, "<");
        assert!(a.asking_stop, "Esc asks too");
        assert!(matches!(keys(&mut a, "y"), Some(Command::Stop)));
        assert!(a.stopping && !a.asking_stop);
        assert!(
            keys(&mut a, "q<q").is_none(),
            "while stopping q does not quit"
        );
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Quit)));
    }

    #[test]
    fn ctrl_c_stops_and_only_a_second_one_quits() {
        let mut a = running();
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Stop)));
        assert!(a.stopping);
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Quit)));
    }

    #[test]
    fn without_a_job_q_and_ctrl_c_leave() {
        let mut a = app(&["A"]);
        assert!(matches!(keys(&mut a, "q"), Some(Command::Quit)));
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Quit)));
        let mut a = choosing();
        assert!(matches!(keys(&mut a, "q"), Some(Command::Quit)));
        keys(&mut a, "\nq");
        assert_eq!(a.input, "q", "in a text field q is typed");
        assert!(matches!(a.key(Key::Interrupt), Some(Command::Quit)));
    }

    #[test]
    fn a_new_screen_is_told_once_and_progress_is_no_new_screen() {
        let mut a = app(&["A"]);
        assert!(!a.take_screen_change());
        keys(&mut a, "v^");
        assert!(
            !a.take_screen_change(),
            "the cursor moved, the screen stayed"
        );
        keys(&mut a, "\n");
        assert!(a.take_screen_change());
        assert!(!a.take_screen_change(), "told once");
        a.message(Message::Loaded(Ok(offer())));
        assert!(a.take_screen_change());
        keys(&mut a, "\npw\npw\n\n");
        assert!(a.take_screen_change());
        job(
            &mut a,
            Event::Progress {
                item: "x".into(),
                bytes_done: 1,
                bytes_total: 2,
            },
        );
        assert!(!a.take_screen_change());
        keys(&mut a, "q");
        assert!(a.take_screen_change(), "the question is new");
    }

    #[test]
    fn question_mark_lists_every_key_of_the_screen() {
        let mut a = choosing();
        let keys_of = |a: &App| a.key_help().iter().map(|(k, _)| *k).collect::<Vec<_>>();
        let easy = ["↑ ↓", "Space", "Enter", "a", "Esc", "q", "?", "Ctrl-C"];
        assert_eq!(keys_of(&a), easy);
        keys(&mut a, "?");
        assert!(a.help.is_some());
        keys(&mut a, "?");
        assert!(a.help.is_none());
        keys(&mut a, "a\t\t\t");
        assert_eq!(a.screen, Screen::Choose(Tab::Options));
        let options = [
            "↑ ↓", "Space", "← →", "Tab", "Enter", "a", "Esc", "q", "?", "Ctrl-C",
        ];
        assert_eq!(keys_of(&a), options);
        assert!(
            keys(&mut a, "?q").is_none(),
            "any key closes the list, and only that"
        );
        assert!(a.help.is_none());
        let mut a = running();
        keys(&mut a, "q");
        assert_eq!(keys_of(&a), ["y", "n  Esc", "Ctrl-C"]);
    }

    #[test]
    fn progress_counts_items_and_keeps_notices() {
        let mut a = running();
        job(
            &mut a,
            Event::Notice {
                message: "Keep the computer awake".into(),
            },
        );
        for e in [
            Event::Started {
                job: "transfer".into(),
                device: "d".into(),
                items: vec!["x".into(), "y".into()],
                total_bytes: 400,
            },
            Event::ItemStarted {
                item: "x".into(),
                bytes_total: 100,
            },
            Event::ItemFinished {
                report: item(
                    "x",
                    CategoryId::Photos,
                    Outcome::Failed {
                        error: "bad".into(),
                    },
                ),
            },
            Event::ItemStarted {
                item: "y".into(),
                bytes_total: 300,
            },
            Event::Progress {
                item: "y".into(),
                bytes_done: 100,
                bytes_total: 300,
            },
        ] {
            job(&mut a, e);
        }
        let p = &a.progress;
        assert_eq!((p.finished, p.current(), p.items), (1, 2, 2));
        assert_eq!((p.done_bytes(), p.percent()), (200, 50));
        assert_eq!(p.log, ["Keep the computer awake", "x: bad"]);
    }

    #[test]
    fn the_bar_waits_at_99_until_the_job_has_finished() {
        let mut a = running();
        for e in [
            Event::Started {
                job: "transfer".into(),
                device: "d".into(),
                items: vec!["x".into()],
                total_bytes: 100,
            },
            Event::ItemStarted {
                item: "x".into(),
                bytes_total: 100,
            },
            Event::ItemFinished {
                report: item("x", CategoryId::Photos, done()),
            },
        ] {
            job(&mut a, e);
        }
        assert_eq!((a.progress.done_bytes(), a.progress.percent()), (100, 99));
        let r = report("transfer", vec![item("x", CategoryId::Photos, done())]);
        job(
            &mut a,
            Event::Finished {
                report: r,
                backup: None,
                export: None,
            },
        );
        assert_eq!(a.progress.percent(), 100);
    }

    /// Once all data has moved the bar waits at 99 %, and the screen says what is left: the
    /// items that have not finished, then the job's own last step.
    #[test]
    fn at_99_the_screen_says_what_the_last_steps_are() {
        let mut a = running();
        let items = ["photos:DCIM", "wifi", "deviceid"];
        job(
            &mut a,
            Event::Started {
                job: "transfer".into(),
                device: "d".into(),
                items: items.iter().map(|i| i.to_string()).collect(),
                total_bytes: 100,
            },
        );
        job(
            &mut a,
            Event::ItemStarted {
                item: "photos:DCIM".into(),
                bytes_total: 100,
            },
        );
        let p = |done| Event::Progress {
            item: "photos:DCIM".into(),
            bytes_done: done,
            bytes_total: 100,
        };
        job(&mut a, p(50));
        assert_eq!(a.progress.last_steps(), None);
        job(&mut a, p(100));
        let said = a.progress.last_steps();
        assert_eq!(
            said.as_deref(),
            Some("Last steps: photos:DCIM, wifi, deviceid")
        );
        for (i, (finished, left)) in [
            ("photos:DCIM", "Last steps: wifi, deviceid"),
            ("media-scan", "Last steps: wifi, deviceid"),
            ("wifi", "Last steps: deviceid"),
            ("deviceid", "Last step: tidying up"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = item(finished, CategoryId::Photos, done());
            job(&mut a, Event::ItemFinished { report: r });
            assert_eq!(a.progress.last_steps().as_deref(), Some(left), "{i}");
            assert_eq!(a.progress.percent(), 99);
        }
        let r = report("transfer", vec![]);
        job(
            &mut a,
            Event::Finished {
                report: r,
                backup: None,
                export: None,
            },
        );
        assert_eq!(a.progress.last_steps(), None);

        // A backup's last step is its list of contents.
        let mut b = running();
        let started = Event::Started {
            job: "backup".into(),
            device: "d".into(),
            items: vec!["photos:DCIM".into()],
            total_bytes: 10,
        };
        job(&mut b, started);
        let photos = Event::ItemStarted {
            item: "photos:DCIM".into(),
            bytes_total: 10,
        };
        job(&mut b, photos);
        let r = item("photos:DCIM", CategoryId::Photos, done());
        job(&mut b, Event::ItemFinished { report: r });
        let said = b.progress.last_steps();
        assert_eq!(
            said.as_deref(),
            Some("Last step: saving the list of what the backup holds")
        );
    }

    /// The offer of a phone that has contacts and messages, too.
    pub fn offer_with_contacts() -> Offer {
        let mut o = offer();
        for (c, note) in [
            (CategoryId::Contacts, "2 contacts"),
            (CategoryId::Messages, "3 messages"),
        ] {
            o.rows.push(row(c, Availability::Available, note));
        }
        o
    }

    #[test]
    fn contacts_into_an_account_need_a_consent_that_is_off() {
        for (to_account, picked, asked) in [
            (false, true, false),
            (true, true, true),
            (true, false, false),
        ] {
            let mut a = app(&["A", "B"]);
            keys(&mut a, "vv\nv\n");
            let mut o = offer_with_contacts();
            o.contacts_to_account = to_account;
            a.message(Message::Loaded(Ok(o)));
            if !picked {
                keys(&mut a, "vvvv ");
            }
            keys(&mut a, "\n");
            assert_eq!(a.screen, Screen::Confirm);
            let says = |a: &App, what: &str| a.confirm_lines().iter().any(|l| l.contains(what));
            let at = a
                .consents()
                .iter()
                .position(|c| *c == Consent::ContactsToGoogle);
            assert_eq!(at.is_some(), asked, "{to_account} {picked}");
            assert!(!a.spec.contacts_to_google, "off until the user turns it on");
            assert_eq!(says(&a, "No contact is added"), asked);
            if let Some(at) = at {
                keys(&mut a, &"v".repeat(at));
                keys(&mut a, " ");
                assert!(!says(&a, "No contact is added") && says(&a, "uploads them"));
                assert!(started(keys(&mut a, "\n")).contacts_to_google);
            }
        }
    }

    /// Nobody needs to fear that phonehop sends the old messages, or takes over as the app for
    /// them. A backup writes none.
    #[test]
    fn confirm_says_what_becomes_of_messages() {
        for (kind, said) in [("vv\nv\n", true), ("\nv\n", false)] {
            let mut a = app(&["A", "B"]);
            keys(&mut a, kind);
            let mut o = offer_with_contacts();
            o.slow_messages = Some("About 6000 picture messages: a while.".into());
            a.message(Message::Loaded(Ok(o)));
            a.spec.encrypt = false;
            keys(&mut a, "\n");
            assert_eq!(a.screen, Screen::Confirm);
            for what in ["Nothing is sent.", "About 6000 picture messages"] {
                let says = a.confirm_lines().iter().any(|l| l.contains(what));
                assert_eq!(says, said, "{kind:?}: {what}");
            }
        }
    }

    /// The notice of the job is gone with the Running screen.
    #[test]
    fn done_says_to_open_the_messaging_app_after_messages_came() {
        let done = || Outcome::Done {
            detail: "2 messages added".into(),
        };
        let failed = || Outcome::Failed { error: "no".into() };
        for (job, outcome, said) in [
            ("restore", done(), true),
            ("transfer", done(), true),
            ("backup", done(), false),
            ("restore", failed(), false),
        ] {
            let mut a = running();
            a.spec.kind = Kind::Restore;
            let items = vec![item("messages", CategoryId::Messages, outcome)];
            a.message(Message::Ended(Ok(vec![report(job, items)])));
            let v = a.summary();
            let at = v.iter().position(|l| l == "What to do now:");
            assert_eq!(at.is_some(), said, "{job}: {v:?}");
            let app = v.iter().any(|l| l.starts_with("Open your messaging app."));
            assert_eq!(app, said, "{job}: {v:?}");
        }
    }

    /// A job of contacts and messages has no bytes: the bar goes by items and counts.
    #[test]
    fn a_job_without_bytes_goes_by_counts() {
        let mut a = running();
        let started = Event::Started {
            job: "restore".into(),
            device: "d".into(),
            items: vec!["contacts".into(), "messages".into()],
            total_bytes: 0,
        };
        job(&mut a, started);
        let begin = |item: &str| Event::ItemStarted {
            item: item.into(),
            bytes_total: 0,
        };
        let counted = |item: &str, done, total| Event::Counted {
            item: item.into(),
            done,
            total,
        };
        let done = |name: &str, c| Event::ItemFinished {
            report: item(
                name,
                c,
                Outcome::Done {
                    detail: "ok".into(),
                },
            ),
        };
        job(&mut a, begin("contacts"));
        assert_eq!(a.progress.percent(), 0);
        job(&mut a, counted("contacts", 50, 100));
        assert_eq!((a.progress.percent(), a.progress.last_steps()), (25, None));
        job(&mut a, done("contacts", CategoryId::Contacts));
        assert_eq!((a.progress.percent(), a.progress.counted), (50, None));
        job(&mut a, begin("messages"));
        // More than the phone told before, and a phone that told nothing.
        job(&mut a, counted("messages", 7, 5));
        assert_eq!(a.progress.percent(), 99);
        job(&mut a, counted("messages", 0, 0));
        assert_eq!(a.progress.percent(), 50);
        job(&mut a, done("messages", CategoryId::Messages));
        assert_eq!(a.progress.percent(), 99, "the job has not ended");
        let last = a.progress.last_steps();
        assert_eq!(last.as_deref(), Some("Last step: tidying up"));
    }

    /// The photos are done, and the messages still come: the bar waits, and says for what.
    #[test]
    fn counted_items_after_the_data_are_last_steps() {
        let mut a = running();
        let started = Event::Started {
            job: "transfer".into(),
            device: "d".into(),
            items: vec!["photos:DCIM".into(), "messages".into()],
            total_bytes: 1000,
        };
        job(&mut a, started);
        let skipped = Outcome::Skipped {
            reason: "no".into(),
        };
        let r = item("photos:DCIM", CategoryId::Photos, skipped);
        job(&mut a, Event::ItemFinished { report: r });
        assert_eq!(a.progress.percent(), 99);
        let last = a.progress.last_steps();
        assert_eq!(last.as_deref(), Some("Last steps: messages"));
    }

    /// A job that moves no data says no last steps at 0 %. When an app was skipped (the new
    /// phone has it), its data never comes: once only items without data are left, the bar
    /// waits at 99 % and says them.
    #[test]
    fn the_last_steps_come_when_only_items_without_data_are_left() {
        let started = |items: &[&str], total_bytes| Event::Started {
            job: "transfer".into(),
            device: "d".into(),
            items: items.iter().map(|i| i.to_string()).collect(),
            total_bytes,
        };
        let mut a = running();
        job(&mut a, started(&["permissions:com.a.one", "wifi"], 0));
        assert_eq!((a.progress.percent(), a.progress.last_steps()), (0, None));

        let mut a = running();
        let items = ["apps:com.a.one", "photos:DCIM", "wifi", "deviceid"];
        job(&mut a, started(&items, 1000));
        let skipped = Outcome::Skipped {
            reason: "the phone already has version 1".into(),
        };
        let r = item("apps:com.a.one", CategoryId::Apps, skipped);
        job(&mut a, Event::ItemFinished { report: r });
        let photos = Event::ItemStarted {
            item: "photos:DCIM".into(),
            bytes_total: 700,
        };
        job(&mut a, photos);
        assert_eq!(a.progress.last_steps(), None);
        let r = item("photos:DCIM", CategoryId::Photos, done());
        job(&mut a, Event::ItemFinished { report: r });
        assert_eq!(a.progress.percent(), 99);
        let said = a.progress.last_steps();
        assert_eq!(said.as_deref(), Some("Last steps: wifi, deviceid"));
    }

    #[test]
    fn speed_and_time_left_wait_for_enough_data() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut a = running();
        a.tick(t0);
        let progress = |done| Event::Progress {
            item: "photos:DCIM".into(),
            bytes_done: done,
            bytes_total: 100_000,
        };
        job(
            &mut a,
            Event::Started {
                job: "transfer".into(),
                device: "d".into(),
                items: vec!["photos:DCIM".into()],
                total_bytes: 100_000,
            },
        );
        job(
            &mut a,
            Event::ItemStarted {
                item: "photos:DCIM".into(),
                bytes_total: 100_000,
            },
        );
        a.tick(t0 + s(5));
        job(&mut a, progress(50_000));
        assert_eq!(a.progress.rate(a.now), None, "not before 10 s");
        a.tick(t0 + s(20));
        job(&mut a, progress(500));
        assert_eq!(a.progress.rate(a.now), None, "not before 1%");
        a.tick(t0 + s(25));
        job(&mut a, progress(50_000));
        assert_eq!(a.progress.rate(a.now), Some(2_000));
        assert_eq!(a.progress.left(a.now), Some(s(25)));
    }

    #[test]
    fn half_a_minute_without_data_is_noticed() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut a = running();
        a.tick(t0);
        job(
            &mut a,
            Event::Started {
                job: "transfer".into(),
                device: "d".into(),
                items: vec!["x".into()],
                total_bytes: 10,
            },
        );
        a.tick(t0 + s(29));
        assert_eq!(a.progress.quiet(a.now), None);
        a.tick(t0 + s(31));
        let notice = Event::Notice {
            message: "Look at the phone".into(),
        };
        job(&mut a, notice);
        assert_eq!(a.progress.quiet(a.now), Some(s(31)), "a notice is no data");
        job(
            &mut a,
            Event::ItemStarted {
                item: "x".into(),
                bytes_total: 10,
            },
        );
        assert_eq!(a.progress.quiet(a.now), None);
    }

    #[test]
    fn confirm_says_what_stays_behind_and_what_a_move_needs() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        let mut o = offer();
        o.rows
            .push(row(CategoryId::DeviceId, Availability::Available, ""));
        let later = Availability::Locked(Reason::NotYetSupported);
        o.rows.push(row(CategoryId::Contacts, later, ""));
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        let lines = a.confirm_lines();
        for want in [
            "Not moved:",
            "App data (logins, chats, game saves): Needs a rooted phone",
            "Device ID: left out",
            &not_copied_in_two()[1],
            "Apps come without their logins: sign in again on the new phone.",
            "Don't open the moved apps until phonehop is done.",
            "Leave the computer on and plugged in until phonehop is done.",
            "Keep the old phone until you have checked the new one.",
        ] {
            assert!(has(&lines, want), "{want}\n{lines:#?}");
        }
        let contacts = lines.iter().any(|l| l.starts_with("Contacts"));
        assert!(!contacts, "the sentence names what phonehop never copies");
        let mut a = choosing();
        keys(&mut a, "\npw\npw\n");
        let lines = a.confirm_lines();
        assert!(has(&lines, "Not in this backup:") && has(&lines, &not_copied_in_two()[1]));
        assert!(
            !lines.iter().any(|l| l.contains("plugged in")),
            "{lines:#?}"
        );
    }

    /// Two rooted phones: App data is ticked, and its consent is off until Space turns it on.
    /// Without the consent the move leaves the data out, as the engine says.
    #[test]
    fn app_data_without_its_consent_does_not_move() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        let mut o = offer();
        o.rows[3].state.availability = Availability::Available;
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        assert_eq!(a.consents(), [Consent::PlayProtect, Consent::AppData]);
        assert!(!a.spec.replace_app_data);
        let without = "Apps come without their logins: sign in again on the new phone.";
        assert!(has(&a.confirm_lines(), without), "{:#?}", a.confirm_lines());
        keys(&mut a, "v ");
        assert!(!has(&a.confirm_lines(), without), "agreed: the data moves");
        keys(&mut a, " \n");
        a.message(Message::Ended(Ok(vec![report("transfer", vec![])])));
        let lines = a.summary();
        assert!(has(&lines, "Sign in to your apps."), "{lines:#?}");
        assert!(!has(&lines, "Don't use the moved apps on both phones."));
    }

    /// A move that keeps a copy: the backup ran to its end, then the restore could not start.
    /// Done shows the backup and where it is, and no steps for after a move: nothing moved.
    #[test]
    fn done_shows_a_kept_copy_whose_restore_did_not_start() {
        let mut a = running();
        a.spec.keep_copy = true;
        let copy = report(
            "backup",
            vec![item("photos:DCIM", CategoryId::Photos, done())],
        );
        let folder = Some("backups/phonehop-1".to_string());
        job(
            &mut a,
            Event::Finished {
                report: copy,
                backup: folder,
                export: None,
            },
        );
        a.message(Message::Ended(Err("phone B is not connected".into())));
        assert_eq!(a.screen, Screen::Done);
        assert_eq!(a.error.as_deref(), Some("phone B is not connected"));
        let lines = a.summary();
        for want in [
            "backup:",
            "Photos & videos: 1 done, 0 skipped, 0 failed",
            "Backup in: backups/phonehop-1",
            "Not moved:",
        ] {
            assert!(has(&lines, want), "{want}\n{lines:#?}");
        }
        assert!(!has(&lines, "What to do now:"), "{lines:#?}");
    }

    #[test]
    fn done_after_a_move_says_what_to_do_now() {
        let mut a = running();
        let gone = Outcome::Failed {
            error: "gone".into(),
        };
        let items = vec![
            item("apps:com.a.one", CategoryId::Apps, done()),
            item("appmedia:com.a.one", CategoryId::AppMedia, gone),
        ];
        a.message(Message::Ended(Ok(vec![report("transfer", items)])));
        assert_eq!(a.screen, Screen::Done);
        let lines = a.summary();
        for want in [
            "Apps: 1 done, 0 skipped, 0 failed",
            "FAILED appmedia:com.a.one: gone",
            "Not moved:",
            "App data (logins, chats, game saves): Needs a rooted phone",
            &not_copied_in_two()[1],
            "What to do now:",
            "Sign in to your apps.",
            "If an app asks for Google Play, install it from there.",
            "Move two-step login codes with that app's own export.",
            "Open your chat app and check the chats.",
            "Keep the old phone until all this works.",
        ] {
            assert!(has(&lines, want), "{want}\n{lines:#?}");
        }
        assert!(!has(&lines, "Don't use the moved apps on both phones."));

        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        let mut o = offer();
        o.rows[3].state.availability = Availability::Available;
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\nv \n");
        a.message(Message::Ended(Ok(vec![report("transfer", vec![])])));
        let lines = a.summary();
        assert!(has(&lines, "Don't use the moved apps on both phones."));
        assert!(!has(&lines, "Sign in to your apps."), "{lines:#?}");

        let mut a = choosing();
        keys(&mut a, "\npw\npw\n\n");
        a.message(Message::Ended(Ok(vec![report("backup", vec![])])));
        let lines = a.summary();
        assert!(has(&lines, "Not in this backup:") && !has(&lines, "What to do now:"));
    }
}

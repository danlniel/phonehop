//! What both UIs share: the screens and which one follows, what is picked, what was agreed to.
//! Pure: a person's actions, the worker's messages and the time in; commands for the worker
//! out. It knows no keys and no HTML, and talks to no phone (see `worker`).

pub mod progress;
#[cfg(test)]
pub mod samples;
pub mod words;
pub mod work;
pub mod worker;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use phonehop_core::device::parse::ListedDevice;
use phonehop_core::engine::{Event, ItemReport, Outcome, Report};
use phonehop_core::format::Password;
use phonehop_core::model::capability::{Availability, CategoryState, Reason, another_way};
use phonehop_core::model::category::{CategoryId, not_copied_in_two};

use self::progress::Progress;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Backup,
    Restore,
    Transfer,
    /// From a backup to files on this computer: no phone.
    Export,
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
    /// For a restore: what to do about messages before the SIM moves. Who comes from an iPhone
    /// has to know it on Confirm, and again on Done.
    pub before_messages: Option<&'static str>,
    /// For an export: what stays in the backup, and why.
    pub stays: Vec<String>,
    /// How many photos an iPhone backup has in the Hidden album.
    pub hidden_photos: u64,
    /// The backup was not made by phonehop, so what phonehop leaves on a phone is not missing in it.
    pub from_elsewhere: bool,
    /// The reading of the typed password that opened the backup (`Spec::open_with`).
    pub password: Option<Password>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub state: CategoryState,
    /// Size and counts of an available row.
    pub note: String,
    /// Ticked. `Flow` sets it when the offer arrives: every available row but device IDs, and
    /// photos that are all hidden.
    pub on: bool,
}

impl Row {
    /// Photos of an iPhone that are all in its Hidden album: the row and the choice for that
    /// album are one tick.
    pub fn only_hidden(&self) -> bool {
        self.state.availability == Availability::NotInBackup(Reason::OnlyInTheHiddenAlbum)
    }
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
    /// The backup to restore or to export.
    pub backup: PathBuf,
    /// Where a backup, the copy a move keeps, or an export is saved.
    pub save_to: PathBuf,
    pub keep_copy: bool,
    pub encrypt: bool,
    /// The password of a new backup; otherwise the one that opened the backup.
    pub password: Option<Password>,
    /// The readings of the password typed for an existing backup, the most likely first: those
    /// that `phonehop restore` tries.
    pub open_with: Vec<Password>,
    pub only: Vec<CategoryId>,
    /// `only` is every row there is.
    pub all_rows: bool,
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
    pub hidden_photos: bool,
}

impl Spec {
    fn new(kind: Kind, save_to: PathBuf) -> Self {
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
            all_rows: false,
            apps: None,
            skip_folders: Vec::new(),
            excludes: Vec::new(),
            level: 3,
            overwrite: false,
            pause_play_protect: true,
            replace_app_data: false,
            restart_for_device_id: false,
            contacts_to_google: false,
            hidden_photos: false,
        }
    }

    /// Writes a backup folder that may need a password.
    pub fn saves(&self) -> bool {
        self.kind == Kind::Backup || self.keep_copy
    }

    /// Writes to a phone.
    pub fn writes(&self) -> bool {
        matches!(self.kind, Kind::Restore | Kind::Transfer)
    }
}

/// What the worker is asked to do.
#[derive(Debug)]
pub enum Command {
    ListPhones,
    /// Read what `spec`'s phones and backup have to offer.
    Load(Box<Spec>),
    Start(Box<Spec>),
    /// Finish the current file, then end the job. Or end the reading of a backup.
    Stop,
    /// Leave. While a job runs this is the hard way out: the next run cleans up on the phone.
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
    /// The backup is encrypted; `wrong`: the password given does not open it. `iphone`: it is
    /// the backup of an iPhone, whose password was set in Finder or the like.
    NeedsPassword {
        wrong: bool,
        iphone: bool,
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
    HiddenPhotos,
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

/// Enter on Confirm counts only this long after Confirm appeared, and after an Enter that did
/// not count: a held Enter must not start the job. Its repeats look like presses, and the first
/// one comes after the system's delay: 0.6 s on KDE, 0.66 s on X11, up to 1 s on Windows.
pub const READ_CONFIRM: Duration = Duration::from_millis(1200);
/// What an Enter on Confirm that did not count says.
pub const READ_FIRST: &str = "Read this first, then press Enter again.";

pub const HOME: [(&str, Option<Kind>); 5] = [
    ("Back up a phone", Some(Kind::Backup)),
    ("Restore a backup to a phone", Some(Kind::Restore)),
    ("Move to a new phone", Some(Kind::Transfer)),
    ("Export a backup to files", Some(Kind::Export)),
    ("Quit", None),
];

/// Who speaks: a few sentences name a key, and a page has buttons instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Terminal,
    Page,
}

pub struct Flow {
    pub face: Face,
    pub screen: Screen,
    pub phones: Vec<ListedDevice>,
    pub spec: Spec,
    pub offer: Offer,
    pub advanced: bool,
    /// The password that is asked for is that of an iPhone backup.
    pub of_an_iphone: bool,
    first_password: String,
    /// Why the last action did nothing, or what went wrong.
    pub error: Option<String>,
    pub progress: Progress,
    /// "Stop after this file?" is on the screen.
    pub asking_stop: bool,
    /// The job was asked to stop after the current file, or the reading of a backup to end.
    pub stopping: bool,
    /// One per job, as each job finishes: a move that keeps a copy runs two.
    pub reports: Vec<Report>,
    /// The job ended with an error, which `error` says until the next action.
    pub failed: bool,
    /// The backup folder the job wrote, as its `Finished` says.
    pub saved_in: Option<String>,
    /// The folder of an export, as its `Finished` says.
    pub exported_to: Option<String>,
    /// The time of the last `tick`.
    pub now: Instant,
    save_to: PathBuf,
    /// How many screens there have been: what was meant for an earlier one is not done.
    step: u64,
    /// Since then nobody tried to start on this screen too early.
    quiet_since: Instant,
}

impl Flow {
    pub fn new(face: Face, phones: Vec<ListedDevice>, save_to: PathBuf) -> Self {
        let now = Instant::now();
        Flow {
            face,
            screen: Screen::Home,
            phones,
            spec: Spec::new(Kind::Backup, save_to.clone()),
            offer: Offer::default(),
            advanced: false,
            of_an_iphone: false,
            first_password: String::new(),
            error: None,
            progress: Progress::default(),
            asking_stop: false,
            stopping: false,
            reports: Vec::new(),
            failed: false,
            saved_in: None,
            exported_to: None,
            now,
            save_to,
            step: 0,
            quiet_since: now,
        }
    }

    /// The time, for speed, time left and silence. A face calls it before each frame and action.
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
    }

    pub fn step(&self) -> u64 {
        self.step
    }

    fn says(&self, terminal: &str, page: &str) -> String {
        match self.face {
            Face::Terminal => terminal.into(),
            Face::Page => page.into(),
        }
    }

    fn go(&mut self, screen: Screen) {
        if screen == Screen::Home {
            // A page can stay open for hours: no password waits in it.
            self.spec.password = None;
            self.spec.open_with.clear();
            self.first_password.clear();
        }
        self.screen = screen;
        self.step += 1;
        self.quiet_since = self.now;
    }

    /// What the text field of this screen starts with.
    pub fn prefill(&self) -> String {
        match self.screen {
            Screen::Text(Ask::SaveTo) => self.spec.save_to.display().to_string(),
            Screen::Text(Ask::Excludes) => self.spec.excludes.join(", "),
            _ => String::new(),
        }
    }

    pub fn begin(&mut self, kind: Kind) -> Option<Command> {
        let ready = self.ready_phones();
        let ready: Vec<String> = ready.iter().map(|p| p.serial.clone()).collect();
        let needed = match kind {
            Kind::Export => 0,
            Kind::Backup | Kind::Restore => 1,
            Kind::Transfer => 2,
        };
        if ready.len() < needed {
            let error = if self.phones.iter().any(|p| p.state == "unauthorized") {
                self.says(
                    "Unlock the phone and tap 'Allow' on the USB debugging prompt, then press r.",
                    "Unlock the phone and tap 'Allow' on the USB debugging prompt.",
                )
            } else if needed == 2 {
                self.says(
                    "Plug in both phones with USB debugging on, then press r.",
                    "Plug in both phones with USB debugging on.",
                )
            } else {
                self.says(
                    "No phone is ready. Turn on USB debugging, plug it in, tap 'Allow', then press r.",
                    "No phone is ready. Turn on USB debugging, plug it in and tap 'Allow'.",
                )
            };
            self.error = Some(error);
            return None;
        }
        self.spec = Spec::new(kind, self.save_to.clone());
        self.advanced = false;
        if kind == Kind::Export {
            return self.after_phones();
        }
        if let [only] = ready.as_slice() {
            self.spec.phone = only.clone();
            return self.after_phones();
        }
        self.go(Screen::Phone { new: false });
        None
    }

    /// On `Screen::Phone`: only a phone of its list counts.
    pub fn pick_phone(&mut self, serial: &str) -> Option<Command> {
        let Screen::Phone { new } = self.screen else {
            return None;
        };
        let listed = self.ready_phones().into_iter().find(|p| p.serial == serial);
        let serial = listed?.serial.clone();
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
        let rest = self.ready_phones();
        let rest: Vec<String> = rest.iter().map(|p| p.serial.clone()).collect();
        if let [only] = rest.as_slice() {
            self.spec.new_phone = only.clone();
            return self.after_phones();
        }
        None
    }

    fn after_phones(&mut self) -> Option<Command> {
        if matches!(self.spec.kind, Kind::Restore | Kind::Export) {
            self.go(Screen::Text(Ask::BackupPath));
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

    /// What somebody typed on a `Text` screen.
    pub fn answer(&mut self, text: String) -> Option<Command> {
        let Screen::Text(ask) = self.screen else {
            return None;
        };
        match ask {
            Ask::BackupPath if text.trim().is_empty() => return None,
            Ask::SaveTo if text.trim().is_empty() => self.go(Screen::Choose(Tab::Options)),
            Ask::BackupPath | Ask::SaveTo => return self.answer_path(typed_path(&text)),
            Ask::OpenPassword => {
                let readings = crate::password::readings(&text).into_iter();
                self.spec.open_with = readings.map(Password::new).collect();
                return self.load();
            }
            Ask::Excludes => {
                self.set_excludes(&text);
                self.go(Screen::Choose(Tab::Options));
            }
            Ask::NewPassword if text.is_empty() => {
                self.error = Some(self.says(
                    "Type a password, or press Esc, then a, and turn it off in Options.",
                    "Type a password. To save without one, go back and choose \"More choices\".",
                ));
            }
            Ask::NewPassword => {
                self.first_password = text;
                self.go(Screen::Text(Ask::RepeatPassword));
            }
            Ask::RepeatPassword => {
                let first = std::mem::take(&mut self.first_password);
                if text == first {
                    self.spec.password = Some(Password::new(text));
                    self.go(Screen::Confirm);
                } else {
                    self.go(Screen::Text(Ask::NewPassword));
                    self.error = Some("The passwords don't match. Type it again.".into());
                }
            }
        }
        None
    }

    /// A folder that was picked from a list: taken as it is.
    pub fn answer_path(&mut self, path: PathBuf) -> Option<Command> {
        match self.screen {
            Screen::Text(Ask::BackupPath) => {
                self.spec.backup = path;
                self.load()
            }
            Screen::Text(Ask::SaveTo) => {
                self.spec.save_to = path;
                self.go(Screen::Choose(Tab::Options));
                None
            }
            _ => None,
        }
    }

    /// The worker opens a backup. For files of many GB that takes minutes, and it can end at once;
    /// what a restore then asks the phone is short.
    pub fn reads_a_backup(&self) -> bool {
        let of_a_backup = matches!(self.spec.kind, Kind::Restore | Kind::Export);
        of_a_backup && matches!(self.screen, Screen::Busy(_))
    }

    /// One screen back. A job that runs has no way back, only `ask_stop`.
    pub fn back(&mut self) -> Option<Command> {
        let to = match self.screen {
            Screen::Phone { .. } | Screen::Choose(_) => Screen::Home,
            Screen::Text(Ask::BackupPath | Ask::OpenPassword) => Screen::Home,
            Screen::Text(Ask::SaveTo | Ask::Excludes) => Screen::Choose(Tab::Options),
            Screen::Text(Ask::NewPassword | Ask::RepeatPassword) | Screen::Confirm => {
                Screen::Choose(Tab::What)
            }
            Screen::Done => {
                self.go(Screen::Home);
                return Some(Command::ListPhones);
            }
            Screen::Busy(_) if self.reads_a_backup() => return self.stop(),
            Screen::Home | Screen::Busy(_) | Screen::Running => return None,
        };
        self.first_password.clear();
        self.go(to);
        None
    }

    /// One page of the Choose screen in the terminal UI, the only one that has pages.
    pub fn show(&mut self, tab: Tab) {
        self.go(Screen::Choose(tab));
    }

    /// Single apps, folders and options, or not.
    pub fn more(&mut self, on: bool) {
        self.advanced = on;
    }

    pub fn pick_row(&mut self, at: usize, on: bool) {
        let Some(row) = self.offer.rows.get(at) else {
            return;
        };
        let hidden = row.only_hidden();
        match self.availability(row).reason() {
            Some(why) => self.error = Some(why.message().into()),
            None => {
                self.offer.rows[at].on = on;
                if hidden {
                    self.spec.hidden_photos = on;
                }
            }
        }
    }

    /// Whether an option is on; None for those that hold a text or a number.
    pub fn option_on(&self, o: Opt) -> Option<bool> {
        match o {
            Opt::KeepCopy => Some(self.spec.keep_copy),
            Opt::Encrypt => Some(self.spec.encrypt),
            Opt::Overwrite => Some(self.spec.overwrite),
            Opt::HiddenPhotos => Some(self.spec.hidden_photos),
            Opt::SaveTo | Opt::Level | Opt::Excludes => None,
        }
    }

    pub fn set_option(&mut self, o: Opt, on: bool) {
        match o {
            Opt::KeepCopy => self.spec.keep_copy = on,
            Opt::Encrypt => self.spec.encrypt = on,
            Opt::Overwrite => self.spec.overwrite = on,
            Opt::HiddenPhotos => {
                self.spec.hidden_photos = on;
                let rows = self.offer.rows.iter_mut();
                rows.filter(|r| r.only_hidden()).for_each(|r| r.on = on);
            }
            Opt::SaveTo | Opt::Level | Opt::Excludes => return,
        }
        // Turning the password off unticks what holds logins and passwords.
        let rows = self.offer.rows.iter();
        let locked: Vec<bool> = rows.map(|r| !self.availability(r).is_available()).collect();
        for (r, locked) in self.offer.rows.iter_mut().zip(locked) {
            r.on &= !locked;
        }
    }

    /// Opens the text field of an option that has one.
    pub fn edit(&mut self, o: Opt) {
        match o {
            Opt::SaveTo => self.go(Screen::Text(Ask::SaveTo)),
            Opt::Excludes => self.go(Screen::Text(Ask::Excludes)),
            _ => {}
        }
    }

    pub fn set_level(&mut self, level: i32) {
        self.spec.level = level.clamp(1, 19);
    }

    pub fn set_excludes(&mut self, text: &str) {
        let paths = text.split(',').map(|s| s.trim().to_string());
        self.spec.excludes = paths.filter(|s| !s.is_empty()).collect();
    }

    /// From Choose to the password, or to Confirm.
    pub fn go_on(&mut self) -> Option<Command> {
        let rows = self.offer.rows.iter().filter(|r| r.on);
        let only: Vec<CategoryId> = rows.map(|r| r.state.category).collect();
        if only.is_empty() {
            self.error = Some(self.says(
                "Nothing is picked. Press Space on a row to pick it.",
                "Nothing is picked. Tick at least one row.",
            ));
            return None;
        }
        self.spec.only = only;
        // Hidden photos are nobody's row unless they are chosen.
        self.spec.all_rows = self.offer.rows.iter().all(|r| r.on || r.only_hidden());
        let on: Vec<String> = names(&self.offer.apps, true);
        self.spec.apps = (on.len() < self.offer.apps.len()).then_some(on);
        self.spec.skip_folders = names(&self.offer.folders, false);
        if self.spec.saves() && self.spec.encrypt {
            self.go(Screen::Text(Ask::NewPassword));
        } else {
            if self.spec.saves() {
                self.spec.password = None;
            }
            self.go(Screen::Confirm);
        }
        None
    }

    pub fn agreed(&self, c: Consent) -> bool {
        match c {
            Consent::PlayProtect => self.spec.pause_play_protect,
            Consent::AppData => self.spec.replace_app_data,
            Consent::DeviceId => self.spec.restart_for_device_id,
            Consent::ContactsToGoogle => self.spec.contacts_to_google,
        }
    }

    pub fn agree(&mut self, c: Consent, on: bool) {
        match c {
            Consent::PlayProtect => self.spec.pause_play_protect = on,
            Consent::AppData => self.spec.replace_app_data = on,
            Consent::DeviceId => self.spec.restart_for_device_id = on,
            Consent::ContactsToGoogle => self.spec.contacts_to_google = on,
        }
    }

    /// Only on Confirm, and only once it could be read.
    pub fn start(&mut self) -> Option<Command> {
        if self.screen != Screen::Confirm {
            return None;
        }
        if self.now.saturating_duration_since(self.quiet_since) < READ_CONFIRM {
            self.quiet_since = self.now;
            self.error = Some(self.says(READ_FIRST, "Read this first, then press Start again."));
            return None;
        }
        self.progress = Progress::starting(self.now);
        self.reports.clear();
        self.failed = false;
        self.saved_in = None;
        self.exported_to = None;
        self.stopping = false;
        self.go(Screen::Running);
        Some(Command::Start(Box::new(self.spec.clone())))
    }

    pub fn ask_stop(&mut self) {
        self.asking_stop = self.screen == Screen::Running && !self.stopping;
    }

    pub fn dont_stop(&mut self) {
        self.asking_stop = false;
    }

    pub fn stop(&mut self) -> Option<Command> {
        let can_stop = self.screen == Screen::Running || self.reads_a_backup();
        if !can_stop || self.stopping {
            return None;
        }
        self.asking_stop = false;
        self.stopping = true;
        Some(Command::Stop)
    }

    /// What the worker says, and what to ask it next.
    pub fn message(&mut self, m: Message) -> Option<Command> {
        match m {
            Message::Phones(Ok(p)) => self.phones = p,
            Message::Phones(Err(e)) => self.error = Some(e),
            // Somebody went back meanwhile: whatever was read, nobody waits for it.
            Message::Loaded(_) if self.stopping => {
                self.stopping = false;
                self.go(Screen::Home);
                return Some(Command::ListPhones);
            }
            Message::Loaded(Ok(offer)) => {
                self.offer = offer;
                self.spec.hidden_photos = false;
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
            Message::Loaded(Err(LoadError::NeedsPassword { wrong, iphone })) => {
                self.of_an_iphone = iphone;
                self.go(Screen::Text(Ask::OpenPassword));
                if wrong {
                    self.error = Some(match iphone {
                        true => "Wrong password. It is the one that was set in Finder, iTunes or the Apple Devices app, not the passcode of the iPhone.".into(),
                        false => "Wrong password. Try again.".into(),
                    });
                }
            }
            Message::Loaded(Err(LoadError::Other(e))) => {
                self.go(Screen::Home);
                self.error = Some(e);
            }
            Message::Job(Event::Finished {
                report,
                backup,
                export,
            }) => {
                self.progress.ended = true;
                self.reports.push(report);
                if backup.is_some() {
                    self.saved_in = backup;
                }
                if export.is_some() {
                    self.exported_to = export;
                }
            }
            Message::Job(e) => self.progress.event(e, self.now),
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
        None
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
        let hidden = (self.offer.hidden_photos > 0).then_some(Opt::HiddenPhotos);
        if s.kind == Kind::Export {
            return [Opt::SaveTo].into_iter().chain(hidden).collect();
        }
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
        v.extend(hidden);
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
        if r.only_hidden() {
            return Availability::Available;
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

    pub fn stop_question(&self) -> &'static str {
        match self.spec.kind {
            Kind::Backup => "Stop after this file? What is saved so far stays.",
            Kind::Restore => "Stop after this file? What is restored so far stays.",
            Kind::Transfer => "Stop after this file? What has been moved stays.",
            Kind::Export => "Stop after this file? The export is then unfinished.",
        }
    }

    /// What this job leaves behind and why: locked rows, rows left out, and what phonehop
    /// never copies from an Android phone. Begins with an empty line; empty when all of it comes.
    pub fn staying_behind(&self) -> Vec<String> {
        let head = match self.spec.kind {
            Kind::Backup => "Not in this backup:",
            Kind::Restore => "Not restored:",
            Kind::Transfer => "Not moved:",
            Kind::Export => "Not exported:",
        };
        let mut v = Vec::new();
        for r in &self.offer.rows {
            let why = match self.availability(r).reason() {
                // The sentence below names them.
                Some(Reason::NotYetSupported) => continue,
                // On an iPhone, say, what only Android phones have.
                Some(why) if why.is_never_missed() => continue,
                Some(why) => why.message(),
                None if r.on => continue,
                None if r.only_hidden() => Reason::OnlyInTheHiddenAlbum.message(),
                None => "left out",
            };
            v.push(format!("{}: {why}", r.state.category.label()));
        }
        match self.spec.kind {
            Kind::Export => v.extend(self.offer.stays.iter().cloned()),
            _ if self.offer.from_elsewhere => {}
            _ => v.extend(not_copied_in_two()),
        }
        // In a restore the phone that is too old is the new one: the app would not help.
        if matches!(self.spec.kind, Kind::Backup | Kind::Transfer) {
            let states: Vec<CategoryState> = self.offer.rows.iter().map(|r| r.state).collect();
            v.extend(another_way(&states).map(String::from));
        }
        if !v.is_empty() {
            v.splice(0..0, [String::new(), head.into()]);
        }
        v
    }

    /// What an export left in the backup and `staying_behind` names.
    fn stays(&self, i: &ItemReport) -> bool {
        let Outcome::Skipped { reason } = &i.outcome else {
            return false;
        };
        let line = format!("{}: {reason}", i.category.label());
        self.offer.stays.contains(&line)
    }

    /// What to keep in mind during a move and after it.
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
        if self.picked(CategoryId::Messages) {
            v.extend(self.offer.before_messages.map(String::from));
        }
        if s.writes() && self.asks_about_contacts() {
            v.push(if s.contacts_to_google {
                "Contacts go to the account that the phone uses for new ones, such as Google. That uploads them.".into()
            } else {
                "No contact is added: the phone would upload them to an account, such as Google. Agree above to put them there.".into()
            });
        }
        // The backup was opened without the hidden photos, so its note leaves them out.
        let comes = |note: &str| s.hidden_photos && note.contains("Hidden album");
        let notes = self.offer.notes.iter().filter(|n| !comes(n));
        v.extend(notes.cloned());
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
        if s.hidden_photos && self.picked(CategoryId::Photos) {
            v.push("Also the photos of the Hidden album".into());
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
        if s.kind == Kind::Export {
            v.push(format!("A new folder in {}", s.save_to.display()));
            v.push(crate::render::NOT_ENCRYPTED.into());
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
            let items: Vec<&ItemReport> = r.items.iter().filter(|i| !self.stays(i)).collect();
            for c in CategoryId::ALL {
                let of = items.iter().filter(|i| i.category == c);
                let of: Vec<&&ItemReport> = of.collect();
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
            for i in items {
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
                v.push(match self.spec.kind {
                    Kind::Export => format!("Stopped early: {why}."),
                    _ => format!("Stopped early: {why}. Run it again to go on."),
                });
            }
        }
        if let Some(folder) = &self.saved_in {
            v.push(format!("Backup in: {folder}"));
        }
        if let Some(folder) = &self.exported_to {
            let stopped = self.reports.iter().any(|r| r.stopped.is_some());
            v.push(crate::render::export_line(folder, stopped));
        }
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
        // Not when only the backup of a kept copy ran, nor after an export: nothing came to a
        // phone.
        let to_phone = |r: &&Report| r.job != "backup" && r.job != "export";
        let mut wrote = self.reports.iter().filter(to_phone).peekable();
        if wrote.peek().is_none() {
            return v;
        }
        let mut items = wrote.flat_map(|r| &r.items);
        let messages = items.find(|i| i.category == CategoryId::Messages);
        let messages = messages.map(|i| &i.outcome);
        // Some can be on the phone after a failure, too.
        if matches!(
            messages,
            Some(Outcome::Done { .. } | Outcome::Failed { .. })
        ) {
            v.extend(self.offer.before_messages.map(String::from));
        }
        if matches!(messages, Some(Outcome::Done { .. })) {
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

/// All on when none is, otherwise all off.
pub fn all_or_none(list: &mut [Pick]) {
    let on = !list.iter().any(|p| p.on);
    list.iter_mut().for_each(|p| p.on = on);
}

fn names(list: &[Pick], on: bool) -> Vec<String> {
    list.iter()
        .filter(|p| p.on == on)
        .map(|p| p.name.clone())
        .collect()
}

/// A path as somebody types it: `~` is the home folder, alone or before a separator.
fn typed_path(text: &str) -> PathBuf {
    let path = unquote(text);
    let separator = std::path::is_separator;
    let below = path.strip_prefix('~');
    let below = below.filter(|b| b.is_empty() || b.starts_with(separator));
    let home = std::env::home_dir().filter(|h| h.is_absolute());
    let (Some(below), Some(mut folder)) = (below, home) else {
        return path.into();
    };
    let below = below.trim_start_matches(separator);
    if !below.is_empty() {
        folder.push(below);
    }
    folder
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
mod tests {
    use super::samples::{listed, offer};
    use super::*;

    /// Nobody has a shell in mind on a page, and the terminal UI is none either. The commands
    /// get their paths from a shell, which has done this already.
    #[test]
    fn a_typed_tilde_is_the_home_folder() {
        let home = std::env::home_dir().unwrap();
        let mut cases = vec![
            ("~", home.clone()),
            ("~/", home.clone()),
            (" ~/my backups ", home.join("my backups")),
            ("'~/a'", home.join("a")),
            ("~//a", home.join("a")),
            // Another user's home, for a shell; and folders that have this name.
            ("~a", "~a".into()),
            ("a/~", "a/~".into()),
            ("./~", "./~".into()),
        ];
        if cfg!(windows) {
            cases.push(("~\\a", home.join("a")));
        }
        for face in [Face::Terminal, Face::Page] {
            for (typed, want) in &cases {
                let mut f = Flow::new(face, vec![], "here".into());
                f.go(Screen::Text(Ask::BackupPath));
                f.answer(typed.to_string());
                f.go(Screen::Text(Ask::SaveTo));
                f.answer(typed.to_string());
                // As text: a path ignores a slash at its end.
                for got in [&f.spec.backup, &f.spec.save_to] {
                    assert_eq!(got.as_os_str(), want.as_os_str(), "{face:?}: {typed}");
                }
            }
        }
        let mut f = Flow::new(Face::Page, vec![], "here".into());
        f.go(Screen::Text(Ask::BackupPath));
        f.answer_path("~".into());
        assert_eq!(f.spec.backup.as_os_str(), "~", "picked from a list");
    }

    /// A page can stay open for hours.
    #[test]
    fn no_password_waits_on_home() {
        let mut f = Flow::new(Face::Page, vec![listed("A", "device")], "here".into());
        f.begin(Kind::Restore);
        f.answer("backup".into());
        f.message(Message::Loaded(Err(LoadError::NeedsPassword {
            wrong: false,
            iphone: false,
        })));
        f.answer("s3cret".into());
        let mut o = offer();
        o.password = Some(Password::new("s3cret"));
        f.message(Message::Loaded(Ok(o)));
        assert!(f.spec.password.is_some() && !f.spec.open_with.is_empty());
        f.back();
        assert_eq!(f.screen, Screen::Home);
        assert!(f.spec.password.is_none(), "the one that opened the backup");
        assert!(f.spec.open_with.is_empty(), "the one that was typed");
        f.first_password = "s3cret".into();
        f.go(Screen::Home);
        assert!(f.first_password.is_empty(), "the first of two");
    }
}

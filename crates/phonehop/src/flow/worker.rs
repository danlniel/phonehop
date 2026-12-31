//! The worker of both UIs: a thread that talks to the phones and runs the same jobs as the
//! commands. A UI sends it a `Command` and gets `Message`s back. It decides nothing that
//! a command does not decide too.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender};

use phonehop_core::device::Device;
use phonehop_core::device::parse::ListedDevice;
use phonehop_core::engine::{
    AnyBackup, BackupJob, Conflict, Event, ExportJob, ExportKind, Report, RestoreJob, RestorePlan,
    TransferJob, contacts_go_to_an_account, exact_rule, look, offer_export, plan_restore,
    plan_transfer, run_backup, run_export, run_restore, run_transfer, run_transfer_with_copy,
    wait_for_phones,
};
use phonehop_core::error::one_line;
use phonehop_core::format::{Manifest, Password, SeriesKind};
use phonehop_core::journal::Journal;
use phonehop_core::model::capability::{Availability, CategoryState, Reason};
use phonehop_core::model::category::{APP_MEDIA_DIR, CategoryId};
use phonehop_core::model::phone::DeviceInfo;
use phonehop_core::stop::StopFlag;
use phonehop_core::survey::{Survey, survey};
use phonehop_core::{Error, Result};

use super::{Command, Kind, LoadError, Message, Offer, Pick, Row, Spec};
use crate::awake::KeepAwake;
use crate::cli::Cli;
use crate::fake_setup::{fake_phone, has_fake_phone, save_fake_phone, second_fake_phone};
use crate::phones::{Phone, list_phones, open_phone};
use crate::render::{counted, human_bytes};

/// Where phones come from: adb, or the tests' fake ones.
pub trait Phones: Sync {
    fn list(&self) -> Result<Vec<ListedDevice>>;
    fn open(&self, serial: &str) -> Result<Phone>;
}

/// The phones of the command line: adb's, or the tests' fake ones.
pub struct CliPhones<'a>(pub &'a Cli);

impl Phones for CliPhones<'_> {
    fn list(&self) -> Result<Vec<ListedDevice>> {
        list_phones(self.0)
    }

    fn open(&self, serial: &str) -> Result<Phone> {
        if has_fake_phone() {
            let mut fakes = [fake_phone(), second_fake_phone()].into_iter().flatten();
            let found = fakes.find(|p| p.device().info().serial == serial);
            return found.ok_or_else(|| Error::Usage(format!("phone {serial} is not connected")));
        }
        open_phone(self.0, Some(serial))
    }
}

/// Passes a command on to the worker. `Stop` goes past it, because it is busy with the job.
/// Each job and each reading of a backup gets its flag here, and not when it begins: a stop can
/// come before that.
pub fn pass_on(c: Command, commands: &Sender<Command>, stop: &Mutex<StopFlag>) {
    let mut flag = stop.lock().unwrap_or_else(|e| e.into_inner());
    match c {
        Command::Stop => return flag.stop(),
        Command::Start(_) | Command::Load(_) => *flag = StopFlag::default(),
        _ => {}
    }
    let _ = commands.send(c);
}

pub struct Worker<'a> {
    pub phones: &'a dyn Phones,
    /// How long a phone that is locked or still starting is waited for before a move is
    /// planned, as the move waits.
    pub reconnect_timeout: std::time::Duration,
    /// Phones that the wait before the last move's offer found do not say whether they are
    /// locked: the move goes by their storage at once.
    lock_unclear: std::cell::RefCell<Vec<String>>,
    pub journal: Journal,
    /// Where apps pass through the computer in a move.
    pub staging: PathBuf,
    /// The flag of the last job or reading that was asked for (`pass_on`).
    pub stop: &'a Mutex<StopFlag>,
    /// How hard a backup's password is to try out (scrypt); None: as for `phonehop backup`.
    pub work_factor: Option<u8>,
    /// Keeps the computer awake during a job, and says what the user has to know about it.
    pub keep_awake: fn() -> (Option<KeepAwake>, &'static str),
}

impl<'a> Worker<'a> {
    pub fn new(phones: &'a dyn Phones, stop: &'a Mutex<StopFlag>) -> Self {
        Worker {
            phones,
            reconnect_timeout: phonehop_core::engine::RECONNECT_TIMEOUT,
            lock_unclear: Default::default(),
            journal: Journal::in_state_dir(),
            staging: phonehop_core::state_dir::state_dir().join("transfer"),
            stop,
            work_factor: test_work_factor(),
            keep_awake: || {
                let (awake, says) = KeepAwake::start();
                (Some(awake), says)
            },
        }
    }

    /// Answers commands until the screen is gone.
    pub fn run(&self, commands: Receiver<Command>, out: Sender<Message>) {
        for c in commands {
            let answer = match c {
                Command::ListPhones => Message::Phones(self.phones.list().map_err(text)),
                Command::Load(s) => Message::Loaded(self.load(&s)),
                Command::Start(s) => {
                    let mut sink = |e: &Event| {
                        let _ = out.send(Message::Job(e.clone()));
                    };
                    Message::Ended(self.start(&s, &mut sink).map_err(text))
                }
                // The faces handle these.
                Command::Stop | Command::Quit => continue,
            };
            if out.send(answer).is_err() {
                return;
            }
        }
    }

    /// What there is to pick from, with sizes. Changes nothing on a phone.
    pub fn load(&self, s: &Spec) -> std::result::Result<Offer, LoadError> {
        match s.kind {
            Kind::Backup => self.offer_backup(s).map_err(other),
            Kind::Restore => self.offer_restore(s),
            Kind::Transfer => self.offer_move(s).map_err(other),
            Kind::Export => self.offer_export(s),
        }
    }

    fn offer_backup(&self, s: &Spec) -> Result<Offer> {
        let phone = self.phones.open(&s.phone)?;
        let dev = phone.device();
        let found = survey(dev)?;
        let apps = found.apps.iter().map(|a| {
            let data = found.app_data.get(a.package()).copied().unwrap_or(0);
            pick(a.package(), a.apk_bytes() + data)
        });
        let tops = found
            .top_folders()
            .map(|(name, _, bytes)| pick(name, bytes));
        let media = found.app_media.iter();
        let media = media.map(|(name, bytes)| pick(&format!("{APP_MEDIA_DIR}/{name}"), *bytes));
        let row = |state| Row {
            state,
            note: phone_note(&found, state.category),
            on: false,
        };
        Ok(Offer {
            title: format!(
                "{} (Android {})",
                dev.info().display_name(),
                dev.info().android_release
            ),
            rows: found.states.iter().copied().map(row).collect(),
            apps: apps.collect(),
            folders: tops.chain(media).collect(),
            ..Offer::default()
        })
    }

    fn offer_restore(&self, s: &Spec) -> std::result::Result<Offer, LoadError> {
        let (backup, manifest, password) = open_backup(s, &self.journal, &self.stop_flag())?;
        let encrypted = backup.encrypted();
        let lacks = backup.incomplete().map_err(other)?.sentence();
        let phone = self.phones.open(&s.phone).map_err(other)?;
        let dev = phone.device();
        let target = dev.info();
        let plan = plan_restore(target, &manifest, encrypted, None, None).map_err(other)?;
        let mut offer = plan_offer(&plan, pair(&manifest.source, target));
        offer.contacts_to_account = to_account(&plan, dev).map_err(other)?;
        offer.password = password;
        // The words that `phonehop restore` adds to its question.
        if !encrypted {
            offer.warnings.push("This backup is NOT encrypted.".into());
        }
        offer.warnings.extend(lacks);
        offer.notes = backup.photo_notes();
        offer.hidden_photos = backup.hidden_photos();
        offer.from_elsewhere = !backup.made_by_phonehop();
        offer.before_messages = backup.before_messages();
        for row in offer.rows.iter_mut().filter(|r| r.only_hidden()) {
            row.note = hidden_note(offer.hidden_photos);
        }
        Ok(offer)
    }

    fn offer_move(&self, s: &Spec) -> Result<Offer> {
        let old = self.phones.open(&s.phone)?;
        let new = self.phones.open(&s.new_phone)?;
        let (source, target) = (old.device(), new.device());
        // A phone that is locked or still starting shows too little. The screen says to
        // unlock it; when the time is up, the error says why. What the wait found out (a phone
        // that does not say its lock state) the jobs take as known, so Confirm says it.
        let mut notes = Vec::new();
        let unclear = wait_for_phones(
            source,
            target,
            None,
            self.reconnect_timeout,
            &mut |e: &Event| {
                if let Event::Notice { message } = e {
                    notes.push(message.clone());
                }
            },
        )?;
        *self.lock_unclear.borrow_mut() = unclear;
        let plan = plan_transfer(source, target, None, None, &[])?;
        let mut offer = plan_offer(&plan.restore, pair(source.info(), target.info()));
        offer.contacts_to_account = to_account(&plan.restore, target)?;
        offer.notes = notes;
        Ok(offer)
    }

    fn offer_export(&self, s: &Spec) -> std::result::Result<Offer, LoadError> {
        let (backup, manifest, password) = open_backup(s, &self.journal, &self.stop_flag())?;
        let lacks = backup.incomplete().map_err(other)?;
        let found = offer_export(&manifest, &lacks).map_err(other)?;
        let row = |k: &ExportKind| Row {
            state: CategoryState {
                category: k.category,
                availability: Availability::Available,
            },
            note: match k.entries {
                0 => human_bytes(k.bytes),
                n => k.category.entries(n),
            },
            on: false,
        };
        let mut rows: Vec<Row> = found.kinds.iter().map(row).collect();
        let hidden = Reason::OnlyInTheHiddenAlbum;
        let is_hidden = |why: &str| why == hidden.message();
        if found.stays.iter().any(|(_, why)| is_hidden(why)) {
            rows.push(Row {
                state: CategoryState {
                    category: CategoryId::Photos,
                    availability: Availability::NotInBackup(hidden),
                },
                note: hidden_note(backup.hidden_photos()),
                on: false,
            });
        }
        if rows.is_empty() {
            // With the way to get photos that are only in iCloud.
            let why = "This backup holds nothing that other programs can open.";
            let all = [vec![why.to_string()], backup.photo_notes()].concat();
            return Err(LoadError::Other(all.join(" ")));
        }
        let stays = found.stays.iter().filter(|(_, why)| !is_hidden(why));
        Ok(Offer {
            title: format!("backup of {}", manifest.source.display_name()),
            rows,
            stays: stays
                .map(|(c, why)| format!("{}: {why}", c.label()))
                .collect(),
            warnings: lacks.sentence().into_iter().collect(),
            notes: backup.photo_notes(),
            hidden_photos: backup.hidden_photos(),
            from_elsewhere: !backup.made_by_phonehop(),
            password,
            ..Offer::default()
        })
    }

    /// The flag of what the worker does now.
    fn stop_flag(&self) -> StopFlag {
        self.stop.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Runs the job of `s`, as its command would.
    pub fn start(&self, s: &Spec, sink: &mut dyn FnMut(&Event)) -> Result<Vec<Report>> {
        let stop = self.stop_flag();
        let mut sink = |e: &Event| sink(e);
        // Until the job has ended, whatever its kind.
        let (_awake, says) = (self.keep_awake)();
        sink(&Event::Notice {
            message: says.into(),
        });
        match s.kind {
            Kind::Backup => {
                let phone = self.phones.open(&s.phone)?;
                let result = run_backup(self.backup_job(phone.device(), s, &stop), &mut sink);
                save_fake_phone(&phone)?;
                result.map(|(_, report)| vec![report])
            }
            Kind::Restore => {
                let phone = self.phones.open(&s.phone)?;
                let mut job = self.restore_job(phone.device(), s.backup.clone(), s, &stop);
                job.hidden_photos = s.hidden_photos;
                let result = run_restore(job, &mut sink);
                save_fake_phone(&phone)?;
                result.map(|report| vec![report])
            }
            Kind::Transfer => {
                let old = self.phones.open(&s.phone)?;
                let new = self.phones.open(&s.new_phone)?;
                let (source, target) = (old.device(), new.device());
                let unclear = self.lock_unclear.borrow().clone();
                let result = if s.keep_copy {
                    let mut backup = self.backup_job(source, s, &stop);
                    backup.lock_unclear = unclear.clone();
                    let restore = |dir| {
                        let mut r = self.restore_job(target, dir, s, &stop);
                        r.lock_unclear = unclear.clone();
                        r
                    };
                    run_transfer_with_copy(backup, target, restore, &mut sink).map(|(_, r)| r)
                } else {
                    let mut job = TransferJob::new(source, target);
                    job.target = self.restore_job(target, self.staging.clone(), s, &stop);
                    job.target.lock_unclear = unclear;
                    job.staging = self.staging.clone();
                    job.excludes = excludes(s);
                    run_transfer(job, &mut sink).map(|report| vec![report])
                };
                save_fake_phone(&old)?;
                save_fake_phone(&new)?;
                result
            }
            Kind::Export => {
                let mut job = ExportJob::new(s.backup.clone(), s.save_to.clone());
                job.password = s.password.clone();
                // Without a choice, the export also says what stays in the backup.
                job.only = (!s.all_rows).then(|| s.only.clone());
                job.stop = stop.clone();
                job.journal = self.journal.clone();
                job.hidden_photos = s.hidden_photos;
                run_export(job, &mut sink).map(|(_, report)| vec![report])
            }
        }
    }

    fn backup_job<'d>(&self, dev: &'d dyn Device, s: &Spec, stop: &StopFlag) -> BackupJob<'d> {
        let mut j = BackupJob::new(dev, s.save_to.clone());
        j.only = Some(s.only.clone());
        j.apps = s.apps.clone();
        j.excludes = excludes(s);
        j.level = s.level;
        j.password = s.password.clone();
        j.work_factor = self.work_factor;
        j.journal = self.journal.clone();
        j.stop = stop.clone();
        j
    }

    fn restore_job<'d>(
        &self,
        dev: &'d dyn Device,
        backup: PathBuf,
        s: &Spec,
        stop: &StopFlag,
    ) -> RestoreJob<'d> {
        let mut j = RestoreJob::new(dev, backup);
        j.password = s.password.clone();
        j.only = Some(s.only.clone());
        j.apps = s.apps.clone();
        if s.kind == Kind::Restore {
            // A move, and the copy it keeps, leave them out with `excludes`.
            j.skip_folders = s.skip_folders.clone();
        }
        j.conflict = if s.overwrite {
            Conflict::Overwrite
        } else {
            Conflict::KeepPhone
        };
        j.pause_play_protect = s.pause_play_protect;
        j.confirm_app_data = Some(s.replace_app_data);
        j.confirm_device_id = Some(s.restart_for_device_id);
        j.contacts_to_google = Some(s.contacts_to_google);
        j.journal = self.journal.clone();
        j.stop = stop.clone();
        j
    }
}

type Opened = (AnyBackup, Manifest, Option<Password>);

/// Opens the backup of `s`. As `password::open_backup`: each reading of the typed password in
/// turn.
fn open_backup(
    s: &Spec,
    journal: &Journal,
    stop: &StopFlag,
) -> std::result::Result<Opened, LoadError> {
    let found = look(&s.backup).map_err(other)?;
    let read = |p: Option<&Password>| -> Result<Opened> {
        let backup = AnyBackup::open(&found.folder, p, false, journal, stop)?;
        let manifest = backup.manifest()?;
        Ok((backup, manifest, p.cloned()))
    };
    if !found.encrypted {
        return read(None).map_err(other);
    }
    let mut tried = s.open_with.iter().map(|p| read(Some(p)));
    match tried.find(|r| !matches!(r, Err(Error::WrongPassword))) {
        Some(opened) => opened.map_err(other),
        None => Err(LoadError::NeedsPassword {
            wrong: !s.open_with.is_empty(),
            iphone: found.iphone.is_some(),
        }),
    }
}

/// As `phonehop backup` does for the tests: `PHONEHOP_TEST_WORK_FACTOR` with the fake phone.
fn test_work_factor() -> Option<u8> {
    #[cfg(feature = "fake")]
    if let Ok(wf) = std::env::var("PHONEHOP_TEST_WORK_FACTOR") {
        return wf.parse().ok();
    }
    None
}

/// Folders switched off are left out like `--exclude FOLDER`: `DCIM`, `Android/media/<app>`.
/// A `*` or `?` in a folder's name is no wildcard.
fn excludes(s: &Spec) -> Vec<String> {
    let off = s.skip_folders.iter().map(|f| exact_rule(f));
    s.excludes.iter().cloned().chain(off).collect()
}

/// An error as one line. Our own words can have several, and those of adb.
fn text(e: Error) -> String {
    match e {
        Error::Usage(_) | Error::AdbFailed(_) => one_line(&e.to_string()),
        _ => e.to_string(),
    }
}

fn other(e: Error) -> LoadError {
    LoadError::Other(text(e))
}

fn pick(name: &str, bytes: u64) -> Pick {
    Pick {
        name: name.to_string(),
        note: human_bytes(bytes),
        on: true,
    }
}

fn hidden_note(n: u64) -> String {
    format!("only in the Hidden album ({n})")
}

fn apps_word(n: usize) -> String {
    if n == 1 {
        "1 app".into()
    } else {
        format!("{n} apps")
    }
}

/// "Pixel 5 to Galaxy S26"; with the serials when both are called the same.
fn pair(old: &DeviceInfo, new: &DeviceInfo) -> String {
    let (a, b) = (old.display_name(), new.display_name());
    if a == b {
        format!("{a} ({}) to {b} ({})", old.serial, new.serial)
    } else {
        format!("{a} to {b}")
    }
}

/// There are contacts to write, and the phone would put them into an account.
fn to_account(plan: &RestorePlan, target: &dyn Device) -> Result<bool> {
    Ok(plan.phone_data.contains_key(&CategoryId::Contacts) && contacts_go_to_an_account(target)?)
}

/// The size of a category on the phone, or how many it has, for a backup.
fn phone_note(found: &Survey, c: CategoryId) -> String {
    let size = found.bytes(c).map(human_bytes);
    match c {
        CategoryId::Apps => format!(
            "{}, {}",
            apps_word(found.apps.len()),
            size.unwrap_or_default()
        ),
        CategoryId::Permissions => format!("for {}", apps_word(found.apps.len())),
        c if found.counts.contains_key(&c) => counted(c, found.counts[&c]),
        _ => size.unwrap_or_default(),
    }
}

/// What a restore or a move can do, with the sizes of the backup or of the old phone.
fn plan_offer(plan: &RestorePlan, title: String) -> Offer {
    let parts = |(_, parts): &(String, Vec<phonehop_core::format::PartInfo>)| {
        parts.iter().map(|p| p.uncompressed_bytes).sum::<u64>()
    };
    let media = |c: CategoryId| -> u64 {
        let of_c = plan
            .media
            .iter()
            .filter(|(_, p)| p.first().is_some_and(|p| p.category == c));
        of_c.map(parts).sum()
    };
    let apk: u64 = plan.apps.iter().map(|a| a.apk_bytes).sum();
    let data: u64 = plan.apps.iter().map(|a| a.data_bytes).sum();
    let note = |c: CategoryId| match c {
        CategoryId::Photos | CategoryId::Files | CategoryId::AppMedia => human_bytes(media(c)),
        CategoryId::Apps => format!("{}, {}", apps_word(plan.installs()), human_bytes(apk)),
        CategoryId::Permissions => format!("for {}", apps_word(plan.permission_apps())),
        CategoryId::AppData => human_bytes(data),
        c => plan
            .counts
            .get(&c)
            .map(|n| c.entries(*n))
            .unwrap_or_default(),
    };
    let folders = plan.media.iter().filter_map(|m| {
        let folder = SeriesKind::parse(&m.0).folder()?;
        Some(pick(&folder, parts(m)))
    });
    Offer {
        title,
        rows: plan
            .states
            .iter()
            .map(|st| Row {
                state: *st,
                note: note(st.category),
                on: false,
            })
            .collect(),
        apps: plan
            .apps
            .iter()
            .map(|a| pick(&a.package, a.apk_bytes + a.data_bytes))
            .collect(),
        folders: folders.collect(),
        slow_messages: plan.slow_messages(),
        ..Offer::default()
    }
}

#[cfg(all(test, feature = "fake"))]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

    use phonehop_core::device::{Device, STORAGE_ROOT as R};
    use phonehop_core::engine::Outcome;
    use phonehop_core::fake_phone::{FakeApp, FakeDevice};
    use phonehop_core::iphone::made_up::iphone;

    use super::*;
    use crate::flow::{Ask, Opt, Screen, Tab};
    use crate::tui::model::tests::keys;
    use crate::tui::model::{App, Key};

    struct Fakes(Vec<FakeDevice>);

    impl Phones for Fakes {
        fn list(&self) -> Result<Vec<ListedDevice>> {
            let listed = |d: &FakeDevice| ListedDevice {
                serial: d.info().serial.clone(),
                state: "device".into(),
                model: Some(d.info().model.clone()),
            };
            Ok(self.0.iter().map(listed).collect())
        }

        fn open(&self, serial: &str) -> Result<Phone> {
            let d = self.0.iter().find(|d| d.info().serial == serial);
            Ok(Phone::Fake(d.expect("a phone of the test").clone()))
        }
    }

    /// OLD has a photo, a song, a chat app and its media; NEW is empty.
    fn old_and_new() -> Fakes {
        let old = FakeDevice::android(34).with_serial("OLD");
        old.put_file(&format!("{R}/DCIM/a.jpg"), b"jpeg", 100);
        old.put_file(&format!("{R}/Music/m.mp3"), b"mp3", 100);
        old.put_file(&format!("{R}/{CHAT}/v.opus"), b"voice", 100);
        old.install_app(FakeApp::new("com.example.chat", 1));
        Fakes(vec![old, FakeDevice::android(34).with_serial("NEW")])
    }

    const CHAT: &str = "Android/media/com.example.chat";

    fn worker<'a>(phones: &'a Fakes, dir: &Path, stop: &'a Mutex<StopFlag>) -> Worker<'a> {
        let mut w = Worker::new(phones, stop);
        w.journal = Journal::new(dir.join("state"));
        w.staging = dir.join("staging");
        w.work_factor = Some(1);
        w.keep_awake = || (None, "Keep this computer on.");
        w
    }

    /// Runs the UI without a terminal: each group of keys, then the worker's answers.
    fn drive(app: &mut App, w: &Worker, groups: &[&str]) {
        for g in groups {
            let Some(command) = keys(app, g) else {
                continue;
            };
            let (to_worker, commands) = channel();
            let (out, answers) = channel();
            to_worker.send(command).unwrap();
            drop(to_worker);
            w.run(commands, out);
            for m in answers {
                app.message(m);
            }
        }
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            app.key(Key::Char(c));
        }
    }

    /// Keys from the What tab that switch these folders off on the Folders tab.
    fn folders_off(app: &App, names: &[&str]) -> String {
        let mut keys = String::from("a\t\t");
        let mut at = 0;
        for name in names {
            let folders = &app.offer.folders;
            let to = folders.iter().position(|f| f.name == *name);
            let to = to.unwrap_or_else(|| panic!("{name} in {folders:?}"));
            keys += &if to >= at {
                "v".repeat(to - at)
            } else {
                "^".repeat(at - to)
            };
            keys.push(' ');
            at = to;
        }
        keys
    }

    fn folder_names(app: &App) -> Vec<&str> {
        let mut names: Vec<&str> = app.offer.folders.iter().map(|f| f.name.as_str()).collect();
        names.sort();
        names
    }

    fn done(app: &App, item: &str) -> bool {
        let items = app.reports.iter().flat_map(|r| &r.items);
        items
            .filter(|i| i.item == item)
            .any(|i| matches!(i.outcome, Outcome::Done { .. }))
    }

    fn all_fine(app: &App) {
        assert_eq!(app.screen, Screen::Done, "{:?}", app.error);
        let codes: Vec<i32> = app.reports.iter().map(|r| r.exit_code()).collect();
        assert!(
            !codes.is_empty() && codes.iter().all(|c| *c == 0),
            "{:?} {:#?}",
            app.error,
            app.reports
        );
        // Every kind of job keeps the computer awake, and says so once.
        let log = &app.progress.log;
        let said = log.iter().filter(|l| *l == "Keep this computer on.");
        assert_eq!(said.count(), 1, "{log:?}");
    }

    /// The lines about what phonehop cannot read from an Android phone.
    fn of_android(lines: Vec<String>) -> Vec<String> {
        let words = [
            "RCS",
            "SD card",
            "work profile",
            "Secure Folder",
            "nothing that Android",
        ];
        let about = |l: &String| words.iter().any(|w| l.contains(w));
        lines.into_iter().filter(about).collect()
    }

    /// A backup of OLD without Music, with the password `pw`; its folder.
    fn back_up(phones: &Fakes, w: &Worker, dir: &Path) -> std::path::PathBuf {
        let mut app = App::new(phones.list().unwrap(), dir.join("backups"));
        drive(&mut app, w, &["\n\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        assert_eq!(folder_names(&app), [CHAT, "DCIM", "Music"]);
        let off = folders_off(&app, &["Music"]);
        drive(&mut app, w, &[&format!("{off}\npw\npw\n\n")]);
        all_fine(&app);
        assert!(done(&app, "photos:DCIM") && done(&app, "appmedia:com.example.chat"));
        assert!(!done(&app, "files:Music"), "{:#?}", app.reports);
        let made = std::fs::read_dir(dir.join("backups")).unwrap().next();
        made.unwrap().unwrap().path()
    }

    #[test]
    fn files_of_sms_backup_and_restore_are_offered() {
        let tmp = tempfile::tempdir().unwrap();
        phonehop_core::sms_backup::made_up::write(tmp.path(), 2, 1).unwrap();
        let (phones, stop) = (old_and_new(), Mutex::default());
        let w = worker(&phones, tmp.path(), &stop);
        let mut spec = Spec::new(Kind::Restore, tmp.path().join("out"));
        (spec.phone, spec.backup) = ("NEW".into(), tmp.path().into());
        let offer = w.offer_restore(&spec).ok().unwrap();
        let can = offer
            .rows
            .iter()
            .filter(|r| r.state.availability.reason().is_none());
        let can = can.map(|r| r.note.as_str());
        assert_eq!(can.collect::<Vec<_>>(), ["3 messages", "2 calls"]);
        spec.kind = Kind::Export;
        let offer = w.offer_export(&spec).ok().unwrap();
        let rows = offer.rows.iter().map(|r| r.note.as_str());
        assert_eq!(rows.collect::<Vec<_>>(), ["2 calls", "3 messages"]);
        assert!(
            offer.from_elsewhere && offer.stays.is_empty(),
            "{:?}",
            offer.stays
        );
    }

    /// No phone is read, so nothing is said about what phonehop leaves on one.
    #[test]
    fn restores_and_exports_files_of_sms_backup_and_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let (phones, stop) = (old_and_new(), Mutex::default());
        let w = worker(&phones, tmp.path(), &stop);
        let files = tmp.path().join("SMSBackupRestore");
        std::fs::create_dir(&files).unwrap();
        phonehop_core::sms_backup::made_up::write(&files, 3, 2).unwrap();
        let none: [String; 0] = [];
        let on = |app: &App| -> Vec<CategoryId> {
            let on = app.offer.rows.iter().filter(|r| r.on);
            on.map(|r| r.state.category).collect()
        };

        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        keys(&mut app, "v\nv\n");
        assert_eq!(
            crate::flow::words::title(&app),
            "Folder or file of the backup to restore"
        );
        type_in(&mut app, files.to_str().unwrap());
        drive(&mut app, &w, &["\n"]);
        let what = Screen::Choose(Tab::What);
        assert_eq!(app.screen, what, "no password: {:?}", app.error);
        assert_eq!(on(&app), [CategoryId::Messages, CategoryId::Calls]);
        drive(&mut app, &w, &["\n"]);
        assert_eq!(app.screen, Screen::Confirm);
        assert_eq!(of_android(app.confirm_lines()), none);
        drive(&mut app, &w, &["\n"]);
        all_fine(&app);
        assert_eq!(of_android(app.summary()), none);
        assert!(done(&app, "messages") && done(&app, "calls"));
        let there = phones.0[1].phone_data();
        assert_eq!((there.sms.len(), there.calls.len()), (3, 3));

        let one = files.join("sms-20260101020000.xml");
        let mut app = App::new(Vec::new(), tmp.path().join("exports"));
        keys(&mut app, "vvv\n");
        assert_eq!(
            crate::flow::words::title(&app),
            "Folder or file of the backup to export"
        );
        type_in(&mut app, one.to_str().unwrap());
        drive(&mut app, &w, &["\n", "\n"]);
        assert_eq!(on(&app), [CategoryId::Messages]);
        let lines = app.confirm_lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("None of these files has calls")),
            "{lines:?}"
        );
        assert_eq!(of_android(lines), none);
        drive(&mut app, &w, &["\n"]);
        all_fine(&app);
        assert_eq!(of_android(app.summary()), none);
        assert!(done(&app, "messages"));
    }

    /// Files of many GB are read whole before there is anything to pick from.
    #[test]
    fn a_stop_ends_the_reading_of_a_backup() {
        let tmp = tempfile::tempdir().unwrap();
        phonehop_core::sms_backup::made_up::write(tmp.path(), 2, 1).unwrap();
        let (phones, stop) = (old_and_new(), Mutex::default());
        let w = worker(&phones, tmp.path(), &stop);
        for kind in [Kind::Restore, Kind::Export] {
            let mut spec = Spec::new(kind, tmp.path().join("out"));
            (spec.phone, spec.backup) = ("NEW".into(), tmp.path().into());
            let (commands, _inbox) = channel();
            // The stop of an earlier reading is not one of this.
            stop.lock().unwrap().stop();
            pass_on(Command::Load(Box::new(spec.clone())), &commands, &stop);
            assert!(w.load(&spec).is_ok(), "{kind:?}");
            pass_on(Command::Stop, &commands, &stop);
            assert!(w.load(&spec).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn backs_up_without_the_folder_switched_off() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        assert!(back_up(&phones, &w, tmp.path()).is_dir());
    }

    /// Contacts for an account wait for a yes on Confirm; the counts are on the rows.
    #[test]
    fn moves_contacts_to_an_account_after_a_yes_only() {
        for agrees in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let mut phones = old_and_new();
            let ada = r#"{"contacts": [[{"account_type": null, "data": []}, []]],
                "sms": [{"address": "110", "date": 1, "type": 1, "body": "hi"}]}"#;
            phones.0[0].set_phone_data(serde_json::from_str(ada).unwrap());
            phones.0[1] = FakeDevice::android(36).with_serial("NEW");
            phones.0[1].sends_contacts_to_google();
            let stop = Mutex::default();
            let w = worker(&phones, tmp.path(), &stop);
            let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
            drive(&mut app, &w, &["vv\n\n"]);
            assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
            let note = |c: CategoryId| {
                let row = app.offer.rows.iter().find(|r| r.state.category == c);
                row.map(|r| r.note.clone()).unwrap_or_default()
            };
            assert_eq!(note(CategoryId::Contacts), "1 contact");
            assert_eq!(note(CategoryId::Messages), "1 message");
            assert_eq!(note(CategoryId::Calls), "0 calls");
            // Play Protect is the first consent, the contacts are the second.
            let agree = if agrees { "\nv \n" } else { "\n\n" };
            drive(&mut app, &w, &[agree]);
            assert_eq!(app.screen, Screen::Done, "{:?}", app.error);
            assert_eq!(done(&app, "contacts"), agrees, "{:#?}", app.reports);
            assert!(done(&app, "messages"));
            // Leaving the consent off is a choice, not a failure.
            all_fine(&app);
            let there = phones.0[1].phone_data();
            assert_eq!(there.contacts.len(), usize::from(agrees));
            assert_eq!(there.sms.len(), 1);
        }
    }

    #[test]
    fn restores_a_backup_that_needs_its_password() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let made = back_up(&phones, &w, tmp.path());
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        keys(&mut app, "v\nv\n");
        assert_eq!(app.screen, Screen::Text(Ask::BackupPath));
        type_in(&mut app, &made.display().to_string());
        drive(&mut app, &w, &["\n"]);
        assert_eq!(
            app.screen,
            Screen::Text(Ask::OpenPassword),
            "{:?}",
            app.error
        );
        drive(&mut app, &w, &["nope\n"]);
        assert!(app.error.as_deref().unwrap().contains("Wrong password"));
        drive(&mut app, &w, &["pw\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        assert_eq!(
            folder_names(&app),
            [CHAT, "DCIM"],
            "Music is not in the backup"
        );
        assert!(app.offer.warnings.is_empty(), "{:?}", app.offer.warnings);
        let off = folders_off(&app, &[CHAT]);
        drive(&mut app, &w, &[&format!("{off}\n\n")]);
        all_fine(&app);
        let new = &phones.0[1];
        assert!(new.exists(&format!("{R}/DCIM/a.jpg")));
        assert!(!new.exists(&format!("{R}/{CHAT}")));
        assert_eq!(new.apps().len(), 1);
    }

    /// Its password is the one for local backups, and hidden photos are a tick.
    #[test]
    fn restores_and_exports_the_backup_of_an_iphone() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let made = tmp.path().join("iphone");
        std::fs::create_dir(&made).unwrap();
        iphone(3, 0).password(Some("pw")).write(&made);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        keys(&mut app, "v\nv\n");
        type_in(&mut app, made.to_str().unwrap());
        drive(&mut app, &w, &["\n"]);
        assert_eq!(app.screen, Screen::Text(Ask::OpenPassword));
        assert!(crate::flow::words::title(&app).contains("Encrypt local backup"));
        drive(&mut app, &w, &["nope\n"]);
        assert!(app.error.as_deref().unwrap().contains("not the passcode"));
        drive(&mut app, &w, &["pw\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        assert_eq!(folder_names(&app), ["DCIM"]);
        let notes = &app.offer.notes;
        assert!(
            notes.iter().any(|n| n.contains("Hidden album")),
            "{notes:?}"
        );
        assert_eq!(app.options(), [Opt::Overwrite, Opt::HiddenPhotos]);
        let left_out = |app: &App| {
            let lines = app.confirm_lines();
            let hidden: Vec<_> = lines.iter().filter(|l| l.contains("Hidden")).collect();
            assert_eq!(hidden.len(), 1, "{lines:?}");
            hidden[0].contains("left out")
        };
        assert!(left_out(&app));
        app.set_option(Opt::HiddenPhotos, true);
        assert!(!left_out(&app), "Confirm says what will happen");
        // What only an Android phone has is not missing here.
        let none: [String; 0] = [];
        assert_eq!(of_android(app.confirm_lines()), none);
        // All of it comes, so nothing stands below such a heading.
        let heading = |lines: Vec<String>| lines.iter().any(|l| l.starts_with("Not "));
        assert!(!heading(app.confirm_lines()), "{:#?}", app.confirm_lines());
        assert_ne!(app.confirm_lines().last().unwrap(), "");
        drive(&mut app, &w, &["\n\n"]);
        all_fine(&app);
        assert_eq!(of_android(app.summary()), none);
        assert!(!heading(app.summary()), "{:#?}", app.summary());
        assert_ne!(app.summary().last().unwrap(), "");
        assert!(done(&app, "contacts") && done(&app, "calls") && done(&app, "calendar"));
        assert!(done(&app, "messages"));
        let new = &phones.0[1];
        assert!(new.exists(&format!("{R}/DCIM/100APPLE/IMG_0001.PNG")));
        assert!(new.exists(&format!("{R}/Pictures/iPhone hidden/100APPLE/IMG_0004.PNG")));

        let mut app = App::new(Vec::new(), tmp.path().join("exports"));
        keys(&mut app, "vvv\n");
        type_in(&mut app, made.to_str().unwrap());
        drive(&mut app, &w, &["\n", "pw\n"]);
        assert_eq!(app.options(), [Opt::SaveTo, Opt::HiddenPhotos]);
        assert_eq!(of_android(app.confirm_lines()), none);
        app.set_option(Opt::HiddenPhotos, true);
        assert!(!heading(app.confirm_lines()), "{:#?}", app.confirm_lines());
        drive(&mut app, &w, &["\n\n"]);
        all_fine(&app);
        assert_eq!(of_android(app.summary()), none);
        assert!(!heading(app.summary()), "{:#?}", app.summary());
        let folder = app.exported_to.clone().unwrap();
        assert!(Path::new(&folder).join("Calls.html").is_file(), "{folder}");
        assert!(Path::new(&folder).join("Messages/index.html").is_file());
    }

    /// Who moves the SIM first gets no texts from other iPhones. So it stands where people decide
    /// and where they read what is left to do, but only when messages come.
    #[test]
    fn a_restore_of_messages_says_to_turn_off_imessage_before_and_after() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let made = tmp.path().join("iphone");
        std::fs::create_dir(&made).unwrap();
        iphone(2, 0).write(&made);
        let at = |lines: &[String]| {
            let of = |l: &String| l.contains("turn off iMessage") && l.contains("SIM");
            assert!(lines.iter().filter(|l| of(l)).count() < 2, "{lines:#?}");
            lines.iter().position(of)
        };
        for with_messages in [true, false] {
            let mut app = App::new(phones.list().unwrap(), tmp.path().join("out"));
            keys(&mut app, "v\nv\n");
            type_in(&mut app, made.to_str().unwrap());
            drive(&mut app, &w, &["\n"]);
            let is_messages = |r: &Row| r.state.category == CategoryId::Messages;
            let row = app.offer.rows.iter().position(is_messages).unwrap();
            app.pick_row(row, with_messages);
            drive(&mut app, &w, &["\n"]);
            assert_eq!(app.screen, Screen::Confirm);
            // Right after the warnings, in sight in a small window too.
            let warnings = app.offer.warnings.len();
            assert_eq!(at(&app.confirm_lines()), with_messages.then_some(warnings));
            drive(&mut app, &w, &["\n"]);
            all_fine(&app);
            let lines = app.summary();
            let now = lines.iter().position(|l| l == "What to do now:");
            assert_eq!(at(&lines).is_some(), with_messages, "{lines:#?}");
            assert!(!with_messages || at(&lines) > now, "{lines:#?}");
        }

        let mut app = App::new(Vec::new(), tmp.path().join("exports"));
        keys(&mut app, "vvv\n");
        type_in(&mut app, made.to_str().unwrap());
        drive(&mut app, &w, &["\n", "\n"]);
        assert_eq!(at(&app.confirm_lines()), None, "nothing goes to a phone");
    }

    /// A made-up iPhone whose photos all have these values of `ZHIDDEN` and `ZCLOUDLOCALSTATE`.
    fn iphone_with_photos(dir: &Path, hidden: u8, in_icloud: u8) -> String {
        std::fs::create_dir(dir).unwrap();
        let sql = format!(
            "CREATE TABLE ZASSET (ZDIRECTORY, ZFILENAME, ZHIDDEN, ZCLOUDLOCALSTATE);
             INSERT INTO ZASSET VALUES ('DCIM/100APPLE', 'IMG_000{}.PNG', {hidden}, {in_icloud});",
            // The second one has no file.
            if in_icloud == 0 { 1 } else { 9 }
        );
        let library = "Media/PhotoData/Photos.sqlite";
        let made = iphone(3, 0).database(phonehop_core::iphone::CAMERA_ROLL, library, &sql);
        made.write(dir);
        dir.to_str().unwrap().into()
    }

    /// Then the row of the photos and the choice for the Hidden album are one tick: off at first,
    /// and each brings the photos.
    #[test]
    fn hidden_photos_can_be_chosen_when_there_are_no_others() {
        for (kind, by_row) in [("v\nv\n", true), ("vvv\n", true), ("vvv\n", false)] {
            let tmp = tempfile::tempdir().unwrap();
            let phones = old_and_new();
            let stop = Mutex::default();
            let w = worker(&phones, tmp.path(), &stop);
            let made = iphone_with_photos(&tmp.path().join("iphone"), 1, 0);
            let mut app = App::new(phones.list().unwrap(), tmp.path().join("out"));
            keys(&mut app, kind);
            type_in(&mut app, &made);
            drive(&mut app, &w, &["\n"]);
            assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
            assert!(app.options().contains(&Opt::HiddenPhotos));
            let rows = &app.offer.rows;
            let at = rows
                .iter()
                .position(|r| r.state.category == CategoryId::Photos);
            let at = at.expect("the photos have a row");
            assert!(!app.offer.rows[at].on, "nobody chose them yet");
            assert!(app.offer.rows[at].note.contains("Hidden album"));
            let why =
                "Photos & videos: The only photos in this iPhone backup are in the Hidden album";
            let stays = |app: &App| app.confirm_lines().iter().any(|l| l.starts_with(why));
            assert!(stays(&app), "{:#?}", app.confirm_lines());

            if by_row {
                keys(&mut app, &("v".repeat(at) + " "));
            } else {
                app.set_option(Opt::HiddenPhotos, true);
            }
            assert_eq!(app.error, None, "it is not locked");
            assert!(app.offer.rows[at].on && app.spec.hidden_photos && !stays(&app));
            drive(&mut app, &w, &["\n\n"]);
            all_fine(&app);
            let photo = "Pictures/iPhone hidden/100APPLE/IMG_0001.PNG";
            let there = match app.exported_to.clone() {
                Some(folder) => Path::new(&folder)
                    .join("Photos/Pictures/iPhone hidden/100APPLE")
                    .is_dir(),
                None => phones.0[1].exists(&format!("{R}/{photo}")),
            };
            assert!(there, "{:#?}", app.reports);
        }
    }

    /// Left alone, the job goes on without them, and an export still says all that stays.
    #[test]
    fn hidden_photos_that_nobody_chose_are_no_choice_among_the_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        // One contact and one hidden photo: no messages, calls or calendars.
        let dir = tmp.path().join("iphone");
        std::fs::create_dir(&dir).unwrap();
        let contacts = "CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY, First TEXT); CREATE TABLE ABMultiValue (x); INSERT INTO ABPerson VALUES (1, 'Ana');";
        let photos = "CREATE TABLE ZASSET (ZDIRECTORY, ZFILENAME, ZHIDDEN); INSERT INTO ZASSET VALUES ('DCIM/100APPLE', 'IMG_0001.PNG', 1);";
        let rolls = phonehop_core::iphone::CAMERA_ROLL;
        phonehop_core::iphone::test_backup::TestBackup::new()
            .database(
                phonehop_core::iphone::HOME,
                "Library/AddressBook/AddressBook.sqlitedb",
                contacts,
            )
            .database(rolls, "Media/PhotoData/Photos.sqlite", photos)
            .file(rolls, "Media/DCIM/100APPLE/IMG_0001.PNG", b"png", 1)
            .write(&dir);
        let mut app = App::new(Vec::new(), tmp.path().join("out"));
        keys(&mut app, "vvv\n");
        type_in(&mut app, dir.to_str().unwrap());
        drive(&mut app, &w, &["\n"]);
        // Back and forth is as never.
        app.set_option(Opt::HiddenPhotos, true);
        app.set_option(Opt::HiddenPhotos, false);
        drive(&mut app, &w, &["\n\n"]);
        all_fine(&app);
        let readme = Path::new(&app.exported_to.clone().unwrap()).join("README.txt");
        let readme = std::fs::read_to_string(readme).unwrap();
        for part in [
            "photos: The only photos",
            "messages: ",
            "1 photo in the Hidden album",
        ] {
            assert!(readme.contains(part), "{part}: {readme}");
        }
    }

    #[test]
    fn photos_that_are_only_in_icloud_are_told_before_and_after() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let made = iphone_with_photos(&tmp.path().join("iphone"), 0, 1);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("out"));
        keys(&mut app, "v\nv\n");
        type_in(&mut app, &made);
        drive(&mut app, &w, &["\n", "\n"]);
        let tells = |lines: &[String], what: &str| lines.iter().any(|l| l.contains(what));
        assert!(tells(&app.confirm_lines(), "Download and Keep Originals"));
        drive(&mut app, &w, &["\n"]);
        all_fine(&app);
        let why = "Photos & videos: Not in this iPhone backup: the photos are only in iCloud";
        assert!(tells(&app.summary(), why), "{:#?}", app.summary());
    }

    /// Nothing but photos in iCloud: the way to get them is all that helps.
    #[test]
    fn a_backup_with_nothing_to_export_tells_about_its_photos() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let dir = tmp.path().join("iphone");
        std::fs::create_dir(&dir).unwrap();
        let sql = "CREATE TABLE ZASSET (ZDIRECTORY, ZFILENAME, ZCLOUDLOCALSTATE); INSERT INTO ZASSET VALUES ('DCIM/100APPLE', 'a.jpg', 1);";
        phonehop_core::iphone::test_backup::TestBackup::new()
            .database(
                phonehop_core::iphone::CAMERA_ROLL,
                "Media/PhotoData/Photos.sqlite",
                sql,
            )
            .write(&dir);
        let mut app = App::new(Vec::new(), tmp.path().join("out"));
        keys(&mut app, "vvv\n");
        type_in(&mut app, dir.to_str().unwrap());
        drive(&mut app, &w, &["\n"]);
        let error = app.error.clone().unwrap();
        assert!(error.contains("Download and Keep Originals"), "{error}");
    }

    /// Up to 0.2.1 a backup took the first line of a password file as it was, with the byte
    /// order mark that Notepad puts in front. The typed password opens it, as with
    /// `phonehop restore`, and the restore then uses the reading that opened it.
    #[test]
    fn restores_a_backup_whose_password_has_a_byte_order_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let mut job = BackupJob::new(&phones.0[0], tmp.path().join("backups"));
        job.only = Some(vec![CategoryId::Photos]);
        job.password = Some(Password::new("\u{feff}pw"));
        job.work_factor = Some(1);
        job.journal = w.journal.clone();
        let (made, _) = run_backup(job, &mut |_: &Event| {}).unwrap();

        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        keys(&mut app, "v\nv\n");
        type_in(&mut app, &made.display().to_string());
        drive(&mut app, &w, &["\n"]);
        assert_eq!(app.screen, Screen::Text(Ask::OpenPassword));
        drive(&mut app, &w, &["pw\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        drive(&mut app, &w, &["\n\n"]);
        all_fine(&app);
        assert!(phones.0[1].exists(&format!("{R}/DCIM/a.jpg")));
    }

    /// As the question of `phonehop restore`: somebody may have replaced a backup made with a
    /// password, and nobody should wipe the old phone after restoring half a backup.
    #[test]
    fn a_restore_warns_of_a_backup_without_a_password_that_lacks_something() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let lost = &phones.0[0];
        lost.disconnect_next_stream(9);
        lost.stay_gone();
        let mut job = BackupJob::new(lost, tmp.path().join("backups"));
        job.only = Some(vec![CategoryId::Photos, CategoryId::Files]);
        job.reconnect_timeout = std::time::Duration::from_millis(10);
        job.journal = w.journal.clone();
        let (made, report) = run_backup(job, &mut |_: &Event| {}).unwrap();
        assert!(report.stopped.is_some(), "{report:#?}");

        let new = FakeDevice::android(34).with_serial("NEW");
        let phones = Fakes(vec![new]);
        let w = worker(&phones, tmp.path(), &stop);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        keys(&mut app, "v\n\n");
        type_in(&mut app, &made.display().to_string());
        drive(&mut app, &w, &["\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        assert_eq!(
            app.offer.warnings,
            [
                "This backup is NOT encrypted.",
                "This backup is incomplete: it stopped before it finished. \
                 Not in it: photos:DCIM, files:Music.",
            ]
        );
    }

    #[test]
    fn moves_to_the_new_phone_without_the_folders_switched_off() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        assert_eq!(
            (app.spec.phone.as_str(), app.spec.new_phone.as_str()),
            ("OLD", "NEW")
        );
        let off = folders_off(&app, &["Music", CHAT]);
        drive(&mut app, &w, &[&format!("{off}\n\n")]);
        all_fine(&app);
        let new = &phones.0[1];
        assert!(new.exists(&format!("{R}/DCIM/a.jpg")));
        assert!(!new.exists(&format!("{R}/Music")));
        assert!(!new.exists(&format!("{R}/{CHAT}")));
        assert_eq!(new.apps().len(), 1);
    }

    /// The running screen says what the new phone does at the end, and a gallery that is
    /// still busy after the limit is a note on the Done screen, not a failure.
    #[test]
    fn a_move_says_that_the_new_phone_adds_the_files_to_its_gallery() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        phones.0[1].media_scan_never_answers();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        drive(&mut app, &w, &["\n\n"]);
        all_fine(&app);
        let log = &app.progress.log;
        let said = "The new phone is adding the moved files to its gallery.";
        assert!(log.iter().any(|l| l.starts_with(said)), "{log:#?}");
        let scan = app.reports.iter().flat_map(|r| &r.items);
        let scan: Vec<_> = scan.filter(|i| i.item == "media-scan").collect();
        assert!(matches!(scan[0].outcome, Outcome::Done { .. }), "{scan:?}");
        assert!(
            scan[0].warnings[0].contains("restart of the new phone"),
            "{scan:?}"
        );
    }

    /// A name in an error may hold a line break, which is then shown. Those of adb are none.
    #[test]
    fn what_adb_says_on_several_lines_is_one_line() {
        let said = "* daemon not running\r\n\r\nerror: cannot connect\r\n";
        assert_eq!(
            text(Error::AdbFailed(said.into())),
            "adb failed: * daemon not running error: cannot connect"
        );
        let named = Error::UnsafePath("a\nb".into());
        assert!(text(named).contains("a\nb"));
    }

    /// The Confirm screen's ticks are a person's answers: one left off is a no, which skips
    /// those items with exit code 0 even when they were picked. Only nobody's answer fails
    /// them (`phonehop restore --only appdata` without a terminal or `--yes`).
    #[test]
    fn a_consent_left_off_on_confirm_is_a_no() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        for (kind, on) in [
            (Kind::Restore, false),
            (Kind::Transfer, false),
            (Kind::Restore, true),
        ] {
            let mut s = Spec::new(kind, tmp.path().to_path_buf());
            s.only = vec![CategoryId::AppData, CategoryId::DeviceId];
            (s.replace_app_data, s.restart_for_device_id) = (on, on);
            let j = w.restore_job(&phones.0[1], tmp.path().join("b"), &s, &StopFlag::default());
            let answers = (j.confirm_app_data, j.confirm_device_id);
            assert_eq!(answers, (Some(on), Some(on)), "{kind:?}");
        }
    }

    /// A folder switched off is left out by name: a `*` or `?` in it is no wildcard. The new phone
    /// refuses both characters, so these folders have another name there.
    #[test]
    fn a_folder_switched_off_leaves_out_itself_alone() {
        for off in ["Mus*", "Musi?"] {
            let tmp = tempfile::tempdir().unwrap();
            let phones = old_and_new();
            for name in ["Mus*", "Musi?"] {
                phones.0[0].put_file(&format!("{R}/{name}/x.mp3"), b"mp3", 100);
            }
            let stop = Mutex::default();
            let w = worker(&phones, tmp.path(), &stop);
            let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
            drive(&mut app, &w, &["vv\n\n"]);
            let keys = folders_off(&app, &[off]);
            drive(&mut app, &w, &[&format!("{keys}\n\n")]);
            all_fine(&app);
            let new = &phones.0[1];
            for (name, there) in [
                ("Mus*", "Mus_-643FD96D/x.mp3"),
                ("Musi?", "Musi_-056A2553/x.mp3"),
                ("Music", "Music/m.mp3"),
            ] {
                let there = new.exists(&format!("{R}/{there}"));
                assert_eq!(there, name != off, "{off} off: {name}");
            }
        }
    }

    /// A restarted old phone that is still locked shows none of its files: the offer of a move
    /// waits for it, as the move does, and gives up the same way.
    #[test]
    fn a_move_offer_waits_for_a_locked_phone() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        phones.0[0].unlocks_itself_after(2);
        let stop = Mutex::default();
        let mut w = worker(&phones, tmp.path(), &stop);
        w.reconnect_timeout = std::time::Duration::from_secs(5);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        let photos = app
            .offer
            .rows
            .iter()
            .find(|r| r.state.category == CategoryId::Photos);
        assert_eq!(photos.unwrap().note, "1.0 KB");

        // Nobody unlocks it.
        let phones = old_and_new();
        phones.0[0].lock();
        let mut w = worker(&phones, tmp.path(), &stop);
        w.reconnect_timeout = std::time::Duration::from_millis(50);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        assert_eq!(app.screen, Screen::Home);
        let error = app.flow.error.unwrap_or_default();
        assert!(
            error.contains("locked") && error.contains("unlock it"),
            "{error}"
        );
    }

    /// A phone that does not say whether it is locked: the offer's wait gives it its time
    /// once, and Confirm says that phonehop goes by its storage. The move, or the kept copy's
    /// backup and restore, take that as known: no second wait, no second note.
    #[test]
    fn a_phone_that_does_not_say_its_lock_state_is_waited_for_once() {
        for (odd, phone) in [(0, "old phone"), (1, "new phone")] {
            for keep_copy in [false, true] {
                let tmp = tempfile::tempdir().unwrap();
                let phones = old_and_new();
                let dev = &phones.0[odd];
                dev.put_file(&format!("{R}/Download/x"), b"x", 1); // the user's folders
                dev.is_unclear_about_its_user(u32::MAX, 0, "ODD_STATE", "");
                let stop = Mutex::default();
                let mut w = worker(&phones, tmp.path(), &stop);
                w.reconnect_timeout = std::time::Duration::from_millis(300);
                let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
                drive(&mut app, &w, &["vv\n\n"]);
                assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
                let note = format!("phonehop could not read the {phone}'s lock state");
                let noted = app.offer.notes.iter().filter(|w| w.starts_with(&note));
                assert_eq!(noted.count(), 1, "{:?}", app.offer.notes);
                let looks = || {
                    let log = dev.log().into_iter();
                    log.filter(|c| c.contains("get-started-user-state")).count()
                };
                let before = looks();
                let keys = if keep_copy {
                    "a\t\t\t \npw\npw\n\n"
                } else {
                    "\n\n"
                };
                drive(&mut app, &w, &[keys]);
                all_fine(&app);
                assert_eq!(app.reports.len(), 1 + usize::from(keep_copy));
                // A full wait asks about 80 times.
                let case = format!("{phone}, keep_copy {keep_copy}");
                assert!(looks() - before < 30, "{case}: {} looks", looks() - before);
                let log = &app.progress.log;
                let again = log.iter().filter(|l| l.contains("lock state"));
                assert_eq!(again.count(), 0, "{case}: {log:#?}");
            }
        }
    }

    /// On Confirm the move's lines (leave the computer on, keep the old phone) come before the
    /// lock-state notes, so a small window shows them; the notes ask for nothing, so they are
    /// not shown like errors.
    #[test]
    fn on_confirm_the_lock_state_notes_come_after_the_moves_warnings() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        for dev in &phones.0 {
            dev.put_file(&format!("{R}/Download/x"), b"x", 1);
            dev.is_unclear_about_its_user(u32::MAX, 0, "ODD_STATE", "");
        }
        let stop = Mutex::default();
        let mut w = worker(&phones, tmp.path(), &stop);
        w.reconnect_timeout = std::time::Duration::from_millis(300);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        let lines = app.confirm_lines();
        let at = |text: &str| {
            let found = lines.iter().position(|l| l.starts_with(text));
            found.unwrap_or_else(|| panic!("{text}: {lines:#?}"))
        };
        let notes = [
            at("phonehop could not read the old phone"),
            at("phonehop could not read the new phone"),
        ];
        for line in ["Leave the computer on", "Keep the old phone"] {
            assert!(notes.iter().all(|n| at(line) < *n), "{lines:#?}");
        }
        // The first lines of the offer's warnings are shown like errors.
        assert!(
            notes.iter().all(|n| *n >= app.offer.warnings.len()),
            "{lines:#?}"
        );
    }

    #[test]
    fn a_move_that_keeps_a_copy_backs_up_then_restores() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        let off = folders_off(&app, &["Music"]);
        // Options: keep a copy, which asks for its password.
        drive(&mut app, &w, &[&format!("{off}\t \npw\npw\n\n")]);
        all_fine(&app);
        assert_eq!(app.reports.len(), 2, "{:#?}", app.reports);
        assert!(app.saved_in.is_some());
        let new = &phones.0[1];
        assert!(new.exists(&format!("{R}/DCIM/a.jpg")));
        assert!(!new.exists(&format!("{R}/Music")));
    }

    #[test]
    fn a_folder_that_is_no_backup_is_said_on_the_home_screen() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let mut app = App::new(phones.list().unwrap(), tmp.path().into());
        keys(&mut app, "v\n\n");
        type_in(&mut app, "/nowhere/at/all");
        drive(&mut app, &w, &["\n"]);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.error.as_deref().unwrap().contains("/nowhere/at/all"));
    }

    #[test]
    fn stop_reaches_the_running_job() {
        let tmp = tempfile::tempdir().unwrap();
        let phones = old_and_new();
        let stop = Mutex::default();
        let w = worker(&phones, tmp.path(), &stop);
        let mut app = App::new(phones.list().unwrap(), tmp.path().join("backups"));
        drive(&mut app, &w, &["vv\n\n"]);
        keys(&mut app, "\n");
        assert_eq!(app.screen, Screen::Confirm);
        let reports = w
            .start(&app.spec, &mut |e: &Event| {
                if matches!(e, Event::ItemStarted { item, .. } if item.starts_with("apps:")) {
                    w.stop.lock().unwrap().stop();
                }
            })
            .unwrap();
        assert_eq!(reports[0].stopped.as_deref(), Some("stopped by you"));
        assert!(!phones.0[1].exists(&format!("{R}/DCIM/a.jpg")));
    }

    #[test]
    fn exports_a_backup_with_its_password() {
        let tmp = tempfile::tempdir().unwrap();
        let (phones, stop) = (old_and_new(), Mutex::new(StopFlag::default()));
        let w = worker(&phones, tmp.path(), &stop);
        let backup = back_up(&phones, &w, tmp.path());
        let mut app = App::new(Vec::new(), tmp.path().join("exports"));
        keys(&mut app, "vvv\n");
        type_in(&mut app, backup.to_str().unwrap());
        drive(&mut app, &w, &["\n"]);
        assert_eq!(app.screen, Screen::Text(Ask::OpenPassword));
        drive(&mut app, &w, &["no\n"]);
        assert_eq!(app.error.as_deref(), Some("Wrong password. Try again."));
        drive(&mut app, &w, &["pw\n"]);
        assert_eq!(app.screen, Screen::Choose(Tab::What), "{:?}", app.error);
        assert!(
            app.offer.stays.iter().any(|s| s.starts_with("Apps")),
            "{:?}",
            app.offer
        );
        drive(&mut app, &w, &["\n\n"]);
        all_fine(&app);
        let folder = app.exported_to.clone().unwrap();
        assert!(Path::new(&folder).join("README.txt").is_file(), "{folder}");
    }

    /// Everything that can be exported is ticked: the README.txt then says what stays in the
    /// backup, as after `phonehop export`, and Done says it once. With a row off it is an
    /// export of what was picked, as with `--only`.
    #[test]
    fn an_export_of_everything_says_what_stays_in_the_backup() {
        let stays = "only a phone can use this, so it stays in the backup";
        let tmp = tempfile::tempdir().unwrap();
        let (phones, stop) = (old_and_new(), Mutex::default());
        let w = worker(&phones, tmp.path(), &stop);
        let backup = back_up(&phones, &w, tmp.path());
        for (row_off, in_readme) in [("", true), (" ", false)] {
            let mut app = App::new(Vec::new(), tmp.path().join("exports"));
            keys(&mut app, "vvv\n");
            type_in(&mut app, backup.to_str().unwrap());
            drive(&mut app, &w, &["\n", "pw\n", row_off, "\n\n"]);
            all_fine(&app);
            let folder = app.exported_to.clone().unwrap();
            let readme = std::fs::read_to_string(Path::new(&folder).join("README.txt")).unwrap();
            let line = format!("- apps: {stays}\n");
            assert_eq!(readme.contains(&line), in_readme, "{readme}");
            let done = app.summary();
            let about_apps = done
                .iter()
                .filter(|l| l.contains("Apps") || l.contains("apps:"));
            let about_apps: Vec<&String> = about_apps.collect();
            assert_eq!(about_apps, [&format!("Apps: {stays}")], "{done:#?}");
        }
    }

    /// Start, and Stop before the worker has begun: nothing is exported. The job after it is
    /// not stopped.
    #[test]
    fn a_stop_that_comes_before_the_job_begins_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let (phones, stop) = (old_and_new(), Mutex::default());
        let w = worker(&phones, tmp.path(), &stop);
        let mut s = Spec::new(Kind::Export, tmp.path().join("exports"));
        s.backup = back_up(&phones, &w, tmp.path());
        s.password = Some(Password::new("pw"));
        s.all_rows = true;
        for (stops, says) in [(true, Some("stopped by you")), (false, None)] {
            let (commands, inbox) = channel();
            let (out, answers) = channel();
            pass_on(Command::Start(Box::new(s.clone())), &commands, &stop);
            if stops {
                pass_on(Command::Stop, &commands, &stop);
            }
            drop(commands);
            w.run(inbox, out);
            let Some(Message::Ended(Ok(reports))) = answers.into_iter().last() else {
                panic!("no reports");
            };
            assert_eq!(reports[0].stopped.as_deref(), says);
        }
    }

    /// Without the word the job would go on to the last file.
    #[test]
    fn stop_reaches_a_running_export() {
        let tmp = tempfile::tempdir().unwrap();
        let (phones, stop) = (old_and_new(), Mutex::default());
        let w = worker(&phones, tmp.path(), &stop);
        let mut s = Spec::new(Kind::Export, tmp.path().join("exports"));
        s.backup = back_up(&phones, &w, tmp.path());
        s.password = Some(Password::new("pw"));
        s.only = vec![CategoryId::Photos, CategoryId::AppMedia];
        let reports = w.start(&s, &mut |e: &Event| {
            if matches!(e, Event::ItemFinished { .. }) {
                w.stop.lock().unwrap().stop();
            }
        });
        let report = &reports.unwrap()[0];
        assert_eq!(report.stopped.as_deref(), Some("stopped by you"));
        assert_eq!(report.not_done().count(), 1, "{report:#?}");
    }
}

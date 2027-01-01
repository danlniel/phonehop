//! The terminal UI's keys: what each does on each screen. The state behind them, and every
//! decision, is in `flow`.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::time::Instant;

use phonehop_core::device::parse::ListedDevice;

pub use crate::flow::*;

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

pub struct App {
    pub flow: Flow,
    /// The selected line. On Confirm and Done it also scrolls the text.
    pub cursor: usize,
    /// What is typed on a `Text` screen.
    pub input: String,
    /// The list of keys is on the screen, scrolled to this line.
    pub help: Option<usize>,
    /// The window is smaller than the screen needs, which then only asks for a bigger one.
    pub small: bool,
    changed: bool,
    /// The step, the question about stopping, whether it stops, the list of keys: as last seen.
    seen: (u64, bool, bool, bool),
}

impl Deref for App {
    type Target = Flow;
    fn deref(&self) -> &Flow {
        &self.flow
    }
}

impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Flow {
        &mut self.flow
    }
}

impl App {
    pub fn new(phones: Vec<ListedDevice>, save_to: PathBuf) -> Self {
        App {
            flow: Flow::new(Face::Terminal, phones, save_to),
            cursor: 0,
            input: String::new(),
            help: None,
            small: false,
            changed: false,
            seen: (0, false, false, false),
        }
    }

    /// As `Flow::tick`. Through `DerefMut`, `a.tick(a.now + …)` would borrow `a` twice.
    pub fn tick(&mut self, now: Instant) {
        self.flow.tick(now);
    }

    /// The screen is another one since the last call: keys pressed before it was drawn are
    /// meant for the old one (a held Enter must not run through to the start).
    pub fn take_screen_change(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// After whatever may have changed the screen.
    fn follow(&mut self) {
        if self.flow.step() != self.seen.0 {
            self.cursor = 0;
            self.help = None;
            self.input = self.flow.prefill();
        }
        let f = &self.flow;
        let now = (f.step(), f.asking_stop, f.stopping, self.help.is_some());
        self.changed |= now != self.seen;
        self.seen = now;
    }

    pub fn message(&mut self, m: Message) -> Option<Command> {
        let next = self.flow.message(m);
        self.follow();
        self.cursor = self.cursor.min(self.rows().saturating_sub(1));
        next
    }

    pub fn key(&mut self, key: Key) -> Option<Command> {
        let command = self.press(key);
        self.follow();
        command
    }

    fn press(&mut self, key: Key) -> Option<Command> {
        if key == Key::Interrupt {
            return self.interrupt();
        }
        if self.small {
            return self.key_in_small_window(key);
        }
        if let Some(top) = self.help {
            self.help = match key {
                Key::Up => Some(top.saturating_sub(1)),
                Key::Down => Some((top + 1).min(self.key_help().len() - 1)),
                _ => None,
            };
            return None;
        }
        if self.asking_stop {
            return match key {
                Key::Char('y' | 'Y') => self.stop(),
                Key::Char('n' | 'N') | Key::Esc => {
                    self.dont_stop();
                    None
                }
                _ => None,
            };
        }
        self.error = None;
        match (key, self.screen.clone()) {
            (Key::Up, _) => self.cursor = self.cursor.saturating_sub(1),
            (Key::Down, _) => {
                self.cursor = (self.cursor + 1).min(self.rows().saturating_sub(1));
            }
            (_, Screen::Text(_)) => return self.type_key(key),
            (Key::Char('?'), _) => self.help = Some(0),
            (Key::Char('q') | Key::Esc, Screen::Running) => self.ask_stop(),
            (_, Screen::Running) => {}
            (Key::Char('q'), _) => return Some(Command::Quit),
            (Key::Enter, Screen::Done) | (Key::Esc, _) => return self.back(),
            (_, Screen::Home) => return self.home(key),
            (Key::Enter, Screen::Phone { .. }) => {
                let serial = self.ready_phones().get(self.cursor)?.serial.clone();
                return self.pick_phone(&serial);
            }
            (_, Screen::Choose(tab)) => return self.choose(key, tab),
            (Key::Char(' '), Screen::Confirm) => {
                let consent = *self.consents().get(self.cursor)?;
                let on = !self.agreed(consent);
                self.agree(consent, on);
            }
            (Key::Enter, Screen::Confirm) => return self.start(),
            _ => {}
        }
        None
    }

    fn home(&mut self, key: Key) -> Option<Command> {
        match key {
            Key::Enter => match HOME[self.cursor].1 {
                None => Some(Command::Quit),
                Some(kind) => self.begin(kind),
            },
            Key::Char('r') => Some(Command::ListPhones),
            _ => None,
        }
    }

    fn type_key(&mut self, key: Key) -> Option<Command> {
        match key {
            Key::Char(c) => self.input.push(c),
            Key::Backspace => {
                self.input.pop();
            }
            Key::Esc => return self.back(),
            Key::Enter => {
                let text = std::mem::take(&mut self.input);
                return self.answer(text);
            }
            _ => {}
        }
        None
    }

    fn choose(&mut self, key: Key, tab: Tab) -> Option<Command> {
        match key {
            Key::Char('a') => {
                let more = !self.advanced;
                self.more(more);
                self.show(Tab::What);
            }
            Key::Tab => {
                let tabs = self.tabs();
                let at = tabs.iter().position(|t| *t == tab).unwrap_or(0);
                self.show(tabs[(at + 1) % tabs.len()]);
            }
            Key::Char(' ') => self.toggle(tab),
            Key::Char('n') if tab == Tab::Apps => all_or_none(&mut self.offer.apps),
            Key::Char('n') if tab == Tab::Folders => all_or_none(&mut self.offer.folders),
            Key::Left | Key::Right if tab == Tab::Options => {
                if self.options().get(self.cursor) == Some(&Opt::Level) {
                    let step = if key == Key::Left { -1 } else { 1 };
                    let level = self.spec.level + step;
                    self.set_level(level);
                }
            }
            Key::Enter => return self.go_on(),
            _ => {}
        }
        None
    }

    fn toggle(&mut self, tab: Tab) {
        let at = self.cursor;
        match tab {
            Tab::What => {
                let on = self.offer.rows.get(at).is_some_and(|r| !r.on);
                self.pick_row(at, on);
            }
            Tab::Apps | Tab::Folders => {
                let list = match tab {
                    Tab::Apps => &mut self.offer.apps,
                    _ => &mut self.offer.folders,
                };
                if let Some(p) = list.get_mut(at) {
                    p.on = !p.on;
                }
            }
            Tab::Options => {
                let Some(o) = self.options().get(at).copied() else {
                    return;
                };
                match self.option_on(o) {
                    Some(on) => self.set_option(o, !on),
                    None => self.edit(o),
                }
            }
        }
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
            Screen::Busy(_) => {
                if self.reads_a_backup() && !self.stopping {
                    v.push(("Esc", "back"));
                }
                v.push(("q", "quit"));
            }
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
            Screen::Running if self.stopping && self.spec.kind == Kind::Export => {
                "leave at once; the export is then unfinished"
            }
            Screen::Running if self.stopping => "leave at once; the next run cleans up",
            Screen::Running => "stop after this file; once more: leave at once",
            _ => "quit",
        };
        v.push(("Ctrl-C", ctrl_c));
        v
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use phonehop_core::engine::{Event, Outcome};
    use phonehop_core::model::capability::{Availability, Reason};
    use phonehop_core::model::category::{CategoryId, not_copied_in_two};

    pub use crate::flow::samples::*;

    use super::*;

    pub fn app(serials: &[&str]) -> App {
        App::new(
            serials.iter().map(|s| listed(s, "device")).collect(),
            PathBuf::from("backups"),
        )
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

    /// Files of many GB take minutes, so Esc leads back. What was read by then is not shown.
    #[test]
    fn the_reading_of_a_backup_has_a_way_back() {
        let reading = |what: &str| {
            let mut a = app(&["A"]);
            keys(&mut a, what);
            assert!(matches!(keys(&mut a, "x\n"), Some(Command::Load(_))));
            a
        };
        for what in ["v\n", "vvv\n"] {
            for answer in [Ok(offer()), Err(LoadError::Other("stopped".into()))] {
                let mut a = reading(what);
                assert!(a.key_help().contains(&("Esc", "back")));
                assert!(matches!(keys(&mut a, "<"), Some(Command::Stop)));
                assert!(keys(&mut a, "<").is_none(), "once is enough");
                let next = a.message(Message::Loaded(answer));
                assert_eq!((&a.screen, &a.error), (&Screen::Home, &None));
                // Phones may have come and gone meanwhile.
                assert!(matches!(next, Some(Command::ListPhones)), "{next:?}");
            }
            let mut a = reading(what);
            assert!(matches!(a.key(Key::Interrupt), Some(Command::Quit)));
        }
        // Only what the worker can end at once: a phone answers when it does.
        let mut a = app(&["A"]);
        keys(&mut a, "\n");
        assert!(keys(&mut a, "<").is_none());
        a.message(Message::Loaded(Ok(offer())));
        assert_eq!(a.screen, Screen::Choose(Tab::What));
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
            iphone: false,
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
            iphone: false,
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

    /// Where the calls of an old Android are said to stay, it is also said how they can come.
    #[test]
    fn an_old_phone_that_keeps_its_calls_has_another_way() {
        let says = |a: &App| {
            let lines = a.staying_behind();
            let of_the_app = |l: &&String| l.contains("SMS Backup & Restore");
            assert!(lines.iter().filter(of_the_app).count() < 2, "{lines:#?}");
            lines.last().is_some_and(|l| of_the_app(&l))
        };
        let with = |a: &mut App, why| {
            let mut o = offer();
            o.rows
                .push(row(CategoryId::Calls, Availability::Locked(why), ""));
            a.message(Message::Loaded(Ok(o)));
        };
        let mut backup = app(&["A"]);
        keys(&mut backup, "\n");
        with(&mut backup, Reason::NeedsAndroid12);
        assert!(says(&backup), "{:#?}", backup.staying_behind());
        assert!(!says(&choosing()), "nothing is kept");

        for (why, said) in [
            (Reason::OldPhoneNeedsAndroid12, true),
            (Reason::NewPhoneNeedsAndroid12, false),
            (Reason::BothPhonesNeedAndroid12, false),
        ] {
            let mut a = app(&["A", "B"]);
            keys(&mut a, "vv\n\n");
            with(&mut a, why);
            assert_eq!(says(&a), said, "{why:?}");
        }

        // The phone that is too old is the new one.
        let mut restore = app(&["A"]);
        keys(&mut restore, "v\nx\n");
        with(&mut restore, Reason::NeedsAndroid12);
        assert!(!says(&restore), "{:#?}", restore.staying_behind());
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

    /// It reads a backup and writes files: no phone, no password for what it makes.
    #[test]
    fn an_export_needs_no_phone_and_says_that_it_is_not_encrypted() {
        let mut a = app(&[]);
        assert!(keys(&mut a, "vvv\n").is_none());
        assert_eq!(a.screen, Screen::Text(Ask::BackupPath));
        let load = keys(&mut a, "b\n");
        assert!(
            matches!(&load, Some(Command::Load(s)) if s.kind == Kind::Export),
            "{load:?}"
        );
        let mut o = offer();
        o.apps.clear();
        o.folders.clear();
        o.rows.truncate(2);
        o.stays = vec!["Wi-Fi networks: these are passwords".into()];
        a.message(Message::Loaded(Ok(o)));
        assert_eq!(a.options(), [Opt::SaveTo]);
        keys(&mut a, " \n");
        assert_eq!(a.screen, Screen::Confirm, "no password is asked for");
        assert!(a.consents().is_empty());
        let lines = a.confirm_lines();
        assert!(has(&lines, crate::render::NOT_ENCRYPTED), "{lines:#?}");
        assert!(
            has(&lines, "Wi-Fi networks: these are passwords"),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.ends_with(": left out")),
            "{lines:#?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("does not copy")),
            "{lines:#?}"
        );
        let s = started(keys(&mut a, "\n"));
        assert_eq!((s.kind, s.only), (Kind::Export, vec![CategoryId::AppMedia]));
    }

    /// After an export nobody is sent to the messaging app: nothing came to a phone.
    #[test]
    fn a_finished_export_names_its_folder() {
        for (stopped, says) in [
            (false, "Exported to: out/x"),
            (true, "Unfinished export in: out/x"),
        ] {
            let mut a = app(&[]);
            a.flow.spec.kind = Kind::Export;
            let mut r = report(
                "export",
                vec![item("messages", CategoryId::Messages, done())],
            );
            r.stopped = stopped.then(|| "stopped by you".to_string());
            job(
                &mut a,
                Event::Finished {
                    report: r.clone(),
                    backup: None,
                    export: Some("out/x".into()),
                },
            );
            a.message(Message::Ended(Ok(vec![r])));
            let s = a.summary();
            assert!(s.iter().any(|l| l.starts_with(says)), "{s:#?}");
            assert!(
                !s.iter()
                    .any(|l| l.contains("What to do now") || l.contains("Run it again"))
            );
        }
    }

    /// What `Not exported` names is not said a second time, and what only the report knows is
    /// said.
    #[test]
    fn a_finished_export_says_each_thing_once() {
        let skipped = |name: &str, c, why: &str| {
            let reason = why.to_string();
            item(name, c, Outcome::Skipped { reason })
        };
        let (stays, newer) = ("only a phone can use this", "made by a newer phonehop");
        let mut a = app(&[]);
        a.flow.spec.kind = Kind::Export;
        a.offer.stays = vec![format!("Apps: {stays}")];
        let r = report(
            "export",
            vec![
                item("photos:DCIM", CategoryId::Photos, done()),
                skipped("newdata", CategoryId::Files, newer),
                skipped("apps", CategoryId::Apps, stays),
            ],
        );
        a.message(Message::Ended(Ok(vec![r])));
        assert_eq!(
            a.summary(),
            [
                "Photos & videos: 1 done, 0 skipped, 0 failed",
                "Files & downloads: 0 done, 1 skipped, 0 failed",
                "skipped newdata: made by a newer phonehop",
                "",
                "Not exported:",
                "Apps: only a phone can use this",
            ]
        );
    }

    /// Leaving a job at once leaves something to clean up on a phone. An export has no phone,
    /// and no next run finishes it: what is there of it has to go.
    #[test]
    fn leaving_an_export_at_once_promises_no_clean_up() {
        let mut a = running();
        for (kind, help) in [
            (Kind::Transfer, "leave at once; the next run cleans up"),
            (Kind::Export, "leave at once; the export is then unfinished"),
        ] {
            a.spec.kind = kind;
            a.flow.stopping = true;
            assert_eq!(a.key_help().last(), Some(&("Ctrl-C", help)));
        }
        let of = crate::flow::words::left_at_once;
        for kind in [Kind::Backup, Kind::Restore, Kind::Transfer] {
            assert_eq!(
                of(kind),
                "Stopped. Run phonehop again to finish or clean up."
            );
        }
        assert_eq!(
            of(Kind::Export),
            "Stopped. The export is unfinished: delete its folder before you try again."
        );
    }
}

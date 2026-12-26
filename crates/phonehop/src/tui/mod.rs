//! The terminal UI: `phonehop` without a command, in a terminal.

mod model;
mod view;
mod worker;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{TryRecvError, channel};
use std::time::{Duration, Instant};

use phonehop_core::device::parse::ListedDevice;
use phonehop_core::stop::StopFlag;
use phonehop_core::{Error, Result};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::cli::Cli;
use crate::fake_setup::{fake_phone, has_fake_phone, second_fake_phone};
use crate::output;
use crate::phones::{Phone, list_phones, open_phone};
use model::{App, Command, Key, Message, Screen};
use worker::{Phones, Worker};

/// While a job runs, the screen is drawn at most this often: a screen reader reads every
/// change.
const RUNNING_FRAME: Duration = Duration::from_secs(1);

/// Both ends are a terminal, and it can move the cursor.
pub fn usable() -> bool {
    std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::env::var_os("TERM").is_none_or(|t| t != "dumb")
}

/// The phones of the command line: adb's, or the tests' fake ones.
struct CliPhones<'a>(&'a Cli);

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

/// Presses, and for the arrows also repeats: a held arrow goes on through a list. Windows also
/// reports the release. Most terminals send a repeat as one more press, and only `READ_CONFIRM`
/// keeps a held Enter from starting a job. The kitty keyboard protocol does not help there: it
/// tells repeats apart, but not for Enter, unless every key comes as an escape code.
fn key(k: KeyEvent) -> Option<Key> {
    let arrow = matches!(
        k.code,
        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
    );
    match k.kind {
        KeyEventKind::Press => {}
        KeyEventKind::Repeat if arrow => {}
        _ => return None,
    }
    // Windows reports AltGr as Ctrl+Alt: with Alt it is a character to type.
    let ctrl =
        k.modifiers.contains(KeyModifiers::CONTROL) && !k.modifiers.contains(KeyModifiers::ALT);
    Some(match k.code {
        KeyCode::Char('c') if ctrl => Key::Interrupt,
        KeyCode::Char(_) if ctrl => return None,
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        _ => return None,
    })
}

/// On every way out of the screen, also an error or a panic: a job that still runs is asked to
/// stop after its current file, and the terminal is put back before phonehop waits for that.
struct Leaving<'a> {
    stop: &'a Mutex<StopFlag>,
    put_back: &'a dyn Fn(),
    /// A job runs: say why nothing ends at once.
    job: bool,
}

impl<'a> Leaving<'a> {
    fn new(stop: &'a Mutex<StopFlag>, put_back: &'a dyn Fn()) -> Self {
        Leaving {
            stop,
            put_back,
            job: false,
        }
    }
}

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        self.stop.lock().unwrap_or_else(|e| e.into_inner()).stop();
        (self.put_back)();
        if self.job {
            output::say("The screen ended: the job stops after the current file.");
        }
    }
}

/// What the worker is doing, as far as leaving goes.
#[derive(Debug, Default)]
struct Work {
    /// Commands sent whose answer has not come: the list of phones may still be on its way
    /// when a load is asked for.
    unanswered: usize,
    /// One of them is a job, which changes phones. Listing phones and reading what they
    /// offer change nothing.
    job: bool,
}

/// How the screen ends when the user leaves.
#[derive(Debug, PartialEq, Eq)]
enum Leave {
    /// As usual.
    Now,
    /// At once, without waiting for the worker: it only reads.
    WithoutWaiting,
    /// At once, in the middle of a job: the next run cleans up.
    Hard,
}

impl Work {
    fn sent(&mut self, c: &Command) {
        self.unanswered += 1;
        self.job |= matches!(c, Command::Start(_));
    }

    /// Each command gets one answer; a job's events come before its own.
    fn got(&mut self, m: &Message) {
        match m {
            Message::Job(_) => {}
            Message::Ended(_) => {
                self.unanswered = self.unanswered.saturating_sub(1);
                self.job = false;
            }
            Message::Phones(_) | Message::Loaded(_) => {
                self.unanswered = self.unanswered.saturating_sub(1);
            }
        }
    }

    fn leave(&self) -> Leave {
        if self.job {
            Leave::Hard
        } else if self.unanswered > 0 {
            Leave::WithoutWaiting
        } else {
            Leave::Now
        }
    }
}

/// Draw now: after every change; while a job runs, also once a second for its progress.
fn redraw_due(running: bool, changed: bool, since_drawn: Duration) -> bool {
    changed || (running && since_drawn >= RUNNING_FRAME)
}

pub fn run(cli: &Cli) -> Result<i32> {
    // Before the screen is taken over: finding adb may ask to download it.
    let phones = list_phones(cli)?;
    let theme = view::Theme {
        color: std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
    };
    let stop = Mutex::new(StopFlag::default());
    let source = CliPhones(cli);
    let worker = Worker::new(&source, &stop);
    let mut app = App::new(phones, PathBuf::from("."));
    // Also puts the terminal back after a panic.
    let mut terminal = ratatui::try_init().inspect_err(|_| ratatui::restore())?;
    let result = std::thread::scope(|scope| -> std::io::Result<()> {
        let (commands, inbox) = channel();
        let (outbox, messages) = channel();
        scope.spawn(move || worker.run(inbox, outbox));
        // Dropped before `scope` waits for the worker.
        let mut leaving = Leaving::new(&stop, &ratatui::restore);
        let mut work = Work::default();
        let mut changed = true;
        let mut drawn = Instant::now();
        loop {
            let now = Instant::now();
            app.tick(now);
            leaving.job = app.screen == Screen::Running;
            if redraw_due(app.screen == Screen::Running, changed, now - drawn) {
                terminal.draw(|f| view::draw(f, &app, &theme))?;
                (drawn, changed) = (now, false);
            }
            if event::poll(Duration::from_millis(100))? {
                match event::read()? {
                    Event::Key(k) => {
                        let Some(k) = key(k) else {
                            continue;
                        };
                        app.tick(Instant::now());
                        let size = terminal.size()?;
                        app.small = view::too_small(size.width, size.height);
                        match app.key(k) {
                            Some(Command::Quit) => match work.leave() {
                                Leave::Now => return Ok(()),
                                // Leaving at once runs no `Drop`: the old phone's adb would
                                // read its folder on.
                                Leave::WithoutWaiting => {
                                    phonehop_core::device::adb::end_streams();
                                    ratatui::restore();
                                    std::process::exit(0);
                                }
                                // What the job changed on a phone is in the cleanup journal:
                                // the next run undoes it.
                                Leave::Hard => {
                                    phonehop_core::device::adb::end_streams();
                                    ratatui::restore();
                                    output::say(
                                        "Stopped. Run phonehop again to finish or clean up.",
                                    );
                                    std::process::exit(1);
                                }
                            },
                            Some(Command::Stop) => {
                                stop.lock().unwrap_or_else(|e| e.into_inner()).stop();
                            }
                            Some(c) => {
                                work.sent(&c);
                                let _ = commands.send(c);
                            }
                            None => {}
                        }
                        changed = true;
                    }
                    Event::Resize(..) => changed = true,
                    _ => {}
                }
            }
            loop {
                match messages.try_recv() {
                    Ok(m) => {
                        work.got(&m);
                        changed |= app.screen != Screen::Running;
                        app.message(m);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        return Err(std::io::Error::other("the worker of the screen ended"));
                    }
                }
            }
            if app.take_screen_change() {
                // Keys pressed before the new screen was drawn were meant for the old one.
                while event::poll(Duration::ZERO)? {
                    event::read()?;
                }
                changed = true;
            }
        }
    });
    result?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    use super::model::Key;
    use super::*;

    #[test]
    fn only_presses_become_keys() {
        let press = |code, m| key(KeyEvent::new(code, m));
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(press(KeyCode::Char('c'), ctrl), Some(Key::Interrupt));
        assert_eq!(press(KeyCode::Char('x'), ctrl), None);
        let none = KeyModifiers::NONE;
        assert_eq!(press(KeyCode::Char('c'), none), Some(Key::Char('c')));
        let shift = KeyModifiers::SHIFT;
        assert_eq!(press(KeyCode::Char('A'), shift), Some(Key::Char('A')));
        assert_eq!(press(KeyCode::Enter, none), Some(Key::Enter));
        assert_eq!(press(KeyCode::F(1), none), None);
        for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Char('q')] {
            for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
                let held = KeyEvent::new_with_kind(code, none, kind);
                assert_eq!(key(held), None, "{code:?} {kind:?}");
            }
        }
    }

    /// A held arrow goes on through a long list, also where the terminal reports it as a
    /// repeat. Its release does nothing.
    #[test]
    fn a_held_arrow_goes_on() {
        let none = KeyModifiers::NONE;
        for (code, moves) in [
            (KeyCode::Up, Key::Up),
            (KeyCode::Down, Key::Down),
            (KeyCode::Left, Key::Left),
            (KeyCode::Right, Key::Right),
        ] {
            let held = |kind| key(KeyEvent::new_with_kind(code, none, kind));
            assert_eq!(held(KeyEventKind::Press), Some(moves));
            assert_eq!(held(KeyEventKind::Repeat), Some(moves));
            assert_eq!(held(KeyEventKind::Release), None);
        }
    }

    /// Windows reports AltGr as Ctrl+Alt, with the character it types: `@`, `{`, `\` or `€`
    /// on many keyboards. It is typed, also into a password; and AltGr+C is no Ctrl-C.
    #[test]
    fn altgr_types_its_character() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        let press = |c| key(KeyEvent::new(KeyCode::Char(c), altgr));
        for c in ['@', '{', '\\', '€', 'c'] {
            assert_eq!(press(c), Some(Key::Char(c)), "{c}");
        }
    }

    /// However the screen ends, also by an error or a panic, a job still running is asked to
    /// stop after its current file, and the terminal is put back before phonehop waits for it.
    #[test]
    fn every_way_out_stops_the_job_and_puts_the_terminal_back() {
        let put_back = std::cell::Cell::new(0);
        let count = || put_back.set(put_back.get() + 1);

        let stop = Mutex::new(StopFlag::default());
        let job = stop.lock().unwrap().clone();
        drop(Leaving::new(&stop, &count));
        assert!(job.is_set());
        assert_eq!(put_back.get(), 1);

        let stop = Mutex::new(StopFlag::default());
        let job = stop.lock().unwrap().clone();
        let broke = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _leaving = Leaving::new(&stop, &count);
            panic!("the screen broke");
        }));
        assert!(broke.is_err());
        assert!(job.is_set());
        assert_eq!(put_back.get(), 2);
    }

    /// Only a job changes phones. While the screen only reads, `q` leaves at once, as on a
    /// screen that waits for nothing, and says nothing about cleaning up.
    #[test]
    fn only_a_running_job_is_left_the_hard_way() {
        use super::model::tests::{app, keys, offer};
        let mut w = Work::default();
        assert_eq!(w.leave(), Leave::Now);
        let mut a = app(&["A", "B"]);
        let load = keys(&mut a, "vv\n\n").unwrap();
        assert!(matches!(load, Command::Load(_)));
        w.sent(&load);
        assert_eq!(w.leave(), Leave::WithoutWaiting);
        w.got(&Message::Loaded(Ok(offer())));
        assert_eq!(w.leave(), Leave::Now);
        w.sent(&Command::ListPhones);
        assert_eq!(w.leave(), Leave::WithoutWaiting);
        w.got(&Message::Phones(Ok(Vec::new())));
        a.message(Message::Loaded(Ok(offer())));
        let start = keys(&mut a, "\n\n").unwrap();
        assert!(matches!(start, Command::Start(_)));
        w.sent(&start);
        assert_eq!(w.leave(), Leave::Hard);
        w.got(&Message::Job(phonehop_core::engine::Event::Notice {
            message: "x".into(),
        }));
        assert_eq!(w.leave(), Leave::Hard);
        w.got(&Message::Ended(Ok(Vec::new())));
        assert_eq!(w.leave(), Leave::Now);
    }

    /// `r` asks for the phones, and a move is picked before the list came: the list's answer
    /// leaves the load running, and `q` must not wait for it.
    #[test]
    fn q_does_not_wait_for_a_load_that_follows_a_list() {
        use super::model::tests::{app, keys, offer};
        let mut a = app(&["A", "B"]);
        let mut w = Work::default();
        let list = a.key(Key::Char('r')).unwrap();
        assert!(matches!(list, Command::ListPhones));
        w.sent(&list);
        let load = keys(&mut a, "vv\n\n").unwrap();
        assert!(matches!(load, Command::Load(_)));
        w.sent(&load);
        w.got(&Message::Phones(Ok(Vec::new())));
        assert_eq!(w.leave(), Leave::WithoutWaiting);
        w.got(&Message::Loaded(Ok(offer())));
        assert_eq!(w.leave(), Leave::Now);
    }

    #[test]
    fn running_draws_once_a_second_and_the_rest_on_a_change() {
        let ms = Duration::from_millis;
        assert!(!redraw_due(true, false, ms(900)));
        assert!(redraw_due(true, false, ms(1000)));
        assert!(redraw_due(true, true, ms(10)), "a key shows at once");
        assert!(!redraw_due(false, false, ms(5000)));
        assert!(redraw_due(false, true, ms(0)));
    }
}

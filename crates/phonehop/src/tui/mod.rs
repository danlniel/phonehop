//! The terminal UI: `phonehop` without a command, in a terminal.

mod model;
mod view;
mod worker;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{TryRecvError, channel};
use std::time::{Duration, Instant};

use phonehop_core::device::parse::ListedDevice;
use phonehop_core::stop::StopFlag;
use phonehop_core::{Error, Result};
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::supports_keyboard_enhancement;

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

/// Presses only: a held key repeats, and Windows also reports the release.
fn key(k: KeyEvent) -> Option<Key> {
    if k.kind != KeyEventKind::Press {
        return None;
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

/// Asks a terminal that has the kitty keyboard protocol to report a held key as a repeat:
/// `key` then drops the repeats. Elsewhere a repeat looks like a new press, and only
/// `READ_CONFIRM` keeps a held Enter from starting a job. Says whether it asked.
fn report_repeats(out: &mut impl Write, supported: bool) -> std::io::Result<bool> {
    if supported {
        let flags = KeyboardEnhancementFlags::REPORT_EVENT_TYPES;
        execute!(out, PushKeyboardEnhancementFlags(flags))?;
    }
    Ok(supported)
}

/// Undoes `report_repeats`, before the screen is put back.
fn stop_reporting_repeats(out: &mut impl Write, asked: bool) {
    if asked {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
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
    let can_tell = supports_keyboard_enhancement().unwrap_or(false);
    let repeats = report_repeats(&mut std::io::stdout(), can_tell).unwrap_or(false);
    let put_back = move || {
        // After a panic its hook has put the screen back: the keyboard is the shell's again.
        if !std::thread::panicking() {
            stop_reporting_repeats(&mut std::io::stdout(), repeats);
        }
        ratatui::restore();
    };
    let result = std::thread::scope(|scope| -> std::io::Result<()> {
        let (commands, inbox) = channel();
        let (outbox, messages) = channel();
        scope.spawn(move || worker.run(inbox, outbox));
        // Dropped before `scope` waits for the worker.
        let mut leaving = Leaving::new(&stop, &put_back);
        let mut busy = false;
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
                        match app.key(k) {
                            Some(Command::Quit) if busy => {
                                // The worker is in the middle of something. What it changed on
                                // a phone is in the cleanup journal: the next run undoes it.
                                // Leaving at once runs no `Drop`: the old phone's adb would
                                // read its folder on.
                                phonehop_core::device::adb::end_streams();
                                put_back();
                                output::say("Stopped. Run phonehop again to finish or clean up.");
                                std::process::exit(1);
                            }
                            Some(Command::Quit) => return Ok(()),
                            Some(Command::Stop) => {
                                stop.lock().unwrap_or_else(|e| e.into_inner()).stop();
                            }
                            Some(c) => {
                                busy = true;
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
                        busy = matches!(m, Message::Job(_));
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
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            let held = KeyEvent::new_with_kind(KeyCode::Enter, none, kind);
            assert_eq!(key(held), None, "{kind:?}");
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

    /// A terminal with the kitty keyboard protocol is asked to report a held key as a repeat,
    /// which `key` drops, and to stop again at the end. The others are asked nothing.
    #[cfg(unix)]
    #[test]
    fn a_terminal_that_can_tell_repeats_is_asked_to() {
        let mut out = Vec::new();
        assert!(report_repeats(&mut out, true).unwrap());
        assert_eq!(out, b"\x1b[>2u");
        let mut out = Vec::new();
        stop_reporting_repeats(&mut out, true);
        assert_eq!(out, b"\x1b[<1u");
        let mut out = Vec::new();
        assert!(!report_repeats(&mut out, false).unwrap());
        stop_reporting_repeats(&mut out, false);
        assert!(out.is_empty());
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

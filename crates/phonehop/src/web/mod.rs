//! `phonehop gui`: a page in the browser of this computer. This file has the threads and the
//! connections; who may come in is in `door`, what a press does in `actions`.

mod actions;
mod browser;
mod door;
mod folders;
mod html;
mod http;

use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, MutexGuard};
use std::thread::{Builder, Scope};
use std::time::{Duration, Instant};

use phonehop_core::journal::Journal;
use phonehop_core::stop::StopFlag;
use phonehop_core::{Error, Result};
use serde_json::{Value, json};

use crate::cli::Cli;
use crate::flow::worker::{CliPhones, Worker, pass_on};
use crate::flow::{Command, Message};
use crate::output::{self, Text};
use crate::phones::list_phones;
use actions::{Page, Press, code_in, seen_in};
use door::{Door, Way};
use http::{Answer, BAD_REQUEST, Conn, OK, STALE, Status};

/// Connections at a time. A browser opens up to six.
const MAX_OPEN: usize = 32;
/// How often phonehop looks whether a page is still there…
const TICK: Duration = Duration::from_secs(5);
/// …and after how many looks without one it ends: 30 minutes. Counted, not measured, so that
/// the time a computer sleeps is none.
const QUIET_TICKS: u32 = 360;

fn file(target: &str) -> Answer {
    let (kind, body) = match target {
        "/app.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../../../web/app.js"),
        ),
        "/style.css" => (
            "text/css; charset=utf-8",
            include_str!("../../../../web/style.css"),
        ),
        "/logo.svg" => ("image/svg+xml", include_str!("../../../../assets/logo.svg")),
        _ => (
            "text/html; charset=utf-8",
            include_str!("../../../../web/index.html"),
        ),
    };
    Answer {
        status: OK,
        kind,
        body: body.into(),
    }
}

fn answer(status: Status, v: &Value) -> Answer {
    Answer {
        status,
        kind: "application/json",
        body: v.to_string().into_bytes(),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Site<'a> {
    door: Door,
    page: Mutex<Page>,
    commands: Sender<Command>,
    stop: &'a Mutex<StopFlag>,
    /// The exit code, when it is time to leave.
    end: Sender<i32>,
    /// A page has asked for something since the last look.
    contact: AtomicBool,
    open: AtomicUsize,
}

/// One of the `MAX_OPEN` connections, given back also after a panic.
struct Slot<'a>(&'a AtomicUsize);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Site<'_> {
    fn pass_on(&self, page: &mut Page, c: Option<Command>) {
        if let Some(c) = c {
            page.sent(&c);
            pass_on(c, &self.commands, self.stop);
        }
    }

    /// The answer, and whether phonehop ends after it.
    fn handle(&self, conn: &mut Conn) -> std::result::Result<(Answer, bool), Status> {
        let head = conn.head()?;
        let way = self.door.check(&head)?;
        let body = conn.body(head.length)?;
        let now = Instant::now();
        match way {
            Way::File(target) => Ok((file(target), false)),
            Way::Open => {
                let code = code_in(&body).ok_or(BAD_REQUEST)?;
                let key = self.door.open(&code, now)?;
                Ok((answer(OK, &json!({ "key": key })), false))
            }
            Way::Screen => {
                let seen = seen_in(&body).ok_or(BAD_REQUEST)?;
                self.contact.store(true, Ordering::SeqCst);
                let mut page = lock(&self.page);
                let look = page.look_again(now);
                self.pass_on(&mut page, look);
                Ok((answer(OK, &page.view(seen, now)), false))
            }
            Way::Do => {
                let press = Press::parse(&body).ok_or(BAD_REQUEST)?;
                self.contact.store(true, Ordering::SeqCst);
                let mut page = lock(&self.page);
                let status = match page.press(&press, now) {
                    Ok(Some(Command::Quit)) => {
                        return Ok((answer(OK, &json!({ "ended": true })), true));
                    }
                    Ok(c) => {
                        self.pass_on(&mut page, c);
                        OK
                    }
                    Err(STALE) => STALE,
                    Err(s) => return Err(s),
                };
                Ok((answer(status, &page.view(press.seen, now)), false))
            }
        }
    }

    fn serve_one(&self, stream: TcpStream) {
        let mut conn = Conn::new(stream);
        match self.handle(&mut conn) {
            Ok((answer, ends)) => {
                conn.answer(answer);
                if ends {
                    let _ = self.end.send(0);
                }
            }
            Err(status) => conn.answer(Answer::refuse(status)),
        }
    }

    /// What the worker says goes into the page.
    fn follow(&self, messages: Receiver<Message>) {
        for m in messages {
            lock(&self.page).message(m, Instant::now());
        }
        output::say("Something in phonehop broke. The next start cleans up what it left.");
        let _ = self.end.send(1);
    }

    fn wait_for_the_end(&self, ended: &Receiver<i32>) -> i32 {
        let mut quiet = 0;
        loop {
            match ended.recv_timeout(TICK) {
                Ok(code) => return code,
                Err(RecvTimeoutError::Disconnected) => return 1,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let contact = self.contact.swap(false, Ordering::SeqCst);
            quiet = quiet_ticks(quiet, contact, lock(&self.page).busy());
            if quiet >= QUIET_TICKS {
                output::say("No page was open for 30 minutes, so phonehop ends.");
                return 0;
            }
        }
    }
}

fn quiet_ticks(before: u32, contact: bool, busy: bool) -> u32 {
    if contact || busy { 0 } else { before + 1 }
}

fn serve<'s>(scope: &'s Scope<'s, '_>, site: &'s Site<'_>, listener: &TcpListener) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            // Out of file handles, say. Trying on at once would only burn the processor.
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let before = site.open.fetch_add(1, Ordering::SeqCst);
        let slot = Slot(&site.open);
        if before >= MAX_OPEN {
            continue;
        }
        // Without a new thread there is no answer. The next request may get one.
        let _ = Builder::new().spawn_scoped(scope, move || {
            let _slot = slot;
            site.serve_one(stream);
        });
    }
}

pub fn run(cli: &Cli, no_browser: bool) -> Result<i32> {
    if cli.json {
        return Err(Error::Usage("the page has no output as JSON".into()));
    }
    let Some(_lock) = Journal::in_state_dir().lock_page()? else {
        output::say(
            "phonehop is already open as a page. Use the link in its terminal, or end it there \
             with Ctrl-C.",
        );
        return Ok(1);
    };
    // Before the page opens: finding adb may ask to download it.
    let phones = list_phones(cli)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let save_to = std::env::current_dir()?;
    let stop = Mutex::new(StopFlag::default());
    let source = CliPhones(cli);
    let worker = Worker::new(&source, &stop);
    let (commands, inbox) = channel();
    let (outbox, messages) = channel();
    let (end, ended) = channel();
    let now = Instant::now();
    let site = Site {
        door: Door::new(listener.local_addr()?.port(), now),
        page: Mutex::new(Page::new(phones, save_to, now)),
        commands,
        stop: &stop,
        end,
        contact: AtomicBool::new(true),
        open: AtomicUsize::new(0),
    };
    let mut link = Text::default();
    link.line(site.door.terminal_link());
    output::say("The page of phonehop. Do not share this link:");
    link.print()?;
    output::say("Leave this terminal open: phonehop ends with it. Ctrl-C ends it, too.");
    let (site, listener) = (&site, &listener);
    std::thread::scope(|scope| -> Result<i32> {
        scope.spawn(move || worker.run(inbox, outbox));
        scope.spawn(move || site.follow(messages));
        scope.spawn(move || serve(scope, site, listener));
        if !no_browser && !browser::open(&site.door.browser_link()) {
            output::say("No browser opened. Open the link above in one.");
        }
        let code = site.wait_for_the_end(&ended);
        // The threads wait for requests and for work that will not come. What a job changed on
        // a phone is in the cleanup journal, but the page only ends without one.
        phonehop_core::device::adb::end_streams();
        std::process::exit(code)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ends_only_after_a_long_time_with_nobody_there() {
        let ticks = |contact, busy| (0..QUIET_TICKS).fold(0, |n, _| quiet_ticks(n, contact, busy));
        assert_eq!(ticks(false, false), QUIET_TICKS);
        assert_eq!(ticks(true, false), 0, "a hidden page asks once a minute");
        assert_eq!(ticks(false, true), 0, "a job runs, or its result waits");
        assert_eq!(TICK * QUIET_TICKS, Duration::from_secs(30 * 60));
    }

    #[test]
    fn the_files_are_what_they_say() {
        let of = |target| String::from_utf8(file(target).body).unwrap();
        let page = of("/");
        assert!(page.starts_with("<!DOCTYPE html>"));
        // The page's policy forbids both, so they would silently do nothing.
        assert!(
            !page.contains("<style") && !page.contains("style=\"") && !page.contains("onclick")
        );
        for target in ["/app.js", "/style.css", "/logo.svg"] {
            assert!(page.contains(&format!("\"{target}\"")), "{target}");
            assert!(!of(target).contains("https://"), "{target} loads nothing");
        }
    }
}

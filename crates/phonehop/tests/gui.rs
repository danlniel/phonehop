//! `phonehop gui`: the real program, spoken to as a browser would, and as nobody should.
#![cfg(feature = "fake")]

mod support;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::*;

const PASSWORD: &str = "pw-näher-7";

/// An open page. The program ends with it.
struct Gui {
    child: Child,
    port: u16,
    code: String,
    key: String,
    /// The last answer.
    now: Value,
    html: String,
    /// Every answer, to look for passwords in.
    heard: String,
}

impl Drop for Gui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn gui(dir: &Path) -> Command {
    let mut c = bin();
    c.args(["gui", "--no-browser"])
        .current_dir(dir)
        .env("PHONEHOP_TEST_WORK_FACTOR", "1")
        .stdin(Stdio::null());
    c
}

/// Every file below `dir`, as one text.
fn files_in(dir: &Path) -> String {
    let mut all = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        all += &match path.is_dir() {
            true => files_in(&path),
            false => String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned(),
        };
    }
    all
}

fn send(port: u16, request: &[u8]) -> (u16, String) {
    let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    // A refusal can come before all of it is sent.
    let _ = s.write_all(request);
    let _ = s.shutdown(Shutdown::Write);
    let mut got = Vec::new();
    let _ = s.read_to_end(&mut got);
    let got = String::from_utf8_lossy(&got).into_owned();
    let status = got.split(' ').nth(1).and_then(|s| s.parse().ok());
    let body = got.split_once("\r\n\r\n").map(|(_, b)| b.to_string());
    (status.unwrap_or(0), body.unwrap_or_default())
}

impl Gui {
    fn open(command: &mut Command) -> Gui {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut link = String::new();
        let out = child.stdout.take().unwrap();
        BufReader::new(out).read_line(&mut link).unwrap();
        let rest = link.trim().strip_prefix("http://127.0.0.1:");
        let (port, code) = rest.and_then(|r| r.split_once("/#")).unwrap_or_else(|| {
            let mut why = String::new();
            let _ = child.stderr.take().unwrap().read_to_string(&mut why);
            panic!("{link}{why}")
        });
        let mut g = Gui {
            port: port.parse().unwrap(),
            code: code.into(),
            child,
            key: String::new(),
            now: json!({"step": 0}),
            html: String::new(),
            heard: String::new(),
        };
        let (status, body) = g.post("/api/open", &json!({"code": g.code}));
        assert_eq!(status, 200, "{body}");
        let key: Value = serde_json::from_str(&body).unwrap();
        g.key = key["key"].as_str().unwrap().into();
        g.look();
        g
    }

    fn request(&self, target: &str, key: &str, body: &str) -> String {
        let port = self.port;
        format!(
            "POST {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Origin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\n\
             Content-Type: application/json\r\nX-Phonehop-Key: {key}\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn post(&self, target: &str, body: &Value) -> (u16, String) {
        send(
            self.port,
            self.request(target, &self.key, &body.to_string())
                .as_bytes(),
        )
    }

    fn take(&mut self, body: &str) {
        self.heard += body;
        self.now = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"));
        if let Some(html) = self.now["html"].as_str() {
            self.html = html.into();
        }
    }

    fn look(&mut self) {
        let (status, body) = self.post("/api/screen", &json!({"seen": 0}));
        assert_eq!(status, 200, "{body}");
        self.take(&body);
    }

    fn press(&mut self, act: &str, id: &str, on: bool, fields: Value) {
        let press = json!({"seen": self.now["draw"], "step": self.now["step"], "act": act, "id": id, "on": on, "fields": fields});
        let (status, body) = self.post("/api/do", &press);
        assert_eq!(status, 200, "{act} {id}: {body}");
        self.take(&body);
    }

    fn click(&mut self, act: &str, id: &str) {
        self.press(act, id, false, json!({}));
    }

    fn title(&self) -> &str {
        self.now["title"].as_str().unwrap()
    }

    /// Looks until the title begins like this.
    fn wait_for(&mut self, title: &str) {
        let until = Instant::now() + Duration::from_secs(60);
        while !self.title().starts_with(title) {
            assert!(
                Instant::now() < until,
                "{title}: {}\n{}",
                self.title(),
                self.html
            );
            std::thread::sleep(Duration::from_millis(100));
            self.look();
        }
    }

    /// Its exit code, soon.
    fn ends(&mut self) -> Option<i32> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(Instant::now() < until, "still there");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// "Quit phonehop": what it said on the terminal meanwhile.
    fn quit(&mut self) -> String {
        self.click("quit", "");
        assert_eq!(self.now["ended"], true);
        assert_eq!(self.ends(), Some(0));
        let mut said = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut said).unwrap();
        said
    }

    /// From Choose on: the password of a new backup if there is one, Confirm, and the job.
    fn finish(&mut self, password: Option<&str>) {
        self.start(password);
        self.wait_for("Done");
    }

    fn start(&mut self, password: Option<&str>) {
        self.click("next", "");
        if let Some(p) = password {
            self.press("answer", "", false, json!({"password": p, "repeat": p}));
        }
        assert!(self.html.contains("id=\"start\""), "{}", self.html);
        std::thread::sleep(Duration::from_millis(1300));
        self.click("start", "");
    }
}

/// A backup with a password, and that backup on a phone again: with a wrong password first.
#[test]
fn a_backup_and_its_restore() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    let back = tempfile::tempdir().unwrap();
    let mut g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    g.click("begin", "backup");
    g.wait_for("Back up: ");
    g.finish(Some(PASSWORD));
    assert!(g.html.contains("Backup in:"), "{}", g.html);
    let backup = only_entry(dir.path());
    assert!(backup.join("header.json").is_file());
    let said = g.quit();
    assert!(said.contains("Do not share this link"), "{said}");
    for text in [&said, &g.heard, &files_in(&state_dir())] {
        assert!(!text.contains(PASSWORD), "{text}");
    }
    drop(g);

    let empty = tempfile::tempdir().unwrap();
    let mut g =
        Gui::open(fake(&mut gui(dir.path()), empty.path()).env("PHONEHOP_FAKE_DUMP", back.path()));
    g.click("begin", "restore");
    assert!(g.html.contains("· backup"), "it is offered: {}", g.html);
    g.click("use", backup.to_str().unwrap());
    g.wait_for("Password of this backup");
    g.press("answer", "", false, json!({"password": "no"}));
    g.wait_for("Password of this backup");
    assert!(g.html.contains("Wrong password"), "{}", g.html);
    g.press("answer", "", false, json!({"password": PASSWORD}));
    g.wait_for("Restore: ");
    g.finish(None);
    let photo = back.path().join("DCIM/Camera/a.jpg");
    assert_eq!(std::fs::read(photo).unwrap().len(), 5000);
    assert!(!g.heard.contains(PASSWORD));
}

#[test]
fn a_move_and_an_export() {
    let (old, new) = (phone_dir(), tempfile::tempdir().unwrap());
    let (dir, moved) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let backup = make_backup(dir.path(), None, false);
    let mut c = gui(dir.path());
    fake(&mut c, old.path())
        .env("PHONEHOP_FAKE_DEVICE_2", new.path())
        .env("PHONEHOP_FAKE_DUMP_2", moved.path());
    let mut g = Gui::open(&mut c);
    g.click("begin", "move");
    assert_eq!(g.title(), "Which one is the OLD phone?");
    g.click("phone", "FAKE01");
    g.wait_for("Move: ");
    g.finish(None);
    assert!(moved.path().join("DCIM/Camera/a.jpg").is_file());
    assert!(g.html.contains("Keep the old phone"), "{}", g.html);

    g.click("back", "");
    g.click("begin", "export");
    g.click("use", backup.to_str().unwrap());
    g.wait_for("Export: ");
    g.finish(None);
    assert!(g.html.contains("not encrypted"), "{}", g.html);
    let name = backup.file_name().unwrap().to_str().unwrap();
    let export = dir.path().join(format!("{name}_export"));
    assert!(export.join("README.txt").is_file());

    g.quit();
}

/// The folder is opened, and a button takes all of its files. One that is gone by the time it is
/// pressed gives an error, and the page goes on.
#[test]
fn files_of_sms_backup_and_restore() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    let files = dir.path().join("SMSBackupRestore");
    std::fs::create_dir(&files).unwrap();
    phonehop_core::sms_backup::made_up::write(&files, 3, 2).unwrap();
    let mut g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    let path = files.to_str().unwrap();
    g.click("begin", "export");
    assert!(!g.html.contains("all-files"), "{}", g.html);
    g.click("folder", path);
    assert!(g.html.contains("id=\"all-files\""), "{}", g.html);
    g.click("use", path);
    g.wait_for("Export: ");
    g.finish(None);
    let export = dir
        .path()
        .join("SMS-Backup-Restore_20260101-020000Z_export");
    assert!(export.join("Messages/index.html").is_file(), "{}", g.html);
    assert!(export.join("Calls.html").is_file());

    g.click("back", "");
    g.click("begin", "export");
    g.click("folder", path);
    let one = files.join("sms-20260101020000.xml");
    std::fs::remove_file(&one).unwrap();
    g.click("use", one.to_str().unwrap());
    g.wait_for("phonehop");
    assert!(g.html.contains("role=\"alert\""), "{}", g.html);
    let said = "sms-20260101020000.xml: nothing is there";
    assert!(g.html.contains(said), "{}", g.html);
    g.quit();
}

/// A second tab, or a double click: what was meant for an earlier screen is not done, and the
/// answer is the screen of now.
#[test]
fn a_press_that_comes_late_shows_the_screen_of_now() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    let mut g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    let old = g.now["step"].clone();
    g.click("begin", "restore");
    let quit = json!({"seen": 0, "step": old, "act": "quit", "id": "", "on": false, "fields": {}});
    let (status, body) = g.post("/api/do", &quit);
    assert_eq!(status, 409);
    g.take(&body);
    assert_eq!(g.title(), "Folder or file of the backup to restore");
    // The link of the terminal opens a second page on the same screen.
    let (status, body) = g.post("/api/open", &json!({"code": g.code}));
    assert_eq!(status, 200);
    assert!(!body.contains(&g.key), "with a key of its own");
    assert_eq!(g.post("/api/open", &json!({"code": g.key})).0, 403);
    g.look();
}

/// In the middle of a job, and while connections say nothing: phonehop ends at once, and can be
/// started again.
#[cfg(unix)]
#[test]
fn a_signal_ends_it_in_a_job() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    std::fs::write(phone.path().join("DCIM/large.mp4"), vec![7; 100_000_000]).unwrap();
    let mut g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    g.click("begin", "backup");
    g.wait_for("Back up: ");
    g.start(Some(PASSWORD));
    while !g.title().ends_with("% done") || g.title() == "Back up: 0% done" {
        assert!(g.title().starts_with("Back up: "), "{}", g.title());
        g.look();
    }
    let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, g.port)).unwrap();
    let _silent: Vec<TcpStream> = (0..40).map(|_| connect()).collect();
    // As Ctrl-C, which a program ignores that was started with a shell's `&`, as tests can be.
    let pid = g.child.id().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(sent.success());
    assert_eq!(g.ends(), None, "by the signal");
    let names = std::fs::read_dir(only_entry(dir.path())).unwrap();
    let names: Vec<_> = names.map(|e| e.unwrap().file_name()).collect();
    let has = |start: &str| names.iter().any(|n| n.to_string_lossy().starts_with(start));
    assert!(
        has("header.json") && !has("report.json"),
        "it was in the middle: {names:?}"
    );
    drop(g);
    Gui::open(fake(&mut gui(dir.path()), phone.path())).quit();
}

/// Whatever arrives, it is refused, and the page goes on.
#[test]
fn bad_requests_change_nothing() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    let g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    let quit = r#"{"seen":0,"step":0,"act":"quit","id":"","on":false,"fields":{}}"#;
    let good = g.request("/api/do", &g.key, quit);
    let with = |from: &str, to: &str| {
        assert!(good.contains(from), "{from}");
        good.replacen(from, to, 1).into_bytes()
    };
    let (host, origin) = (
        format!("127.0.0.1:{}", g.port),
        format!("http://127.0.0.1:{}", g.port),
    );
    let bad: Vec<(&str, u16, Vec<u8>)> = vec![
        ("no key", 403, g.request("/api/do", "", quit).into_bytes()),
        (
            "the code is no key",
            403,
            g.request("/api/do", &g.code, quit).into_bytes(),
        ),
        (
            "another name",
            403,
            with(&format!("Host: {host}"), "Host: evil.example"),
        ),
        (
            "another site",
            403,
            with(&format!("Origin: {origin}"), "Origin: https://evil.example"),
        ),
        ("a form", 415, with("application/json", "text/plain")),
        (
            "a link",
            405,
            format!("GET /api/do HTTP/1.1\r\nHost: {host}\r\n\r\n").into_bytes(),
        ),
        ("a preflight", 405, with("POST", "OPTIONS")),
        (
            "pieces",
            400,
            with(
                "Content-Length",
                "Transfer-Encoding: chunked\r\nContent-Length",
            ),
        ),
        (
            "two lengths",
            400,
            with("Content-Length", "Content-Length: 0\r\nContent-Length"),
        ),
        (
            "a huge promise",
            413,
            with("Content-Length: ", "Content-Length: 99999999999"),
        ),
        (
            "a long line",
            414,
            with("/api/do", &format!("/{}", "a".repeat(5000))),
        ),
        (
            "a large head",
            431,
            with("Host", &format!("X: {}\r\nHost", "a".repeat(40_000))),
        ),
        ("no HTTP", 400, b"\x16\x03\x01\x02\x00\x01\r\n\r\n".to_vec()),
        (
            "another JSON",
            400,
            g.request("/api/do", &g.key, "[]").into_bytes(),
        ),
    ];
    for (what, status, request) in &bad {
        assert_eq!(send(g.port, request).0, *status, "{what}");
        assert_eq!(
            g.post("/api/screen", &json!({"seen": 0})).0,
            200,
            "after {what}"
        );
    }
    // Two in one: only the first counts. The second would end the program.
    let look = g.request("/api/screen", &g.key, "{\"seen\":0}");
    assert_eq!(send(g.port, format!("{look}{good}").as_bytes()).0, 200);
    assert_eq!(g.post("/api/screen", &json!({"seen": 0})).0, 200);
}

/// Connections that say nothing: beyond a number they are closed at once, and the others after
/// five seconds. A job goes on meanwhile.
#[test]
fn many_silent_connections_do_not_stay() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    let mut g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    g.click("begin", "backup");
    g.wait_for("Back up: ");
    g.start(Some("pw"));
    let connect = || TcpStream::connect((Ipv4Addr::LOCALHOST, g.port)).unwrap();
    let silent: Vec<TcpStream> = (0..40).map(|_| connect()).collect();
    // A busy computer takes a while to get to all of them. Those within the limit have five
    // seconds, so whatever is closed before that was beyond it.
    let at_once = Instant::now() + Duration::from_secs(3);
    let closed_by = |s: &TcpStream, end: Instant| loop {
        s.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        // Closed, with or without a word; not: nothing yet.
        let got = (&*s).read(&mut [0; 16]);
        if !got.is_err_and(|e| matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
    };
    let beyond = silent[34..].iter().all(|s| closed_by(s, at_once));
    assert!(beyond, "beyond the limit");
    std::thread::sleep(Duration::from_secs(6));
    let now = Instant::now();
    assert!(silent.iter().all(|s| closed_by(s, now)), "after their time");
    drop(silent);
    g.look();
    g.wait_for("Done");
    assert!(only_entry(dir.path()).join("header.json").is_file());
}

#[test]
fn one_page_at_a_time_and_no_json() {
    let (phone, dir) = (phone_dir(), tempfile::tempdir().unwrap());
    let g = Gui::open(fake(&mut gui(dir.path()), phone.path()));
    let second = within_time(fake(&mut gui(dir.path()), phone.path()));
    assert_eq!(second.status.code(), Some(1));
    assert!(text(&second).contains("already open"), "{}", text(&second));
    drop(g);
    let json = within_time(fake(&mut gui(dir.path()), phone.path()).arg("--json"));
    assert_eq!(json.status.code(), Some(64), "{}", text(&json));
}

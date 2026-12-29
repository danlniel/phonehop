//! Who may use the page. Any website that is open in the browser can send requests to
//! 127.0.0.1, and so can every program and user of this computer. So a request has to show that
//! it comes from the page itself, and the page that somebody gave it a code.
//!
//! There is no cookie: a browser sends those to every port of 127.0.0.1, so any other local
//! server would get it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use phonehop_core::secret::{random_key, same_key};

use super::http::{FORBIDDEN, Head, Method, NOT_FOUND, NOT_JSON, Status, WRONG_METHOD};

/// How long the code that the browser is started with opens the page.
const BROWSER_HAS: Duration = Duration::from_secs(60);
/// Pages that are open at a time; the oldest one goes.
const MAX_KEYS: usize = 16;

/// What a request wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// One of the fixed files, by its target.
    File(&'static str),
    Open,
    Screen,
    Do,
}

const WAYS: [(&str, Method, Way); 7] = [
    ("/", Method::Get, Way::File("/")),
    ("/app.js", Method::Get, Way::File("/app.js")),
    ("/style.css", Method::Get, Way::File("/style.css")),
    ("/logo.svg", Method::Get, Way::File("/logo.svg")),
    ("/api/open", Method::Post, Way::Open),
    ("/api/screen", Method::Post, Way::Screen),
    ("/api/do", Method::Post, Way::Do),
];

/// No `Debug`: it holds the codes and the keys.
pub struct Door {
    /// `127.0.0.1:PORT`. Not `localhost`: a browser may take that for `::1`, where another
    /// program can listen.
    host: String,
    origin: String,
    /// In the link on the terminal: good until phonehop ends.
    terminal: String,
    /// In the link that the browser is started with. Every user of this computer can see the
    /// arguments of a program.
    browser: String,
    browser_until: Instant,
    keys: Mutex<Keys>,
}

#[derive(Default)]
struct Keys {
    all: Vec<String>,
    /// The key that the browser's code gave; an empty one: the code gives none any more.
    of_browser: Option<String>,
}

impl Keys {
    /// The browser's code is done with, and so is the page that it has opened.
    fn end_browser(&mut self) {
        if let Some(first) = self.of_browser.replace(String::new()) {
            self.all.retain(|k| *k != first);
        }
    }
}

impl Door {
    pub fn new(port: u16, now: Instant) -> Self {
        let host = format!("127.0.0.1:{port}");
        Door {
            origin: format!("http://{host}"),
            host,
            terminal: random_key(),
            browser: random_key(),
            browser_until: now + BROWSER_HAS,
            keys: Mutex::default(),
        }
    }

    /// A browser keeps what is behind the `#` to itself: it is in no request.
    pub fn terminal_link(&self) -> String {
        format!("{}/#{}", self.origin, self.terminal)
    }

    fn browser_link(&self) -> String {
        format!("{}/#{}", self.origin, self.browser)
    }

    /// Starts a browser with a link of its own; whether one seems to open. If none does, only
    /// somebody else can use that link.
    pub fn start_browser(&self, open: impl FnOnce(&str) -> bool) -> bool {
        let opens = open(&self.browser_link());
        if !opens {
            let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
            keys.end_browser();
        }
        opens
    }

    /// Everything about a request that can be known without its body.
    pub fn check(&self, head: &Head) -> Result<Way, Status> {
        // First, for every request: a website whose name points to 127.0.0.1 is not the page.
        if head.get("host") != Some(self.host.as_str()) {
            return Err(FORBIDDEN);
        }
        let known = WAYS.iter().find(|(target, ..)| *target == head.target);
        let (_, method, way) = known.ok_or(NOT_FOUND)?;
        if *method != head.method {
            return Err(WRONG_METHOD);
        }
        if head.method == Method::Get {
            return Ok(*way);
        }
        // Another website cannot fake these two.
        let site = head.get("sec-fetch-site");
        if head.get("origin") != Some(self.origin.as_str())
            || site.is_some_and(|s| s != "same-origin")
        {
            return Err(FORBIDDEN);
        }
        // Nor can it send this one without asking first, and nobody answers that question.
        if head.get("content-type") != Some("application/json") {
            return Err(NOT_JSON);
        }
        if *way != Way::Open {
            let key = head.get("x-phonehop-key").ok_or(FORBIDDEN)?;
            let keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
            if !keys.all.iter().any(|k| same_key(k, key)) {
                return Err(FORBIDDEN);
            }
        }
        Ok(*way)
    }

    /// The key for a code.
    pub fn open(&self, code: &str, now: Instant) -> Result<String, Status> {
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        let of_browser = same_key(code, &self.browser);
        if of_browser {
            if keys.of_browser.is_some() {
                // Used twice: somebody else has read it, and may have been first.
                keys.end_browser();
                return Err(FORBIDDEN);
            }
            if now > self.browser_until {
                return Err(FORBIDDEN);
            }
        } else if same_key(code, &self.terminal) {
            // Who opens this one by hand may never have seen the browser's page: then it is
            // somebody else's.
            keys.end_browser();
        } else {
            return Err(FORBIDDEN);
        }
        let key = random_key();
        keys.all.push(key.clone());
        if keys.all.len() > MAX_KEYS {
            keys.all.remove(0);
        }
        if of_browser {
            keys.of_browser = Some(key.clone());
        }
        Ok(key)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    use super::*;
    use crate::web::http::{Answer, Conn, parse};

    fn door() -> (Door, Instant) {
        let now = Instant::now();
        (Door::new(4567, now), now)
    }

    fn code(link: &str) -> &str {
        link.strip_prefix("http://127.0.0.1:4567/#").unwrap()
    }

    /// A request of the page itself; `change` replaces a header, or takes it away with "".
    fn post(target: &str, key: &str, change: (&str, &str)) -> Head {
        let mut text = format!("POST {target} HTTP/1.1\r\n");
        for (name, value) in [
            ("Host", "127.0.0.1:4567"),
            ("Origin", "http://127.0.0.1:4567"),
            ("Sec-Fetch-Site", "same-origin"),
            ("Content-Type", "application/json"),
            ("Content-Length", "2"),
            ("X-Phonehop-Key", key),
        ] {
            let value = if name == change.0 { change.1 } else { value };
            if !value.is_empty() {
                text += &format!("{name}: {value}\r\n");
            }
        }
        parse(format!("{text}\r\n").as_bytes()).unwrap_or_else(|s| panic!("{s:?}: {text}"))
    }

    fn get(target: &str, host: &str) -> Head {
        parse(format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
            .unwrap_or_else(|s| panic!("{s:?}"))
    }

    #[test]
    fn the_page_gets_in() {
        let (d, now) = door();
        let key = d.open(code(&d.terminal_link()), now).unwrap();
        for (target, way) in [("/api/screen", Way::Screen), ("/api/do", Way::Do)] {
            assert_eq!(d.check(&post(target, &key, ("", ""))), Ok(way));
        }
        // Before there is a key; and an older browser that does not say where it comes from.
        assert_eq!(d.check(&post("/api/open", "", ("", ""))), Ok(Way::Open));
        let old = post("/api/do", &key, ("Sec-Fetch-Site", ""));
        assert_eq!(d.check(&old), Ok(Way::Do));
        assert_eq!(
            d.check(&get("/app.js", "127.0.0.1:4567")),
            Ok(Way::File("/app.js"))
        );
    }

    /// Each check on its own: everything else about the request is right.
    #[test]
    fn everybody_else_stays_out() {
        let (d, now) = door();
        let key = d.open(code(&d.terminal_link()), now).unwrap();
        let other = random_key();
        for (name, value, status) in [
            ("Host", "", 403),
            ("Host", "localhost:4567", 403),
            ("Host", "127.0.0.1", 403),
            ("Host", "127.0.0.1:4568", 403),
            ("Host", "evil.example:4567", 403),
            ("Host", "127.0.0.1.:4567", 403),
            ("Host", "127.0.0.1:04567", 403),
            ("Host", "127.1:4567", 403),
            ("Host", "[::1]:4567", 403),
            ("Host", "a@127.0.0.1:4567", 403),
            ("Origin", "", 403),
            ("Origin", "null", 403),
            ("Origin", "http://127.0.0.1:4568", 403),
            ("Origin", "https://127.0.0.1:4567", 403),
            ("Origin", "http://127.0.0.1:4567.evil.example", 403),
            ("Origin", "http://localhost:4567", 403),
            ("Origin", "http://127.0.0.1:4567/", 403),
            ("Origin", "http://evil.example http://127.0.0.1:4567", 403),
            ("Sec-Fetch-Site", "cross-site", 403),
            ("Sec-Fetch-Site", "same-site", 403),
            ("Sec-Fetch-Site", "none", 403),
            ("Content-Type", "", 415),
            ("Content-Type", "text/plain", 415),
            ("Content-Type", "application/x-www-form-urlencoded", 415),
            ("Content-Type", "multipart/form-data; boundary=a", 415),
            ("Content-Type", "text/plain, application/json", 415),
            ("X-Phonehop-Key", "", 403),
            ("X-Phonehop-Key", &key[1..], 403),
            ("X-Phonehop-Key", other.as_str(), 403),
        ] {
            let got = d.check(&post("/api/do", &key, (name, value)));
            assert_eq!(got, Err(Status(status)), "{name}: {value}");
        }
        // The codes open the page; they are no keys. And nobody gets a key without one.
        for link in [d.terminal_link(), d.browser_link()] {
            let got = d.check(&post("/api/do", code(&link), ("", "")));
            assert_eq!(got, Err(FORBIDDEN));
        }
        for change in [
            ("Host", "evil.example:4567"),
            ("Origin", "http://evil.example"),
            ("Origin", ""),
            ("Sec-Fetch-Site", "cross-site"),
        ] {
            assert_eq!(
                d.check(&post("/api/open", "", change)),
                Err(FORBIDDEN),
                "{change:?}"
            );
        }
        // The files, too, and what there is not: a website learns nothing by its own name.
        for target in ["/", "/app.js", "/x", "/api/do"] {
            for host in ["evil.example:4567", "localhost:4567"] {
                assert_eq!(
                    d.check(&get(target, host)),
                    Err(FORBIDDEN),
                    "{host}{target}"
                );
            }
        }
        // None of them has locked the page itself out.
        assert_eq!(d.check(&post("/api/do", &key, ("", ""))), Ok(Way::Do));
    }

    /// Over a connection: who may not come in is told so before the body is there, and is told
    /// nothing else.
    #[test]
    fn a_stranger_is_refused_before_the_body() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = listener.local_addr().unwrap();
        let d = Door::new(at.port(), Instant::now());
        let mut client = TcpStream::connect(at).unwrap();
        let head = format!(
            "POST /api/do HTTP/1.1\r\nHost: {at}\r\nOrigin: http://{at}\r\n\
             Content-Type: application/json\r\nContent-Length: 60000\r\n\
             X-Phonehop-Key: a-guess\r\n\r\n"
        );
        client.write_all(head.as_bytes()).unwrap();
        let mut conn = Conn::new(listener.accept().unwrap().0);
        let refused = d.check(&conn.head().unwrap()).unwrap_err();
        conn.answer(Answer::refuse(refused));
        let mut got = String::new();
        client.read_to_string(&mut got).unwrap();
        let (head, body) = got.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{head}");
        assert_eq!(body, "403 Forbidden\n");
    }

    /// `cmd` on Windows acts on characters such as `&`: a link has none of them.
    #[test]
    fn a_link_is_letters_and_digits() {
        let (d, _) = door();
        for link in [d.terminal_link(), d.browser_link()] {
            assert_eq!(code(&link).len(), 64);
            let plain = |b: u8| b.is_ascii_alphanumeric() || b":/.#".contains(&b);
            assert!(link.bytes().all(plain), "{link}");
        }
    }

    #[test]
    fn only_what_there_is() {
        let (d, _) = door();
        let me = "127.0.0.1:4567";
        for target in [
            "/x",
            "/api",
            "/?a",
            "//",
            "/../Cargo.toml",
            "/index.html",
            "/API/do",
            "/api/do/",
            "/api/do?key=a",
            "/%61pi/do",
            "/./app.js",
            "/app.js#a",
            "/..%2fapp.js",
            "/\\app.js",
        ] {
            assert_eq!(d.check(&get(target, me)), Err(NOT_FOUND), "{target}");
        }
        // An action is never a link, so no picture and no bookmark can do one.
        assert_eq!(d.check(&get("/api/do", me)), Err(WRONG_METHOD));
        assert_eq!(d.check(&post("/", "", ("", ""))), Err(WRONG_METHOD));
    }

    #[test]
    fn the_browsers_code_opens_once_and_not_for_long() {
        let (d, now) = door();
        let link = d.browser_link();
        assert_ne!(link, d.terminal_link());
        let late = now + BROWSER_HAS + Duration::from_secs(1);
        assert_eq!(d.open(code(&link), late), Err(FORBIDDEN));

        let (d, now) = door();
        let link = d.browser_link();
        let first = d.open(code(&link), now).unwrap();
        let screen = |key: &str| d.check(&post("/api/screen", key, ("", "")));
        assert_eq!(screen(&first), Ok(Way::Screen));
        // Somebody else has read it, too. Nobody knows who was first, so both are out.
        assert_eq!(d.open(code(&link), now), Err(FORBIDDEN));
        assert_eq!(screen(&first), Err(FORBIDDEN));
    }

    /// The link was in the list of programs all the same, and somebody may have been quick.
    #[test]
    fn a_browser_that_does_not_start_leaves_no_code_behind() {
        for starts in [true, false] {
            let (d, now) = door();
            let mut link = String::new();
            let mut key = String::new();
            let started = d.start_browser(|l| {
                link = l.into();
                key = d.open(code(l), now).unwrap();
                starts
            });
            assert_eq!(started, starts);
            let inside = d.check(&post("/api/do", &key, ("", ""))).is_ok();
            assert_eq!(inside, starts, "the page that the code opened");
        }
        let (d, now) = door();
        let mut link = String::new();
        d.start_browser(|l| {
            link = l.into();
            false
        });
        assert_eq!(d.open(code(&link), now), Err(FORBIDDEN));
    }

    /// Somebody who uses it had no page from the browser, or does not need that one any more.
    #[test]
    fn the_terminals_link_ends_what_the_browsers_code_opened() {
        let (d, now) = door();
        let (browser, terminal) = (d.browser_link(), d.terminal_link());
        let screen = |d: &Door, key: &str| d.check(&post("/api/screen", key, ("", "")));
        let first = d.open(code(&browser), now).unwrap();
        assert_eq!(screen(&d, &first), Ok(Way::Screen));
        let by_hand = d.open(code(&terminal), now).unwrap();
        assert_eq!(screen(&d, &first), Err(FORBIDDEN));
        let second_tab = d.open(code(&terminal), now).unwrap();

        // Nor does the code open anything from then on, also when nobody has used it.
        let (unused, now) = door();
        unused.open(code(&unused.terminal_link()), now).unwrap();
        assert_eq!(
            unused.open(code(&unused.browser_link()), now),
            Err(FORBIDDEN)
        );
        assert_eq!(d.open(code(&browser), now), Err(FORBIDDEN));
        for key in [&by_hand, &second_tab] {
            assert_eq!(screen(&d, key), Ok(Way::Screen));
        }
    }

    /// Also when the second use comes late, or in the same moment.
    #[test]
    fn a_code_used_twice_leaves_nobody_inside() {
        let (d, now) = door();
        let link = d.browser_link();
        let first = d.open(code(&link), now).unwrap();
        let late = now + BROWSER_HAS * 2;
        for _ in 0..2 {
            assert_eq!(d.open(code(&link), late), Err(FORBIDDEN));
        }
        assert_eq!(d.check(&post("/api/do", &first, ("", ""))), Err(FORBIDDEN));

        let (d, now) = door();
        let link = d.browser_link();
        let keys: Vec<String> = std::thread::scope(|s| {
            let open = || d.open(code(&link), now);
            let all: Vec<_> = (0..8).map(|_| s.spawn(open)).collect();
            all.into_iter()
                .filter_map(|t| t.join().unwrap().ok())
                .collect()
        });
        assert_eq!(keys.len(), 1);
        assert_eq!(
            d.check(&post("/api/do", &keys[0], ("", ""))),
            Err(FORBIDDEN)
        );
    }

    #[test]
    fn the_terminals_link_opens_again_and_again() {
        let (d, now) = door();
        let hours = now + Duration::from_secs(36_000);
        let keys: Vec<String> = (0..MAX_KEYS + 1)
            .map(|_| d.open(code(&d.terminal_link()), hours).unwrap())
            .collect();
        let screen = |key: &str| d.check(&post("/api/screen", key, ("", "")));
        assert_eq!(screen(&keys[0]), Err(FORBIDDEN), "the oldest goes");
        assert!(keys[1..].iter().all(|k| screen(k).is_ok()));
        assert_eq!(d.open("", now), Err(FORBIDDEN));
        assert_eq!(d.open(&random_key(), now), Err(FORBIDDEN));
        // The key of another start of phonehop.
        assert_eq!(
            door().0.check(&post("/api/do", &keys[1], ("", ""))),
            Err(FORBIDDEN)
        );
    }
}

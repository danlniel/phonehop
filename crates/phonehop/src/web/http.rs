//! The server's side of HTTP, as little of it as a browser needs for one page. Any program and
//! any website can send something here, so whatever a browser would not send is refused, and
//! nothing is kept or waited for beyond a limit.
//!
//! One request for each connection: what follows it is never read as a second one.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

/// The first line. The page's own longest one has 27 characters.
pub const MAX_LINE: usize = 2 * 1024;
/// All headers. Browsers send the cookies of every other server on 127.0.0.1 along.
pub const MAX_HEAD: usize = 32 * 1024;
pub const MAX_HEADERS: usize = 100;
pub const MAX_BODY: usize = 64 * 1024;
/// For a whole request, and then for its answer.
pub const TIME: Duration = Duration::from_secs(5);
/// How much is read at once.
const PIECE: usize = 4 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status(pub u16);

/// The other side has left: there is nobody to answer.
pub const GONE: Status = Status(0);
pub const OK: Status = Status(200);
pub const BAD_REQUEST: Status = Status(400);
pub const FORBIDDEN: Status = Status(403);
pub const NOT_FOUND: Status = Status(404);
pub const WRONG_METHOD: Status = Status(405);
pub const TOO_SLOW: Status = Status(408);
/// The action was meant for an earlier screen.
pub const STALE: Status = Status(409);
pub const NO_LENGTH: Status = Status(411);
pub const TOO_LARGE: Status = Status(413);
pub const LINE_TOO_LONG: Status = Status(414);
pub const NOT_JSON: Status = Status(415);
pub const HEAD_TOO_LARGE: Status = Status(431);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

/// A request without its body. No `Debug`: it holds the session key.
pub struct Head {
    pub method: Method,
    pub target: String,
    /// How long the body is, as the request says.
    pub length: usize,
    headers: Vec<(String, String)>,
}

impl Head {
    /// The value of a header; its name in small letters.
    pub fn get(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(n, _)| n == name);
        found.map(|(_, value)| value.as_str())
    }
}

/// Headers that decide something: a request that says one twice could mean either.
const ONCE: [&str; 6] = [
    "host",
    "origin",
    "content-length",
    "content-type",
    "sec-fetch-site",
    "x-phonehop-key",
];

fn is_name(s: &str) -> bool {
    let of_token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    !s.is_empty() && s.bytes().all(of_token)
}

/// `head` ends with the empty line.
pub fn parse(head: &[u8]) -> Result<Head, Status> {
    // A cookie of another server may hold any bytes.
    let text = String::from_utf8_lossy(head);
    let text = text.strip_suffix("\r\n\r\n").ok_or(BAD_REQUEST)?;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or_default();
    if first.len() > MAX_LINE {
        return Err(LINE_TOO_LONG);
    }
    // Only CR LF ends a line: a lone CR or LF is one of these.
    let odd = |c: char| c.is_ascii_control() && c != '\t';
    if text.split("\r\n").any(|l| l.contains(odd)) {
        return Err(BAD_REQUEST);
    }
    let words: Vec<&str> = first.split(' ').collect();
    let [method, target, "HTTP/1.1"] = words[..] else {
        return Err(BAD_REQUEST);
    };
    let method = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        _ => return Err(WRONG_METHOD),
    };
    if !target.starts_with('/') {
        return Err(BAD_REQUEST);
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if headers.len() == MAX_HEADERS {
            return Err(HEAD_TOO_LARGE);
        }
        let (name, value) = line.split_once(':').ok_or(BAD_REQUEST)?;
        let name = name.to_ascii_lowercase();
        let again = ONCE.contains(&name.as_str()) && headers.iter().any(|(n, _)| *n == name);
        // The page's script never sends a body in pieces, and never asks before it sends one.
        if !is_name(&name) || again || name == "transfer-encoding" || name == "expect" {
            return Err(BAD_REQUEST);
        }
        headers.push((name, value.trim_matches([' ', '\t']).to_string()));
    }
    let mut head = Head {
        method,
        target: target.to_string(),
        length: 0,
        headers,
    };
    head.length = match (method, head.get("content-length")) {
        (Method::Get, None | Some("0")) => 0,
        (Method::Get, Some(_)) => return Err(BAD_REQUEST),
        (Method::Post, None) => return Err(NO_LENGTH),
        (Method::Post, Some(n)) if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) => {
            return Err(BAD_REQUEST);
        }
        // More digits than a number holds are too many, too.
        (Method::Post, Some(n)) => match n.parse() {
            Ok(n) if n <= MAX_BODY => n,
            _ => return Err(TOO_LARGE),
        },
    };
    Ok(head)
}

pub struct Answer {
    pub status: Status,
    pub kind: &'static str,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn refuse(status: Status) -> Self {
        Answer {
            status,
            kind: "text/plain; charset=utf-8",
            body: format!("{} {}\n", status.0, reason(status)).into_bytes(),
        }
    }
}

fn reason(s: Status) -> &'static str {
    match s {
        OK => "OK",
        FORBIDDEN => "Forbidden",
        NOT_FOUND => "Not Found",
        WRONG_METHOD => "Method Not Allowed",
        TOO_SLOW => "Request Timeout",
        STALE => "Conflict",
        NO_LENGTH => "Length Required",
        TOO_LARGE => "Content Too Large",
        LINE_TOO_LONG => "URI Too Long",
        NOT_JSON => "Unsupported Media Type",
        HEAD_TOO_LARGE => "Request Header Fields Too Large",
        _ => "Bad Request",
    }
}

/// - The policy allows the page's own files and nothing else: no inline script, no form that is
///   sent, no other site that shows the page.
/// - `same-origin`, not `no-referrer`: with that one, a browser may send `Origin: null`.
const PROTECTION: &str = "\
Connection: close\r\n\
Cache-Control: no-store\r\n\
Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; \
frame-ancestors 'none'\r\n\
X-Frame-Options: DENY\r\n\
X-Content-Type-Options: nosniff\r\n\
Referrer-Policy: same-origin\r\n\
Cross-Origin-Resource-Policy: same-origin\r\n\
Cross-Origin-Opener-Policy: same-origin\r\n";

pub struct Conn {
    stream: TcpStream,
    /// `TIME`, but for tests.
    time: Duration,
    /// The request is here by then, or it is given up.
    until: Instant,
    /// What has arrived and is not used yet.
    buf: Vec<u8>,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Self {
        Conn {
            stream,
            time: TIME,
            until: Instant::now() + TIME,
            buf: Vec::new(),
        }
    }

    /// Reads on, for as long as the whole request still has.
    fn more(&mut self) -> Result<(), Status> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(TOO_SLOW);
        }
        self.stream.set_read_timeout(Some(left)).map_err(|_| GONE)?;
        let mut piece = [0; PIECE];
        match self.stream.read(&mut piece) {
            Ok(0) => Err(GONE),
            Ok(n) => {
                self.buf.extend_from_slice(&piece[..n]);
                Ok(())
            }
            Err(e) => match e.kind() {
                ErrorKind::Interrupted => Ok(()),
                ErrorKind::WouldBlock | ErrorKind::TimedOut => Err(TOO_SLOW),
                _ => Err(GONE),
            },
        }
    }

    pub fn head(&mut self) -> Result<Head, Status> {
        let end = loop {
            if let Some(at) = find(&self.buf, b"\r\n\r\n") {
                break at + 4;
            }
            // As `parse` counts: without the end of the line.
            let line = self.buf.get(..MAX_LINE + 2);
            if line.is_some_and(|l| find(l, b"\r\n").is_none()) {
                return Err(LINE_TOO_LONG);
            }
            if self.buf.len() > MAX_HEAD {
                return Err(HEAD_TOO_LARGE);
            }
            self.more()?;
        };
        if end > MAX_HEAD {
            return Err(HEAD_TOO_LARGE);
        }
        let rest = self.buf.split_off(end);
        parse(&std::mem::replace(&mut self.buf, rest))
    }

    /// `length` is the head's, which `parse` has checked.
    pub fn body(&mut self, length: usize) -> Result<Vec<u8>, Status> {
        while self.buf.len() < length {
            self.more()?;
        }
        let mut body = std::mem::take(&mut self.buf);
        body.truncate(length);
        Ok(body)
    }

    pub fn answer(mut self, a: Answer) {
        if a.status == GONE {
            return;
        }
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n{PROTECTION}\r\n",
            a.status.0,
            reason(a.status),
            a.kind,
            a.body.len()
        );
        let mut bytes = head.into_bytes();
        bytes.extend(a.body);
        self.send(&bytes);
        // Closing with unread bytes would reset the connection, and the browser would never see
        // why it was refused. So the rest is read and dropped, but not for long.
        let _ = self.stream.shutdown(Shutdown::Write);
        self.until = Instant::now() + Duration::from_millis(250);
        let mut dropped = 0;
        while dropped < 2 * MAX_BODY {
            self.buf.clear();
            match self.more() {
                Ok(()) => dropped += self.buf.len(),
                Err(_) => break,
            }
        }
    }

    /// All of it, or as much as the other side takes in time.
    fn send(&mut self, mut bytes: &[u8]) {
        let until = Instant::now() + self.time;
        while !bytes.is_empty() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || self.stream.set_write_timeout(Some(left)).is_err() {
                return;
            }
            match self.stream.write(bytes) {
                Ok(0) => return,
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }
}

fn find(all: &[u8], what: &[u8]) -> Option<usize> {
    all.windows(what.len()).position(|w| w == what)
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use super::*;

    fn refused(head: &str) -> u16 {
        match parse(head.as_bytes()) {
            Ok(_) => 200,
            Err(s) => s.0,
        }
    }

    #[test]
    fn reads_what_a_browser_sends() {
        let head = parse(
            b"POST /api/do HTTP/1.1\r\nHost: 127.0.0.1:5\r\nContent-Length: 12\r\n\
              Accept-Language:de\r\nCookie: a=\xff\xfe; b=\xc2\x85\r\n\r\n",
        )
        .unwrap();
        assert_eq!(head.method, Method::Post);
        assert_eq!((head.target.as_str(), head.length), ("/api/do", 12));
        assert_eq!(head.get("host"), Some("127.0.0.1:5"));
        assert_eq!(head.get("accept-language"), Some("de"));
        assert_eq!(head.get("origin"), None);
    }

    #[test]
    fn refuses_what_no_browser_sends() {
        let many = "A: b\r\n".repeat(MAX_HEADERS + 1);
        let many = format!("GET / HTTP/1.1\r\n{many}\r\n");
        let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_LINE));
        for (head, status) in [
            ("GET / HTTP/1.0\r\n\r\n", 400),
            ("GET / HTTP/2\r\n\r\n", 400),
            ("GET / http/1.1\r\n\r\n", 400),
            ("GET / HTTP/1.1 \r\n\r\n", 400),
            ("GET /a b HTTP/1.1\r\n\r\n", 400),
            ("GET\t/ HTTP/1.1\r\n\r\n", 400),
            ("GET  / HTTP/1.1\r\n\r\n", 400),
            ("GET /\r\n\r\n", 400),
            ("\r\n\r\n", 400),
            ("GET http://127.0.0.1/ HTTP/1.1\r\n\r\n", 400),
            ("OPTIONS * HTTP/1.1\r\n\r\n", 405),
            ("CONNECT 127.0.0.1:5 HTTP/1.1\r\n\r\n", 405),
            ("get / HTTP/1.1\r\n\r\n", 405),
            ("PUT / HTTP/1.1\r\n\r\n", 405),
            ("OPTIONS / HTTP/1.1\r\n\r\n", 405),
            // Lines that another server could read in another way.
            ("GET / HTTP/1.1\nHost: a\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\nHost: a\rX: b\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\nHost: a\0\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\nHost : a\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\nHost: a\r\n b\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\nHost\r\n\r\n", 400),
            ("GET / HTTP/1.1\r\n: a\r\n\r\n", 400),
            // What decides is said once.
            ("GET / HTTP/1.1\r\nHost: a\r\nhost: b\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nOrigin: a\r\nOrigin: a\r\n\r\n", 400),
            (
                "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\n",
                400,
            ),
            (
                "POST / HTTP/1.1\r\nX-Phonehop-Key: a\r\nx-phonehop-key: b\r\n\r\n",
                400,
            ),
            // A body with one length, and no other way to say where it ends.
            ("POST / HTTP/1.1\r\n\r\n", 411),
            ("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n", 400),
            (
                "POST / HTTP/1.1\r\nContent-Length: 1\r\ntransfer-ENCODING:\tx\r\n\r\n",
                400,
            ),
            (
                "POST / HTTP/1.1\r\nContent-Length: 1\r\nTransfer-Encoding : chunked\r\n\r\n",
                400,
            ),
            (
                "POST / HTTP/1.1\r\nContent-Length: 1\r\nExpect: 100-continue\r\n\r\n",
                400,
            ),
            ("POST / HTTP/1.1\r\nContent-Length: +1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 0x1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 1 1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 1, 1\r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: \r\n\r\n", 400),
            ("POST / HTTP/1.1\r\nContent-Length: 65537\r\n\r\n", 413),
            (
                "POST / HTTP/1.1\r\nContent-Length: 99999999999999999999999\r\n\r\n",
                413,
            ),
            ("GET / HTTP/1.1\r\nContent-Length: 5\r\n\r\n", 400),
            (long.as_str(), 414),
            (many.as_str(), 431),
        ] {
            assert_eq!(refused(head), status, "{:?}", &head[..head.len().min(80)]);
        }
    }

    #[test]
    fn what_just_fits_is_read() {
        let line = format!("GET /{} HTTP/1.1", "a".repeat(MAX_LINE - 14));
        assert_eq!(line.len(), MAX_LINE);
        assert!(parse(format!("{line}\r\n\r\n").as_bytes()).is_ok());
        let headers = "A: b\r\n".repeat(MAX_HEADERS);
        assert!(parse(format!("GET / HTTP/1.1\r\n{headers}\r\n").as_bytes()).is_ok());
        let body = format!("POST / HTTP/1.1\r\nContent-Length: {MAX_BODY}\r\n\r\n");
        assert_eq!(parse(body.as_bytes()).unwrap().length, MAX_BODY);
    }

    /// One byte changed, added or lost anywhere in a good request: never a panic, and never a
    /// header that hides another one.
    #[test]
    fn a_damaged_request_is_refused_or_read_as_one() {
        let good = b"POST /api/do HTTP/1.1\r\nHost: 127.0.0.1:5\r\nX-Phonehop-Key: ab\r\n\
                     Content-Length: 12\r\n\r\n";
        for at in 0..good.len() {
            let mut damaged: Vec<Vec<u8>> = vec![good[..at].to_vec()];
            let mut lost = good.to_vec();
            lost.remove(at);
            damaged.push(lost);
            for byte in [
                b'\0', b'\r', b'\n', b' ', b'\t', b':', b'a', b'9', 0x7f, 0xc2, 0xff,
            ] {
                let mut changed = good.to_vec();
                changed[at] = byte;
                let mut added = good.to_vec();
                added.insert(at, byte);
                damaged.extend([changed, added]);
            }
            for request in damaged {
                let Ok(head) = parse(&request) else { continue };
                assert!(head.target.starts_with('/') && head.length <= MAX_BODY);
                for (name, value) in &head.headers {
                    assert!(is_name(name), "{name:?}");
                    assert!(!value.contains(['\r', '\n', '\0']), "{value:?}");
                }
            }
        }
    }

    /// Both ends of a connection. The server's end has `time` for the request, and then for the
    /// answer.
    fn pair(time: Duration) -> (TcpStream, Conn) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut conn = Conn::new(listener.accept().unwrap().0);
        conn.time = time;
        conn.until = Instant::now() + time;
        (client, conn)
    }

    const TIME_TO_TEST: Duration = Duration::from_millis(400);
    /// Far more than that, for a busy computer, and less than `TIME`.
    const SOON: Duration = Duration::from_secs(3);

    fn all_of(mut client: TcpStream) -> String {
        let mut got = String::new();
        client.read_to_string(&mut got).unwrap();
        got
    }

    #[test]
    fn a_request_can_come_in_pieces_and_what_follows_it_is_ignored() {
        let (mut client, mut conn) = pair(TIME);
        let sent = std::thread::spawn(move || {
            for piece in [
                "POST / HTTP/1.1\r",
                "\nContent-Length: 5\r\n\r",
                "\nhel",
                "loGET /",
            ] {
                client.write_all(piece.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            client
        });
        let head = conn.head().unwrap();
        assert_eq!(head.length, 5);
        assert_eq!(conn.body(head.length).unwrap(), b"hello");
        assert!(conn.buf.is_empty());
        drop(sent.join().unwrap());
    }

    /// A byte now and then does not buy more time.
    #[test]
    fn a_slow_request_is_given_up() {
        let (mut client, mut conn) = pair(TIME_TO_TEST);
        std::thread::spawn(move || {
            while client.write_all(b"a").is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let began = Instant::now();
        assert_eq!(conn.head().err(), Some(TOO_SLOW));
        assert!(began.elapsed() < SOON, "{:?}", began.elapsed());

        let (mut client, mut conn) = pair(TIME_TO_TEST);
        client
            .write_all(b"POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nabc")
            .unwrap();
        let head = conn.head().unwrap();
        assert_eq!(conn.body(head.length).err(), Some(TOO_SLOW));
        assert!(began.elapsed() < SOON, "{:?}", began.elapsed());

        // Nothing at all.
        let (_client, mut conn) = pair(TIME_TO_TEST);
        assert_eq!(conn.head().err(), Some(TOO_SLOW));
    }

    /// More than the system keeps for a connection, so that `answer` has to wait for the reader.
    #[test]
    fn who_does_not_read_the_answer_is_given_up() {
        for reads in [false, true] {
            let (mut client, conn) = pair(TIME_TO_TEST);
            let reader = std::thread::spawn(move || {
                let mut byte = [0];
                while reads && matches!(client.read(&mut byte), Ok(1)) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                client
            });
            let began = Instant::now();
            conn.answer(Answer {
                status: OK,
                kind: "text/plain",
                body: vec![b'a'; 32 * 1024 * 1024],
            });
            assert!(began.elapsed() < SOON, "{reads}: {:?}", began.elapsed());
            if !reads {
                drop(reader.join().unwrap());
            }
        }
    }

    #[test]
    fn a_line_that_just_fits_can_come_in_pieces() {
        let (mut client, mut conn) = pair(TIME);
        let line = format!("GET /{} HTTP/1.1", "a".repeat(MAX_LINE - 14));
        let sent = std::thread::spawn(move || {
            for piece in [line.as_str(), "\r", "\nHost: a", "\r\n\r\n"] {
                client.write_all(piece.as_bytes()).unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            client
        });
        assert_eq!(conn.head().err(), None);
        drop(sent.join().unwrap());
    }

    #[test]
    fn a_head_that_just_fits_is_read_and_one_byte_more_is_not() {
        for (length, refused) in [(MAX_HEAD, None), (MAX_HEAD + 1, Some(HEAD_TOO_LARGE))] {
            let (mut client, mut conn) = pair(TIME);
            let mut head = String::from("GET / HTTP/1.1\r\nCookie: ");
            head += &"a".repeat(length - head.len() - 4);
            head += "\r\n\r\n";
            assert_eq!(head.len(), length);
            client.write_all(head.as_bytes()).unwrap();
            assert_eq!(conn.head().err(), refused);
        }
    }

    /// Refused by what it says, before any of it is there; and who sends it all the same can
    /// read why.
    #[test]
    fn a_body_that_is_too_large_is_not_waited_for() {
        for (length, sent) in [("99999999999", 0), ("65537", MAX_BODY + 1)] {
            let (mut client, mut conn) = pair(TIME);
            let head = format!("POST / HTTP/1.1\r\nContent-Length: {length}\r\n\r\n");
            client.write_all(head.as_bytes()).unwrap();
            let sender = std::thread::spawn(move || {
                let _ = client.write_all(&vec![b'a'; sent]);
                client
            });
            let began = Instant::now();
            assert_eq!(conn.head().err(), Some(TOO_LARGE));
            assert!(began.elapsed() < SOON, "{:?}", began.elapsed());
            conn.answer(Answer::refuse(TOO_LARGE));
            let got = all_of(sender.join().unwrap());
            assert!(got.starts_with("HTTP/1.1 413 "), "{got}");
        }
    }

    /// The second one gets no answer, also when the first one lies about its length.
    #[test]
    fn two_requests_in_one_are_one() {
        let second = "POST /api/do HTTP/1.1\r\nContent-Length: 0\r\n\r\n";
        for length in ["0", "3"] {
            let (mut client, mut conn) = pair(TIME);
            let both = format!("POST / HTTP/1.1\r\nContent-Length: {length}\r\n\r\n{second}");
            client.write_all(both.as_bytes()).unwrap();
            let head = conn.head().unwrap();
            assert_eq!(head.target, "/");
            assert_eq!(conn.body(head.length).unwrap().len(), head.length);
            assert!(conn.buf.is_empty(), "the rest is gone");
            conn.answer(Answer::refuse(NOT_FOUND));
            assert_eq!(all_of(client).matches("HTTP/1.1 ").count(), 1);
        }
    }

    #[test]
    fn a_request_without_an_end_is_refused_at_the_limit() {
        for (begin, status) in [
            ("GET /", LINE_TOO_LONG),
            ("GET / HTTP/1.1\r\n", HEAD_TOO_LARGE),
        ] {
            let (mut client, mut conn) = pair(TIME);
            let sender = std::thread::spawn(move || {
                let _ = client.write_all(begin.as_bytes());
                let _ = client.write_all(&[b'a'; MAX_HEAD * 2]);
                client
            });
            assert_eq!(conn.head().err(), Some(status), "{begin}");
            assert!(conn.buf.len() <= MAX_HEAD + PIECE, "no more is kept");
            conn.answer(Answer::refuse(status));
            let got = all_of(sender.join().unwrap());
            assert!(got.starts_with(&format!("HTTP/1.1 {} ", status.0)), "{got}");
        }
    }

    #[test]
    fn a_connection_that_ends_early_gets_no_answer() {
        let (client, mut conn) = pair(TIME);
        drop(client);
        assert_eq!(conn.head().err(), Some(GONE));

        let (mut client, mut conn) = pair(TIME);
        client
            .write_all(b"POST / HTTP/1.1\r\nContent-Length: 9\r\n\r\nabc")
            .unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let head = conn.head().unwrap();
        assert_eq!(conn.body(head.length).err(), Some(GONE));
        conn.answer(Answer::refuse(GONE));
        assert_eq!(all_of(client), "");
    }

    #[test]
    fn a_refusal_says_only_its_status() {
        let all = [
            BAD_REQUEST,
            FORBIDDEN,
            NOT_FOUND,
            WRONG_METHOD,
            TOO_SLOW,
            STALE,
            NO_LENGTH,
            TOO_LARGE,
            LINE_TOO_LONG,
            NOT_JSON,
            HEAD_TOO_LARGE,
        ];
        for status in all {
            let a = Answer::refuse(status);
            assert_eq!((a.status, a.kind), (status, "text/plain; charset=utf-8"));
            let body = String::from_utf8(a.body).unwrap();
            assert_eq!(body, format!("{} {}\n", status.0, reason(status)));
            assert_eq!(
                reason(status) == "Bad Request",
                status == BAD_REQUEST,
                "{status:?}"
            );
        }
    }

    #[test]
    fn every_answer_has_the_headers_that_protect_the_page() {
        let (client, conn) = pair(TIME);
        conn.answer(Answer {
            status: OK,
            kind: "text/plain; charset=utf-8",
            body: b"hi".to_vec(),
        });
        let got = all_of(client);
        let (head, body) = got.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, "hi");
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        for line in [
            "Content-Length: 2",
            "Connection: close",
            "Cache-Control: no-store",
            "X-Frame-Options: DENY",
            "X-Content-Type-Options: nosniff",
            "Referrer-Policy: same-origin",
            "Cross-Origin-Resource-Policy: same-origin",
            "Cross-Origin-Opener-Policy: same-origin",
        ] {
            assert!(head.lines().any(|l| l == line), "{line}: {head}");
        }
        assert!(head.contains("frame-ancestors 'none'") && head.contains("default-src 'none'"));
        assert!(!head.contains("Access-Control") && !head.contains("unsafe"));
    }
}

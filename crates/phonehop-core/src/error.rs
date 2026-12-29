use std::fmt;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    AdbNotFound,
    AdbFailed(String),
    Command {
        cmd: String,
        code: i32,
        stderr: String,
    },
    Parse(String),
    DeviceGone(String),
    /// The phone answers, but cannot be used yet: it is still starting, or locked since then.
    PhoneNotReady(String),
    WrongPassword,
    Format(String),
    UnsafePath(String),
    Checksum(String),
    NoSpace {
        needed: u64,
        available: u64,
    },
    Download(String),
    Usage(String),
    /// The phone refused a step, in plain words (e.g. an app install).
    Phone(String),
    /// The cleanup journal is not a JSON list; phonehop never deletes or moves it.
    JournalDamaged(PathBuf),
    /// A file or folder on the computer, and what is wrong with it.
    File {
        path: PathBuf,
        problem: String,
    },
    /// The user stopped the job (`StopFlag`).
    Stopped,
}

impl Error {
    /// We could not write on: whoever read our stream stopped, and knows why.
    pub fn is_broken_pipe(&self) -> bool {
        matches!(self, Error::Io(e) if e.kind() == std::io::ErrorKind::BrokenPipe)
    }

    /// No later item of a job could work either, so the job stops here.
    pub fn ends_job(&self) -> bool {
        matches!(
            self,
            Error::WrongPassword
                | Error::NoSpace { .. }
                | Error::DeviceGone(_)
                | Error::PhoneNotReady(_)
                | Error::Stopped
        ) || matches!(self, Error::Io(e) if e.kind() == std::io::ErrorKind::StorageFull)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// What a program said on several lines, as one line of a text for people.
pub fn one_line(said: &str) -> String {
    let lines = said.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.collect::<Vec<_>>().join(" ")
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Json(e) => write!(f, "invalid JSON: {e}"),
            Error::AdbNotFound => write!(
                f,
                "adb was not found; rerun with --download-adb, or pass --adb PATH"
            ),
            Error::AdbFailed(m) => write!(f, "adb failed: {m}"),
            Error::Command { cmd, code, stderr } => {
                write!(
                    f,
                    "phone command `{cmd}` failed with code {code}: {}",
                    one_line(stderr)
                )
            }
            Error::Parse(m) => write!(f, "could not understand phone output: {m}"),
            Error::DeviceGone(s) => write!(f, "phone {s} was disconnected"),
            Error::WrongPassword => write!(f, "wrong password"),
            Error::Format(m) => write!(f, "backup format error: {m}"),
            Error::UnsafePath(p) => write!(f, "refusing unsafe path in backup: {p}"),
            Error::Checksum(p) => write!(f, "checksum mismatch: {p} is damaged"),
            Error::NoSpace { needed, available } => write!(
                f,
                "not enough free space: need {} MB, have {} MB",
                needed / 1_048_576,
                available / 1_048_576
            ),
            Error::Download(m) => write!(f, "download failed: {m}"),
            Error::Usage(m) => write!(f, "{m}"),
            Error::Phone(m) | Error::PhoneNotReady(m) => write!(f, "{m}"),
            Error::File { path, problem } => write!(f, "{}: {problem}", path.display()),
            Error::Stopped => write!(f, "stopped by you"),
            Error::JournalDamaged(p) => write!(
                f,
                "phonehop's cleanup journal {} is damaged, so changes an earlier run made to a phone cannot be undone; look at it, then move it away to continue",
                p.display()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

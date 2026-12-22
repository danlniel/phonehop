//! phonehop's own folder on the computer.

use std::path::PathBuf;

pub fn state_dir() -> PathBuf {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(p) = env("PHONEHOP_STATE_DIR") {
        return p;
    }
    if cfg!(windows) {
        if let Some(p) = env("LOCALAPPDATA") {
            return p.join("phonehop");
        }
    } else if cfg!(target_os = "macos") {
        if let Some(h) = env("HOME") {
            return h.join("Library/Application Support/phonehop");
        }
    } else {
        if let Some(x) = env("XDG_STATE_HOME") {
            return x.join("phonehop");
        }
        if let Some(h) = env("HOME") {
            return h.join(".local/state/phonehop");
        }
    }
    PathBuf::from(".phonehop")
}

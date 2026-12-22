//! Fake phone: settings, phonehop's temp folder and the Android framework.

use std::collections::BTreeMap;

use super::FakeDevice;
use crate::category::device_id::WRITE_FILE_SCRIPT;
use crate::device::cmd::Cmd;
use crate::device::{CmdOutput, SinkStream};

/// A saved Wi-Fi network: (ssid, add-network type, passphrase, hidden).
pub type FakeWifi = (String, String, Option<String>, bool);

#[derive(Debug)]
pub(super) struct SysState {
    settings: BTreeMap<String, String>,
    framework_running: bool,
    /// After the next `start`, this many `settings` calls find no settings service yet.
    settings_late: u32,
    settings_down: u32,
    wifi: Vec<FakeWifi>,
    fail_xml2abx: bool,
}

impl Default for SysState {
    fn default() -> Self {
        SysState {
            settings: BTreeMap::new(),
            framework_running: true,
            settings_late: 0,
            settings_down: 0,
            wifi: Vec::new(),
            fail_xml2abx: false,
        }
    }
}

impl FakeDevice {
    pub fn setting(&self, namespace: &str, key: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .sys
            .settings
            .get(&format!("{namespace}/{key}"))
            .cloned()
    }

    pub fn set_setting(&self, namespace: &str, key: &str, value: &str) {
        self.state
            .lock()
            .unwrap()
            .sys
            .settings
            .insert(format!("{namespace}/{key}"), value.to_string());
    }

    /// The phone's saved Wi-Fi networks, in the order they were added.
    pub fn wifi_networks(&self) -> Vec<FakeWifi> {
        self.state.lock().unwrap().sys.wifi.clone()
    }

    /// The next `xml2abx -i` fails (and leaves its file as it was).
    pub fn fail_next_xml2abx(&self) {
        self.state.lock().unwrap().sys.fail_xml2abx = true;
    }

    pub fn framework_running(&self) -> bool {
        self.state.lock().unwrap().sys.framework_running
    }

    /// After the next `start`, the package manager answers before the settings provider is
    /// installed: the first `calls` settings commands find no settings service (API 37
    /// emulator, 2026-12-22: `pm path android` worked while `settings` said "Can't find
    /// service: settings" and `dumpsys package` printed only an exception).
    pub fn settings_late_after_start(&self, calls: u32) {
        self.state.lock().unwrap().sys.settings_late = calls;
    }

    /// No settings service: the framework is stopped, or just started (see above).
    fn settings_missing(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if !st.sys.framework_running {
            return true;
        }
        if st.sys.settings_down > 0 {
            st.sys.settings_down -= 1;
            return true;
        }
        false
    }

    /// Removes `path` and everything under it.
    pub(super) fn remove_tree(&self, path: &str) {
        let prefix = format!("{path}/");
        self.state
            .lock()
            .unwrap()
            .fs
            .retain(|p, _| p != path && !p.starts_with(&prefix));
    }
}

pub(super) fn run(dev: &FakeDevice, cmd: &Cmd, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        ["settings", ..] if dev.settings_missing() => {
            FakeDevice::out(20, "", "cmd: Can't find service: settings")
        }
        ["settings", "get", ns, key] => {
            let v = dev.setting(ns, key).unwrap_or_else(|| "null".into());
            FakeDevice::out(0, format!("{v}\n"), "")
        }
        ["settings", "put", ns, key, value] => {
            dev.set_setting(ns, key, value);
            FakeDevice::out(0, "", "")
        }
        ["settings", "delete", ns, key] => {
            let gone = dev
                .state
                .lock()
                .unwrap()
                .sys
                .settings
                .remove(&format!("{ns}/{key}"))
                .is_some();
            FakeDevice::out(0, format!("Deleted {} rows\n", u8::from(gone)), "")
        }
        ["rm", "-rf", path] => {
            dev.remove_tree(path);
            FakeDevice::out(0, "", "")
        }
        ["stop"] if cmd.is_root() => {
            let mut st = dev.state.lock().unwrap();
            st.sys.framework_running = false;
            st.pkg.drop_unwritten_grants();
            drop(st);
            FakeDevice::out(0, "", "")
        }
        ["start"] if cmd.is_root() => {
            let mut st = dev.state.lock().unwrap();
            st.sys.framework_running = true;
            st.sys.settings_down = std::mem::take(&mut st.sys.settings_late);
            drop(st);
            FakeDevice::out(0, "", "")
        }
        ["getprop", "sys.boot_completed"] => {
            let up = dev.framework_running();
            FakeDevice::out(0, if up { "1\n" } else { "\n" }, "")
        }
        ["cat", path] => match dev.file(path) {
            Some((data, _)) => FakeDevice::out(0, data, ""),
            None => FakeDevice::out(1, "", &format!("cat: {path}: No such file or directory")),
        },
        ["abx2xml", path, "-"] => match dev.file(path) {
            Some((data, _)) if data.starts_with(b"ABX\0") => {
                FakeDevice::out(0, data[4..].to_vec(), "")
            }
            _ => FakeDevice::out(1, "", "abx2xml: not binary XML"),
        },
        ["cmd", "wifi", ..] => return wifi(dev, a),
        ["xml2abx", "-i", path] if cmd.is_root() => {
            let fail = std::mem::take(&mut dev.state.lock().unwrap().sys.fail_xml2abx);
            match dev.file(path) {
                Some(_) if fail => FakeDevice::out(1, "", "xml2abx: java.io.IOException"),
                Some((data, mtime)) => {
                    let mut v = b"ABX\0".to_vec();
                    v.extend_from_slice(&data);
                    dev.put_file(path, &v, mtime);
                    FakeDevice::out(0, "", "")
                }
                None => FakeDevice::out(1, "", "xml2abx: no such file"),
            }
        }
        // `chown` (which sets owners) is in fake/apps.rs.
        ["chmod", _, path] | ["restorecon", path] if cmd.is_root() => {
            FakeDevice::out(if dev.exists(path) { 0 } else { 1 }, "", "")
        }
        ["mv", from, to] if cmd.is_root() => match dev.file(from) {
            Some((data, mtime)) => {
                let owner = dev.owner(from);
                dev.remove_tree(from);
                dev.put_file(to, &data, mtime);
                if let Some(o) = owner {
                    dev.state
                        .lock()
                        .unwrap()
                        .pkg
                        .owners
                        .insert(to.to_string(), o);
                }
                FakeDevice::out(0, "", "")
            }
            None => FakeDevice::out(1, "", "mv: no such file"),
        },
        ["rm", "-f", path] => {
            dev.remove_tree(path);
            FakeDevice::out(0, "", "")
        }
        ["pm", "path", "android"] => {
            if dev.framework_running() {
                FakeDevice::out(0, "package:/system/framework/framework-res.apk\n", "")
            } else {
                FakeDevice::out(1, "", "cmd: Can't find service: package")
            }
        }
        _ => return None,
    };
    Some(out)
}

/// `cmd wifi add-network` and `cmd wifi list-networks` like API 37 (spike 2026-12-21):
/// a network Android refuses (passphrase not 8–63 characters, unknown type) gives exit 0
/// and no output, and is simply not added.
fn wifi(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    if dev.info.sdk < 30 {
        return Some(FakeDevice::out(255, "", "Unknown command"));
    }
    let out = match a {
        ["cmd", "wifi", "add-network", ssid, kind, rest @ ..] => {
            let hidden = rest.contains(&"-h");
            let pass = rest.iter().find(|x| **x != "-h").map(|s| s.to_string());
            let ok = match *kind {
                "open" | "owe" => pass.is_none(),
                "wpa2" | "wpa3" => pass
                    .as_ref()
                    .is_some_and(|p| (8..=63).contains(&p.chars().count())),
                _ => false,
            };
            if ok {
                let mut st = dev.state.lock().unwrap();
                match st.sys.wifi.iter_mut().find(|n| n.0 == *ssid) {
                    Some(n) => *n = (ssid.to_string(), kind.to_string(), pass, hidden),
                    None => st
                        .sys
                        .wifi
                        .push((ssid.to_string(), kind.to_string(), pass, hidden)),
                }
            }
            FakeDevice::out(0, "", "")
        }
        ["cmd", "wifi", "add-network", ..] => FakeDevice::out(
            255,
            "",
            "Invalid args for add-network: java.lang.IllegalArgumentException\n",
        ),
        ["cmd", "wifi", "list-networks"] => {
            let mut s = "Network Id      SSID                         Security type\n".to_string();
            for (id, (ssid, kind, _, _)) in dev.wifi_networks().iter().enumerate() {
                let types: &[&str] = match kind.as_str() {
                    "open" => &["open", "owe^"],
                    "owe" => &["owe "],
                    "wpa2" => &["wpa2-psk", "wpa3-sae^"],
                    _ => &["wpa3-sae"],
                };
                for t in types {
                    s.push_str(&format!("{id:<13}{ssid:<33}{t}\n"));
                }
            }
            FakeDevice::out(0, s, "")
        }
        _ => return None,
    };
    Some(out)
}

/// Words of one shell line as `quote::sh_quote` writes them: '…' quotes, `'\''` for `'`.
fn sh_words(line: &str) -> Vec<String> {
    let (mut words, mut cur, mut any) = (Vec::new(), String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                any = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    cur.push(q);
                }
            }
            '\\' => {
                any = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() => {
                if any {
                    words.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                any = true;
                cur.push(c);
            }
        }
    }
    if any {
        words.push(cur);
    }
    words
}

/// `sh` reading a script from stdin: `echo` lines, `echo "@rc $?"` and `cmd wifi …` lines.
/// The commands are not written to the log: on a phone they run inside that shell, not
/// on an adb command line.
struct ShSink {
    dev: FakeDevice,
    buf: Vec<u8>,
}

impl std::io::Write for ShSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for ShSink {
    fn finish(self: Box<Self>) -> crate::Result<CmdOutput> {
        let text = String::from_utf8_lossy(&self.buf).to_string();
        let (mut out, mut last) = (String::new(), 0);
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line == "echo \"@rc $?\"" {
                out.push_str(&format!("@rc {last}\n"));
                continue;
            }
            let mut w = sh_words(line);
            if w.last().map(String::as_str) == Some("2>&1") {
                w.pop();
            }
            if w.first().map(String::as_str) == Some("echo") {
                out.push_str(&w[1..].join(" "));
                out.push('\n');
                last = 0;
                continue;
            }
            let args: Vec<&str> = w.iter().map(String::as_str).collect();
            match wifi(&self.dev, &args) {
                Some(o) => {
                    out.push_str(&o.text());
                    out.push_str(&o.stderr);
                    if !o.stderr.is_empty() && !o.stderr.ends_with('\n') {
                        out.push('\n');
                    }
                    last = o.code;
                }
                None => {
                    out.push_str("sh: not found\n");
                    last = 127;
                }
            }
        }
        Ok(FakeDevice::out(0, out, ""))
    }
}

/// `sh -c WRITE_FILE_SCRIPT sh <path>`: stdin becomes the file.
struct FileSink {
    dev: FakeDevice,
    path: String,
    buf: Vec<u8>,
}

impl std::io::Write for FileSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for FileSink {
    fn finish(self: Box<Self>) -> crate::Result<CmdOutput> {
        self.dev.put_file(&self.path, &self.buf, 1_700_000_000);
        Ok(FakeDevice::out(0, "", ""))
    }
}

pub(super) fn write_stream(dev: &FakeDevice, a: &[&str]) -> Option<Box<dyn SinkStream>> {
    match a {
        ["sh"] => Some(Box::new(ShSink {
            dev: dev.clone(),
            buf: Vec::new(),
        })),
        ["sh", "-c", script, "sh", path] if *script == WRITE_FILE_SCRIPT => {
            Some(Box::new(FileSink {
                dev: dev.clone(),
                path: path.to_string(),
                buf: Vec::new(),
            }))
        }
        _ => None,
    }
}

//! Fake phone: settings, phonehop's temp folder and the Android framework.

use std::collections::BTreeMap;

use super::{FakeDevice, LostSwap};
use crate::category::wifi::store_path;
use crate::device::cmd::Cmd;
use crate::device::framework::SWAP_SCRIPT;
use crate::device::root_shell::WRITE_FILE_SCRIPT;
use crate::device::{CmdOutput, SinkStream};

/// A saved Wi-Fi network: (ssid, add-network type, passphrase, hidden).
pub type FakeWifi = (String, String, Option<String>, bool);

#[derive(Debug)]
pub(super) struct SysState {
    settings: BTreeMap<String, String>,
    pub(super) framework_running: bool,
    framework_stops: u32,
    settings_down: u32,
    /// See `FakeDevice::starts_slowly`.
    pub(super) starting_for: u32,
    pub(super) unlocks_itself_after: Option<u32>,
    pub(super) unlocking_for: u32,
    pub(super) unclear: (u32, Option<CmdOutput>),
    /// A swap that goes on without adb: from, to, looks until it is done.
    late_swap: Option<(String, String, u32)>,
    wifi: Vec<FakeWifi>,
    /// Networks added, but not in the store yet: `stop` loses them.
    wifi_unsaved: Vec<String>,
    /// Looks at the store until Android writes it.
    wifi_save_in: Option<u32>,
}

impl Default for SysState {
    fn default() -> Self {
        SysState {
            settings: BTreeMap::new(),
            framework_running: true,
            framework_stops: 0,
            settings_down: 0,
            starting_for: 0,
            unlocks_itself_after: None,
            unlocking_for: 0,
            unclear: Default::default(),
            late_swap: None,
            wifi: Vec::new(),
            wifi_unsaved: Vec::new(),
            wifi_save_in: None,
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

    pub fn framework_running(&self) -> bool {
        self.state.lock().unwrap().sys.framework_running
    }

    /// How often Android was stopped.
    pub fn framework_stops(&self) -> u32 {
        self.state.lock().unwrap().sys.framework_stops
    }

    /// Counts a look at Android's Wi-Fi store, which may be when Android writes it.
    fn look_at_wifi_store(&self, path: &str) -> &Self {
        if path != store_path(self.info.sdk) {
            return self;
        }
        if !self.exists(path) {
            self.write_wifi_store(); // a phone has one from its first start
        }
        let mut st = self.state.lock().unwrap();
        if let Some(n) = st.sys.wifi_save_in.as_mut() {
            *n = n.saturating_sub(1);
            if *n == 0 {
                st.sys.wifi_save_in = None;
                st.sys.wifi_unsaved.clear();
                drop(st);
                self.write_wifi_store();
            }
        }
        self
    }

    /// Writes the saved networks to Android's Wi-Fi store, as Android does.
    fn write_wifi_store(&self) {
        let st = self.state.lock().unwrap();
        let saved = st
            .sys
            .wifi
            .iter()
            .filter(|n| !st.sys.wifi_unsaved.contains(&n.0));
        let quoted = |t: &str| {
            let t = t
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!("&quot;{}&quot;", t.replace('"', "&quot;"))
        };
        let mut x = String::from("<WifiConfigStoreData><NetworkList>");
        for (ssid, kind, pass, hidden) in saved {
            let key = match kind.as_str() {
                "open" => "NONE",
                "owe" => "OWE",
                "wpa2" => "WPA_PSK",
                _ => "SAE",
            };
            let ssid = quoted(ssid);
            x.push_str(&format!("<Network><WifiConfiguration><string name=\"ConfigKey\">{ssid}{key}</string><string name=\"SSID\">{ssid}</string>"));
            if let Some(p) = pass {
                x.push_str(&format!(
                    "<string name=\"PreSharedKey\">{}</string>",
                    quoted(p)
                ));
            }
            x.push_str(&format!(
                "<boolean name=\"HiddenSSID\" value=\"{hidden}\" /></WifiConfiguration></Network>"
            ));
        }
        x.push_str("</NetworkList></WifiConfigStoreData>");
        drop(st);
        self.put_file(store_path(self.info.sdk), x.as_bytes(), 1_700_000_000);
    }

    /// No settings service: the framework is stopped, or just started (see above).
    fn settings_missing(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if !st.sys.framework_running || st.sys.starting_for > 0 {
            return true;
        }
        if st.sys.settings_down > 0 {
            st.sys.settings_down -= 1;
            return true;
        }
        false
    }
}

pub(super) fn run(dev: &FakeDevice, cmd: &Cmd, a: &[&str]) -> Option<CmdOutput> {
    let out = match a {
        // The fake phone's clock stands still at the time tar gives a file it was writing.
        ["date", "+%s"] => FakeDevice::out(0, format!("{}\n", dev.phone_now()), ""),
        ["settings", ..] if dev.settings_missing() => {
            FakeDevice::out(20, "", "cmd: Can't find service: settings")
        }
        ["settings", "put" | "delete", ..]
            if !cmd.is_root() && dev.state.lock().unwrap().faults.usb_security_off =>
        {
            FakeDevice::out(
                255,
                "",
                "\nException occurred while executing 'put':\njava.lang.SecurityException: Permission denial: writing to settings requires:android.permission.WRITE_SECURE_SETTINGS\n",
            )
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
        ["rm", "-f", paths @ ..] if !paths.is_empty() => {
            let mut why = String::new();
            for path in paths {
                if !dev.remove_file(path) {
                    why.push_str(&format!("rm: {path}: Is a directory\n"));
                }
            }
            FakeDevice::out(i32::from(!why.is_empty()), "", &why)
        }
        ["stop"] if cmd.is_root() => {
            let mut st = dev.state.lock().unwrap();
            st.sys.framework_running = false;
            st.sys.framework_stops += 1;
            let unsaved = std::mem::take(&mut st.sys.wifi_unsaved);
            st.sys.wifi.retain(|n| !unsaved.contains(&n.0));
            st.sys.wifi_save_in = None;
            let delay = st.faults.grant_write_delay;
            st.pkg.drop_unwritten_grants(delay);
            drop(st);
            FakeDevice::out(0, "", "")
        }
        ["start"] if cmd.is_root() => {
            let mut st = dev.state.lock().unwrap();
            st.sys.framework_running = true;
            // Android has read the old file by now, and writes it over the new one later.
            if let Some((from, ..)) = st.sys.late_swap.take() {
                drop(st);
                dev.remove_tree(&from);
                st = dev.state.lock().unwrap();
            }
            st.sys.settings_down = std::mem::take(&mut st.faults.settings_late);
            drop(st);
            FakeDevice::out(0, "", "")
        }
        // In one shell: once it runs, neither the cable nor root can stop it halfway.
        ["sh", "-c", script, "sh", from, to] if *script == SWAP_SCRIPT => {
            run(dev, cmd, &["stop"]);
            let lost = dev.state.lock().unwrap().faults.swap.take();
            if let Some(LostSwap::DoneAfter(looks)) = lost {
                let late = (from.to_string(), to.to_string(), looks);
                dev.state.lock().unwrap().sys.late_swap = Some(late);
            }
            if lost.is_some() {
                return Some(FakeDevice::out(0, "", "")); // nobody hears this
            }
            let moved = run(dev, cmd, &["mv", from, to])?;
            run(dev, cmd, &["start"]);
            FakeDevice::out(moved.code, "@stopping\n@started\n", &moved.stderr)
        }
        ["ls", "-d", path] => {
            let mut st = dev.state.lock().unwrap();
            let late = st.sys.late_swap.take_if(|(from, _, looks)| {
                *looks = looks.saturating_sub(u32::from(from == path));
                *looks == 0
            });
            drop(st);
            if let Some((from, to, _)) = late {
                run(dev, cmd, &["mv", &from, &to]);
                run(dev, cmd, &["start"]);
            }
            if dev.exists(path) {
                FakeDevice::out(0, format!("{path}\n"), "")
            } else {
                FakeDevice::out(1, "", &format!("ls: {path}: No such file or directory\n"))
            }
        }
        ["getprop", "sys.boot_completed"] => {
            let mut st = dev.state.lock().unwrap();
            let up = st.sys.starting_for == 0; // it stays 1 after a `stop`
            st.sys.starting_for = st.sys.starting_for.saturating_sub(1);
            FakeDevice::out(0, if up { "1\n" } else { "\n" }, "")
        }
        ["am", "get-started-user-state", "0"] => {
            let mut st = dev.state.lock().unwrap();
            if st.sys.unclear.0 > 0 {
                st.sys.unclear.0 -= 1;
                return st.sys.unclear.1.clone();
            }
            if let Some(looks) = st.sys.unlocks_itself_after.as_mut() {
                *looks = looks.saturating_sub(1);
            }
            if !st.sys.framework_running {
                FakeDevice::out(20, "", "cmd: Can't find service: activity")
            } else if st.sys.starting_for > 0 {
                FakeDevice::out(0, "BOOTING\n", "")
            } else if st.fs.locked {
                if st.sys.unlocks_itself_after == Some(0) {
                    st.fs.locked = false;
                }
                FakeDevice::out(0, "RUNNING_LOCKED\n", "")
            } else if st.sys.unlocking_for > 0 {
                st.sys.unlocking_for -= 1;
                FakeDevice::out(0, "RUNNING_UNLOCKING\n", "")
            } else {
                FakeDevice::out(0, "RUNNING_UNLOCKED\n", "")
            }
        }
        ["cat", path] => match dev.look_at_wifi_store(path).file(path) {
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
            let fail = std::mem::take(&mut dev.state.lock().unwrap().faults.fail_xml2abx);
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
        // `chown` (which sets owners) is in packages.rs.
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
        ["pm", ..] if dev.state.lock().unwrap().sys.starting_for > 0 => {
            FakeDevice::out(20, "", "cmd: Can't find service: package")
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
/// and no output, and is simply not added. Android 11 differs (`WifiShellCommand` in its
/// source): it has no hidden networks, its list has other names for the types, and no rows
/// for automatic upgrades.
fn wifi(dev: &FakeDevice, a: &[&str]) -> Option<CmdOutput> {
    if dev.info.sdk < 30 {
        return Some(FakeDevice::out(255, "", "Unknown command"));
    }
    let out = match a {
        ["cmd", "wifi", "add-network", ssid, kind, rest @ ..] => {
            let android_11 = dev.info.sdk == 30;
            let asks_hidden = rest.contains(&"-h");
            let hidden = asks_hidden && !android_11;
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
                match st.faults.wifi_saved_after {
                    Some(looks) => {
                        st.sys.wifi_unsaved.push(ssid.to_string());
                        st.sys.wifi_save_in.get_or_insert(looks);
                    }
                    None => {
                        drop(st);
                        dev.write_wifi_store();
                    }
                }
            }
            let says = if asks_hidden && android_11 {
                "Ignoring unknown option -h\n"
            } else {
                ""
            };
            FakeDevice::out(0, says, "")
        }
        ["cmd", "wifi", "add-network", ..] => FakeDevice::out(
            255,
            "",
            "Invalid args for add-network: java.lang.IllegalArgumentException\n",
        ),
        ["cmd", "wifi", "list-networks"] if dev.wifi_networks().is_empty() => {
            FakeDevice::out(0, "No networks\n", "")
        }
        ["cmd", "wifi", "list-networks"] => {
            let mut s = "Network Id      SSID                         Security type\n".to_string();
            for (id, (ssid, kind, _, _)) in dev.wifi_networks().iter().enumerate() {
                let types: &[&str] = match kind.as_str() {
                    kind if dev.info.sdk == 30 => &[kind],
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
    /// See `Cmd::confirmed`.
    confirmed: bool,
    /// See `FakeDevice::lose_next_file_write_after`.
    lost_after: Option<usize>,
}

impl std::io::Write for FileSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let room = self
            .lost_after
            .map_or(b.len(), |n| n.saturating_sub(self.buf.len()));
        self.buf.extend_from_slice(&b[..room.min(b.len())]);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SinkStream for FileSink {
    fn finish(self: Box<Self>) -> crate::Result<CmdOutput> {
        self.dev.put_file(&self.path, &self.buf, 1_700_000_000);
        let ok = self.confirmed && self.lost_after.is_none();
        Ok(FakeDevice::out(0, if ok { "@ok\n" } else { "" }, ""))
    }
}

pub(super) fn write_stream(
    dev: &FakeDevice,
    a: &[&str],
    confirmed: bool,
) -> Option<Box<dyn SinkStream>> {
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
                confirmed,
                lost_after: dev
                    .state
                    .lock()
                    .unwrap()
                    .faults
                    .file_write_lost_after
                    .take(),
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;

    fn wifi(d: &FakeDevice, args: &[&str]) -> CmdOutput {
        d.run(&Cmd::new("cmd").arg("wifi").args(args.iter().copied()))
            .unwrap()
    }

    #[test]
    fn android_11_lists_networks_in_its_own_words() {
        let list = |sdk: u32| {
            let d = FakeDevice::android(sdk);
            assert_eq!(wifi(&d, &["list-networks"]).text(), "No networks\n");
            for args in [
                &["add-network", "Home", "wpa2", "homepass1"][..],
                &["add-network", "New", "wpa3", "homepass1"],
                &["add-network", "Cafe", "open"],
                &["add-network", "Shop", "owe"],
            ] {
                assert_eq!(wifi(&d, args).code, 0);
            }
            let rows = wifi(&d, &["list-networks"]).text();
            let kinds = rows.lines().skip(1).map(|l| l[46..].trim_end().to_string());
            kinds.collect::<Vec<_>>()
        };
        assert_eq!(list(30), ["wpa2", "wpa3", "open", "owe"]);
        let later = ["wpa2-psk", "wpa3-sae^", "wpa3-sae", "open", "owe^", "owe"];
        assert_eq!(list(31), later);
        assert_eq!(list(36), later);
    }

    #[test]
    fn android_11_does_not_know_hidden_networks() {
        for (sdk, hidden, says) in [
            (30, false, "Ignoring unknown option -h\n"),
            (31, true, ""),
            (36, true, ""),
        ] {
            let d = FakeDevice::android(sdk);
            let out = wifi(&d, &["add-network", "Home", "wpa2", "homepass1", "-h"]);
            assert_eq!((out.code, out.text().as_str()), (0, says), "{sdk}");
            assert_eq!(d.wifi_networks()[0].3, hidden, "{sdk}");
        }
    }
}

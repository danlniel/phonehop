//! Wi-Fi networks (spec §8.6): read from WifiConfigStore.xml as root; added back with
//! `cmd wifi add-network` (Android 11+, no root), fed through a shell's stdin so no
//! password is ever in a command line on the computer.

use std::io::Write;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::device::cmd::Cmd;
use crate::device::{Device, root_shell};
use crate::format::crypto::Hidden;
use crate::format::part_reader::SeriesReader;
use crate::format::part_writer::{PartSeriesWriter, append_json_entry};
use crate::xml::{self, Element};
use crate::{Error, Result};

pub const STORE_NEW: &str = "/data/misc/apexdata/com.android.wifi/WifiConfigStore.xml";
pub const STORE_OLD: &str = "/data/misc/wifi/WifiConfigStore.xml";
pub const ENTRY: &str = "wifi.json";

pub fn store_path(sdk: u32) -> &'static str {
    if sdk >= 30 { STORE_NEW } else { STORE_OLD }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    Open,
    Owe,
    Wpa2,
    Wpa3,
}

impl Security {
    /// The type argument of `cmd wifi add-network`.
    pub fn add_network_arg(self) -> &'static str {
        match self {
            Security::Open => "open",
            Security::Owe => "owe",
            Security::Wpa2 => "wpa2",
            Security::Wpa3 => "wpa3",
        }
    }

    /// The type column of `cmd wifi list-networks`: Android 11 says `wpa2` and `wpa3`,
    /// later versions `wpa2-psk` and `wpa3-sae` (WifiShellCommand).
    pub fn list_networks_labels(self) -> &'static [&'static str] {
        match self {
            Security::Open => &["open"],
            Security::Owe => &["owe"],
            Security::Wpa2 => &["wpa2-psk", "wpa2"],
            Security::Wpa3 => &["wpa3-sae", "wpa3"],
        }
    }
}

/// A saved network. Its Debug output hides the passphrase (spec §10).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub ssid: String,
    pub security: Security,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub hidden: bool,
}

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Network")
            .field("ssid", &self.ssid)
            .field("security", &self.security)
            .field("passphrase", &self.passphrase.as_ref().map(|_| Hidden))
            .field("hidden", &self.hidden)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiBackup {
    pub networks: Vec<Network>,
    /// Networks left out, each "<name>: <why>".
    #[serde(default)]
    pub skipped: Vec<String>,
}

/// `"text"` → `text`; hex (non-text names and raw keys) → None.
fn quoted(s: &str) -> Option<String> {
    s.strip_prefix('"')?.strip_suffix('"').map(str::to_string)
}

fn network(conf: &Element) -> std::result::Result<Network, String> {
    let text = |name: &str| {
        conf.named("string", name)
            .map(Element::text)
            .unwrap_or_default()
    };
    let raw_ssid = text("SSID");
    let ssid =
        quoted(&raw_ssid).ok_or_else(|| format!("{raw_ssid}: the network name is not text"))?;
    let key = text("ConfigKey");
    let kind = key.rsplit('"').next().unwrap_or("");
    let security = match kind {
        "NONE" => Security::Open,
        "OWE" => Security::Owe,
        "WPA_PSK" => Security::Wpa2,
        "SAE" => Security::Wpa3,
        "WEP" => return Err(format!("{ssid}: WEP is outdated and not restored")),
        other => {
            return Err(format!(
                "{ssid}: an enterprise or other network ({other}); add it by hand"
            ));
        }
    };
    let passphrase = match security {
        Security::Wpa2 | Security::Wpa3 => Some(
            quoted(&text("PreSharedKey"))
                .ok_or_else(|| format!("{ssid}: the password is stored as a raw key"))?,
        ),
        Security::Open | Security::Owe => None,
    };
    let hidden = conf
        .named("boolean", "HiddenSSID")
        .and_then(|e| e.attr("value"))
        == Some("true");
    Ok(Network {
        ssid,
        security,
        passphrase,
        hidden,
    })
}

pub fn parse_store(text: &str) -> Result<WifiBackup> {
    let doc = xml::parse(text)?;
    let list = doc
        .root
        .child("NetworkList")
        .ok_or_else(|| Error::Parse("WifiConfigStore.xml has no NetworkList".into()))?;
    let mut b = WifiBackup::default();
    for net in list.elements().filter(|e| e.name == "Network") {
        if let Some(conf) = net.child("WifiConfiguration") {
            match network(conf) {
                Ok(n) => b.networks.push(n),
                Err(why) => b.skipped.push(why),
            }
        }
    }
    Ok(b)
}

/// Root: reads the store and writes `wifi.json` into the series.
pub fn backup(dev: &dyn Device, writer: &mut PartSeriesWriter) -> Result<WifiBackup> {
    let (text, _) = root_shell::read_phone_xml(dev, store_path(dev.info().sdk))?;
    let b = parse_store(&text)?;
    append_json_entry(writer, ENTRY, &b)?;
    Ok(b)
}

pub fn read_backup(series: SeriesReader) -> Result<WifiBackup> {
    series.read_json_entry(ENTRY)
}

/// How long Android may take to write new networks to its store: about 10–15 s after a
/// change (spike 2026-12-21).
pub const SAVE_TIMEOUT: Duration = Duration::from_secs(60);

/// Marks the start of `cmd wifi list-networks` in the restore output.
const LIST_MARK: &str = "@list";

/// The lines fed to `sh` on the phone: per network a marker, the command, its exit code;
/// then the phone's list of networks, since `add-network` exits 0 also when Android
/// refuses a network (spike 2026-12-21).
pub fn restore_script(networks: &[Network]) -> String {
    let mut s = String::new();
    for (i, n) in networks.iter().enumerate() {
        let mut cmd = Cmd::new("cmd")
            .args(["wifi", "add-network"])
            .arg(n.ssid.as_str())
            .arg(n.security.add_network_arg());
        if let Some(p) = &n.passphrase {
            cmd = cmd.arg(p.as_str());
        }
        if n.hidden {
            cmd = cmd.arg("-h");
        }
        s.push_str(&format!(
            "echo '@net {i}'\n{} 2>&1\necho \"@rc $?\"\n",
            cmd.render()
        ));
    }
    s.push_str(&format!(
        "echo '{LIST_MARK}'\n{} 2>&1\n",
        Cmd::new("cmd").args(["wifi", "list-networks"]).render()
    ));
    s
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WifiRestoreStats {
    pub added: u64,
    /// (network name, the phone's message)
    pub failed: Vec<(String, String)>,
}

/// One row of `cmd wifi list-networks`: `<id>  <ssid, padded>  <type>`. The automatic
/// upgrade twins (`wpa3-sae^`, `owe^`) and the header give None.
fn list_row(line: &str) -> Option<(String, String)> {
    let (rest, kind) = line.trim_end().rsplit_once(char::is_whitespace)?;
    if kind.ends_with('^') {
        return None;
    }
    let (id, ssid) = rest.trim_start().split_once(char::is_whitespace)?;
    id.parse::<u32>().ok()?;
    Some((ssid.trim().to_string(), kind.to_string()))
}

pub fn parse_restore_output(out: &str, networks: &[Network]) -> WifiRestoreStats {
    // Per network: None = no answer, Some(Ok) = exit 0, Some(Err(message)).
    let mut answers: Vec<Option<std::result::Result<(), String>>> = vec![None; networks.len()];
    let mut listed: Option<Vec<(String, String)>> = None;
    let mut cur: Option<usize> = None;
    let mut msg = String::new();
    for l in out.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some(rows) = listed.as_mut() {
            rows.extend(list_row(l));
        } else if l == LIST_MARK {
            listed = Some(Vec::new());
        } else if let Some(i) = l.strip_prefix("@net ") {
            cur = i.trim().parse().ok().filter(|i| *i < networks.len());
            msg.clear();
        } else if let Some(rc) = l.strip_prefix("@rc ") {
            if let Some(i) = cur.take() {
                answers[i] = Some(if rc.trim() == "0" {
                    Ok(())
                } else if msg.trim().is_empty() {
                    Err(format!("exit {}", rc.trim()))
                } else {
                    Err(msg.trim().to_string())
                });
            }
        } else if cur.is_some() {
            msg.push_str(l);
            msg.push(' ');
        }
    }
    let mut st = WifiRestoreStats::default();
    for (n, answer) in networks.iter().zip(answers) {
        let why = match (answer, &listed) {
            (None, _) => "no answer from the phone".to_string(),
            // Should the phone repeat the passphrase in its message, it is hidden.
            (Some(Err(m)), _) => match n.passphrase.as_deref() {
                Some(p) if !p.is_empty() => m.replace(p, "***"),
                _ => m,
            },
            (Some(Ok(())), None) => {
                "could not check: the phone did not list its Wi-Fi networks".to_string()
            }
            (Some(Ok(())), Some(rows))
                if rows.iter().any(|(s, t)| {
                    s == n.ssid.trim() && n.security.list_networks_labels().contains(&t.as_str())
                }) =>
            {
                st.added += 1;
                continue;
            }
            (Some(Ok(())), Some(_)) => {
                "the phone refused this network (check its password)".to_string()
            }
        };
        st.failed.push((n.ssid.clone(), why));
    }
    st
}

/// Adds the networks on an Android 11+ phone (no root needed). Adding a network the phone
/// already has updates it. Android 11 ignores the hidden flag, and a hidden network saved as
/// a visible one never connects: such a network is not sent there.
pub fn restore(dev: &dyn Device, networks: &[Network]) -> Result<WifiRestoreStats> {
    let android_11 = dev.info().sdk == 30;
    let (send, hidden): (Vec<Network>, Vec<Network>) = networks
        .iter()
        .cloned()
        .partition(|n| !(android_11 && n.hidden));
    let mut st = if send.is_empty() {
        WifiRestoreStats::default()
    } else {
        let mut sink = dev.write_stream(&Cmd::new("sh"))?;
        let wrote = sink.write_all(restore_script(&send).as_bytes());
        let out = sink.finish()?;
        wrote?;
        parse_restore_output(&out.text(), &send)
    };
    let why = "Android 11 cannot add a hidden network; add it by hand";
    st.failed
        .extend(hidden.into_iter().map(|n| (n.ssid, why.to_string())));
    Ok(st)
}

/// Root: waits until Android has written `networks` to its store, up to `timeout`, and
/// returns the names of those it has not. Android writes a change some seconds later, and a
/// network it has not written when it is stopped is lost.
pub fn wait_until_saved(
    dev: &dyn Device,
    networks: &[Network],
    timeout: Duration,
) -> Result<Vec<String>> {
    let every = (timeout / 20).min(Duration::from_secs(2));
    let until = Instant::now() + timeout;
    loop {
        let (text, _) = root_shell::read_phone_xml(dev, store_path(dev.info().sdk))?;
        let saved = parse_store(&text)?.networks;
        let missing: Vec<String> = networks
            .iter()
            .filter(|n| !saved.contains(n))
            .map(|n| n.ssid.clone())
            .collect();
        if missing.is_empty() || Instant::now() >= until {
            return Ok(missing);
        }
        std::thread::sleep(every);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
    use crate::model::category::CategoryId;
    use crate::model::phone::RootMode;
    use crate::test_support::{fixture, part_spec};

    fn net(ssid: &str, security: Security, pass: Option<&str>, hidden: bool) -> Network {
        Network {
            ssid: ssid.into(),
            security,
            passphrase: pass.map(str::to_string),
            hidden,
        }
    }

    const REFUSED: &str = "the phone refused this network (check its password)";

    #[test]
    fn reads_the_emulators_store() {
        let b = parse_store(&fixture("wifi-config-store.xml")).unwrap();
        let find = |s: &str| b.networks.iter().find(|n| n.ssid == s).cloned();
        assert_eq!(
            find("e2e-wpa2"),
            Some(net("e2e-wpa2", Security::Wpa2, Some("e2epass123"), false))
        );
        assert_eq!(
            find("e2e-wpa3"),
            Some(net("e2e-wpa3", Security::Wpa3, Some("e2epass123"), false))
        );
        assert_eq!(
            find("e2e-open"),
            Some(net("e2e-open", Security::Open, None, false))
        );
        assert_eq!(
            find("e2e-owe"),
            Some(net("e2e-owe", Security::Owe, None, false))
        );
        assert_eq!(find("e2e-hidden").map(|n| n.hidden), Some(true));
        assert_eq!(
            find("Cafe 'Bob' \"5G\""),
            Some(net(
                "Cafe 'Bob' \"5G\"",
                Security::Wpa2,
                Some("p$ss w0rd\\\"'x"),
                false
            ))
        );
        assert_eq!(
            find("Café-ü"),
            Some(net("Café-ü", Security::Wpa3, Some("pässwörd123"), false))
        );
        assert_eq!((b.networks.len(), b.skipped.len()), (8, 0));
    }

    #[test]
    fn skips_what_cannot_be_added_back_and_says_why() {
        let xml = r#"<WifiConfigStoreData><NetworkList>
<Network><WifiConfiguration><string name="ConfigKey">&quot;Corp&quot;WPA_EAP</string><string name="SSID">&quot;Corp&quot;</string></WifiConfiguration></Network>
<Network><WifiConfiguration><string name="ConfigKey">&quot;Old&quot;WEP</string><string name="SSID">&quot;Old&quot;</string></WifiConfiguration></Network>
<Network><WifiConfiguration><string name="ConfigKey">&quot;Raw&quot;WPA_PSK</string><string name="SSID">&quot;Raw&quot;</string><string name="PreSharedKey">0123abcd</string></WifiConfiguration></Network>
<Network><WifiConfiguration><string name="ConfigKey">c0ffeeWPA_PSK</string><string name="SSID">c0ffee</string></WifiConfiguration></Network>
</NetworkList></WifiConfigStoreData>"#;
        let b = parse_store(xml).unwrap();
        assert!(b.networks.is_empty());
        assert_eq!(b.skipped.len(), 4);
        assert!(
            b.skipped[0].starts_with("Corp: an enterprise"),
            "{:?}",
            b.skipped
        );
        assert!(b.skipped[1].contains("WEP"));
        assert!(b.skipped[2].contains("raw key"));
        assert!(b.skipped[3].contains("not text"));
        assert!(parse_store("<WifiConfigStoreData/>").is_err());
    }

    #[test]
    fn backup_and_read_back_through_a_part() {
        let tmp = tempfile::tempdir().unwrap();
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.put_file(STORE_NEW, fixture("wifi-config-store.xml").as_bytes(), 1);
        let mut w = PartSeriesWriter::new(part_spec(tmp.path(), "wifi", CategoryId::Wifi));
        let b = backup(&dev, &mut w).unwrap();
        let parts = w.finish().unwrap();
        assert_eq!(parts[0].path, "wifi.0001.tar.zst");
        assert_eq!(
            read_backup(SeriesReader::new(tmp.path(), &parts, None)).unwrap(),
            b
        );
        let mut w =
            PartSeriesWriter::new(part_spec(&tmp.path().join("x"), "wifi", CategoryId::Wifi));
        assert!(
            backup(&FakeDevice::android(34), &mut w).is_err(),
            "needs root"
        );
        w.abort();
    }

    #[test]
    fn the_script_ends_by_listing_the_phones_networks() {
        let s = restore_script(&[net("Home", Security::Wpa2, Some("s3cret pass"), true)]);
        assert_eq!(
            s,
            "echo '@net 0'\ncmd wifi add-network Home wpa2 's3cret pass' -h 2>&1\necho \"@rc $?\"\necho '@list'\ncmd wifi list-networks 2>&1\n"
        );
    }

    #[test]
    fn restores_through_stdin_without_root_and_never_shows_a_password() {
        let dev = FakeDevice::android(31);
        let nets = vec![
            net("Home & Co's", Security::Wpa2, Some("s3cret pass"), false),
            net("Hidden", Security::Wpa3, Some("another1"), true),
            net("Cafe", Security::Open, None, false),
            net("Too short", Security::Wpa2, Some("abc"), false),
        ];
        let st = restore(&dev, &nets).unwrap();
        assert_eq!(
            st,
            WifiRestoreStats {
                added: 3,
                failed: vec![("Too short".into(), REFUSED.into())]
            }
        );
        assert_eq!(
            dev.wifi_networks(),
            vec![
                (
                    "Home & Co's".into(),
                    "wpa2".into(),
                    Some("s3cret pass".into()),
                    false
                ),
                (
                    "Hidden".into(),
                    "wpa3".into(),
                    Some("another1".into()),
                    true
                ),
                ("Cafe".into(), "open".into(), None, false),
            ]
        );
        assert!(
            dev.log()
                .iter()
                .all(|c| !c.contains("s3cret") && !c.contains("another1")),
            "{:?}",
            dev.log()
        );
    }

    /// Spike 2026-12-21: `add-network` exits 0 with no output also when Android refuses a
    /// network; only `list-networks` tells. The output and the list come from API 37.
    #[test]
    fn counts_only_networks_the_phone_lists() {
        let out = format!(
            "{}@list\n{}",
            fixture("wifi-restore-script-output.txt"),
            fixture("cmd-wifi-list-networks.txt")
        );
        let nets = vec![
            net(
                "Cafe 'Bob' \"5G\"",
                Security::Wpa2,
                Some("p$ss w0rd"),
                false,
            ),
            net("Café-ü", Security::Wpa3, Some("pässwörd123"), false),
            net("e2e-owe", Security::Owe, None, false),
            net("short", Security::Wpa2, Some("abc"), false),
            net("badtype", Security::Wpa2, Some("whatever1"), false),
        ];
        let st = parse_restore_output(&out, &nets);
        assert_eq!(st.added, 3, "{st:?}");
        assert_eq!(
            st.failed,
            vec![
                ("short".into(), REFUSED.into()),
                ("badtype".into(), REFUSED.into())
            ]
        );
        // A listed name with another type (only the `^` upgrade twin matches) is refused too.
        let wpa3 = [net("e2e-wpa2", Security::Wpa3, Some("e2epass123"), false)];
        let st = parse_restore_output(
            &format!(
                "@net 0\n@rc 0\n@list\n{}",
                fixture("cmd-wifi-list-networks.txt")
            ),
            &wpa3,
        );
        assert_eq!(st.failed, vec![("e2e-wpa2".into(), REFUSED.into())]);
    }

    /// Android 11 lists networks in its own words (`wpa2`, `wpa3`), and ignores `-h`: a
    /// hidden network would be saved as a visible one and never connect (audit A3-05).
    #[test]
    fn android_11_networks_count_and_a_hidden_one_is_not_sent() {
        let nets = vec![
            net("Home", Security::Wpa2, Some("homepass1"), false),
            net("New", Security::Wpa3, Some("newpass12"), false),
            net("Cafe", Security::Open, None, false),
            net("Shop", Security::Owe, None, false),
            net("Attic", Security::Wpa2, Some("atticpass"), true),
        ];
        let dev = FakeDevice::android(30);
        let st = restore(&dev, &nets).unwrap();
        let hidden = "Android 11 cannot add a hidden network; add it by hand";
        assert_eq!(
            st,
            WifiRestoreStats {
                added: 4,
                failed: vec![("Attic".into(), hidden.into())]
            }
        );
        let names: Vec<String> = dev.wifi_networks().into_iter().map(|n| n.0).collect();
        assert_eq!(names, ["Home", "New", "Cafe", "Shop"]);

        let dev = FakeDevice::android(31);
        assert_eq!(restore(&dev, &nets).unwrap().added, 5);
        assert!(dev.wifi_networks()[4].3, "hidden from Android 12 on");
    }

    /// The store cannot be read (here: no root): no point in waiting for it.
    #[test]
    fn a_store_that_cannot_be_read_is_not_waited_for() {
        let dev = FakeDevice::android(34);
        let nets = [net("Home", Security::Wpa2, Some("homepass1"), false)];
        let started = std::time::Instant::now();
        let r = wait_until_saved(&dev, &nets, Duration::from_secs(5));
        assert!(r.is_err(), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Spec §10: a passphrase never reaches a report, event or log, so not Debug either.
    #[test]
    fn debug_output_never_shows_a_password() {
        let n = net("Home", Security::Wpa2, Some("s3cret pass"), false);
        let b = WifiBackup {
            networks: vec![n.clone(), net("Cafe", Security::Open, None, false)],
            skipped: vec![],
        };
        for text in [
            format!("{n:?}"),
            format!("{n:#?}"),
            format!("{b:?}"),
            format!("{b:#?}"),
        ] {
            assert!(!text.contains("s3cret"), "{text}");
            assert!(text.contains("Home"), "{text}");
        }
        assert_eq!(
            format!("{n:?}"),
            "Network { ssid: \"Home\", security: Wpa2, passphrase: Some(***), hidden: false }"
        );
        assert!(format!("{b:?}").contains("passphrase: None"));
    }

    /// Should the phone ever repeat a passphrase in its error, the report gets `***`.
    #[test]
    fn a_password_in_the_phones_answer_is_hidden() {
        let nets = [net("Home", Security::Wpa2, Some("s3cretpass1"), false)];
        let out = "@net 0\nError: bad passphrase s3cretpass1 for Home\n@rc 255\n@list\n";
        let st = parse_restore_output(out, &nets);
        assert_eq!(
            st.failed,
            vec![("Home".into(), "Error: bad passphrase *** for Home".into())]
        );
    }

    #[test]
    fn failures_are_reported_per_network() {
        let out = "@net 0\n@rc 0\n@net 1\nError: Passphrase must be at least 8 characters\n@rc 255\n@list\nNetwork Id      SSID                         Security type\n0            A                                open\n";
        let nets = vec![
            net("A", Security::Open, None, false),
            net("B", Security::Wpa2, Some("short"), false),
            net("C", Security::Open, None, false),
        ];
        let st = parse_restore_output(out, &nets);
        assert_eq!(st.added, 1);
        assert_eq!(
            st.failed,
            vec![
                (
                    "B".into(),
                    "Error: Passphrase must be at least 8 characters".into()
                ),
                ("C".into(), "no answer from the phone".into())
            ]
        );
        // Without the list nothing can be confirmed.
        let st = parse_restore_output("@net 0\n@rc 0\n", &nets[..1]);
        assert_eq!(st.added, 0);
        assert_eq!(
            st.failed,
            vec![(
                "A".into(),
                "could not check: the phone did not list its Wi-Fi networks".into()
            )]
        );
    }
}

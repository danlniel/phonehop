//! Finds the phone a command works on.

use phonehop_core::device::Device;
use phonehop_core::device::adb::AdbDevice;
use phonehop_core::device::parse::ListedDevice;
use phonehop_core::{Error, Result};

use crate::adb_setup;
use crate::cli::Cli;
use crate::fake_setup::{fake_phone, second_fake_phone};

pub const SETUP_HELP: &str = "\
No phone found. On the phone:
  1. Settings > About phone > tap 'Build number' 7 times.
  2. Settings > System > Developer options > turn on 'USB debugging'.
  3. Connect the cable, unlock the phone and tap 'Allow' on the prompt.
  Samsung: turn off Auto Blocker first. Xiaomi: also turn on 'Install via USB'.";

pub enum Phone {
    Adb(AdbDevice),
    #[cfg(feature = "fake")]
    Fake(phonehop_core::fake_phone::FakeDevice),
}

impl Phone {
    pub fn device(&self) -> &dyn Device {
        match self {
            Phone::Adb(d) => d,
            #[cfg(feature = "fake")]
            Phone::Fake(d) => d,
        }
    }
}

pub fn list_phones(cli: &Cli) -> Result<Vec<ListedDevice>> {
    if let Some(p) = fake_phone() {
        let listed = |p: Phone| {
            let i = p.device().info();
            ListedDevice {
                serial: i.serial.clone(),
                state: "device".into(),
                model: Some(i.model.clone()),
            }
        };
        return Ok([Some(p), second_fake_phone()]
            .into_iter()
            .flatten()
            .map(listed)
            .collect());
    }
    adb_setup::adb(cli)?.devices()
}

/// The old and the new phone of a move. The direction is never guessed (spec §8.3): when
/// one is missing, the error lists the phones and a command to paste: `command` with both.
pub fn open_pair(
    cli: &Cli,
    command: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<(Phone, Phone)> {
    let (Some(from), Some(to)) = (from, to) else {
        let all = list_phones(cli)?;
        let ready: Vec<&ListedDevice> = all.iter().filter(|d| d.state == "device").collect();
        let named: Vec<String> = ready
            .iter()
            .map(|d| format!("{} ({})", d.serial, d.model.as_deref().unwrap_or_default()))
            .collect();
        let example = match (from, to, ready.as_slice()) {
            (_, _, [a, b, ..]) => {
                let old = from.unwrap_or(&a.serial);
                let new = to.unwrap_or(if old == a.serial {
                    &b.serial
                } else {
                    &a.serial
                });
                format!(" For example: phonehop {command} --from {old} --to {new}")
            }
            _ => String::new(),
        };
        let found = match named.len() {
            0 => format!("No phone is ready.\n{SETUP_HELP}"),
            1 => format!(
                "Only one phone is ready: {}. Connect both phones.",
                named[0]
            ),
            _ => format!("Connected: {}.{example}", named.join(", ")),
        };
        return Err(Error::Usage(format!(
            "Name the old phone with --from and the new one with --to. {found}"
        )));
    };
    if from == to {
        return Err(Error::Usage(format!(
            "--from and --to name the same phone, {from}: a move needs two phones"
        )));
    }
    if fake_phone().is_some() {
        let pick = |serial: &str| {
            [fake_phone(), second_fake_phone()]
                .into_iter()
                .flatten()
                .find(|p| p.device().info().serial == serial)
                .ok_or_else(|| Error::Usage(format!("phone {serial} is not connected")))
        };
        return Ok((pick(from)?, pick(to)?));
    }
    let adb = adb_setup::adb(cli)?;
    let all = adb.devices()?;
    let old = pick_phone(&all, Some(from))?;
    let new = pick_phone(&all, Some(to))?;
    Ok((
        Phone::Adb(adb.open(&old.serial)?),
        Phone::Adb(adb.open(&new.serial)?),
    ))
}

pub fn open_phone(cli: &Cli, serial: Option<&str>) -> Result<Phone> {
    if let Some(p) = fake_phone() {
        return Ok(p);
    }
    let adb = adb_setup::adb(cli)?;
    let all = adb.devices()?;
    let pick = pick_phone(&all, serial)?;
    Ok(Phone::Adb(adb.open(&pick.serial)?))
}

/// The phone with this serial, or the only one that is ready.
fn pick_phone<'a>(all: &'a [ListedDevice], serial: Option<&str>) -> Result<&'a ListedDevice> {
    let (ready, not_ready): (Vec<&ListedDevice>, Vec<&ListedDevice>) = all
        .iter()
        .filter(|d| serial.is_none_or(|s| d.serial == s))
        .partition(|d| d.state == "device");
    let problem = match (ready.as_slice(), not_ready.as_slice(), serial) {
        ([one], _, _) => return Ok(one),
        ([], [], None) => SETUP_HELP.into(),
        ([], [], Some(s)) => format!("phone {s} is not connected; see `phonehop devices`"),
        ([], waiting, _) => {
            let lines: Vec<String> = waiting.iter().map(|d| not_ready_help(d)).collect();
            lines.join("\n")
        }
        (several, _, _) => {
            let list: Vec<String> = several
                .iter()
                .map(|d| format!("{} ({})", d.serial, d.model.as_deref().unwrap_or_default()))
                .collect();
            format!(
                "Several phones are connected: {}. Pick one with -d SERIAL.",
                list.join(", ")
            )
        }
    };
    Err(Error::Usage(problem))
}

/// The way out of each state that adb lists a phone with, other than `device`.
pub fn not_ready_help(d: &ListedDevice) -> String {
    let help = match d.state.as_str() {
        "unauthorized" | "authorizing" => {
            "Unlock the phone and tap 'Allow' on the USB debugging prompt, then try again."
        }
        "no permissions" => {
            "This computer does not let you use the phone. On Linux, install the udev rules for \
             Android phones (Debian and Ubuntu: the package android-sdk-platform-tools-common), \
             then plug the phone in again."
        }
        "offline" => {
            "The phone does not answer. Unplug it, plug it in again and unlock it, then try again. \
             If that does not help, restart the phone."
        }
        "recovery" | "sideload" | "rescue" | "bootloader" => {
            "Android is not running on the phone. Restart it normally, then try again."
        }
        _ => "The phone is not ready. Unplug it, plug it in again and unlock it, then try again.",
    };
    format!("Phone {} ({}): {help}", d.serial, d.state)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (serial, state): the only answer of adb that matters here.
    fn listed(phones: &[(&str, &str)]) -> Vec<ListedDevice> {
        let phone = |(serial, state): &(&str, &str)| ListedDevice {
            serial: (*serial).into(),
            state: (*state).into(),
            model: (*state == "device").then(|| format!("Model-{serial}")),
        };
        phones.iter().map(phone).collect()
    }

    fn pick(phones: &[(&str, &str)], serial: Option<&str>) -> std::result::Result<String, String> {
        match pick_phone(&listed(phones), serial) {
            Ok(d) => Ok(d.serial.clone()),
            Err(Error::Usage(m)) => Err(m),
            Err(e) => panic!("not a usage error: {e}"),
        }
    }

    #[test]
    fn the_only_ready_phone_is_picked() {
        assert_eq!(pick(&[("A", "device")], None).unwrap(), "A");
        let phones = [("A", "offline"), ("B", "device"), ("C", "unauthorized")];
        assert_eq!(pick(&phones, None).unwrap(), "B");
    }

    #[test]
    fn several_ready_phones_need_a_serial() {
        let phones = [("A", "device"), ("B", "device"), ("C", "offline")];
        let m = pick(&phones, None).unwrap_err();
        assert!(m.contains("A (Model-A), B (Model-B)"), "{m}");
        assert!(m.contains("-d SERIAL") && !m.contains("C ("), "{m}");
        assert_eq!(pick(&phones, Some("B")).unwrap(), "B");
    }

    #[test]
    fn a_serial_that_is_not_listed_is_an_error() {
        for phones in [&[][..], &[("A", "device")]] {
            let m = pick(phones, Some("B")).unwrap_err();
            assert!(m.contains("B is not connected"), "{m}");
        }
    }

    #[test]
    fn no_phone_at_all_shows_how_to_set_one_up() {
        assert_eq!(pick(&[], None).unwrap_err(), SETUP_HELP);
    }

    /// Each state has its own way out, with and without a serial.
    #[test]
    fn a_phone_that_is_not_ready_gets_the_help_it_needs() {
        for (state, help) in [
            ("unauthorized", "tap 'Allow'"),
            ("authorizing", "tap 'Allow'"),
            ("no permissions", "udev"),
            ("offline", "plug it in again"),
            ("recovery", "Restart it normally"),
            ("sideload", "Restart it normally"),
            ("rescue", "Restart it normally"),
            ("bootloader", "Restart it normally"),
            ("something-new", "something-new"),
        ] {
            for serial in [None, Some("A")] {
                let m = pick(&[("A", state)], serial).unwrap_err();
                assert!(m.contains(help) && m.contains(state), "{state}: {m}");
                assert!(m.contains("Phone A"), "{state}: {m}");
                assert!(!m.contains("No phone found"), "{state}: {m}");
                let allow = m.contains("Allow");
                assert_eq!(
                    allow,
                    state.starts_with("author") || state == "unauthorized",
                    "{m}"
                );
            }
        }
    }

    #[test]
    fn several_phones_that_are_not_ready_are_all_named() {
        let phones = [("A", "no permissions"), ("B", "unauthorized")];
        let m = pick(&phones, None).unwrap_err();
        let lines: Vec<&str> = m.lines().collect();
        assert_eq!(lines.len(), 2, "{m}");
        assert!(
            lines[0].contains("Phone A") && lines[0].contains("udev"),
            "{m}"
        );
        assert!(
            lines[1].contains("Phone B") && lines[1].contains("Allow"),
            "{m}"
        );
    }
}

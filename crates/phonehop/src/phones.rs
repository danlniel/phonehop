//! Finds the phone a command works on.

use phonehop_core::device::Device;
use phonehop_core::device::adb::AdbDevice;
use phonehop_core::device::parse::ListedDevice;
use phonehop_core::{Error, Result};

use crate::adb_setup;
use crate::cli::Cli;
use crate::fake_setup::fake_phone;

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
        let i = p.device().info();
        return Ok(vec![ListedDevice {
            serial: i.serial.clone(),
            state: "device".into(),
            model: Some(i.model.clone()),
        }]);
    }
    adb_setup::adb(cli)?.devices()
}

pub fn open_phone(cli: &Cli, serial: Option<&str>) -> Result<Phone> {
    if let Some(p) = fake_phone() {
        return Ok(p);
    }
    let adb = adb_setup::adb(cli)?;
    let all = adb.devices()?;
    let pick = match serial {
        Some(s) => all.iter().find(|d| d.serial == s).ok_or_else(|| {
            Error::Usage(format!(
                "phone {s} is not connected; see `phonehop devices`"
            ))
        })?,
        None => {
            let ready: Vec<&ListedDevice> = all.iter().filter(|d| d.state == "device").collect();
            match ready.as_slice() {
                [one] => *one,
                [] if all.iter().any(|d| d.state == "unauthorized") => {
                    return Err(Error::Usage(
                        "Unlock the phone and tap 'Allow' on the USB debugging prompt, then try again."
                            .into(),
                    ));
                }
                [] => return Err(Error::Usage(SETUP_HELP.into())),
                many => {
                    let list: Vec<String> = many
                        .iter()
                        .map(|d| format!("{} ({})", d.serial, d.model.clone().unwrap_or_default()))
                        .collect();
                    return Err(Error::Usage(format!(
                        "Several phones are connected: {}. Pick one with -d SERIAL.",
                        list.join(", ")
                    )));
                }
            }
        }
    };
    if pick.state != "device" {
        return Err(Error::Usage(format!(
            "phone {} is {}; unlock it and tap 'Allow'",
            pick.serial, pick.state
        )));
    }
    Ok(Phone::Adb(adb.open(&pick.serial)?))
}

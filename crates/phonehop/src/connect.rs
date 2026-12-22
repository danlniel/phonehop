use std::io::IsTerminal;

use phonehop_core::device::Device;
use phonehop_core::device::adb::{Adb, AdbDevice};
use phonehop_core::device::adb_program;
use phonehop_core::device::parse::ListedDevice;
use phonehop_core::{Error, Result};

use crate::cli::Cli;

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

#[cfg(feature = "fake")]
fn fake_phone() -> Option<Phone> {
    use phonehop_core::device::cmd::RootMode;
    use phonehop_core::fake_phone::{FakeApp, FakeDevice};
    let dir = std::env::var_os("PHONEHOP_FAKE_DEVICE")?;
    let sdk = std::env::var("PHONEHOP_FAKE_SDK")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(34);
    let mut d = FakeDevice::from_dir(dir.as_ref(), sdk).expect("fake device dir");
    if std::env::var("PHONEHOP_FAKE_ROOT").as_deref() == Ok("adbd") {
        d = d.with_root(RootMode::Adbd);
    }
    if let Some(f) = std::env::var_os("PHONEHOP_FAKE_APPS") {
        let apps: Vec<FakeApp> = serde_json::from_slice(&std::fs::read(f).expect("fake apps file"))
            .expect("fake apps json");
        for app in apps {
            d.install_app(app);
        }
    }
    Some(Phone::Fake(d))
}

#[cfg(not(feature = "fake"))]
fn fake_phone() -> Option<Phone> {
    None
}

fn adb(cli: &Cli) -> Result<Adb> {
    if let Some(p) = adb_program::locate_from_env(cli.adb.as_deref())? {
        return Ok(Adb::new(p));
    }
    let pinned = adb_program::pinned_for_host().ok_or(Error::AdbNotFound)?;
    let ask = !cli.download_adb && std::io::stdin().is_terminal();
    if !cli.download_adb && !ask {
        return Err(Error::AdbNotFound);
    }
    if ask {
        eprint!(
            "adb was not found. Download Google's platform-tools {} (about 15 MB) into {}? [Y/n] ",
            adb_program::PLATFORM_TOOLS_VERSION,
            adb_program::state_dir().display()
        );
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if line.trim().eq_ignore_ascii_case("n") {
            return Err(Error::AdbNotFound);
        }
    }
    let path = adb_program::install(&adb_program::state_dir(), &pinned, &adb_program::http_fetch)?;
    Ok(Adb::new(path))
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
    adb(cli)?.devices()
}

pub fn open_phone(cli: &Cli, serial: Option<&str>) -> Result<Phone> {
    if let Some(p) = fake_phone() {
        return Ok(p);
    }
    let adb = adb(cli)?;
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

/// Ends a command's use of the phone. With the fake phone and
/// `PHONEHOP_FAKE_DUMP=<dir>`, writes the phone's storage there.
pub fn finish_phone(phone: &Phone) -> Result<()> {
    #[cfg(feature = "fake")]
    if let (Phone::Fake(d), Some(dir)) = (phone, std::env::var_os("PHONEHOP_FAKE_DUMP")) {
        d.dump_to_dir(dir.as_ref())?;
    }
    #[cfg(feature = "fake")]
    if let (Phone::Fake(d), Some(f)) = (phone, std::env::var_os("PHONEHOP_FAKE_DUMP_APPS")) {
        std::fs::write(f, serde_json::to_vec_pretty(&d.apps())?)?;
    }
    let _ = phone;
    Ok(())
}

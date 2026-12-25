//! App permissions (spec §8.6): the runtime permissions the user granted, recorded at
//! backup and granted again with `pm grant` once the app is installed.

use std::collections::BTreeSet;

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::packages::PackageDetails;
use crate::model::source::Source;
use crate::{Error, Result};

/// One adb call per app. Arguments: the package, then the permissions. Prints
/// `@ok <perm>` or `@fail <perm> <first useful line of pm's answer>`: on an error `pm`
/// prints an empty line and `Exception occurred while executing 'grant':` before the
/// exception (API 37), so those lines are dropped. The answer ends with `@end`.
pub const GRANT_SCRIPT: &str = "p=\"$1\"; shift; for x in \"$@\"; do if out=$(pm grant \"$p\" \"$x\" 2>&1); then echo \"@ok $x\"; else echo \"@fail $x $(printf '%s\\n' \"$out\" | grep -v -e '^$' -e '^Exception occurred' | head -n 1)\"; fi; done; echo @end";

/// The last line of GRANT_SCRIPT's answer.
const END: &str = "@end";

const BACKGROUND_LOCATION: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";

/// Background location can only be granted after a foreground location permission.
pub fn grant_order(perms: &[String]) -> Vec<String> {
    let (bg, fg): (Vec<String>, Vec<String>) = perms
        .iter()
        .cloned()
        .partition(|p| p == BACKGROUND_LOCATION);
    fg.into_iter().chain(bg).collect()
}

/// What goes into the backup: the granted runtime permissions, once each, in grant order.
pub fn recorded(details: &PackageDetails) -> Vec<String> {
    let mut v: Vec<String> = details.runtime_granted.clone();
    let mut seen = BTreeSet::new();
    v.retain(|p| seen.insert(p.clone()));
    grant_order(&v)
}

/// What to do when the phone refuses grants and settings over USB.
pub fn usb_security_hint(source: Source) -> String {
    let again = match source {
        Source::Backup => "restore again",
        Source::OldPhone => "run the move again",
    };
    format!(
        "On a Xiaomi, Redmi or POCO phone, turn on \"USB debugging (Security settings)\" in Developer options, then {again}."
    )
}

/// The phone's words when the shell may not grant permissions or change settings: a Xiaomi
/// phone without "USB debugging (Security settings)".
pub fn refused_over_usb(message: &str) -> bool {
    ["GRANT_RUNTIME_PERMISSIONS", "WRITE_SECURE_SETTINGS"]
        .iter()
        .any(|p| message.contains(p))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GrantStats {
    pub granted: u64,
    pub total: u64,
    /// How many the phone was asked for: the others the app does not ask for.
    pub sent: u64,
    pub warnings: Vec<String>,
}

pub fn parse_grant_output(out: &str, asked: &[String]) -> GrantStats {
    let mut st = GrantStats {
        total: asked.len() as u64,
        ..GrantStats::default()
    };
    let mut answered = BTreeSet::new();
    for l in out.lines() {
        if let Some(p) = l.strip_prefix("@ok ") {
            st.granted += 1;
            answered.insert(p.trim().to_string());
        } else if let Some(rest) = l.strip_prefix("@fail ") {
            let (p, why) = rest.split_once(' ').unwrap_or((rest, ""));
            answered.insert(p.to_string());
            st.warnings.push(format!("{p} not granted: {}", why.trim()));
        }
    }
    for p in asked {
        if !answered.contains(p) {
            st.warnings.push(format!("{p}: no answer from the phone"));
        }
    }
    st
}

/// Grants `perms` to `package`; a permission the phone refuses is a warning, not an error.
/// `requested` is what the installed version asks for (`PackageDetails::requested`, read
/// after the install): `pm grant` of anything else exits 0 and grants nothing (API 37), so
/// it is not sent and becomes a warning.
pub fn grant_all(
    dev: &dyn Device,
    package: &str,
    perms: &[String],
    requested: &[String],
) -> Result<GrantStats> {
    if perms.is_empty() {
        return Ok(GrantStats::default());
    }
    let (ask, skip): (Vec<String>, Vec<String>) = grant_order(perms)
        .into_iter()
        .partition(|p| requested.contains(p));
    let mut st = if ask.is_empty() {
        GrantStats::default()
    } else {
        let cmd = Cmd::new("sh")
            .args(["-c", GRANT_SCRIPT, "sh", package])
            .args(ask.iter().cloned());
        let out = dev.run(&cmd)?.text();
        // adb before 35.0.1 ends with 0 when it loses the phone: a cut answer is no refusal.
        if !out.lines().any(|l| l == END) {
            return Err(Error::DeviceGone(dev.info().serial.clone()));
        }
        parse_grant_output(&out, &ask)
    };
    st.sent = ask.len() as u64;
    st.total += skip.len() as u64;
    for p in skip {
        st.warnings.push(format!(
            "{p} not granted: this version of the app does not ask for it"
        ));
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::packages::package_details;
    use crate::fake_phone::{FakeApp, FakeDevice};
    use crate::test_support::{CAMERA, fixture};

    const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
    const BACKGROUND: &str = "android.permission.ACCESS_BACKGROUND_LOCATION";
    const SMS: &str = "android.permission.READ_SMS";

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn background_location_comes_last() {
        assert_eq!(
            grant_order(&s(&[BACKGROUND, CAMERA, FINE])),
            s(&[CAMERA, FINE, BACKGROUND])
        );
        let d = PackageDetails {
            runtime_granted: s(&[BACKGROUND, FINE, FINE]),
            ..Default::default()
        };
        assert_eq!(recorded(&d), s(&[FINE, BACKGROUND]));
    }

    /// Made on API 37 with the fixed script (spike change 4b): the message after `@fail` is
    /// the first useful line of `pm grant`'s answer.
    #[test]
    fn parses_the_grant_script_from_the_emulator() {
        let asked = s(&[
            CAMERA,
            "android.permission.READ_CONTACTS",
            "android.permission.NOT_A_PERMISSION",
            "android.permission.INTERNET",
        ]);
        let st = parse_grant_output(&fixture("pm-grant-script.txt"), &asked);
        assert_eq!((st.granted, st.total), (2, 4));
        assert_eq!(st.warnings.len(), 2, "{st:?}");
        assert!(
            st.warnings[0].starts_with(
                "android.permission.NOT_A_PERMISSION not granted: java.lang.IllegalArgumentException: Unknown permission"
            ),
            "{st:?}"
        );
        assert!(
            st.warnings[1].starts_with(
                "android.permission.INTERNET not granted: java.lang.SecurityException:"
            ),
            "{st:?}"
        );
        let st = parse_grant_output(&fixture("pm-grant-script-no-package.txt"), &s(&[CAMERA]));
        assert_eq!((st.granted, st.total), (0, 1));
        assert_eq!(
            st.warnings,
            vec![format!("{CAMERA} not granted: Failure [package not found]")]
        );
    }

    /// The script itself, with a stand-in `pm` that answers like API 37: `pm grant` of an
    /// unknown permission prints an empty line, `Exception occurred …`, the exception and a
    /// stack, exit 255; an unknown package prints `Failure [package not found]`.
    #[cfg(unix)]
    #[test]
    fn the_grant_script_keeps_the_useful_line_of_an_error() {
        let bin = tempfile::tempdir().unwrap();
        let pm = bin.path().join("pm");
        crate::fake_phone::make_program(
            &pm,
            r#"#!/bin/sh
case "$2:$3" in
  org.example.gone:*) echo 'Failure [package not found]'; echo 'Error: package not found' >&2; exit 1;;
  *:android.permission.NOT_A_PERMISSION)
    printf '\nException occurred while executing '\''grant'\'':\njava.lang.IllegalArgumentException: Unknown permission %s\n\tat com.android.server.pm.Stack(Stack.java:1)\n' "$3" >&2
    exit 255;;
  *) exit 0;;
esac
"#,
        );
        let path = format!(
            "{}:{}",
            bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let run = |args: &[&str]| {
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", GRANT_SCRIPT, "sh"])
                .args(args)
                .env("PATH", &path)
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(
            run(&[
                "com.example.chat",
                CAMERA,
                "android.permission.NOT_A_PERMISSION"
            ]),
            format!(
                "@ok {CAMERA}\n@fail android.permission.NOT_A_PERMISSION java.lang.IllegalArgumentException: Unknown permission android.permission.NOT_A_PERMISSION\n@end\n"
            )
        );
        assert_eq!(
            run(&["org.example.gone", CAMERA]),
            format!("@fail {CAMERA} Failure [package not found]\n@end\n")
        );
    }

    /// On API 37 `pm grant` of a permission the app does not ask for exits 0 and grants
    /// nothing (spike change 4a): such a permission is not sent, it becomes a warning.
    #[test]
    fn grants_in_one_call_only_what_the_app_asks_for() {
        let d = FakeDevice::android(34);
        d.install_app(FakeApp::new("com.example.chat", 7).requesting(&[CAMERA, FINE, BACKGROUND]));
        let requested = package_details(&d, "com.example.chat").unwrap().requested;
        let st = grant_all(
            &d,
            "com.example.chat",
            &s(&[BACKGROUND, SMS, CAMERA, FINE]),
            &requested,
        )
        .unwrap();
        assert_eq!((st.granted, st.total), (3, 4));
        assert_eq!(
            st.warnings,
            vec![format!(
                "{SMS} not granted: this version of the app does not ask for it"
            )]
        );
        let mut got = d.app("com.example.chat").unwrap().granted;
        got.sort();
        let mut want = s(&[BACKGROUND, FINE, CAMERA]);
        want.sort();
        assert_eq!(got, want);
        let calls: Vec<String> = d
            .log()
            .into_iter()
            .filter(|c| c.contains("pm grant"))
            .collect();
        assert_eq!(calls.len(), 1, "one adb call per app: {calls:?}");
        assert!(calls[0].ends_with(BACKGROUND), "{calls:?}");
        assert!(!calls[0].contains(SMS), "{calls:?}");
        assert_eq!(
            grant_all(&d, "com.example.chat", &[], &requested).unwrap(),
            GrantStats::default()
        );
    }

    #[test]
    fn nothing_the_app_asks_for_means_no_phone_call() {
        let d = FakeDevice::android(34);
        d.install_app(FakeApp::new("com.example.chat", 7).requesting(&[CAMERA]));
        let before = d.log().len();
        let st = grant_all(&d, "com.example.chat", &s(&[SMS, FINE]), &s(&[CAMERA])).unwrap();
        assert_eq!((st.granted, st.total, st.warnings.len()), (0, 2, 2));
        assert_eq!(d.log().len(), before);
    }

    #[test]
    fn the_fake_answers_like_the_phone() {
        let d = FakeDevice::android(34);
        d.install_app(FakeApp::new("com.example.chat", 7).requesting(&[CAMERA]));
        // Asked for anyway (not through grant_all): `@ok`, but nothing is granted.
        let st = grant_all(&d, "com.example.chat", &s(&[SMS]), &s(&[SMS])).unwrap();
        assert_eq!(st.granted, 1);
        assert!(d.app("com.example.chat").unwrap().granted.is_empty());
        let st = grant_all(&d, "org.example.gone", &s(&[CAMERA]), &s(&[CAMERA])).unwrap();
        assert_eq!(
            st.warnings,
            vec![format!("{CAMERA} not granted: Failure [package not found]")]
        );
    }
}

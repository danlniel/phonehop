//! Android's app ops: what an app may do beyond its permissions (`appops get`, `appops set`).

use crate::Result;
use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::device::settings::confirmed;

/// The package that adb's shell runs as.
pub const SHELL: &str = "com.android.shell";

/// The mode that counts for `op` now: `allow`, `ignore`, `deny`, `foreground` or `default`.
pub fn get(dev: &dyn Device, package: &str, op: &str) -> Result<String> {
    let answer = confirmed(dev, Cmd::new("appops").args(["get", package, op]))?;
    Ok(mode_in(&answer, op).to_string())
}

pub fn set(dev: &dyn Device, package: &str, op: &str, mode: &str) -> Result<()> {
    confirmed(dev, Cmd::new("appops").args(["set", package, op, mode])).map(|_| ())
}

/// The mode of the user id wins over the one of the package. When nobody has set either, the
/// phone names the op's default.
fn mode_in<'a>(answer: &'a str, op: &str) -> &'a str {
    let after = |start: &str| {
        let line = answer
            .lines()
            .find_map(|l| l.trim().strip_prefix(start)?.strip_prefix(':'))?;
        line.trim().split([';', ' ']).next()
    };
    after(&format!("Uid mode: {op}"))
        .or_else(|| after(op))
        .or_else(|| after("Default mode"))
        .unwrap_or("ignore")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::fake_phone::FakeDevice;

    /// What an Android 17 emulator answered (2026-12-26), in the same file for each state.
    macro_rules! answer {
        ($name:literal) => {
            include_str!(concat!(
                "../../tests/fixtures/helper/api37/appops-get-",
                $name,
                ".txt"
            ))
        };
    }

    #[test]
    fn the_mode_in_what_appops_answers() {
        for (answer, op, mode) in [
            (answer!("write-sms-untouched"), "WRITE_SMS", "ignore"),
            (answer!("write-sms-allow"), "WRITE_SMS", "allow"),
            (answer!("write-sms-ignore"), "WRITE_SMS", "ignore"),
            (answer!("write-sms-default"), "WRITE_SMS", "default"),
            // The mode of the whole user id wins over that of the package.
            (
                "Uid mode: WRITE_SMS: ignore\nWRITE_SMS: allow\n",
                "WRITE_SMS",
                "ignore",
            ),
            (
                answer!("read-restricted-messages"),
                "READ_RESTRICTED_MESSAGES",
                "allow",
            ),
            (
                answer!("read-restricted-messages-untouched"),
                "READ_RESTRICTED_MESSAGES",
                "allow",
            ),
            // Not a word about this op: it is not allowed.
            ("READ_SMS: allow\n", "WRITE_SMS", "ignore"),
        ] {
            assert_eq!(mode_in(answer, op), mode, "{answer}");
        }
    }

    #[test]
    fn an_op_is_set_and_read_back() {
        let dev = FakeDevice::android(34);
        assert_eq!(get(&dev, SHELL, "WRITE_SMS").unwrap(), "ignore");
        set(&dev, SHELL, "WRITE_SMS", "allow").unwrap();
        assert_eq!(get(&dev, SHELL, "WRITE_SMS").unwrap(), "allow");
        for command in ["appops get", "appops set"] {
            dev.cut_next_answer_to(command, 0, 0); // adb before 35.0.1 lost the phone
            let result = match command {
                "appops get" => get(&dev, SHELL, "WRITE_SMS").map(|_| ()),
                _ => set(&dev, SHELL, "WRITE_SMS", "ignore"),
            };
            assert!(matches!(result, Err(Error::DeviceGone(_))), "{command}");
        }
    }

    /// Before Android 17 there is no such op.
    #[test]
    fn an_op_that_the_phone_does_not_know_is_an_error() {
        let dev = FakeDevice::android(36);
        let e = get(&dev, SHELL, "READ_RESTRICTED_MESSAGES").unwrap_err();
        assert!(matches!(e, Error::Command { .. }), "{e:?}");
        let dev = FakeDevice::android(37);
        assert_eq!(
            get(&dev, SHELL, "READ_RESTRICTED_MESSAGES").unwrap(),
            "allow"
        );
    }
}

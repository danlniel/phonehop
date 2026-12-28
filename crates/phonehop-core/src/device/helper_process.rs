//! phonehop's helper as a process on the phone. When phonehop is killed or the phone is lost, the
//! helper still writes the entries that have arrived, for up to half a minute on an emulator. A
//! run that looks at the phone meanwhile does not see them, and would add them once more.

use std::time::{Duration, Instant};

use crate::device::Device;
use crate::device::cmd::Cmd;
use crate::{Error, Result};

/// The helper's command line up to its arguments, for `pgrep -f`. It counts from the first
/// character on, so nothing else fits, not even the shells that start the helper or look for it.
pub const PROCESS: &str = r"^app_process /system/bin org\.phonehop\.helper\.Main ";

/// How long an old helper gets.
pub const LIMIT: Duration = Duration::from_secs(60);

fn runs(dev: &dyn Device) -> Result<bool> {
    let look = Cmd::new("pgrep").args(["-f", PROCESS]).end_marked();
    let (found, _) = dev
        .run(&look)?
        .end_mark()
        .ok_or_else(|| Error::DeviceGone(dev.info().serial.clone()))?;
    Ok(!found.trim().is_empty())
}

/// Waits until no helper of an earlier run or try writes any more, and tells `waiting` so. After
/// `limit` it ends the helper; the text says what that can mean. `phone` names the phone:
/// "phone", or in a move "old phone" or "new phone".
pub fn wait_for_end(
    dev: &dyn Device,
    phone: &str,
    limit: Duration,
    waiting: &mut dyn FnMut(String),
) -> Result<Option<String>> {
    let deadline = Instant::now() + limit;
    let mut said = false;
    while runs(dev)? {
        if Instant::now() >= deadline {
            // It ends with 1 when the helper is gone by now: that is as good.
            dev.run(&Cmd::new("pkill").args(["-9", "-f", PROCESS]))?;
            return Ok(Some(format!(
                "The {phone} was still writing what phonehop sent before, so phonehop stopped that. A picture message may be missing its picture."
            )));
        }
        if !std::mem::replace(&mut said, true) {
            waiting(format!(
                "The {phone} is still writing what phonehop sent before. Waiting up to a minute."
            ));
        }
        let pause = (limit / 100).clamp(Duration::from_millis(1), Duration::from_millis(500));
        std::thread::sleep(pause);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    fn wait(dev: &FakeDevice, limit: Duration) -> (Option<String>, Vec<String>) {
        let mut said = Vec::new();
        let ended = wait_for_end(dev, "phone", limit, &mut |w| said.push(w)).unwrap();
        (ended, said)
    }

    #[test]
    fn nothing_is_said_when_no_helper_runs() {
        let dev = FakeDevice::android(34);
        assert_eq!(wait(&dev, LIMIT), (None, Vec::new()));
    }

    #[test]
    fn a_helper_that_ends_is_waited_for_and_one_that_does_not_is_ended() {
        let dev = FakeDevice::android(34);
        dev.old_helper_runs_for(3);
        assert_eq!(
            wait(&dev, Duration::from_millis(500)),
            (
                None,
                vec![
                    "The phone is still writing what phonehop sent before. Waiting up to a minute."
                        .to_string()
                ]
            )
        );
        assert!(!dev.log().iter().any(|l| l.contains("pkill")));
        dev.old_helper_runs_for(u32::MAX);
        let (ended, said) = wait(&dev, Duration::from_millis(20));
        let stopped = "The phone was still writing what phonehop sent before, so phonehop stopped that. A picture message may be missing its picture.";
        assert_eq!((ended.as_deref(), said.len()), (Some(stopped), 1));
        assert_eq!(wait(&dev, LIMIT), (None, Vec::new()), "it is gone");
    }

    /// Without the end of the answer, nobody knows whether one runs.
    #[test]
    fn a_phone_lost_during_the_look_is_a_lost_phone() {
        let dev = FakeDevice::android(34);
        dev.cut_next_answer_to("pgrep", 0, 0);
        let result = wait_for_end(&dev, "phone", LIMIT, &mut |_| {});
        assert!(matches!(result, Err(Error::DeviceGone(_))), "{result:?}");
    }
}

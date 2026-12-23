//! The phone's clock, which may be far from the computer's: a phone just set up may not have
//! the time yet.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::Result;
use crate::device::Device;
use crate::device::cmd::Cmd;

/// The phone's clock as seen from the computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhoneClock {
    /// Phone time minus computer time, in seconds; None when the phone did not say.
    offset: Option<i64>,
}

fn computer_secs() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl PhoneClock {
    /// Asks the phone for its time. An answer that is not a number leaves the clock unknown.
    pub fn read(dev: &dyn Device) -> Result<PhoneClock> {
        let out = dev.run(&Cmd::new("date").arg("+%s"))?;
        let phone = (out.code == 0)
            .then(|| out.text().trim().parse::<i64>().ok())
            .flatten();
        Ok(PhoneClock {
            offset: phone.map(|p| p.saturating_sub(computer_secs())),
        })
    }

    /// The phone's time now, in seconds; None when it is not known.
    pub fn now(&self) -> Option<u64> {
        self.at(SystemTime::now())
    }

    /// The phone's time when the computer's clock said `t`.
    pub fn at(&self, t: SystemTime) -> Option<u64> {
        let since = t.duration_since(UNIX_EPOCH).ok()?;
        let secs = i64::try_from(since.as_secs()).ok()?;
        u64::try_from(secs.saturating_add(self.offset?)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;

    #[test]
    fn the_phone_keeps_its_own_time() {
        let d = FakeDevice::android(34);
        let phone_now = d.run(&Cmd::new("date").arg("+%s")).unwrap().text();
        let phone_now: u64 = phone_now.trim().parse().unwrap();
        let clock = PhoneClock::read(&d).unwrap();
        let seen = clock.now().unwrap();
        assert!(seen.abs_diff(phone_now) <= 2, "{seen} {phone_now}");
        d.fail_next("date", 1, "date: bad");
        assert_eq!(PhoneClock::read(&d).unwrap().now(), None);
    }
}

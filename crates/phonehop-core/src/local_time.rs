//! The clock of this computer: which day and time it showed at a moment. A backup holds moments
//! only; it does not say in which time zone its phone was.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::time::utc_iso;

/// The last second of the year 9999: a later year has five digits.
const LAST: i64 = 253_402_300_799;

#[derive(Debug, Clone)]
pub struct Zone(TimeZone);

impl Zone {
    /// The one this computer is set to. UTC when it does not say.
    pub fn of_this_computer() -> Zone {
        let zone = TimeZone::try_system().ok().filter(|z| !z.is_unknown());
        Zone(zone.unwrap_or(TimeZone::UTC))
    }

    /// From a rule such as `CET-1CEST,M3.5.0,M10.5.0/3`.
    #[cfg(test)]
    pub fn from_rule(rule: &str) -> Zone {
        Zone(TimeZone::posix(rule).unwrap())
    }

    /// `Asia/Jakarta`; words when it has no name.
    pub fn name(&self) -> &str {
        self.0.iana_name().unwrap_or("this computer's time zone")
    }

    /// `Asia/Jakarta`, also for programs: UTC when it has no name.
    pub fn id(&self) -> &str {
        self.0.iana_name().unwrap_or("UTC")
    }

    /// Seconds east of UTC at that moment.
    fn offset(&self, secs: i64) -> i64 {
        Timestamp::from_second(secs).map_or(0, |t| i64::from(self.0.to_offset(t).seconds()))
    }

    /// `2026-03-14T09:05:00Z`, but with the time of this zone.
    fn wall(&self, secs: i64) -> String {
        let secs = secs.clamp(0, LAST);
        utc_iso((secs + self.offset(secs)).clamp(0, LAST) as u64)
    }

    /// `2026-03`
    pub fn month(&self, secs: i64) -> String {
        self.wall(secs)[..7].into()
    }

    /// `2026-03-14`
    pub fn day(&self, secs: i64) -> String {
        self.wall(secs)[..10].into()
    }

    /// `09:05`
    pub fn clock(&self, secs: i64) -> String {
        self.wall(secs)[11..16].into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BERLIN: &str = "CET-1CEST,M3.5.0,M10.5.0/3";

    /// The hour is the one of that date, not of today.
    #[test]
    fn summer_time_goes_by_the_date() {
        let berlin = Zone::from_rule(BERLIN);
        assert_eq!(berlin.clock(1_774_699_200), "13:00"); // 28 March 2026, 12:00 UTC
        assert_eq!(berlin.clock(1_782_907_200), "14:00"); // 1 July 2026, 12:00 UTC
    }

    #[test]
    fn the_day_and_the_month_are_those_of_the_place() {
        let new_year = 1_798_759_800; // 31 December 2026, 23:30 UTC
        let berlin = Zone::from_rule(BERLIN);
        assert_eq!(berlin.day(new_year), "2027-01-01");
        assert_eq!(berlin.month(new_year), "2027-01");
        assert_eq!(Zone::from_rule("UTC0").day(new_year), "2026-12-31");
        assert_eq!(Zone::from_rule("NYC5").clock(new_year), "18:30");
    }

    /// A damaged backup can hold any date.
    #[test]
    fn no_date_is_too_odd() {
        let zone = Zone::from_rule("WIB-7");
        for secs in [i64::MIN, -5, 0, i64::MAX] {
            assert_eq!(zone.day(secs).len(), 10, "{secs}");
            assert_eq!(zone.clock(secs).len(), 5, "{secs}");
        }
    }

    /// UTC in place of a zone that was not found has a name, too. A computer without a zone is
    /// fine, such as a container; CI says that its computers have one.
    #[test]
    fn this_computer_has_a_zone_with_a_name() {
        if std::env::var_os("PHONEHOP_EXPECT_SYSTEM_ZONE").is_some_and(|v| v == "1") {
            let found = TimeZone::try_system();
            assert!(found.as_ref().is_ok_and(|z| !z.is_unknown()), "{found:?}");
        }
        assert!(!Zone::of_this_computer().name().is_empty());
    }
}

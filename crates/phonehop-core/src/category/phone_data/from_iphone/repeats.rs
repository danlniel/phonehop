//! How an iPhone writes that an event repeats, as an iCalendar rule.

/// One row of `Recurrence`.
#[derive(Debug, Default, Clone)]
pub struct Repeat {
    pub frequency: i64,
    pub interval: i64,
    /// 0: without an end, or with `until`.
    pub count: i64,
    /// As iCalendar writes it.
    pub until: Option<String>,
    /// 1 to 7: Monday to Sunday.
    pub week_start: i64,
    /// The days, such as `D=+4TH;O=11`.
    pub days: String,
}

const DAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

/// Apple's letter, iCalendar's word, and the largest number.
const PARTS: [(&str, &str, i64); 5] = [
    ("M", "BYMONTHDAY", 31),
    ("O", "BYMONTH", 12),
    ("Y", "BYYEARDAY", 366),
    ("W", "BYWEEKNO", 53),
    ("S", "BYSETPOS", 366),
];

/// `+4TH` is `4TH`, and `0TU` is `TU`.
fn week_day(raw: &str) -> Option<String> {
    let at = raw.len().checked_sub(2)?;
    let (number, day) = (raw.get(..at)?, raw.get(at..)?);
    if !DAYS.contains(&day) {
        return None;
    }
    let number: i64 = match number {
        "" => 0,
        n => n.parse().ok()?,
    };
    (number.abs() <= 53).then(|| match number {
        0 => day.into(),
        n => format!("{n}{day}"),
    })
}

/// None: it repeats in a way that phonehop does not know. A rule without the part that it does
/// not know would put the event on wrong days.
pub fn rule(r: &Repeat) -> Option<String> {
    let frequency = match r.frequency {
        1 => "DAILY",
        2 => "WEEKLY",
        3 => "MONTHLY",
        4 => "YEARLY",
        _ => return None,
    };
    let mut rule = format!("FREQ={frequency}");
    if r.interval > 1 {
        rule.push_str(&format!(";INTERVAL={}", r.interval));
    }
    match &r.until {
        _ if r.count > 0 => rule.push_str(&format!(";COUNT={}", r.count)),
        Some(until) => rule.push_str(&format!(";UNTIL={until}")),
        None => {}
    }
    for part in r.days.split(';').filter(|p| !p.trim().is_empty()) {
        let (letter, values) = part.trim().split_once('=')?;
        let values = values.split(',').map(str::trim).filter(|v| !v.is_empty());
        let (word, values): (&str, Option<Vec<String>>) = if letter == "D" {
            ("BYDAY", values.map(week_day).collect())
        } else {
            let (_, word, most) = PARTS.iter().find(|(l, ..)| *l == letter)?;
            let one = |v: &str| {
                let n: i64 = v.parse().ok()?;
                (n != 0 && n.abs() <= *most).then(|| n.to_string())
            };
            (word, values.map(one).collect())
        };
        let values = values?;
        if !values.is_empty() {
            rule.push_str(&format!(";{word}={}", values.join(",")));
        }
    }
    let start = usize::try_from(r.week_start).ok()?;
    if let Some(day) = start.checked_sub(1).and_then(|i| DAYS.get(i)) {
        rule.push_str(&format!(";WKST={day}"));
    }
    Some(rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(frequency: i64, days: &str) -> Option<String> {
        let days = days.into();
        rule(&Repeat {
            frequency,
            days,
            ..Repeat::default()
        })
    }

    #[test]
    fn the_rules_that_people_make() {
        assert_eq!(of(1, "").unwrap(), "FREQ=DAILY");
        assert_eq!(of(2, "D=0MO,0WE").unwrap(), "FREQ=WEEKLY;BYDAY=MO,WE");
        assert_eq!(of(3, "D=-1FR").unwrap(), "FREQ=MONTHLY;BYDAY=-1FR");
        assert_eq!(
            of(3, "M=1,15,-1").unwrap(),
            "FREQ=MONTHLY;BYMONTHDAY=1,15,-1"
        );
        assert_eq!(
            of(4, "D=+4TH;O=11").unwrap(),
            "FREQ=YEARLY;BYDAY=4TH;BYMONTH=11"
        );
        let r = Repeat {
            frequency: 2,
            interval: 2,
            until: Some("20270101T000000Z".into()),
            week_start: 7,
            ..Repeat::default()
        };
        let text = "FREQ=WEEKLY;INTERVAL=2;UNTIL=20270101T000000Z;WKST=SU";
        assert_eq!(rule(&r).unwrap(), text);
        let ten = Repeat { count: 10, ..r };
        assert!(rule(&ten).unwrap().contains(";COUNT=10;"));
    }

    #[test]
    fn what_phonehop_does_not_know_is_no_rule() {
        for (frequency, days) in [
            (0, ""),
            (5, ""),
            (2, "D=XX"),
            (3, "Q=1"),
            (3, "M=0"),
            (3, "M=99"),
            (3, "M"),
            (2, "D=é"),
            (2, "D=1\r\nATTACH:x"),
        ] {
            assert_eq!(of(frequency, days), None, "{days}");
        }
    }
}

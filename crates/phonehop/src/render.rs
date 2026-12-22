use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use phonehop_core::Error;
use phonehop_core::engine::{Event, EventSink, ItemReport, Outcome, Report};
use phonehop_core::model::capability::{Availability, CategoryState};
use phonehop_core::model::category::CategoryId;

pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

pub fn state_word(a: Availability) -> &'static str {
    match a {
        Availability::Available => "ready",
        Availability::Locked(_) => "locked",
        Availability::NotInBackup(_) => "not in backup",
    }
}

/// One line per category: label, state, then the reason or the note of a ready row.
pub fn category_lines(states: &[(CategoryState, Option<String>)]) -> String {
    let mut s = String::new();
    for (st, note) in states {
        let extra = match st.availability.reason() {
            Some(r) => r.message().to_string(),
            None => note.clone().unwrap_or_default(),
        };
        let line = format!(
            "  {:<38} {:<14} {}",
            st.category.label(),
            state_word(st.availability),
            extra
        );
        s.push_str(line.trim_end());
        s.push('\n');
    }
    s
}

pub struct AppRow {
    pub package: String,
    pub version: String,
    pub apk_bytes: u64,
    pub data_bytes: Option<u64>,
    pub note: String,
}

pub fn app_table(rows: &[AppRow]) -> String {
    let line = |a: &str, b: &str, c: &str, d: &str, e: &str| {
        format!("  {a:<40} {b:<12} {c:>10} {d:>10}  {e}")
            .trim_end()
            .to_string()
            + "\n"
    };
    let mut s = line("App", "Version", "APKs", "Data", "");
    for r in rows {
        let data = r.data_bytes.map(human_bytes).unwrap_or_else(|| "-".into());
        s.push_str(&line(
            &r.package,
            &r.version,
            &human_bytes(r.apk_bytes),
            &data,
            &r.note,
        ));
    }
    s
}

fn item_lines(items: &[ItemReport]) -> String {
    let mut s = String::new();
    for i in items {
        let (word, text) = match &i.outcome {
            Outcome::Done { detail } => ("done", detail.as_str()),
            Outcome::Skipped { reason } => ("skipped", reason.as_str()),
            Outcome::Failed { error } => ("FAILED", error.as_str()),
        };
        s.push_str(&format!("  {word:<8} {:<28} {text}\n", i.item));
        for w in &i.warnings {
            s.push_str(&format!("           warning: {w}\n"));
        }
    }
    s
}

pub fn summary(report: &Report) -> String {
    let mut s = item_lines(&report.items);
    if let Some(why) = &report.stopped {
        s.push_str(&format!("\nStopped early: {why}\n"));
    }
    s
}

/// The end-of-job summary: per-app items are counted per category, and only the skipped,
/// failed or warned ones are listed (a phone has hundreds of apps).
pub fn final_summary(report: &Report) -> String {
    let per_app = |i: &ItemReport| i.category.per_app() && i.item.contains(':');
    let mut s = String::new();
    for c in CategoryId::ALL.into_iter().filter(|c| c.per_app()) {
        let its: Vec<ItemReport> = report
            .items
            .iter()
            .filter(|i| per_app(i) && i.category == c)
            .cloned()
            .collect();
        if its.is_empty() {
            continue;
        }
        let n = |f: fn(&Outcome) -> bool| its.iter().filter(|i| f(&i.outcome)).count();
        let done = n(|o| matches!(o, Outcome::Done { .. }));
        let skipped = n(|o| matches!(o, Outcome::Skipped { .. }));
        let failed = n(|o| matches!(o, Outcome::Failed { .. }));
        s.push_str(&format!(
            "  {:<37} {done} done, {skipped} skipped, {failed} failed\n",
            c.label()
        ));
        let notable: Vec<ItemReport> = its
            .into_iter()
            .filter(|i| !matches!(i.outcome, Outcome::Done { .. }) || !i.warnings.is_empty())
            .collect();
        s.push_str(&item_lines(&notable));
    }
    let rest: Vec<ItemReport> = report
        .items
        .iter()
        .filter(|i| !per_app(i))
        .cloned()
        .collect();
    s.push_str(&item_lines(&rest));
    if let Some(why) = &report.stopped {
        s.push_str(&format!("\nStopped early: {why}\n"));
    }
    s
}

/// Share of `total` that is `done`, 0 to 100; 0 when `total` is 0.
fn percent(done: u64, total: u64) -> u64 {
    (done * 100).checked_div(total).unwrap_or(0).min(100)
}

pub struct TextProgress {
    tty: bool,
    last: Instant,
}

impl TextProgress {
    pub fn new() -> Self {
        TextProgress {
            tty: std::io::stderr().is_terminal(),
            last: Instant::now() - Duration::from_secs(1),
        }
    }
}

impl Default for TextProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl EventSink for TextProgress {
    fn emit(&mut self, e: &Event) {
        let mut err = std::io::stderr();
        match e {
            Event::Started {
                job,
                device,
                total_bytes,
                ..
            } => {
                let _ = writeln!(
                    err,
                    "Starting {job} of {device} ({})",
                    human_bytes(*total_bytes)
                );
            }
            Event::ItemStarted { item, bytes_total } => {
                let _ = writeln!(err, "  {item} ({})", human_bytes(*bytes_total));
            }
            Event::Progress {
                bytes_done,
                bytes_total,
                ..
            } if self.tty => {
                if self.last.elapsed() >= Duration::from_millis(100) {
                    self.last = Instant::now();
                    let pct = percent(*bytes_done, *bytes_total);
                    let _ = write!(
                        err,
                        "\r    {pct:>3}%  {} of {}   ",
                        human_bytes(*bytes_done),
                        human_bytes(*bytes_total)
                    );
                }
            }
            Event::Progress { .. } => {}
            Event::Notice { message } => {
                let _ = writeln!(err, "  note: {message}");
            }
            Event::Waiting { reason } => {
                let _ = writeln!(err, "\n  {reason}");
            }
            Event::ItemFinished { report } => {
                if self.tty {
                    let _ = write!(err, "\r{:60}\r", "");
                }
                let r = Report {
                    job: String::new(),
                    device: String::new(),
                    started_at: String::new(),
                    finished_at: String::new(),
                    stopped: None,
                    items: vec![report.clone()],
                };
                let _ = write!(err, "{}", summary(&r));
            }
            Event::Finished { report, backup } => {
                let _ = writeln!(err, "\nSummary:\n{}", final_summary(report));
                if let Some(b) = backup {
                    let _ = writeln!(err, "Backup saved in: {b}");
                }
            }
        }
    }
}

pub struct JsonEvents;

impl EventSink for JsonEvents {
    fn emit(&mut self, e: &Event) {
        if let Ok(s) = serde_json::to_string(e) {
            println!("{s}");
        }
    }
}

/// Why the command failed, for `--json`.
pub fn print_error_event(message: &str) {
    println!(
        "{}",
        serde_json::json!({ "event": "error", "message": message })
    );
}

pub fn print_error(json: bool, e: &Error) {
    if json {
        print_error_event(&e.to_string());
    } else {
        eprintln!("error: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_items_are_grouped_in_the_final_summary() {
        use phonehop_core::engine::ItemReport;
        use phonehop_core::model::category::CategoryId;
        let it = |item: &str, category, outcome| ItemReport {
            item: item.into(),
            category,
            outcome,
            warnings: vec![],
        };
        let done = || Outcome::Done {
            detail: "ok".into(),
        };
        let r = Report {
            job: "restore".into(),
            device: "d".into(),
            started_at: "a".into(),
            finished_at: "b".into(),
            stopped: None,
            items: vec![
                it("apps:com.a.b", CategoryId::Apps, done()),
                it(
                    "apps:com.c.d",
                    CategoryId::Apps,
                    Outcome::Skipped {
                        reason: "the phone already has version 2".into(),
                    },
                ),
                it("permissions:com.a.b", CategoryId::Permissions, done()),
                it("photos:DCIM", CategoryId::Photos, done()),
            ],
        };
        let s = final_summary(&r);
        assert!(
            s.contains("Apps") && s.contains("1 done, 1 skipped, 0 failed"),
            "{s}"
        );
        assert!(
            s.contains("apps:com.c.d") && !s.contains("apps:com.a.b"),
            "{s}"
        );
        assert!(s.contains("photos:DCIM"), "{s}");
    }

    #[test]
    fn percent_is_capped_and_safe_for_empty_items() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(5, 0), 0);
        assert_eq!(percent(1, 4), 25);
        assert_eq!(percent(4, 4), 100);
        assert_eq!(percent(9, 4), 100);
    }
}

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use phonehop_core::Error;
use phonehop_core::capability::{Availability, CategoryState};
use phonehop_core::engine::{Event, EventSink, Outcome, Report};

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

pub fn category_lines(states: &[(CategoryState, Option<u64>)]) -> String {
    let mut s = String::new();
    for (st, bytes) in states {
        let extra = match (st.availability.reason(), bytes) {
            (Some(r), _) => r.message().to_string(),
            (None, Some(b)) => human_bytes(*b),
            (None, None) => String::new(),
        };
        s.push_str(&format!(
            "  {:<38} {:<14} {}\n",
            st.category.label(),
            state_word(st.availability),
            extra
        ));
    }
    s
}

pub fn summary(report: &Report) -> String {
    let mut s = String::new();
    for i in &report.items {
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
                let _ = writeln!(err, "\nSummary:\n{}", summary(report));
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

pub fn print_error(json: bool, e: &Error) {
    if json {
        println!(
            "{}",
            serde_json::json!({ "event": "error", "message": e.to_string() })
        );
    } else {
        eprintln!("error: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_is_capped_and_safe_for_empty_items() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(5, 0), 0);
        assert_eq!(percent(1, 4), 25);
        assert_eq!(percent(4, 4), 100);
        assert_eq!(percent(9, 4), 100);
    }
}

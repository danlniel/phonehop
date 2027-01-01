//! What the output looks like: text for people, JSON lines for programs.

use std::io::IsTerminal;
use std::time::{Duration, Instant};

use phonehop_core::Error;
use phonehop_core::engine::{Counted, Event, EventSink, ItemReport, Outcome, Report};
use phonehop_core::model::capability::{Availability, CategoryState};
use phonehop_core::model::category::{CategoryId, not_copied};

use crate::output::{self, Text};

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

/// For sizes that the phone counts in blocks (`du`). The files themselves are a little smaller,
/// and their bytes are what a backup counts.
pub fn space_used(n: u64) -> String {
    format!("{} used on the phone", human_bytes(n))
}

/// " (about 1.2 GB)", for sizes said before the copy: for photos and files, a backup knows only
/// `du`'s then. Nothing for what is counted instead, such as contacts.
pub fn about(n: u64) -> String {
    match n {
        0 => String::new(),
        n => format!(" (about {})", human_bytes(n)),
    }
}

/// "312 contacts", or "312 on the phone, 245 more in an account".
pub fn counted(c: CategoryId, n: Counted) -> String {
    match n.in_accounts {
        0 => c.entries(n.own),
        more => format!("{} on the phone, {more} more in an account", n.own),
    }
}

/// 12345 → "12,345".
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// Asked before contacts go into an account. `phone`: "this phone" or "the new phone".
pub fn contacts_question(phone: &str) -> String {
    format!(
        "New contacts on {phone} go to an account, such as Google. Put these contacts there too? That uploads them. With no, none is added."
    )
}

/// Said where a backup is called fine: it does not have everything that is on the phone.
pub fn not_everything() -> String {
    format!(
        "{} If you need any of these, save them another way.",
        not_copied()
    )
}

pub fn state_word(a: Availability) -> &'static str {
    match a {
        Availability::Available => "ready",
        Availability::Locked(_) => "locked",
        Availability::NotInBackup(_) => "not in backup",
    }
}

/// One line per category: label, state, then the reason or the note of a ready row.
pub fn category_lines(states: &[(CategoryState, Option<String>)]) -> Text {
    let mut s = Text::default();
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
        s.line(line.trim_end());
    }
    s
}

pub struct AppRow {
    pub package: String,
    pub version: String,
    pub apk_bytes: Option<u64>,
    pub data_bytes: Option<u64>,
    /// Shown when at least one row has it.
    pub media_bytes: Option<u64>,
    pub note: String,
}

pub fn app_table(rows: &[AppRow]) -> Text {
    let mut s = Text::default();
    let with_media = rows.iter().any(|r| r.media_bytes.is_some());
    let mut line = |a: &str, b: &str, sizes: [&str; 3], note: &str| {
        let [apks, data, media] = sizes;
        let media = if with_media {
            format!(" {media:>10}")
        } else {
            String::new()
        };
        s.line(format!("  {a:<40} {b:<12} {apks:>10} {data:>10}{media}  {note}").trim_end());
    };
    line("App", "Version", ["APKs", "Data", "Media"], "");
    let size = |bytes: Option<u64>| bytes.map_or_else(|| "-".into(), human_bytes);
    for r in rows {
        let sizes = [r.apk_bytes, r.data_bytes, r.media_bytes].map(size);
        let [apks, data, media] = &sizes;
        line(&r.package, &r.version, [apks, data, media], &r.note);
    }
    s
}

fn item_lines<'a>(s: &mut Text, items: impl IntoIterator<Item = &'a ItemReport>) {
    for i in items {
        let (word, text) = match &i.outcome {
            Outcome::Done { detail } => ("done", detail.as_str()),
            Outcome::Skipped { reason } => ("skipped", reason.as_str()),
            Outcome::Failed { error } => ("FAILED", error.as_str()),
        };
        s.line(format!("  {word:<8} {:<28} {text}", i.item));
        for w in &i.warnings {
            s.line(format!("           warning: {w}"));
        }
    }
}

/// The end-of-job summary: per-app items are counted per category, and only the skipped,
/// failed or warned ones are listed (a phone has hundreds of apps).
pub fn final_summary(report: &Report) -> Text {
    let per_app = |i: &ItemReport| i.category.per_app() && i.item.contains(':');
    let mut s = Text::default();
    for c in CategoryId::ALL.into_iter().filter(|c| c.per_app()) {
        let its: Vec<&ItemReport> = report
            .items
            .iter()
            .filter(|i| per_app(i) && i.category == c)
            .collect();
        if its.is_empty() {
            continue;
        }
        let n = |f: fn(&Outcome) -> bool| its.iter().filter(|i| f(&i.outcome)).count();
        let done = n(|o| matches!(o, Outcome::Done { .. }));
        let skipped = n(|o| matches!(o, Outcome::Skipped { .. }));
        let failed = n(|o| matches!(o, Outcome::Failed { .. }));
        s.line(format!(
            "  {:<37} {done} done, {skipped} skipped, {failed} failed",
            c.label()
        ));
        let notable = its
            .into_iter()
            .filter(|i| !matches!(i.outcome, Outcome::Done { .. }) || !i.warnings.is_empty());
        item_lines(&mut s, notable);
    }
    item_lines(&mut s, report.items.iter().filter(|i| !per_app(i)));
    if let Some(why) = &report.stopped {
        s.line("");
        s.line(format!("Stopped early: {why}"));
    }
    s
}

/// Said before an export starts.
pub const NOT_ENCRYPTED: &str =
    "The export is not encrypted: anyone who can open its folder can read everything in it.";

/// Where an export is. What is there of one that stopped is whole, but nobody can see from the
/// folder what is missing.
pub fn export_line(folder: &str, stopped: bool) -> String {
    match stopped {
        false => format!("Exported to: {folder} (not encrypted)"),
        true => format!("Unfinished export in: {folder}. Delete it before you try again."),
    }
}

/// Share of `total` that is `done`, 0 to 100; 0 when `total` is 0.
fn percent(done: u64, total: u64) -> u64 {
    (done * 100).checked_div(total).unwrap_or(0).min(100)
}

pub struct TextProgress {
    /// Said once, when the job starts: a job that never starts needs no awake computer.
    at_start: Option<&'static str>,
    /// Nothing but the start was there yet. What a job leaves out from the beginning comes now,
    /// and the summary says it.
    begins: bool,
    tty: bool,
    last: Instant,
}

impl TextProgress {
    pub fn new(at_start: &'static str) -> Self {
        TextProgress {
            at_start: Some(at_start),
            begins: false,
            tty: std::io::stderr().is_terminal(),
            last: Instant::now() - Duration::from_secs(1),
        }
    }
}

impl EventSink for TextProgress {
    fn emit(&mut self, e: &Event) {
        if self.begins && matches!(e, Event::ItemFinished { .. }) {
            return;
        }
        self.begins = matches!(e, Event::Started { .. });
        let mut s = Text::default();
        match e {
            Event::Started {
                job,
                device,
                total_bytes,
                ..
            } => {
                s.line(format!("Starting {job} of {device}{}", about(*total_bytes)));
                if let Some(line) = self.at_start.take() {
                    s.line(line);
                }
            }
            Event::ItemStarted { item, bytes_total } => {
                s.line(format!("  {item}{}", about(*bytes_total)));
            }
            Event::Progress {
                bytes_done,
                bytes_total,
                ..
            } => {
                if self.tty && self.last.elapsed() >= Duration::from_millis(100) {
                    self.last = Instant::now();
                    let pct = percent(*bytes_done, *bytes_total);
                    output::say_in_place(&format!(
                        "    {pct:>3}%  {} of {}   ",
                        human_bytes(*bytes_done),
                        human_bytes(*bytes_total)
                    ));
                }
            }
            Event::Counted { done, total, .. } => {
                if self.tty && self.last.elapsed() >= Duration::from_millis(100) {
                    self.last = Instant::now();
                    let (done, total) = (thousands(*done), thousands(*total));
                    output::say_in_place(&format!("    {done} of {total}   "));
                }
            }
            Event::Notice { message } => s.line(format!("  note: {message}")),
            Event::Waiting { reason } => {
                s.line("");
                s.line(format!("  {reason}"));
            }
            Event::ItemFinished { report } => {
                if self.tty {
                    output::say_in_place(&" ".repeat(60));
                    output::say_in_place("");
                }
                item_lines(&mut s, [report]);
            }
            Event::Finished {
                report,
                backup,
                export,
            } => {
                s.line("");
                s.line("Summary:");
                s.add(final_summary(report));
                s.line("");
                if let Some(folder) = backup {
                    s.line(not_everything());
                    let what = match &report.stopped {
                        None => "Backup saved in",
                        Some(_) => "Unfinished backup in",
                    };
                    s.line(format!("{what}: {folder}"));
                }
                if let Some(folder) = export {
                    s.line(export_line(folder, report.stopped.is_some()));
                }
            }
        }
        s.say();
    }
}

/// Events as JSON lines. A job goes on when they cannot be written any more: ending it there
/// would leave a backup that cannot be used, or a phone with a changed setting.
#[derive(Default)]
pub struct JsonEvents {
    failed: bool,
}

impl EventSink for JsonEvents {
    fn emit(&mut self, e: &Event) {
        if self.failed {
            return;
        }
        let line = serde_json::to_string(e).map_err(Error::from);
        if let Err(why) = line.and_then(|l| output::print_json(&l)) {
            self.failed = true;
            output::say(format!(
                "warning: the events cannot be written any more ({why}); the job goes on"
            ));
        }
    }
}

/// Why the command failed, for `--json`.
pub fn print_error_event(message: &str) {
    let event = serde_json::json!({ "event": "error", "message": message });
    if let Err(why) = output::print_json(&event.to_string()) {
        output::say(format!("error: {message} ({why})"));
    }
}

pub fn print_error(json: bool, e: &Error) {
    if json {
        return print_error_event(&e.to_string());
    }
    error_text(e).say();
}

fn error_text(e: &Error) -> Text {
    let message = format!("error: {e}");
    let mut s = Text::default();
    match e {
        // Our own words, on several lines when they are instructions, and those of adb.
        Error::Usage(_) | Error::AdbFailed(_) => s.lines(&message),
        _ => s.line(message),
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_adb_says_keeps_its_lines() {
        let said = "* daemon not running\r\nerror: cannot connect\u{1b}[2J\r\n";
        assert_eq!(
            error_text(&Error::AdbFailed(said.into())).to_string(),
            "error: adb failed: * daemon not running\nerror: cannot connect<U+001B>[2J\n"
        );
        // A name in another error cannot start a line of its own.
        let e = Error::UnsafePath("a\nBackup is OK.".into());
        assert_eq!(error_text(&e).to_string().lines().count(), 1);
    }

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
        let s = final_summary(&r).to_string();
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
    fn an_export_that_stopped_is_called_unfinished() {
        let whole = export_line("out/x_export", false);
        assert_eq!(whole, "Exported to: out/x_export (not encrypted)");
        let stopped = export_line("out/x_export", true);
        assert!(
            stopped.starts_with("Unfinished export in: out/x_export."),
            "{stopped}"
        );
    }

    #[test]
    fn counts_and_sizes_in_words() {
        let n = |own, in_accounts| Counted { own, in_accounts };
        let contacts = |c| counted(CategoryId::Contacts, c);
        assert_eq!(contacts(n(312, 0)), "312 contacts");
        assert_eq!(contacts(n(0, 5)), "0 on the phone, 5 more in an account");
        assert_eq!(about(0), "");
        assert_eq!(about(2048), " (about 2.0 KB)");
        let numbers = [0, 999, 1000, 12_345, 1_234_567].map(thousands);
        assert_eq!(numbers, ["0", "999", "1,000", "12,345", "1,234,567"]);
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

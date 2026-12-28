//! Draws the terminal UI. Every state is a word or a mark (`[x]`, `[ ]`, ` - `, `>`); colour
//! only adds to it. The terminal's own cursor stands on the selected line, for screen readers
//! and magnifiers, and nothing moves by itself: no spinner.

use std::ops::Range;
use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::model::{App, Ask, Consent, HOME, Kind, Opt, Pick, Screen, Tab};
use crate::output::clean;
use crate::render::{human_bytes, thousands};

pub const MIN_WIDTH: u16 = 40;
pub const MIN_HEIGHT: u16 = 10;

pub struct Theme {
    pub color: bool,
}

impl Theme {
    fn accent(&self) -> Style {
        let s = Style::new().add_modifier(Modifier::BOLD);
        if self.color { s.fg(Color::Cyan) } else { s }
    }
    fn dim(&self) -> Style {
        Style::new().add_modifier(Modifier::DIM)
    }
    fn error(&self) -> Style {
        let s = Style::new().add_modifier(Modifier::BOLD);
        if self.color { s.fg(Color::Red) } else { s }
    }
    fn selected(&self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }
}

/// The screen then only asks for a bigger window.
pub fn too_small(width: u16, height: u16) -> bool {
    width < MIN_WIDTH || height < MIN_HEIGHT
}

pub fn draw(f: &mut Frame, app: &App, theme: &Theme) {
    let area = f.area();
    if too_small(area.width, area.height) {
        let text = format!("Make this window at least {MIN_WIDTH} x {MIN_HEIGHT}.");
        let width = usize::from(area.width);
        let lines: Vec<Line> = wrap(&text, width, width)
            .into_iter()
            .map(Line::raw)
            .collect();
        f.render_widget(Paragraph::new(lines), area);
        f.set_cursor_position(area.as_position());
        return;
    }
    let width = usize::from(area.width);
    let said = message(app, width, usize::from(area.height / 3));
    let [head, second, body, under, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(said.len() as u16),
        Constraint::Length(1),
    ])
    .areas(area);
    let title = fit(&clean(&title(app)), width);
    f.render_widget(Line::styled(title, theme.accent()), head);
    if let Some(tabs) = tab_line(app, theme) {
        f.render_widget(tabs, second);
    }
    let said: Vec<Line> = said
        .into_iter()
        .map(|l| Line::styled(l, theme.error()))
        .collect();
    f.render_widget(Paragraph::new(said), under);
    f.render_widget(Line::styled(fit(footer(app), width), theme.dim()), foot);

    let height = usize::from(body.height);
    let page = page(app, width, height, theme);
    // Scroll as little as needed to show the selected lines.
    let top = page.keep.end.saturating_sub(height).min(page.keep.start);
    let shown: Vec<Line> = page.lines.into_iter().skip(top).take(height).collect();
    f.render_widget(Paragraph::new(shown), body);
    let (line, x) = page.cursor;
    let y = line.saturating_sub(top).min(height - 1) as u16;
    f.set_cursor_position((body.x + x, body.y + y));
}

/// While a move waits for both phones: it cannot say which one, nor whether it waits.
const RESTARTED: &str = "If a phone was restarted, unlock it.";

fn verb(kind: Kind) -> &'static str {
    match kind {
        Kind::Backup => "Back up",
        Kind::Restore => "Restore",
        Kind::Transfer => "Move",
    }
}

fn title(app: &App) -> String {
    let verb = verb(app.spec.kind);
    let p = &app.progress;
    match app.screen {
        Screen::Home => "phonehop".into(),
        Screen::Phone { new: true } => "Which one is the NEW phone?".into(),
        Screen::Phone { new: false } if app.spec.kind == Kind::Transfer => {
            "Which one is the OLD phone?".into()
        }
        Screen::Phone { .. } => "Which phone?".into(),
        Screen::Text(Ask::BackupPath) => "Folder of the backup to restore".into(),
        Screen::Text(Ask::OpenPassword) => "Password of this backup".into(),
        Screen::Text(Ask::SaveTo) => "Folder to save backups in".into(),
        Screen::Text(Ask::Excludes) => "Skip these paths (comma between them)".into(),
        Screen::Text(Ask::NewPassword) => "Password to protect the backup".into(),
        Screen::Text(Ask::RepeatPassword) => "Type the password again".into(),
        Screen::Busy(what) => format!("{what}…"),
        Screen::Choose(_) | Screen::Confirm => format!("{verb}: {}", app.offer.title),
        Screen::Running if p.job.is_empty() => format!("{verb}: getting ready…"),
        // A move that keeps a copy runs a backup, then a restore.
        Screen::Running if app.spec.keep_copy => {
            format!("{verb} ({}): {}% done", p.job, p.percent())
        }
        Screen::Running => format!("{verb}: {}% done", p.percent()),
        Screen::Done if app.reports.is_empty() => "It did not start".into(),
        Screen::Done if app.failed => "It did not finish".into(),
        Screen::Done => match app.reports.iter().map(|r| r.exit_code()).max() {
            Some(0) => "Done".into(),
            _ if app.reports.iter().any(|r| r.stopped.is_some()) => "Stopped early".into(),
            _ => "Finished, but some items failed".into(),
        },
    }
}

/// The keys that matter most; `?` shows them all.
fn footer(app: &App) -> &'static str {
    if app.help.is_some() {
        return "↑↓ scroll · any other key: back";
    }
    if app.asking_stop {
        return "y stop · n go on";
    }
    match app.screen {
        Screen::Home => "Enter pick · r refresh · q quit · ? keys",
        Screen::Phone { .. } => "Enter pick · Esc back · q quit · ? keys",
        Screen::Text(_) => "Enter ok · Esc back",
        Screen::Busy(_) => "q quit · ? keys",
        Screen::Choose(Tab::What) if !app.advanced => "Space pick · Enter go · a more · ? keys",
        Screen::Choose(Tab::What) => "Space pick · Tab · Enter go · ? keys",
        Screen::Choose(Tab::Apps | Tab::Folders) => "Space on/off · Tab · Enter go · ? keys",
        Screen::Choose(Tab::Options) => "Space change · Tab · Enter go · ? keys",
        Screen::Confirm if app.consents().is_empty() => "Enter start · Esc back · ? keys",
        Screen::Confirm => "Space on/off · Enter start · ? keys",
        Screen::Running if app.stopping => "Finishing this file… · Ctrl-C leave now",
        Screen::Running => "q stop · ? keys",
        Screen::Done => "↑↓ scroll · Enter home · q quit · ? keys",
    }
}

/// The question, or why the last key did nothing; at most `most` lines (3 or more).
fn message(app: &App, width: usize, most: usize) -> Vec<String> {
    let text = if app.asking_stop {
        format!("{} (y/n)", app.stop_question())
    } else if let Some(e) = &app.error {
        clean(e)
    } else {
        return Vec::new();
    };
    let most = most.max(3);
    let mut lines = wrap(&text, width, width);
    if lines.len() > most {
        lines.truncate(most);
        lines[most - 1] = fit(&format!("{}…", lines[most - 1]), width);
    }
    lines
}

fn tab_line(app: &App, theme: &Theme) -> Option<Line<'static>> {
    let Screen::Choose(here) = app.screen else {
        return None;
    };
    if !app.advanced || app.help.is_some() {
        return None;
    }
    let mut spans = Vec::new();
    for (i, tab) in app.tabs().into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        let name = match tab {
            Tab::What => "What",
            Tab::Apps => "Apps",
            Tab::Folders => "Folders",
            Tab::Options => "Options",
        };
        spans.push(if tab == here {
            Span::styled(format!("[{name}]"), theme.accent())
        } else {
            Span::raw(name)
        });
    }
    Some(Line::from(spans))
}

/// The lines of the body, where the terminal's cursor goes (line, column), and the lines that
/// must be in sight.
struct Page {
    lines: Vec<Line<'static>>,
    cursor: (usize, u16),
    keep: Range<usize>,
}

impl Page {
    fn new() -> Self {
        Page {
            lines: Vec::new(),
            cursor: (0, 0),
            keep: 0..0,
        }
    }

    fn select(&mut self, here: bool, lines: usize) {
        if here {
            let start = self.lines.len() - lines;
            self.cursor = (start, 0);
            self.keep = start..self.lines.len();
        }
    }

    /// A line the cursor can be on, cut to the width.
    fn row(&mut self, here: bool, text: &str, width: usize, style: Style, theme: &Theme) {
        let line = fit(
            &format!("{} {}", if here { ">" } else { " " }, clean(text)),
            width,
        );
        let style = if here {
            style.patch(theme.selected())
        } else {
            style
        };
        self.lines.push(Line::styled(line, style));
        self.select(here, 1);
    }

    /// Text the cursor can be on, wrapped.
    fn entry(&mut self, here: bool, text: &str, width: usize, style: Style, theme: &Theme) {
        let parts = wrap(&clean(text), width - 2, width - 4);
        let n = parts.len();
        let style = if here {
            style.patch(theme.selected())
        } else {
            style
        };
        for (i, part) in parts.into_iter().enumerate() {
            let before = match (i, here) {
                (0, true) => "> ",
                (0, false) => "  ",
                _ => "    ",
            };
            self.lines
                .push(Line::styled(format!("{before}{part}"), style));
        }
        self.select(here, n);
    }

    fn plain(&mut self, text: &str, width: usize, style: Style) {
        self.lines
            .push(Line::styled(fit(&clean(text), width), style));
    }
}

fn mark(on: bool) -> &'static str {
    if on { "[x]" } else { "[ ]" }
}

/// "name · note", without the dot when there is no note.
fn with_note(name: &str, note: &str) -> String {
    if note.is_empty() {
        name.to_string()
    } else {
        format!("{name} · {note}")
    }
}

fn page(app: &App, width: usize, height: usize, theme: &Theme) -> Page {
    let mut page = Page::new();
    if let Some(top) = app.help {
        for (keys, does) in app.key_help().into_iter().skip(top) {
            for (i, part) in wrap(does, width - 10, width - 10).into_iter().enumerate() {
                let keys = if i == 0 { keys } else { "" };
                page.lines.push(Line::raw(format!("{keys:<10}{part}")));
            }
        }
        return page;
    }
    let here = |i: usize| i == app.cursor;
    let plain = Style::new();
    let picks = |page: &mut Page, list: &[Pick]| {
        for (i, p) in list.iter().enumerate() {
            let text = format!("{} {}", mark(p.on), with_note(&p.name, &p.note));
            page.row(here(i), &text, width, plain, theme);
        }
    };
    match app.screen {
        Screen::Home => {
            for (i, (name, _)) in HOME.iter().enumerate() {
                page.row(here(i), name, width, plain, theme);
            }
            page.plain("", width, plain);
            if app.phones.is_empty() {
                page.plain("No phone connected", width, theme.dim());
            }
            for p in &app.phones {
                let state = if p.state == "device" {
                    "ready"
                } else {
                    &p.state
                };
                let model = p.model.as_deref().unwrap_or_default();
                let text = format!("Phone: {model} ({}) {state}", p.serial);
                page.plain(&text, width, theme.dim());
            }
        }
        Screen::Phone { .. } => {
            for (i, p) in app.ready_phones().into_iter().enumerate() {
                let model = p.model.as_deref().unwrap_or_default();
                page.row(
                    here(i),
                    &format!("{model} ({})", p.serial),
                    width,
                    plain,
                    theme,
                );
            }
        }
        Screen::Text(ask) => {
            let secret = matches!(
                ask,
                Ask::OpenPassword | Ask::NewPassword | Ask::RepeatPassword
            );
            let shown = if secret {
                "*".repeat(app.input.chars().count())
            } else {
                clean(&app.input)
            };
            // The end of a long path is what is being typed; one column stays for the cursor.
            let shown = tail(&shown, width - 3);
            page.cursor = (0, 2 + cols(&shown) as u16);
            page.lines.push(Line::raw(format!("> {shown}")));
            page.keep = 0..1;
        }
        Screen::Busy(_) if app.spec.kind == Kind::Transfer => {
            for line in wrap(RESTARTED, width, width) {
                page.plain(&line, width, plain);
            }
        }
        Screen::Busy(_) => {}
        Screen::Choose(Tab::What) => {
            for (i, r) in app.offer.rows.iter().enumerate() {
                let label = r.state.category.label();
                match app.availability(r).reason() {
                    None => {
                        let text = format!("{} {}", mark(r.on), with_note(label, &r.note));
                        page.row(here(i), &text, width, plain, theme);
                    }
                    Some(why) => {
                        let text = format!(" -  {label} · {}", why.message());
                        page.row(here(i), &text, width, theme.dim(), theme);
                    }
                }
            }
        }
        Screen::Choose(Tab::Apps) => picks(&mut page, &app.offer.apps),
        Screen::Choose(Tab::Folders) => picks(&mut page, &app.offer.folders),
        Screen::Choose(Tab::Options) => {
            let s = &app.spec;
            for (i, o) in app.options().into_iter().enumerate() {
                let text = match o {
                    Opt::SaveTo => format!("Save in: {}", s.save_to.display()),
                    Opt::KeepCopy => {
                        format!("{} Also keep a backup on this computer", mark(s.keep_copy))
                    }
                    Opt::Encrypt => {
                        format!("{} Protect the backup with a password", mark(s.encrypt))
                    }
                    Opt::Level => format!("Compression: {} (← → 1 fast, 19 small)", s.level),
                    Opt::Excludes if s.excludes.is_empty() => "Skip paths: none".into(),
                    Opt::Excludes => format!("Skip paths: {}", s.excludes.join(", ")),
                    Opt::Overwrite => {
                        format!("{} Replace files the phone already has", mark(s.overwrite))
                    }
                };
                page.row(here(i), &text, width, plain, theme);
            }
        }
        Screen::Confirm => {
            let consents = app.consents();
            let s = &app.spec;
            for (i, c) in consents.iter().enumerate() {
                let (on, text) = match c {
                    Consent::PlayProtect => {
                        (s.pause_play_protect, "Pause Play Protect while installing")
                    }
                    Consent::AppData => (s.replace_app_data, "Replace the apps' data"),
                    Consent::DeviceId => {
                        (s.restart_for_device_id, "Restart the screen for device IDs")
                    }
                    // Whole in the smallest window: a cut one would hide what it does.
                    Consent::ContactsToGoogle => {
                        (s.contacts_to_google, "Upload contacts to the account")
                    }
                };
                page.row(
                    here(i),
                    &format!("{} {text}", mark(on)),
                    width,
                    plain,
                    theme,
                );
            }
            // The text starts with the offer's warnings; they stand out like errors.
            let warnings = app.offer.warnings.len();
            for (i, line) in app.confirm_lines().iter().enumerate() {
                let style = if i < warnings { theme.error() } else { plain };
                page.entry(here(consents.len() + i), line, width, style, theme);
            }
        }
        Screen::Running => running(app, &mut page, width, height),
        Screen::Done => {
            for (i, line) in app.summary().iter().enumerate() {
                page.entry(here(i), line, width, plain, theme);
            }
        }
    }
    page
}

fn running(app: &App, page: &mut Page, width: usize, height: usize) {
    let p = &app.progress;
    let plain = Style::new();
    let inner = width.min(62) - 2;
    let full = inner * p.percent() as usize / 100;
    let bar = format!("[{}{}]", "#".repeat(full), "-".repeat(inner - full));
    page.plain(&bar, width, plain);
    let quiet = p.quiet(app.now).map(|d| {
        let s = d.as_secs();
        if s < 120 {
            format!("No data for {s} s")
        } else {
            format!("No data for {} min", s / 60)
        }
    });
    let last_steps = p.last_steps();
    if !p.job.is_empty() {
        let mut parts = Vec::new();
        if p.total_bytes > 0 {
            let (done, total) = (human_bytes(p.done_bytes()), human_bytes(p.total_bytes));
            parts.push(format!("{done} of {total}"));
        }
        match quiet {
            Some(q) => parts.push(q),
            None => {
                parts.extend(p.rate(app.now).map(|r| format!("{}/s", human_bytes(r))));
                // The last steps move no data: no time to guess from it.
                parts.extend(p.left(app.now).filter(|_| last_steps.is_none()).map(left));
            }
        }
        page.cursor = (page.lines.len(), 0);
        if !parts.is_empty() {
            for line in join(&parts, width) {
                page.plain(&line, width, plain);
            }
        }
        if !p.item.is_empty() {
            let mut text = format!("Item {} of {}: {}", p.current(), p.items, p.item);
            if let Some((done, total)) = p.counted {
                text.push_str(&format!(", {} of {}", thousands(done), thousands(total)));
            }
            page.plain(&text, width, plain);
        }
        if let Some(steps) = &last_steps {
            page.plain(steps, width, plain);
        }
    } else if let Some(q) = quiet {
        page.plain(&q, width, plain);
    }
    if app.stopping {
        page.plain("Stopping after this file…", width, plain);
    }
    // The newest notices, as many as fit; the newest one always, cut if it is too long.
    let room = height.saturating_sub(page.lines.len() + 1);
    let mut notes: Vec<String> = Vec::new();
    for l in p.log.iter().rev() {
        let mut parts = wrap(&clean(l), width, width);
        if notes.len() + parts.len() > room {
            if notes.is_empty() && room > 0 {
                parts.truncate(room);
                parts[room - 1] = fit(&format!("{}…", parts[room - 1]), width);
                notes = parts;
            }
            break;
        }
        notes.splice(0..0, parts);
    }
    if !notes.is_empty() {
        page.plain("", width, plain);
        for n in notes {
            page.lines.push(Line::raw(n));
        }
    }
}

fn left(d: Duration) -> String {
    let min = d.as_secs().div_ceil(60);
    match d.as_secs() {
        s if s < 60 => "less than a minute left".into(),
        _ if min < 60 => format!("about {min} min left"),
        _ => format!("about {} h {} min left", min / 60, min % 60),
    }
}

/// Columns that `text` takes in a terminal.
fn cols(text: &str) -> usize {
    Span::raw(text).width()
}

/// `text` cut to `width` columns, with an ellipsis.
fn fit(text: &str, width: usize) -> String {
    if cols(text) <= width {
        return text.to_string();
    }
    let mut s = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = cols(c.encode_utf8(&mut [0; 4]));
        if used + w + 1 > width {
            break;
        }
        s.push(c);
        used += w;
    }
    s.push('…');
    s
}

/// The end of `text` in `width` columns, after an ellipsis when it is cut.
fn tail(text: &str, width: usize) -> String {
    if cols(text) <= width {
        return text.to_string();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1;
    for c in text.chars().rev() {
        let w = cols(c.encode_utf8(&mut [0; 4]));
        if used + w > width {
            break;
        }
        kept.push(c);
        used += w;
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

/// `text` broken at spaces: the first line `first` columns wide, the others `rest`. A word
/// too long for a line, such as a path, starts a line and is broken inside, so that all of it
/// shows.
fn wrap(text: &str, first: usize, rest: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let room = |lines: &Vec<String>| if lines.is_empty() { first } else { rest };
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 && cols(&line) + 1 + cols(word) <= room(&lines) {
            line.push(' ');
            line.push_str(word);
            continue;
        }
        if i > 0 {
            lines.push(std::mem::take(&mut line));
        }
        let mut word = word;
        while cols(word) > room(&lines) {
            let (head, tail) = split_at_cols(word, room(&lines));
            lines.push(head.to_string());
            word = tail;
        }
        line = word.to_string();
    }
    lines.push(line);
    lines
}

/// The start of `word` that fits in `width` columns, at least one character, and the rest.
fn split_at_cols(word: &str, width: usize) -> (&str, &str) {
    let mut used = 0;
    for (at, c) in word.char_indices() {
        let w = cols(c.encode_utf8(&mut [0; 4]));
        if at > 0 && used + w > width {
            return word.split_at(at);
        }
        used += w;
    }
    (word, "")
}

/// Parts joined with " · " into lines that fit.
fn join(parts: &[String], width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for part in parts {
        match lines.last_mut() {
            Some(line) if cols(line) + 3 + cols(part) <= width => {
                line.push_str(" · ");
                line.push_str(part);
            }
            _ => lines.push(part.clone()),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use phonehop_core::device::parse::ListedDevice;
    use phonehop_core::engine::{Event, Outcome};
    use phonehop_core::model::category::CategoryId;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::super::model::tests::{app, choosing, done, item, job, keys, report, running};
    use super::super::model::{Key, Message};
    use super::*;

    const MB: u64 = 1024 * 1024;

    /// The frame as text, and where the terminal's cursor is (None: hidden).
    fn draw_at(app: &App, w: u16, h: u16) -> (Vec<String>, Option<(u16, u16)>) {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app, &Theme { color: false })).unwrap();
        let b = t.backend();
        let lines = (0..h)
            .map(|y| {
                let line: String = (0..w).map(|x| b.buffer()[(x, y)].symbol()).collect();
                line.trim_end().to_string()
            })
            .collect();
        let at = b.cursor_position();
        (lines, b.cursor_visible().then_some((at.x, at.y)))
    }

    fn frame(app: &App, w: u16, h: u16) -> Vec<String> {
        draw_at(app, w, h).0
    }

    /// A move a quarter done after 25 s, with two notices.
    fn moving() -> (App, Instant) {
        let t0 = Instant::now();
        let mut a = running();
        a.tick(t0);
        let say = "Keep the computer on and plugged in.";
        job(
            &mut a,
            Event::Notice {
                message: say.into(),
            },
        );
        job(
            &mut a,
            Event::Started {
                job: "transfer".into(),
                device: "d".into(),
                items: vec!["apps:com.a.one".into(), "photos:DCIM".into()],
                total_bytes: 1000 * MB,
            },
        );
        job(
            &mut a,
            Event::ItemStarted {
                item: "apps:com.a.one".into(),
                bytes_total: 50 * MB,
            },
        );
        job(
            &mut a,
            Event::ItemFinished {
                report: item("apps:com.a.one", CategoryId::Apps, done()),
            },
        );
        let wait = "Look at the new phone: tap Install for each app.";
        job(
            &mut a,
            Event::Waiting {
                reason: wait.into(),
            },
        );
        job(
            &mut a,
            Event::ItemStarted {
                item: "photos:DCIM".into(),
                bytes_total: 950 * MB,
            },
        );
        a.tick(t0 + Duration::from_secs(25));
        job(
            &mut a,
            Event::Progress {
                item: "photos:DCIM".into(),
                bytes_done: 200 * MB,
                bytes_total: 950 * MB,
            },
        );
        (a, t0)
    }

    /// Confirm of a restore from a backup without a password that stopped early.
    fn restoring() -> App {
        let mut a = app(&["A"]);
        keys(&mut a, "v\n/b\n");
        let mut o = super::super::model::tests::offer();
        o.warnings = vec![
            "This backup is NOT encrypted.".into(),
            "This backup is incomplete: it stopped before it finished. Not in it: photos:Movies, apps:com.b.two.".into(),
        ];
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        a
    }

    /// A move that ended with a failed app and a note.
    fn finished() -> App {
        let mut a = running();
        let mut photos = item("photos:DCIM", CategoryId::Photos, done());
        photos.warnings = vec!["1 file was skipped: its name is too long".into()];
        let failed = Outcome::Failed {
            error: "made for another processor type".into(),
        };
        let items = vec![
            photos,
            item("apps:com.a.one", CategoryId::Apps, done()),
            item("apps:com.b.two", CategoryId::Apps, failed),
        ];
        a.message(Message::Ended(Ok(vec![report("transfer", items)])));
        a
    }

    /// A word too long for a line, such as a path, is broken inside so that all of it shows.
    #[test]
    fn a_word_too_long_for_a_line_is_broken_not_cut() {
        let text = "Backup in: /media/backups/phonehop-2026-12-25-115959";
        assert_eq!(
            wrap(text, 20, 16),
            [
                "Backup in:",
                "/media/backups/p",
                "honehop-2026-12-",
                "25-115959"
            ]
        );
        assert_eq!(wrap("a  b", 10, 10), ["a  b"]);
        assert_eq!(wrap("", 10, 10), [""]);
        // A character two columns wide is never split.
        assert_eq!(wrap("ééé日本", 4, 4), ["ééé", "日本"]);
    }

    /// Done shows the whole folder of the backup, also in a narrow window.
    #[test]
    fn done_shows_the_whole_folder_of_the_backup() {
        let mut a = finished();
        let folder = "/media/backups/phonehop-2026-12-25-115959-with-a-long-name";
        a.saved_in = Some(folder.into());
        let f = frame(&a, 40, 40);
        let at = f.iter().position(|l| l.contains("Backup in:")).unwrap();
        let shown: String = f[at..]
            .iter()
            .take_while(|l| !l.trim().is_empty())
            .map(|l| l.trim().trim_start_matches("> "))
            .collect();
        assert_eq!(shown, format!("Backup in:{folder}"), "{f:#?}");
    }

    #[test]
    fn home_screen_with_the_cursor_on_the_first_row() {
        let (f, cursor) = draw_at(&app(&["A"]), 50, 11);
        assert_eq!(
            f,
            [
                "phonehop",
                "",
                "> Back up a phone",
                "  Restore a backup to a phone",
                "  Move to a new phone",
                "  Quit",
                "",
                "Phone: Model A (A) ready",
                "",
                "",
                "Enter pick · r refresh · q quit · ? keys",
            ]
        );
        assert_eq!(cursor, Some((0, 2)));
    }

    #[test]
    fn choose_shows_locked_rows_with_their_reason() {
        assert_eq!(
            frame(&choosing(), 64, 10),
            [
                "Back up: Google Pixel 7 (Android 14)",
                "",
                "> [x] Photos & videos · 1.2 GB",
                "  [x] App media (chat photos, voice notes) · 300.0 MB",
                "  [x] Apps · 2 apps, 80.0 MB",
                "   -  App data (logins, chats, game saves) · Needs a rooted pho…",
                "",
                "",
                "",
                "Space pick · Enter go · a more · ? keys",
            ]
        );
    }

    #[test]
    fn confirm_of_a_move_says_what_stays_behind() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        a.message(Message::Loaded(Ok(super::super::model::tests::offer())));
        keys(&mut a, "\n");
        assert_eq!(
            frame(&a, 60, 25),
            [
                "Move: Google Pixel 7 (Android 14)",
                "",
                "> [x] Pause Play Protect while installing",
                "  Don't open the moved apps until phonehop is done.",
                "  Leave the computer on and plugged in until phonehop is",
                "    done.",
                "  Keep the old phone until you have checked the new one.",
                "  Apps come without their logins: sign in again on the new",
                "    phone.",
                "",
                "  What: Photos & videos, App media (chat photos, voice",
                "    notes), Apps",
                "  Files the phone already has are kept",
                "",
                "  Not moved:",
                "  App data (logins, chats, game saves): Needs a rooted phone",
                "  This version of phonehop does not copy RCS chats (the",
                "    messaging app keeps them for itself), message drafts and",
                "    messages that were not sent, voicemail, or blocked",
                "    numbers.",
                "  Nor does it copy an SD card, a work profile, Samsung's",
                "    Secure Folder, or apps that came with the phone (only",
                "    their app media).",
                "",
                "Space on/off · Enter start · ? keys",
            ]
        );
    }

    #[test]
    fn running_shows_how_many_of_how_many() {
        let mut a = running();
        let items = vec!["contacts".to_string(), "messages".to_string()];
        let started = Event::Started {
            job: "transfer".into(),
            device: "d".into(),
            items,
            total_bytes: 0,
        };
        job(&mut a, started);
        let begin = Event::ItemStarted {
            item: "messages".into(),
            bytes_total: 0,
        };
        job(&mut a, begin);
        let counted = Event::Counted {
            item: "messages".into(),
            done: 3200,
            total: 12345,
        };
        job(&mut a, counted);
        let (f, cursor) = draw_at(&a, 40, 10);
        assert_eq!(
            f[..5],
            [
                "Move: 12% done",
                "",
                "[####----------------------------------]",
                "Item 1 of 2: messages, 3,200 of 12,345",
                "",
            ]
        );
        assert_eq!(cursor, Some((0, 3)), "on the line that changes");
    }

    #[test]
    fn confirm_with_contacts_for_an_account_in_the_smallest_window() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        let mut o = super::super::model::tests::offer_with_contacts();
        o.contacts_to_account = true;
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        assert_eq!(
            frame(&a, 40, 10)[2..4],
            [
                "> [x] Pause Play Protect while installi…",
                "  [ ] Upload contacts to the account",
            ]
        );
        keys(&mut a, "vvvvvv");
        assert_eq!(
            frame(&a, 40, 10)[5..9],
            [
                "> No contact is added: the phone would",
                "    upload them to an account, such as",
                "    Google. Agree above to put them",
                "    there.",
            ]
        );
    }

    /// The window scrolls by whole texts: the end of one that is taller could never be read.
    #[test]
    fn every_text_of_confirm_fits_in_the_smallest_window() {
        let height = usize::from(MIN_HEIGHT) - 3;
        for kind in ["\n", "v\nv\n/b\n", "vv\n\n"] {
            let mut a = app(&["A", "B"]);
            keys(&mut a, kind);
            let mut o = super::super::model::tests::offer_with_contacts();
            o.contacts_to_account = true;
            a.message(Message::Loaded(Ok(o)));
            a.spec.encrypt = false;
            keys(&mut a, "\n");
            assert_eq!(a.screen, Screen::Confirm, "{kind:?}");
            for text in a.confirm_lines() {
                let width = usize::from(MIN_WIDTH);
                let lines = wrap(&text, width - 2, width - 4).len();
                assert!(lines <= height, "{lines} lines: {text}");
            }
        }
    }

    /// Before a move, both phones are waited for: the screen says to unlock one that was
    /// restarted.
    #[test]
    fn a_move_says_to_unlock_a_restarted_phone_while_it_waits() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        assert_eq!(
            frame(&a, 40, 10)[..3],
            [
                "Getting both phones ready…",
                "",
                "If a phone was restarted, unlock it."
            ]
        );
    }

    /// An Enter that came too soon says so above the keys, also at 40 × 10.
    #[test]
    fn a_refused_enter_is_in_sight() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        a.message(Message::Loaded(Ok(super::super::model::tests::offer())));
        keys(&mut a, "\n");
        assert_eq!(a.screen, super::super::model::Screen::Confirm);
        a.key(Key::Enter);
        let f = frame(&a, 40, 10);
        assert_eq!(f[8], "Read this first, then press Enter again.", "{f:#?}");
    }

    /// What to keep in mind during a move comes first, so that it is in sight at 40 × 10.
    #[test]
    fn confirm_of_a_move_starts_with_what_to_keep_in_mind() {
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        a.message(Message::Loaded(Ok(super::super::model::tests::offer())));
        keys(&mut a, "\n");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Move: Google Pixel 7 (Android 14)",
                "",
                "> [x] Pause Play Protect while installi…",
                "  Don't open the moved apps until",
                "    phonehop is done.",
                "  Leave the computer on and plugged in",
                "    until phonehop is done.",
                "  Keep the old phone until you have",
                "    checked the new one.",
                "Space on/off · Enter start · ? keys",
            ]
        );
    }

    #[test]
    fn confirm_of_a_restore_starts_with_the_backups_warnings() {
        let mut a = restoring();
        assert_eq!(
            frame(&a, 60, 14),
            [
                "Restore: Google Pixel 7 (Android 14)",
                "",
                "> [x] Pause Play Protect while installing",
                "  This backup is NOT encrypted.",
                "  This backup is incomplete: it stopped before it finished.",
                "    Not in it: photos:Movies, apps:com.b.two.",
                "",
                "  What: Photos & videos, App media (chat photos, voice",
                "    notes), Apps",
                "  Files the phone already has are kept",
                "",
                "  Not restored:",
                "  App data (logins, chats, game saves): Needs a rooted phone",
                "Space on/off · Enter start · ? keys",
            ]
        );
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Restore: Google Pixel 7 (Android 14)",
                "",
                "> [x] Pause Play Protect while installi…",
                "  This backup is NOT encrypted.",
                "  This backup is incomplete: it stopped",
                "    before it finished. Not in it:",
                "    photos:Movies, apps:com.b.two.",
                "",
                "  What: Photos & videos, App media (chat",
                "Space on/off · Enter start · ? keys",
            ]
        );
        // The cursor goes onto each warning, so a screen reader reads it.
        keys(&mut a, "v");
        let (f, cursor) = draw_at(&a, 40, 10);
        assert_eq!(f[3], "> This backup is NOT encrypted.");
        assert_eq!(cursor, Some((0, 3)));
    }

    #[test]
    fn a_restores_warnings_stand_out_like_errors() {
        for color in [false, true] {
            let mut t = Terminal::new(TestBackend::new(60, 14)).unwrap();
            t.draw(|f| draw(f, &restoring(), &Theme { color })).unwrap();
            let b = t.backend().buffer();
            for (x, y) in [(2, 3), (2, 4), (4, 5)] {
                let cell = &b[(x, y)];
                assert!(cell.modifier.contains(Modifier::BOLD), "{x},{y}");
                let red = if color { Color::Red } else { Color::Reset };
                assert_eq!(cell.fg, red, "{x},{y}");
            }
            let what = &b[(2, 7)];
            assert_eq!(what.symbol(), "W");
            assert!(!what.modifier.contains(Modifier::BOLD), "the rest is plain");
        }
    }

    #[test]
    fn running_shows_bytes_speed_time_left_the_item_and_notices() {
        let (a, _) = moving();
        let (f, cursor) = draw_at(&a, 60, 12);
        assert_eq!(
            f,
            [
                "Move: 25% done",
                "",
                "[##############--------------------------------------------]",
                "250.0 MB of 1000.0 MB · 10.0 MB/s · about 2 min left",
                "Item 2 of 2: photos:DCIM",
                "",
                "Keep the computer on and plugged in.",
                "Look at the new phone: tap Install for each app.",
                "",
                "",
                "",
                "q stop · ? keys",
            ]
        );
        assert_eq!(cursor, Some((0, 3)), "on the line that changes");
    }

    /// The newest notice is shown even when it is longer than the room left: its start, cut.
    #[test]
    fn running_cuts_a_long_newest_notice_to_the_room_left() {
        let (mut a, _) = moving();
        let lost = format!(
            "The connection to phone NEW was lost. {} Waiting up to 120 seconds. Then try 2 of 4.",
            phonehop_core::device::framework::LOST_PHONE
        );
        job(&mut a, Event::Waiting { reason: lost });
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Move: 25% done",
                "",
                "[#########-----------------------------]",
                "250.0 MB of 1000.0 MB · 10.0 MB/s",
                "about 2 min left",
                "Item 2 of 2: photos:DCIM",
                "",
                "The connection to phone NEW was lost. If",
                "the phone is restarting, leave the cabl…",
                "q stop · ? keys",
            ]
        );
    }

    /// All data has moved: the bar waits at 99 %, says what is left, and guesses no time.
    #[test]
    fn running_at_99_says_the_last_steps() {
        let (mut a, t0) = moving();
        a.tick(t0 + Duration::from_secs(60));
        job(
            &mut a,
            Event::Progress {
                item: "photos:DCIM".into(),
                bytes_done: 950 * MB,
                bytes_total: 950 * MB,
            },
        );
        assert_eq!(
            frame(&a, 60, 12)[..6],
            [
                "Move: 99% done",
                "",
                "[#########################################################-]",
                "1000.0 MB of 1000.0 MB · 16.7 MB/s",
                "Item 2 of 2: photos:DCIM",
                "Last steps: photos:DCIM",
            ]
        );
    }

    #[test]
    fn running_while_stopping_and_without_data() {
        let (mut a, t0) = moving();
        a.key(Key::Interrupt);
        a.tick(t0 + Duration::from_secs(70));
        assert_eq!(
            frame(&a, 60, 12),
            [
                "Move: 25% done",
                "",
                "[##############--------------------------------------------]",
                "250.0 MB of 1000.0 MB · No data for 45 s",
                "Item 2 of 2: photos:DCIM",
                "Stopping after this file…",
                "",
                "Keep the computer on and plugged in.",
                "Look at the new phone: tap Install for each app.",
                "",
                "",
                "Finishing this file… · Ctrl-C leave now",
            ]
        );
    }

    #[test]
    fn done_with_failures_and_what_to_do_now() {
        assert_eq!(
            frame(&finished(), 60, 24),
            [
                "Finished, but some items failed",
                "",
                "> Photos & videos: 1 done, 0 skipped, 0 failed",
                "  Apps: 1 done, 0 skipped, 1 failed",
                "  note photos:DCIM: 1 file was skipped: its name is too long",
                "  FAILED apps:com.b.two: made for another processor type",
                "",
                "  Not moved:",
                "  App data (logins, chats, game saves): Needs a rooted phone",
                "  This version of phonehop does not copy RCS chats (the",
                "    messaging app keeps them for itself), message drafts and",
                "    messages that were not sent, voicemail, or blocked",
                "    numbers.",
                "  Nor does it copy an SD card, a work profile, Samsung's",
                "    Secure Folder, or apps that came with the phone (only",
                "    their app media).",
                "",
                "  What to do now:",
                "  Sign in to your apps.",
                "  If an app asks for Google Play, install it from there.",
                "  Move two-step login codes with that app's own export.",
                "  Open your chat app and check the chats.",
                "  Keep the old phone until all this works.",
                "↑↓ scroll · Enter home · q quit · ? keys",
            ]
        );
    }

    /// A job that failed after a part of it had finished did start: its title says so.
    #[test]
    fn done_after_a_kept_copy_whose_restore_failed() {
        let mut a = running();
        a.spec.keep_copy = true;
        let copy = report(
            "backup",
            vec![item("photos:DCIM", CategoryId::Photos, done())],
        );
        let backup = Some("backups/phonehop-1".to_string());
        job(
            &mut a,
            Event::Finished {
                report: copy,
                backup,
                export: None,
            },
        );
        a.message(Message::Ended(Err("phone B is not connected".into())));
        let f = frame(&a, 60, 12);
        assert_eq!(f[0], "It did not finish");
        assert_eq!(f[2], "> backup:");
        assert_eq!(f[10], "phone B is not connected", "{f:#?}");
    }

    #[test]
    fn a_password_is_only_stars() {
        let mut a = choosing();
        keys(&mut a, "\nsecret");
        let (f, cursor) = draw_at(&a, 60, 10);
        assert_eq!(f[2], "> ******");
        assert!(!f.join("\n").contains("secret"));
        assert_eq!(cursor, Some((8, 2)), "behind the last star");
    }

    #[test]
    fn names_are_shown_not_obeyed() {
        let phone = ListedDevice {
            serial: "A".into(),
            state: "device".into(),
            model: Some("X\u{1b}[2J\nY".into()),
        };
        let a = App::new(vec![phone], PathBuf::from("b"));
        assert_eq!(frame(&a, 50, 10)[7], r"Phone: X\u{1b}[2J\nY (A) ready");
    }

    #[test]
    fn long_lists_scroll_with_the_cursor_and_tiny_windows_say_so() {
        let mut a = choosing();
        let one = a.offer.apps[0].clone();
        a.offer.apps = (0..40)
            .map(|i| Pick {
                name: format!("com.app{i}"),
                ..one.clone()
            })
            .collect();
        keys(&mut a, "a\t");
        keys(&mut a, &"v".repeat(30));
        let (f, cursor) = draw_at(&a, 60, 12);
        assert_eq!(f[2], "  [x] com.app22 · 1.0 MB");
        assert_eq!(f[10], "> [x] com.app30 · 1.0 MB");
        assert_eq!(cursor, Some((0, 10)));
        assert_eq!(
            frame(&a, 30, 5),
            ["Make this window at least 40 x", "10.", "", "", ""]
        );
    }

    /// Every screen in the smallest window.
    #[test]
    fn every_screen_fits_in_40_by_10() {
        let home = app(&["A"]);
        assert_eq!(
            frame(&home, 40, 10),
            [
                "phonehop",
                "",
                "> Back up a phone",
                "  Restore a backup to a phone",
                "  Move to a new phone",
                "  Quit",
                "",
                "Phone: Model A (A) ready",
                "",
                "Enter pick · r refresh · q quit · ? keys",
            ]
        );

        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Which one is the OLD phone?",
                "",
                "> Model A (A)",
                "  Model B (B)",
                "",
                "",
                "",
                "",
                "",
                "Enter pick · Esc back · q quit · ? keys",
            ]
        );

        let mut a = app(&["A"]);
        keys(&mut a, "v\n");
        for c in "/Users/someone/Backups/phonehop-2026-12-24-pixel".chars() {
            a.key(Key::Char(c));
        }
        let (f, cursor) = draw_at(&a, 40, 10);
        assert_eq!(
            f,
            [
                "Folder of the backup to restore",
                "",
                "> …ne/Backups/phonehop-2026-12-24-pixel",
                "",
                "",
                "",
                "",
                "",
                "",
                "Enter ok · Esc back",
            ]
        );
        assert_eq!(cursor, Some((39, 2)));

        let mut a = app(&["A"]);
        keys(&mut a, "\n");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Reading what is there…",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "q quit · ? keys",
            ]
        );

        let mut a = choosing();
        keys(&mut a, "vvv ");
        let (f, cursor) = draw_at(&a, 40, 10);
        assert_eq!(
            f,
            [
                "Back up: Google Pixel 7 (Android 14)",
                "",
                "  [x] Photos & videos · 1.2 GB",
                "  [x] App media (chat photos, voice not…",
                "  [x] Apps · 2 apps, 80.0 MB",
                ">  -  App data (logins, chats, game sav…",
                "",
                "",
                "Needs a rooted phone",
                "Space pick · Enter go · a more · ? keys",
            ]
        );
        assert_eq!(cursor, Some((0, 5)));

        let mut a = choosing();
        keys(&mut a, "a\t");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Back up: Google Pixel 7 (Android 14)",
                "What  [Apps]  Folders  Options",
                "> [x] com.a.one · 1.0 MB",
                "  [x] com.b.two · 1.0 MB",
                "",
                "",
                "",
                "",
                "",
                "Space on/off · Tab · Enter go · ? keys",
            ]
        );

        keys(&mut a, "\tvv ");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Back up: Google Pixel 7 (Android 14)",
                "What  Apps  [Folders]  Options",
                "  [x] DCIM · 1.0 MB",
                "  [x] Movies · 1.0 MB",
                "> [ ] Android/media/com.a.one · 1.0 MB",
                "",
                "",
                "",
                "",
                "Space on/off · Tab · Enter go · ? keys",
            ]
        );

        keys(&mut a, "\tvv");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Back up: Google Pixel 7 (Android 14)",
                "What  Apps  Folders  [Options]",
                "  Save in: backups",
                "  [x] Protect the backup with a password",
                "> Compression: 3 (← → 1 fast, 19 small)",
                "  Skip paths: none",
                "",
                "",
                "",
                "Space change · Tab · Enter go · ? keys",
            ]
        );

        let mut a = choosing();
        keys(&mut a, "\npw\npw\nvvvvv");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Back up: Google Pixel 7 (Android 14)",
                "",
                "  App data (logins, chats, game saves):",
                "    Needs a rooted phone",
                "> This version of phonehop does not copy",
                "    RCS chats (the messaging app keeps",
                "    them for itself), message drafts and",
                "    messages that were not sent,",
                "    voicemail, or blocked numbers.",
                "Enter start · Esc back · ? keys",
            ]
        );

        let (mut a, _) = moving();
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Move: 25% done",
                "",
                "[#########-----------------------------]",
                "250.0 MB of 1000.0 MB · 10.0 MB/s",
                "about 2 min left",
                "Item 2 of 2: photos:DCIM",
                "",
                "Look at the new phone: tap Install for",
                "each app.",
                "q stop · ? keys",
            ]
        );

        keys(&mut a, "q");
        assert_eq!(
            frame(&a, 40, 10),
            [
                "Move: 25% done",
                "",
                "[#########-----------------------------]",
                "250.0 MB of 1000.0 MB · 10.0 MB/s",
                "about 2 min left",
                "Item 2 of 2: photos:DCIM",
                "",
                "Stop after this file? What has been",
                "moved stays. (y/n)",
                "y stop · n go on",
            ]
        );

        assert_eq!(
            frame(&finished(), 40, 10),
            [
                "Finished, but some items failed",
                "",
                "> Photos & videos: 1 done, 0 skipped, 0",
                "    failed",
                "  Apps: 1 done, 0 skipped, 1 failed",
                "  note photos:DCIM: 1 file was skipped:",
                "    its name is too long",
                "  FAILED apps:com.b.two: made for",
                "    another processor type",
                "↑↓ scroll · Enter home · q quit · ? keys",
            ]
        );

        let mut a = choosing();
        keys(&mut a, "?");
        let (f, cursor) = draw_at(&a, 40, 10);
        assert_eq!(
            f,
            [
                "Back up: Google Pixel 7 (Android 14)",
                "",
                "↑ ↓       move",
                "Space     pick or unpick; on a locked",
                "          row: why",
                "Enter     go on",
                "a         more choices",
                "Esc       back to the start",
                "q         quit",
                "↑↓ scroll · any other key: back",
            ]
        );
        assert_eq!(cursor, Some((0, 2)));
        keys(&mut a, "vvv");
        assert_eq!(frame(&a, 40, 10)[2], "a         more choices");
    }

    /// Confirm of a move at 40 x 10 with the lock-state notes of both phones: what to keep in
    /// mind during the move is in sight first; the notes follow.
    #[test]
    fn confirm_of_a_move_shows_what_to_keep_in_mind_before_the_notes() {
        let note = |p: &str| {
            format!(
                "phonehop could not read the {p}'s lock state, so it goes by the {p}'s storage: the user's folders are there, so the {p} is unlocked."
            )
        };
        let mut a = app(&["A", "B"]);
        keys(&mut a, "vv\n\n");
        let mut o = super::super::model::tests::offer();
        o.notes = vec![note("old phone"), note("new phone")];
        a.message(Message::Loaded(Ok(o)));
        keys(&mut a, "\n");
        let shown = frame(&a, 40, 10).join("\n");
        assert!(shown.contains("Leave the computer on"), "{shown}");
        assert!(shown.contains("Keep the old phone"), "{shown}");
    }
}

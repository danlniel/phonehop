//! The screens as HTML. Every text goes through `text`: names come from phones and backups.
//! Each control has an `id`, so that the focus can go back to it, and says with `data-act` and
//! `data-id` what a press sends. No inline script or style: the page's policy forbids both.

use std::path::{Path, PathBuf};

use phonehop_core::device::parse::ListedDevice;
use phonehop_core::html::escape;
use phonehop_core::model::clean::clean;
use serde_json::{Value, json};

use super::folders::Listing;
use crate::flow::{Ask, Consent, Flow, HOME, Kind, Opt, Pick, Screen, words};
use crate::phones::{SETUP_HELP, not_ready_help};

/// Notices that Running shows.
const NOTES: usize = 5;

pub fn kind_id(k: Kind) -> &'static str {
    match k {
        Kind::Backup => "backup",
        Kind::Restore => "restore",
        Kind::Transfer => "move",
        Kind::Export => "export",
    }
}

pub fn option_id(o: Opt) -> &'static str {
    match o {
        Opt::SaveTo => "save_to",
        Opt::KeepCopy => "keep_copy",
        Opt::Encrypt => "encrypt",
        Opt::Level => "level",
        Opt::Excludes => "excludes",
        Opt::Overwrite => "overwrite",
        Opt::HiddenPhotos => "hidden_photos",
    }
}

pub fn consent_id(c: Consent) -> &'static str {
    match c {
        Consent::PlayProtect => "play_protect",
        Consent::AppData => "app_data",
        Consent::DeviceId => "device_id",
        Consent::ContactsToGoogle => "contacts",
    }
}

/// Letters of the scripts that are read from right to left, such as Hebrew and Arabic.
fn reads_from_right(c: char) -> bool {
    matches!(
        c,
        '\u{590}'..='\u{8ff}'
            | '\u{fb1d}'..='\u{fdff}'
            | '\u{fe70}'..='\u{fefc}'
            | '\u{10800}'..='\u{10fff}'
            | '\u{1e800}'..='\u{1efff}'
    )
}

/// `raw` as people see it (`clean`), with `open` and `close` around each piece that is read from
/// right to left. Isolated like that, a piece cannot turn the numbers and marks beside it, nor
/// the folders of a path. It ends where another name may begin: at a comma, a slash, a colon.
fn isolated(raw: &str, open: &str, close: &str, show: fn(&str) -> String) -> String {
    let inside = |c: char| {
        reads_from_right(c)
            || c.is_whitespace()
            || c.is_numeric()
            || matches!(c, '-' | '_' | '.' | '\u{200c}')
    };
    let raw = clean(raw);
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw.as_str();
    while let Some(start) = rest.find(reads_from_right) {
        let piece = &rest[start..];
        let piece = &piece[..piece.find(|c| !inside(c)).unwrap_or(piece.len())];
        let piece = piece.trim_end_matches(|c| !reads_from_right(c));
        out += &show(&rest[..start]);
        out += &format!("{open}{}{close}", show(piece));
        rest = &rest[start + piece.len()..];
    }
    out + &show(rest)
}

/// Any text as HTML.
fn text(raw: &str) -> String {
    isolated(raw, "<bdi>", "</bdi>", escape)
}

/// The same for what is set as text, never as HTML: characters isolate there.
fn plain(raw: &str) -> String {
    isolated(raw, "\u{2068}", "\u{2069}", str::to_string)
}

/// A name as a `data-id`: each one has its own. `escape` leaves control characters out, and two
/// names may differ in nothing else, so `%` and two digits stand for each, and for `%` itself.
fn data_id(name: &str) -> String {
    let mut id = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_control() || c == '%' {
            id += &format!("%{:02x}", u32::from(c));
        } else {
            id.push(c);
        }
    }
    escape(&id)
}

/// The name that such an id stands for. None: no page sends this.
pub fn name_in(id: &str) -> Option<String> {
    let mut parts = id.split('%');
    let mut name = parts.next()?.to_string();
    for part in parts {
        let (digits, rest) = part.split_at_checked(2)?;
        // The number alone would take a sign, too.
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        name.push(u8::from_str_radix(digits, 16).ok()?.into());
        name += rest;
    }
    Some(name)
}

fn button(id: &str, act: &str, data: &str, label: &str, more: &str) -> String {
    let (data, label) = (data_id(data), text(label));
    format!(
        "<button type=\"button\" id=\"{id}\" data-act=\"{act}\" data-id=\"{data}\"{more}>{label}</button>\n"
    )
}

/// The button of the screen: Enter in a text field presses it.
const MAIN: &str = " class=\"main\"";

fn check(id: &str, act: &str, data: &str, on: bool, label: &str, note: &str) -> String {
    let on = if on { " checked" } else { "" };
    let input = format!(
        "<input type=\"checkbox\" id=\"{id}\" data-act=\"{act}\" data-id=\"{}\"{on}>",
        data_id(data)
    );
    row(id, &input, label, note)
}

fn row(id: &str, input: &str, label: &str, note: &str) -> String {
    let note = match note {
        "" => String::new(),
        note => format!(" <span class=\"note\">{}</span>", text(note)),
    };
    let label = text(label);
    format!("<div class=\"row\">{input}<label for=\"{id}\">{label}{note}</label></div>\n")
}

fn field(name: &str, kind: &str, label: &str, value: &str, complete: &str) -> String {
    format!(
        "<div class=\"field\"><label for=\"{name}\">{}</label>\
         <input type=\"{kind}\" id=\"{name}\" name=\"{name}\" value=\"{}\" \
         autocomplete=\"{complete}\" autocapitalize=\"off\" spellcheck=\"false\"></div>\n",
        text(label),
        // As it is: it comes back when it was changed.
        escape(value)
    )
}

/// Lines in groups: an empty one ends a group. The first `warnings` stand out.
fn lines(all: &[String], warnings: usize) -> String {
    let mut h = String::new();
    let mut open = false;
    for (i, line) in all.iter().enumerate() {
        if open == line.is_empty() {
            h += if open {
                "</ul>\n"
            } else {
                "<ul class=\"lines\">\n"
            };
            open = !open;
        }
        if open {
            let stands_out = i < warnings || line.starts_with("FAILED ");
            let class = if stands_out { " class=\"warning\"" } else { "" };
            h += &format!("<li{class}>{}</li>\n", text(line));
        }
    }
    h + if open { "</ul>\n" } else { "" }
}

/// "Pixel 7 (SERIAL)".
fn name(p: &ListedDevice) -> String {
    match p.model.as_deref() {
        Some(model) if !model.is_empty() => format!("{model} ({})", p.serial),
        _ => p.serial.clone(),
    }
}

/// The screen; its first line is the title, which gets the focus.
pub fn screen(f: &Flow, listing: Option<&Listing>, places: &[(String, PathBuf)]) -> String {
    let title = match f.screen {
        // It counts, so it is one of the `live` texts.
        Screen::Running => String::new(),
        _ => text(&words::title(f)),
    };
    let back = || button("back", "back", "", "Back", "");
    let (body, buttons) = match f.screen {
        Screen::Home => (home(f), button("quit", "quit", "", "Quit phonehop", "")),
        Screen::Phone { .. } => (phones(f), back()),
        Screen::Text(ask @ (Ask::BackupPath | Ask::SaveTo)) => {
            let typed = match ask {
                Ask::SaveTo => "Use the typed folder",
                _ => "Use the typed path",
            };
            let go = button("answer", "answer", "", typed, MAIN);
            let list = listing.map(|l| folder(f, l, places));
            (list.unwrap_or_default(), go + &back())
        }
        Screen::Text(ask) => {
            let go = button("answer", "answer", "", "Go on", MAIN);
            (passwords(ask), go + &back())
        }
        Screen::Busy(_) if f.stopping => ("<p>Stopping…</p>\n".into(), String::new()),
        Screen::Busy(_) if f.reads_a_backup() => (busy(f), back()),
        Screen::Busy(_) => (busy(f), String::new()),
        Screen::Choose(_) => {
            let go = button("next", "next", "", "Go on", MAIN);
            (choose(f), go + &back())
        }
        Screen::Confirm => {
            let go = button("start", "start", "", "Start", MAIN);
            (confirm(f), go + &back())
        }
        Screen::Running => running(f),
        Screen::Done => (
            lines(&f.summary(), 0),
            button("back", "back", "", "Back to the start", MAIN)
                + &button("quit", "quit", "", "Quit phonehop", ""),
        ),
    };
    let error = f.error.as_deref().map(|e| {
        let e = text(e);
        format!("<p class=\"error\" role=\"alert\">{e}</p>\n")
    });
    format!(
        "<h1 id=\"title\" tabindex=\"-1\">{title}</h1>\n{body}<div class=\"end\">\n{}{buttons}</div>\n",
        error.unwrap_or_default()
    )
}

fn home(f: &Flow) -> String {
    let mut h = String::from("<div class=\"list\">\n");
    for (name, kind) in HOME {
        if let Some(kind) = kind {
            let id = kind_id(kind);
            h += &button(&format!("begin-{id}"), "begin", id, name, "");
        }
    }
    h += "</div>\n<h2>Phones</h2>\n";
    if f.phones.is_empty() {
        return h + &format!("<p class=\"pre\">{}</p>\n", escape(SETUP_HELP));
    }
    let say = |p: &ListedDevice| match p.state.as_str() {
        "device" => format!("{}: ready", name(p)),
        _ => not_ready_help(p),
    };
    let all: Vec<String> = f.phones.iter().map(say).collect();
    h + &lines(&all, 0)
}

fn phones(f: &Flow) -> String {
    let mut h = String::from("<div class=\"list\">\n");
    for (i, p) in f.ready_phones().into_iter().enumerate() {
        h += &button(&format!("phone-{i}"), "phone", &p.serial, &name(p), "");
    }
    h + "</div>\n"
}

fn folder(f: &Flow, l: &Listing, places: &[(String, PathBuf)]) -> String {
    let shown = |p: &Path| p.display().to_string();
    let save = f.screen == Screen::Text(Ask::SaveTo);
    let mut h = String::new();
    if !places.is_empty() {
        h += "<p class=\"places\">\n";
        for (i, (name, path)) in places.iter().enumerate() {
            h += &button(&format!("place-{i}"), "folder", &shown(path), name, "");
        }
        h += "</p>\n";
    }
    h += &format!("<p>In: <strong>{}</strong></p>\n", text(&shown(&l.here)));
    if l.error.is_none() && (save || l.is_backup) {
        let label = if save { "Save here" } else { "Use this backup" };
        h += &button("here", "use", &shown(&l.here), label, "");
    } else if !save && l.has_files_of_the_app() {
        let all = "Use all files of SMS Backup & Restore here";
        h += &button("all-files", "use", &shown(&l.here), all, "");
    }
    h += "<div class=\"list\">\n";
    if let Some(up) = &l.up {
        h += &button("up", "folder", &shown(up), "↑ One folder up", "");
    }
    for (i, d) in l.folders.iter().enumerate() {
        let id = format!("folder-{i}");
        h += &match (&d.backup, &d.unreadable) {
            (Some(label), _) if !save => button(&id, "use", &shown(&d.path), label, ""),
            (_, Some(label)) if !save => format!("<p class=\"note\">{}</p>\n", text(label)),
            _ => button(&id, "folder", &shown(&d.path), &d.name, ""),
        };
    }
    for (i, f) in l.files.iter().filter(|_| !save).enumerate() {
        h += &button(&format!("file-{i}"), "use", &shown(&f.path), &f.name, "");
    }
    h += "</div>\n";
    if l.more {
        h += "<p>There are more folders here. Type the path of one that is missing.</p>\n";
    }
    if l.more_files && !save {
        h += "<p>There are more files here. Type the path of one that is missing.</p>\n";
    }
    if let Some(e) = &l.error {
        h += &format!("<p class=\"error\" role=\"alert\">{}</p>\n", text(e));
    }
    let typed = match save {
        true => "Or type the folder",
        false => "Or type the path",
    };
    h + &field("path", "text", typed, "", "off")
}

fn passwords(ask: Ask) -> String {
    let new = ask != Ask::OpenPassword;
    let complete = if new { "new-password" } else { "off" };
    let mut h = field("password", "password", "Password", "", complete);
    if new {
        h += &field(
            "repeat",
            "password",
            "The same password again",
            "",
            complete,
        );
        h += "<p>Keep it safe: without it, nobody can open the backup.</p>\n";
    }
    h
}

fn busy(f: &Flow) -> String {
    match f.spec.kind {
        // It can take minutes, and there is no button.
        Kind::Transfer => format!(
            "<p>{}</p>\n<p>To leave, press Ctrl-C in the terminal.</p>\n",
            escape(words::RESTARTED)
        ),
        _ => "<p>This can take a minute.</p>\n".into(),
    }
}

fn choose(f: &Flow) -> String {
    let mut h = String::from("<fieldset>\n<legend>What</legend>\n");
    for (i, r) in f.offer.rows.iter().enumerate() {
        let (id, c) = (format!("row-{i}"), r.state.category);
        h += &match f.availability(r).reason() {
            None => check(&id, "row", c.id(), r.on, c.label(), &r.note),
            Some(why) => {
                let input = format!("<input type=\"checkbox\" id=\"{id}\" disabled>");
                row(&id, &input, c.label(), why.message())
            }
        };
    }
    h += "</fieldset>\n";
    let options = f.options();
    if options.contains(&Opt::SaveTo) {
        let (label, folder) = (words::option(Opt::SaveTo), f.spec.save_to.display());
        let folder = text(&folder.to_string());
        h += &format!("<p>{label}: <strong>{folder}</strong></p>\n");
        h += &button("edit", "edit", "", "Change the folder", "");
    }
    let switch = check("more", "more", "", f.advanced, "More choices", "");
    // Most exports have nothing else to choose.
    if f.spec.kind != Kind::Export || options.len() > 1 {
        h += &switch;
    }
    if f.advanced {
        h += &picks("Apps", "app", "apps", &f.offer.apps);
        h += &picks("Folders", "dir", "dirs", &f.offer.folders);
        h += "<fieldset>\n<legend>Options</legend>\n";
        for o in options {
            h += &option(f, o);
        }
        h += "</fieldset>\n";
    }
    h
}

fn picks(legend: &str, act: &str, all: &str, list: &[Pick]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let mut h = format!("<fieldset>\n<legend>{legend}</legend>\n");
    h += &button(&format!("all-{all}"), "all", all, "All on, or all off", "");
    for (i, p) in list.iter().enumerate() {
        h += &check(&format!("{act}-{i}"), act, &p.name, p.on, &p.name, &p.note);
    }
    h + "</fieldset>\n"
}

fn option(f: &Flow, o: Opt) -> String {
    let (id, label) = (option_id(o), words::option(o));
    match (f.option_on(o), o) {
        (Some(on), _) => check(id, "option", id, on, label, ""),
        (None, Opt::Level) => {
            let mut h = format!(
                "<div class=\"field\"><label for=\"level\">{label}: 1 is fast, 19 is small</label>\
                 <select id=\"level\" name=\"level\">"
            );
            for n in 1..=19 {
                let on = if n == f.spec.level { " selected" } else { "" };
                h += &format!("<option{on}>{n}</option>");
            }
            h + "</select></div>\n"
        }
        (None, Opt::Excludes) => {
            let label = format!("{label} (comma between them)");
            field(id, "text", &label, &f.spec.excludes.join(", "), "off")
        }
        // Above, with its button.
        (None, _) => String::new(),
    }
}

fn confirm(f: &Flow) -> String {
    let mut h = String::new();
    for c in f.consents() {
        let id = consent_id(c);
        h += &check(id, "agree", id, f.agreed(c), words::consent(c), "");
    }
    h + &lines(&f.confirm_lines(), f.offer.warnings.len())
}

/// Without its texts, which `live` brings: this HTML stays the same while they change.
fn running(f: &Flow) -> (String, String) {
    let body = "<progress id=\"percent\" max=\"100\" aria-labelledby=\"title\"></progress>\n\
                <p id=\"numbers\"></p>\n<p id=\"item\"></p>\n<p id=\"steps\"></p>\n\
                <p id=\"notes\" class=\"pre\" role=\"status\"></p>\n";
    let end = if f.stopping {
        let then = match f.spec.kind {
            Kind::Export => "the export is then unfinished",
            _ => "the next start cleans up",
        };
        format!(
            "<p>Stopping after this file… To leave at once, press Ctrl-C in the terminal: \
             {then}.</p>\n"
        )
    } else if f.asking_stop {
        let question = escape(f.stop_question());
        format!("<p id=\"question\" tabindex=\"-1\" data-focus>{question}</p>\n")
            + &button("stop", "stop", "", "Stop", "")
            + &button("go-on", "go_on", "", "Go on", "")
    } else {
        button("ask-stop", "ask_stop", "", "Stop…", "")
    };
    (body.into(), end)
}

/// The title of the screen as text, for the tab.
pub fn title(f: &Flow) -> String {
    plain(&words::title(f))
}

/// The texts of Running, by the `id` of their element. They are set as text, never as HTML.
pub fn live(f: &Flow) -> Value {
    let log = &f.progress.log;
    let notes = log[log.len().saturating_sub(NOTES)..].iter();
    let notes: Vec<String> = notes.map(|n| plain(n)).collect();
    json!({
        "title": title(f),
        "percent": f.progress.percent().to_string(),
        "numbers": words::numbers(f).join(" · "),
        "item": plain(&words::item(f).unwrap_or_default()),
        "steps": f.progress.last_steps().unwrap_or_default(),
        "notes": notes.join("\n"),
    })
}

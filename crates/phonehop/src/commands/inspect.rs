use std::path::Path;

use phonehop_core::Result;
use phonehop_core::engine::{AnyBackup, describe, describe_files};
use phonehop_core::format::{Header, Manifest, PartInfo, SeriesKind};
use phonehop_core::iphone::Facts;
use phonehop_core::model::capability::Reason;
use phonehop_core::model::category::CategoryId;
use phonehop_core::sms_backup::{BackupFile, Found as Files, Kind};
use phonehop_core::time::utc_iso;

use crate::cli::Cli;
use crate::commands::iphone::facts_json;
use crate::output::{Text, print_json};
use crate::password::{Missing, open_backup};
use crate::render::{AppRow, app_table, human_bytes};

/// Some people have a file for each night of years.
const MOST_LINES: usize = 20;

struct Inside {
    /// None: another program made it.
    header: Option<Header>,
    iphone: Option<Facts>,
    files: Option<Files>,
    encrypted: bool,
    manifest: Manifest,
    notes: Vec<String>,
    unfinished: Option<String>,
}

fn look_inside(b: &AnyBackup) -> Result<Inside> {
    let header = match b {
        AnyBackup::Phonehop(dir) => Some(dir.header().clone()),
        _ => None,
    };
    Ok(Inside {
        header,
        iphone: b.iphone().cloned(),
        files: b.sms_backup().map(|s| s.files().clone()),
        encrypted: b.encrypted(),
        manifest: b.manifest()?,
        notes: b
            .sms_backup()
            .map_or_else(|| b.photo_notes(), |s| s.notes()),
        unfinished: b.incomplete()?.sentence(),
    })
}

fn holds(kind: Kind) -> &'static str {
    match kind {
        Kind::Messages => "messages",
        Kind::Calls => "calls",
    }
}

fn made_at(file: &BackupFile) -> Option<String> {
    let at = u64::try_from(file.head.made_at? / 1000).ok()?;
    Some(utc_iso(at))
}

fn files_json(files: &Files) -> serde_json::Value {
    let each = files.files.iter().map(|f| {
        serde_json::json!({
            "name": f.name(), "holds": holds(f.head.kind), "made_at": made_at(f),
            "count": f.head.count, "bytes": f.bytes,
        })
    });
    let unreadable = files.unreadable.iter();
    let unreadable =
        unreadable.map(|(name, why)| serde_json::json!({ "name": name, "why": why.message() }));
    serde_json::json!({
        "files": each.collect::<Vec<_>>(), "unreadable": unreadable.collect::<Vec<_>>(),
    })
}

/// One line for each of the files of SMS Backup & Restore.
fn add_files(out: &mut Text, files: &Files) {
    for f in files.files.iter().take(MOST_LINES) {
        let made_at = made_at(f).unwrap_or_else(|| "at an unknown time".into());
        let (name, bytes) = (f.name(), human_bytes(f.bytes));
        out.line(format!(
            "  {name:<34} {:<9} {bytes:>10}  {made_at}",
            holds(f.head.kind)
        ));
    }
    if files.files.len() > MOST_LINES {
        out.line(format!("  and {} more", files.files.len() - MOST_LINES));
    }
}

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    let inside = open_backup(
        cli,
        backup,
        password_file,
        Missing::Stop,
        false,
        look_inside,
    )?;
    let Inside {
        header,
        iphone,
        files,
        encrypted,
        manifest: m,
        notes,
        unfinished,
    } = inside;
    if cli.json {
        let v = match (&iphone, &files) {
            (Some(facts), _) => serde_json::json!({
                "iphone": facts_json(facts), "manifest": m, "notes": notes,
            }),
            (_, Some(files)) => serde_json::json!({
                "sms_backup": files_json(files), "manifest": m, "notes": notes,
                "unfinished": unfinished,
            }),
            _ => serde_json::json!({ "header": header, "manifest": m, "notes": m.notes() }),
        };
        print_json(&v.to_string())?;
        return Ok(0);
    }
    let mut out = Text::default();
    let s = &m.source;
    let encrypted = match encrypted {
        true => "encrypted",
        false => "not encrypted",
    };
    match (&iphone, &files) {
        (Some(facts), _) => {
            out.line(format!("Backup of {} · {encrypted}", describe(facts)));
            if let Some(unfinished) = unfinished {
                out.line(unfinished);
            }
        }
        (_, Some(files)) => {
            out.line(format!("{} · {encrypted}", describe_files(files)));
            if let Some(unfinished) = unfinished {
                out.line(unfinished);
            }
            out.line("");
            add_files(&mut out, files);
        }
        _ => {
            out.line(format!(
                "Backup of {} · Android {} · {}",
                s.display_name(),
                s.android_release,
                if s.rooted() { "rooted" } else { "not rooted" }
            ));
            out.line(format!(
                "Made {} by phonehop {} · {encrypted}",
                m.created_at, m.tool_version,
            ));
        }
    }
    out.line("");
    for (series, parts) in m.series() {
        let name = match SeriesKind::parse(&series) {
            SeriesKind::Media { top } => top,
            SeriesKind::AppMedia { name } => name,
            _ => continue,
        };
        let bytes: u64 = parts.iter().map(|p| p.uncompressed_bytes).sum();
        let entries: u64 = parts.iter().map(|p| p.entries).sum();
        let holds = match iphone.is_some() {
            true => format!("{entries} files"),
            false => format!("{entries} entries, {} part(s)", parts.len()),
        };
        out.line(format!(
            "  {:<10} {:<28} {:>10}  {holds}",
            parts[0].category.id(),
            name,
            human_bytes(bytes),
        ));
    }
    for kind in CategoryId::PHONE_DATA {
        if m.parts.iter().any(|p| p.category == kind) {
            let count = m.count(kind).map(|n| kind.entries(n));
            let count = count.unwrap_or_else(|| "in this backup".into());
            out.line(format!("  {:<10} {count}", kind.id()));
        }
    }
    if !m.apps.is_empty() {
        out.line("");
        out.line(format!("Apps ({}):", m.apps.len()));
        let rows: Vec<AppRow> = m
            .apps
            .iter()
            .map(|a| AppRow {
                package: a.package.clone(),
                version: a.version_name.clone(),
                apk_bytes: Some(a.apk_bytes),
                data_bytes: (a.data_bytes > 0).then_some(a.data_bytes),
                media_bytes: None,
                note: if a.permissions.is_empty() {
                    String::new()
                } else {
                    format!("{} permissions", a.permissions.len())
                },
            })
            .collect();
        out.add(app_table(&rows));
    }
    let also: Vec<&str> = [("wifi", "Wi-Fi networks"), ("deviceid", "Device IDs")]
        .into_iter()
        .filter(|(s, _)| m.parts.iter().any(|p| p.series == *s))
        .map(|(_, label)| label)
        .collect();
    if !also.is_empty() {
        out.line("");
        out.line(format!("Also: {}", also.join(", ")));
    }
    let newer = |p: &PartInfo| SeriesKind::parse(&p.series) == SeriesKind::Unknown;
    if m.parts.iter().any(newer) {
        out.line("");
        out.line("This backup also has data from a newer phonehop. Update phonehop to restore it.");
    }
    let unknown = m.unknown_to_maker();
    let left_out = m
        .categories
        .iter()
        .filter(|c| !c.included && !unknown.contains(&c.category));
    let left_out = left_out.map(|c| (c.category, c.why()));
    let unknown = unknown
        .iter()
        .map(|c| (*c, Some(Reason::UnknownToItsMaker)));
    // Of the app's files, one line says it for all other kinds.
    let is_of_the_app = |why: Option<Reason>| why == Some(Reason::OnlyMessagesAndCalls);
    let (of_the_app, missing): (Vec<_>, Vec<_>) = left_out
        .chain(unknown)
        .partition(|(_, why)| is_of_the_app(*why));
    if !missing.is_empty() {
        out.line("");
        out.line("Not included:");
        for (category, why) in missing {
            out.line(format!(
                "  {:<38} {}",
                category.label(),
                why.map(|r| r.message()).unwrap_or("not selected")
            ));
        }
    }
    if !of_the_app.is_empty() {
        out.line("");
        out.line(format!("{}.", Reason::OnlyMessagesAndCalls.message()));
    }
    if !notes.is_empty() {
        out.line("");
        for note in &notes {
            out.line(note);
        }
    }
    out.print()?;
    Ok(0)
}

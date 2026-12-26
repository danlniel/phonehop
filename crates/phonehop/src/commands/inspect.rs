use std::path::Path;

use phonehop_core::Result;
use phonehop_core::format::{BackupDir, PartInfo, SeriesKind};
use phonehop_core::model::capability::Reason;
use phonehop_core::model::category::CategoryId;

use crate::cli::Cli;
use crate::output::{Text, print_json};
use crate::password::{Missing, open_backup};
use crate::render::{AppRow, app_table, human_bytes};

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    let read = |dir: &BackupDir| Ok((dir.header().clone(), dir.manifest()?));
    let (header, m) = open_backup(cli, backup, password_file, Missing::Stop, read)?;
    if cli.json {
        let notes = m.notes();
        let v = serde_json::json!({ "header": header, "manifest": m, "notes": notes });
        print_json(&v.to_string())?;
        return Ok(0);
    }
    let mut out = Text::default();
    let s = &m.source;
    out.line(format!(
        "Backup of {} · Android {} · {}",
        s.display_name(),
        s.android_release,
        if s.rooted() { "rooted" } else { "not rooted" }
    ));
    out.line(format!(
        "Made {} by phonehop {} · {}",
        m.created_at,
        m.tool_version,
        if header.encrypted {
            "encrypted"
        } else {
            "not encrypted"
        }
    ));
    out.line("");
    for (series, parts) in m.series() {
        let name = match SeriesKind::parse(&series) {
            SeriesKind::Media { top } => top,
            SeriesKind::AppMedia { name } => name,
            _ => continue,
        };
        let bytes: u64 = parts.iter().map(|p| p.uncompressed_bytes).sum();
        let entries: u64 = parts.iter().map(|p| p.entries).sum();
        out.line(format!(
            "  {:<10} {:<28} {:>10}  {} entries, {} part(s)",
            parts[0].category.id(),
            name,
            human_bytes(bytes),
            entries,
            parts.len()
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
    let missing: Vec<_> = left_out.chain(unknown).collect();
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
    out.print()?;
    Ok(0)
}

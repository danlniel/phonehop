use std::path::Path;

use phonehop_core::Result;
use phonehop_core::format::{BackupDir, PartInfo, SeriesKind};

use crate::cli::Cli;
use crate::password;
use crate::render::{AppRow, app_table, human_bytes};

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    let header = BackupDir::open(backup, None)?.header().clone();
    let pw = password::for_reading(header.encrypted, password_file)?;
    let dir = BackupDir::open(backup, pw)?;
    let m = dir.manifest()?;
    if cli.json {
        println!("{}", serde_json::json!({ "header": header, "manifest": m }));
        return Ok(0);
    }
    let s = &m.source;
    println!(
        "Backup of {} · Android {} · {}",
        s.display_name(),
        s.android_release,
        if s.rooted() { "rooted" } else { "not rooted" }
    );
    println!(
        "Made {} by phonehop {} · {}",
        m.created_at,
        m.tool_version,
        if header.encrypted {
            "encrypted"
        } else {
            "not encrypted"
        }
    );
    println!();
    for (series, parts) in m.series() {
        if !series.starts_with("media/") {
            continue;
        }
        let bytes: u64 = parts.iter().map(|p| p.uncompressed_bytes).sum();
        let entries: u64 = parts.iter().map(|p| p.entries).sum();
        println!(
            "  {:<10} {:<28} {:>10}  {} entries, {} part(s)",
            parts[0].category.id(),
            series.trim_start_matches("media/"),
            human_bytes(bytes),
            entries,
            parts.len()
        );
    }
    if !m.apps.is_empty() {
        println!("\nApps ({}):", m.apps.len());
        let rows: Vec<AppRow> = m
            .apps
            .iter()
            .map(|a| AppRow {
                package: a.package.clone(),
                version: a.version_name.clone(),
                apk_bytes: a.apk_bytes,
                data_bytes: (a.data_bytes > 0).then_some(a.data_bytes),
                note: if a.permissions.is_empty() {
                    String::new()
                } else {
                    format!("{} permissions", a.permissions.len())
                },
            })
            .collect();
        print!("{}", app_table(&rows));
    }
    let also: Vec<&str> = [("wifi", "Wi-Fi networks"), ("deviceid", "Device IDs")]
        .into_iter()
        .filter(|(s, _)| m.parts.iter().any(|p| p.series == *s))
        .map(|(_, label)| label)
        .collect();
    if !also.is_empty() {
        println!("\nAlso: {}", also.join(", "));
    }
    let newer = |p: &PartInfo| SeriesKind::parse(&p.series) == SeriesKind::Unknown;
    if m.parts.iter().any(newer) {
        println!(
            "\nThis backup also has data from a newer phonehop. Update phonehop to restore it."
        );
    }
    let missing: Vec<_> = m.categories.iter().filter(|c| !c.included).collect();
    if !missing.is_empty() {
        println!("\nNot included:");
        for c in missing {
            println!(
                "  {:<38} {}",
                c.category.label(),
                c.why().map(|r| r.message()).unwrap_or("not selected")
            );
        }
    }
    Ok(0)
}

use std::path::Path;

use phonehop_core::Result;
use phonehop_core::format::{BackupDir, Manifest};

use crate::cli::Cli;
use crate::password;
use crate::render::human_bytes;

pub fn run(cli: &Cli, backup: &Path, password_file: Option<&Path>) -> Result<i32> {
    let header = BackupDir::open(backup, None)?.header().clone();
    let pw = password::for_reading(header.encrypted, password_file)?;
    let dir = BackupDir::open(backup, pw)?;
    let m: Manifest = dir.read_json("manifest.json")?;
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
    let missing: Vec<_> = m.categories.iter().filter(|c| !c.included).collect();
    if !missing.is_empty() {
        println!("\nNot included:");
        for c in missing {
            println!(
                "  {:<38} {}",
                c.category.label(),
                c.reason.map(|r| r.message()).unwrap_or("not selected")
            );
        }
    }
    Ok(0)
}

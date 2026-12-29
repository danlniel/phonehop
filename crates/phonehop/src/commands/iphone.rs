//! `phonehop iphone`: the backups of iPhones on this computer.

use std::path::Path;

use phonehop_core::Result;
use phonehop_core::engine::describe;
use phonehop_core::iphone::Facts;
use phonehop_core::iphone::places::{backups_in, standard_folders};
use phonehop_core::time::utc_iso;

use crate::cli::Cli;
use crate::output::{Text, print_json};

const HOW_TO_MAKE_ONE: &str = "\
To make one: connect the iPhone to this computer and open it in Finder, or on Windows in the
Apple Devices app or iTunes. Choose to back up everything on the iPhone to this computer, and
switch on \"Encrypt local backup\": only an encrypted backup has the call history.
On Linux, `idevicebackup2` makes one. Then name its folder: phonehop iphone FOLDER";

/// What anybody can see of a backup. Without the number of the iPhone, which is personal.
pub fn facts_json(f: &Facts) -> serde_json::Value {
    serde_json::json!({
        "model": f.model,
        "ios": f.ios,
        "made_at": f.made_at.map(utc_iso),
        "encrypted": f.encrypted,
        "finished": f.finished,
    })
}

pub fn run(cli: &Cli, folder: Option<&Path>) -> Result<i32> {
    let mut found = Vec::new();
    match folder {
        Some(folder) => found = backups_in(folder)?,
        None => {
            for folder in standard_folders().iter().filter(|f| f.is_dir()) {
                found.extend(backups_in(folder)?);
            }
        }
    }
    if cli.json {
        let mut all = Vec::new();
        for f in &found {
            let mut v = facts_json(&f.facts);
            v["folder"] = f.folder.display().to_string().into();
            all.push(v);
        }
        print_json(&serde_json::json!({ "backups": all }).to_string())?;
        return Ok(0);
    }
    let mut out = Text::default();
    if found.is_empty() {
        out.line("No iPhone backups here.");
        out.lines(HOW_TO_MAKE_ONE);
    }
    for f in &found {
        let encrypted = match f.facts.encrypted {
            true => "encrypted",
            false => "not encrypted",
        };
        let finished = match f.facts.finished {
            true => "",
            false => " · not finished",
        };
        out.line(format!("{} · {encrypted}{finished}", describe(&f.facts)));
        out.line(format!("  {}", f.folder.display()));
    }
    out.print()?;
    Ok(0)
}

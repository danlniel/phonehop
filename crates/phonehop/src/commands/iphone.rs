//! `phonehop iphone`: the backups of iPhones on this computer.

use std::path::Path;

use phonehop_core::Result;
use phonehop_core::engine::describe;
use phonehop_core::iphone::Facts;
use phonehop_core::iphone::places::{MORE_FOLDERS, Search, backups_in, standard_folders};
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
    let mut all = Search::default();
    match folder {
        Some(folder) => all = backups_in(folder)?,
        None => {
            for folder in standard_folders().iter().filter(|f| f.is_dir()) {
                let of = backups_in(folder)?;
                all.found.extend(of.found);
                all.unreadable.extend(of.unreadable);
                all.more |= of.more;
            }
        }
    }
    let Search {
        found,
        unreadable,
        more,
    } = all;
    if cli.json {
        let of = |folder: &Path, facts: &Facts| {
            let mut v = facts_json(facts);
            v["folder"] = folder.display().to_string().into();
            v
        };
        let backups: Vec<_> = found.iter().map(|f| of(&f.folder, &f.facts)).collect();
        let cannot = unreadable.iter().map(|u| {
            let v = of(&u.folder, &u.facts);
            // The others of `facts_json` are in the list that cannot be read.
            serde_json::json!({"folder": v["folder"], "model": v["model"], "made_at": v["made_at"], "reason": u.why.message()})
        });
        let v = serde_json::json!({
            "backups": backups,
            "unreadable": cannot.collect::<Vec<_>>(),
            "more_folders": more,
        });
        print_json(&v.to_string())?;
        return Ok(0);
    }
    let mut out = Text::default();
    if found.is_empty() {
        out.line(match unreadable.is_empty() {
            true => "No iPhone backups here.",
            false => "phonehop cannot read any of the iPhone backups here.",
        });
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
    for u in &unreadable {
        out.line(format!("{} · {}", describe(&u.facts), u.why.message()));
        out.line(format!("  {}", u.folder.display()));
    }
    if more {
        out.line(MORE_FOLDERS);
    }
    out.print()?;
    Ok(0)
}

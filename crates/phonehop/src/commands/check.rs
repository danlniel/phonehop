use phonehop_core::Result;
use phonehop_core::capability::{CategoryId, backup_states};
use phonehop_core::category::media;

use crate::cli::Cli;
use crate::connect::{finish_phone, open_phone};
use crate::render::category_lines;

pub fn run(cli: &Cli, serial: Option<&str>) -> Result<i32> {
    let phone = open_phone(cli, serial)?;
    let dev = phone.device();
    let info = dev.info();
    let states = backup_states(info);
    let tops = media::scan(dev)?;
    let size = |c: CategoryId| -> Option<u64> {
        matches!(c, CategoryId::Photos | CategoryId::Files).then(|| {
            tops.iter()
                .filter(|t| t.category == c)
                .map(|t| t.bytes)
                .sum()
        })
    };
    if cli.json {
        let cats: Vec<_> = states
            .iter()
            .map(|s| {
                serde_json::json!({
                    "category": s.category.id(),
                    "label": s.category.label(),
                    "availability": s.availability,
                    "message": s.availability.reason().map(|r| r.message()),
                    "bytes": size(s.category),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({ "device": info, "categories": cats })
        );
    } else {
        let root = if info.rooted() {
            "rooted"
        } else {
            "not rooted"
        };
        println!(
            "{} · Android {} · {} ({})\n",
            info.display_name(),
            info.android_release,
            root,
            info.serial
        );
        let rows: Vec<_> = states.iter().map(|s| (*s, size(s.category))).collect();
        print!("{}", category_lines(&rows));
        if !info.rooted() {
            println!(
                "\nLocked items marked 'Needs a rooted phone' become available on a rooted phone."
            );
        }
    }
    finish_phone(&phone)?;
    Ok(0)
}

use phonehop_core::Result;
use phonehop_core::capability::{CategoryId, CategoryState, Reason, backup_states};
use phonehop_core::category::media;

use crate::cli::Cli;
use crate::connect::{finish_phone, open_phone};
use crate::render::category_lines;

/// The "needs a rooted phone" hint only helps when some row is locked for that reason.
fn needs_root_hint(states: &[CategoryState]) -> bool {
    states
        .iter()
        .any(|s| s.availability.reason() == Some(Reason::NeedsRootHere))
}

pub fn run(cli: &Cli, serial: Option<&str>) -> Result<i32> {
    let phone = open_phone(cli, serial)?;
    let dev = phone.device();
    let info = dev.info();
    let states = backup_states(info, true);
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
        if needs_root_hint(&states) {
            println!(
                "\nLocked items marked 'Needs a rooted phone' become available on a rooted phone."
            );
        }
    }
    finish_phone(&phone)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phonehop_core::capability::Availability;

    fn row(category: CategoryId, availability: Availability) -> CategoryState {
        CategoryState {
            category,
            availability,
        }
    }

    #[test]
    fn root_hint_only_when_a_row_needs_root() {
        let later = row(
            CategoryId::Apps,
            Availability::Locked(Reason::NotYetSupported),
        );
        let ready = row(CategoryId::Photos, Availability::Available);
        assert!(!needs_root_hint(&[ready, later]));
        let root = row(
            CategoryId::AppData,
            Availability::Locked(Reason::NeedsRootHere),
        );
        assert!(needs_root_hint(&[ready, later, root]));
    }
}

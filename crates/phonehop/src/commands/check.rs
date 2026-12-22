use phonehop_core::Result;
use phonehop_core::journal::{self, Journal};
use phonehop_core::model::capability::{Availability, CategoryState, Reason};
use phonehop_core::model::category::CategoryId;
use phonehop_core::survey::survey;

use crate::cli::Cli;
use crate::fake_setup::save_fake_phone;
use crate::phones::open_phone;
use crate::render::{AppRow, app_table, category_lines, human_bytes};

/// The "needs a rooted phone" hint only helps when some row is locked for that reason.
fn needs_root_hint(states: &[CategoryState]) -> bool {
    states
        .iter()
        .any(|s| s.availability.reason() == Some(Reason::NeedsRootHere))
}

fn apps_word(n: usize) -> String {
    if n == 1 {
        "1 app".into()
    } else {
        format!("{n} apps")
    }
}

pub fn run(cli: &Cli, serial: Option<&str>, show_apps: bool) -> Result<i32> {
    let phone = open_phone(cli, serial)?;
    let dev = phone.device();
    let info = dev.info();
    let notices = journal::recover_unless_busy(dev, &Journal::in_state_dir())?;
    let phone_has = survey(dev)?;
    let apps = &phone_has.apps;
    let note = |s: &CategoryState| -> Option<String> {
        if !s.availability.is_available() {
            return None;
        }
        let mut parts = Vec::new();
        match s.category {
            CategoryId::Apps => parts.push(format!(
                "{}, {}",
                apps_word(apps.len()),
                human_bytes(phone_has.apk_bytes())
            )),
            CategoryId::Permissions => parts.push(format!("for {}", apps_word(apps.len()))),
            c => parts.extend(phone_has.bytes(c).map(human_bytes)),
        }
        if s.category.holds_secrets() {
            parts.push("needs a backup password".into());
        }
        if !s.category.default_selected() {
            parts.push(format!("only with --only {}", s.category.id()));
        }
        Some(parts.join(" · "))
    };
    if cli.json {
        let cats: Vec<_> = phone_has
            .states
            .iter()
            .map(|s| {
                serde_json::json!({
                    "category": s.category.id(),
                    "label": s.category.label(),
                    "availability": s.availability,
                    "message": s.availability.reason().map(|r| r.message()),
                    "bytes": phone_has.bytes(s.category),
                    "needs_password": s.category.holds_secrets() && s.availability.is_available(),
                    "default_selected": s.category.default_selected(),
                })
            })
            .collect();
        let apps_json: Vec<_> = apps
            .iter()
            .map(|a| {
                serde_json::json!({
                    "package": a.package(),
                    "version_code": a.listed.version_code,
                    "installer": a.listed.installer,
                    "apk_bytes": a.apk_bytes(),
                    "data_bytes": phone_has.app_data.get(a.package()),
                    "availability": Availability::Available,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "device": info,
                "categories": cats,
                "apps": apps_json,
                "notices": notices
            })
        );
    } else {
        for n in &notices {
            eprintln!("note: {n}");
        }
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
        let rows: Vec<_> = phone_has.states.iter().map(|s| (*s, note(s))).collect();
        print!("{}", category_lines(&rows));
        if show_apps && !apps.is_empty() {
            println!();
            let rows: Vec<AppRow> = apps
                .iter()
                .map(|a| AppRow {
                    package: a.package().to_string(),
                    version: a.listed.version_code.to_string(),
                    apk_bytes: a.apk_bytes(),
                    data_bytes: phone_has.app_data.get(a.package()).copied(),
                    note: String::new(),
                })
                .collect();
            print!("{}", app_table(&rows));
        }
        if needs_root_hint(&phone_has.states) {
            println!(
                "\nLocked items marked 'Needs a rooted phone' become available on a rooted phone."
            );
        }
    }
    save_fake_phone(&phone)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phonehop_core::model::capability::Availability;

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

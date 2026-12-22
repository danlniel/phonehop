use std::collections::BTreeMap;

use phonehop_core::Result;
use phonehop_core::category::{app_data, shared_storage};
use phonehop_core::device::packages;
use phonehop_core::journal::{self, Journal};
use phonehop_core::model::capability::{Availability, CategoryState, Reason, backup_states};
use phonehop_core::model::category::CategoryId;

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
    // A password is the default (phonehop asks for one); the note says which rows need it.
    let states = backup_states(info, true);
    let ready = |c: CategoryId| {
        states
            .iter()
            .any(|s| s.category == c && s.availability.is_available())
    };
    let tops = shared_storage::list_top_folders(dev)?;
    let app_list = if ready(CategoryId::Apps)
        || ready(CategoryId::Permissions)
        || ready(CategoryId::AppData)
    {
        packages::list_apps(dev)?
    } else {
        Vec::new()
    };
    let data: BTreeMap<String, u64> = if ready(CategoryId::AppData) {
        let names: Vec<String> = app_list.iter().map(|a| a.package().to_string()).collect();
        app_data::sizes(dev, &names)?
    } else {
        BTreeMap::new()
    };
    let apk_total: u64 = app_list.iter().map(packages::PhoneApp::apk_bytes).sum();
    let bytes = |c: CategoryId| -> Option<u64> {
        match c {
            CategoryId::Photos | CategoryId::Files => Some(
                tops.iter()
                    .filter(|t| t.category == c)
                    .map(|t| t.bytes)
                    .sum(),
            ),
            CategoryId::Apps => Some(apk_total),
            CategoryId::AppData if ready(CategoryId::AppData) => Some(data.values().sum()),
            _ => None,
        }
    };
    let note = |s: &CategoryState| -> Option<String> {
        if !s.availability.is_available() {
            return None;
        }
        let mut parts = Vec::new();
        match s.category {
            CategoryId::Apps => parts.push(format!(
                "{}, {}",
                apps_word(app_list.len()),
                human_bytes(apk_total)
            )),
            CategoryId::Permissions => parts.push(format!("for {}", apps_word(app_list.len()))),
            c => parts.extend(bytes(c).map(human_bytes)),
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
        let cats: Vec<_> = states
            .iter()
            .map(|s| {
                serde_json::json!({
                    "category": s.category.id(),
                    "label": s.category.label(),
                    "availability": s.availability,
                    "message": s.availability.reason().map(|r| r.message()),
                    "bytes": bytes(s.category),
                    "needs_password": s.category.holds_secrets() && s.availability.is_available(),
                    "default_selected": s.category.default_selected(),
                })
            })
            .collect();
        let apps_json: Vec<_> = app_list
            .iter()
            .map(|a| {
                serde_json::json!({
                    "package": a.package(),
                    "version_code": a.listed.version_code,
                    "installer": a.listed.installer,
                    "apk_bytes": a.apk_bytes(),
                    "data_bytes": data.get(a.package()),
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
        let rows: Vec<_> = states.iter().map(|s| (*s, note(s))).collect();
        print!("{}", category_lines(&rows));
        if show_apps && !app_list.is_empty() {
            println!();
            let rows: Vec<AppRow> = app_list
                .iter()
                .map(|a| AppRow {
                    package: a.package().to_string(),
                    version: a.listed.version_code.to_string(),
                    apk_bytes: a.apk_bytes(),
                    data_bytes: data.get(a.package()).copied(),
                    note: String::new(),
                })
                .collect();
            print!("{}", app_table(&rows));
        }
        if needs_root_hint(&states) {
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

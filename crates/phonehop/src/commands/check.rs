use phonehop_core::Result;
use phonehop_core::device::framework::{LOCK_UNCLEAR, LockState};
use phonehop_core::journal::{self, Journal};
use phonehop_core::model::capability::{Availability, CategoryState, Reason};
use phonehop_core::model::category::CategoryId;
use phonehop_core::survey::survey;

use crate::cli::Cli;
use crate::fake_setup::save_fake_phone;
use crate::output::{self, Text, print_json};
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
    let mut notices = journal::recover_unless_busy(dev, &Journal::in_state_dir())?;
    let phone_has = survey(dev)?;
    match phone_has.lock {
        LockState::Unlocked => {}
        LockState::Unclear => notices.push(LOCK_UNCLEAR.into()),
        LockState::Locked => notices.push("the phone is locked since it was restarted, so the sizes of its files cannot be read: unlock it, then run check again".into()),
    }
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
            CategoryId::AppMedia => parts.extend(phone_has.bytes(s.category).map(|bytes| {
                let apps = apps_word(phone_has.app_media.len());
                format!("{apps}, {}", human_bytes(bytes))
            })),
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
                    "media_bytes": phone_has.app_media.get(a.package()),
                    "availability": Availability::Available,
                })
            })
            .collect();
        // Also of apps that are not in `apps`: those that came with the phone, or are gone.
        let app_media: Vec<_> = phone_has
            .app_media
            .iter()
            .map(|(package, bytes)| serde_json::json!({ "package": package, "bytes": bytes }))
            .collect();
        print_json(
            &serde_json::json!({
                "device": info,
                "categories": cats,
                "apps": apps_json,
                "app_media": app_media,
                "notices": notices
            })
            .to_string(),
        )?;
    } else {
        for n in &notices {
            output::say(format!("note: {n}"));
        }
        let mut out = Text::default();
        let root = if info.rooted() {
            "rooted"
        } else {
            "not rooted"
        };
        out.line(format!(
            "{} · Android {} · {} ({})",
            info.display_name(),
            info.android_release,
            root,
            info.serial
        ));
        out.line("");
        let rows: Vec<_> = phone_has.states.iter().map(|s| (*s, note(s))).collect();
        out.add(category_lines(&rows));
        if show_apps && !(apps.is_empty() && phone_has.app_media.is_empty()) {
            out.line("");
            let mut rows: Vec<AppRow> = apps
                .iter()
                .map(|a| AppRow {
                    package: a.package().to_string(),
                    version: a.listed.version_code.to_string(),
                    apk_bytes: Some(a.apk_bytes()),
                    data_bytes: phone_has.app_data.get(a.package()).copied(),
                    media_bytes: phone_has.app_media.get(a.package()).copied(),
                    note: String::new(),
                })
                .collect();
            // Apps that came with the phone, or are gone: only their media can be copied.
            let listed = |package: &String| apps.iter().any(|a| a.package() == package);
            let others = phone_has.app_media.iter().filter(|(p, _)| !listed(p));
            rows.extend(others.map(|(package, bytes)| AppRow {
                package: package.clone(),
                version: "-".into(),
                apk_bytes: None,
                data_bytes: None,
                media_bytes: Some(*bytes),
                note: String::new(),
            }));
            out.add(app_table(&rows));
        }
        if needs_root_hint(&phone_has.states) {
            out.line("");
            out.line(
                "Locked items marked 'Needs a rooted phone' become available on a rooted phone.",
            );
        }
        out.print()?;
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

use phonehop_core::Result;
use phonehop_core::device::framework::{LockState, lock_unclear};
use phonehop_core::engine::{
    Event, RECONNECT_TIMEOUT, TransferPlan, plan_transfer, wait_for_phones,
};
use phonehop_core::journal::{self, Journal};
use phonehop_core::model::capability::{Availability, CategoryState, Reason, another_way};
use phonehop_core::model::category::CategoryId;
use phonehop_core::model::category::not_copied;
use phonehop_core::survey::{Survey, survey};

use crate::cli::Cli;
use crate::fake_setup::save_fake_phone;
use crate::output::{self, Text, print_json};
use crate::phones::{open_pair, open_phone};
use crate::render::{AppRow, app_table, category_lines, counted, human_bytes, space_used};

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

/// Why the answer of `check` is not the whole truth.
fn not_known(phone_has: &Survey) -> Vec<String> {
    let mut notices = Vec::new();
    match phone_has.lock {
        LockState::Unlocked => {}
        LockState::Unclear => notices.push(lock_unclear("the phone")),
        LockState::Locked => notices.push("the phone is locked since it was restarted, so the sizes of its files cannot be read, nor its contacts and messages counted: unlock it, then run check again".into()),
    }
    if let Some(gap) = &phone_has.media_gap {
        notices.push(format!("{gap}; the size of app media leaves that out"));
    }
    notices
}

pub fn run(cli: &Cli, serial: Option<&str>, show_apps: bool) -> Result<i32> {
    let phone = open_phone(cli, serial)?;
    let dev = phone.device();
    let info = dev.info();
    let mut notices =
        journal::recover_unless_busy(dev, &Journal::in_state_dir(), &mut output::say)?;
    let phone_has = survey(dev)?;
    notices.extend(not_known(&phone_has));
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
            c if phone_has.counts.contains_key(&c) => {
                parts.push(counted(c, phone_has.counts[&c]));
            }
            c => parts.extend(phone_has.bytes(c).map(space_used)),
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
                let mut v = serde_json::json!({
                    "category": s.category.id(),
                    "label": s.category.label(),
                    "availability": s.availability,
                    "message": s.availability.reason().map(|r| r.message()),
                    "bytes": phone_has.bytes(s.category),
                    "needs_password": s.category.holds_secrets() && s.availability.is_available(),
                    "default_selected": s.category.default_selected(),
                });
                if let Some(n) = phone_has.counts.get(&s.category) {
                    v["count"] = n.own.into();
                    v["count_in_accounts"] = n.in_accounts.into();
                }
                v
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
            let by_the_phone = |r: &AppRow| r.data_bytes.or(r.media_bytes).is_some();
            let has_such_sizes = rows.iter().any(by_the_phone);
            out.add(app_table(&rows));
            if has_such_sizes {
                out.line("");
                out.line("The sizes of data and media are the space used on the phone.");
            }
        }
        if let Some(way) = another_way(&phone_has.states) {
            out.line("");
            out.line(way);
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

/// How much of `category` a move would copy: bytes, or for permissions a count of apps.
fn move_size(plan: &TransferPlan, category: CategoryId) -> Option<u64> {
    let r = &plan.restore;
    let parts = || {
        r.media
            .iter()
            .flat_map(|(_, p)| p)
            .filter(|p| p.category == category)
    };
    match category {
        CategoryId::Photos | CategoryId::Files | CategoryId::AppMedia => {
            Some(parts().map(|p| p.uncompressed_bytes).sum())
        }
        CategoryId::Apps => Some(r.apps.iter().map(|a| a.apk_bytes).sum()),
        CategoryId::AppData => Some(r.apps.iter().map(|a| a.data_bytes).sum()),
        _ => None,
    }
}

/// `check --from A --to B`: what a move would copy, with sizes and reasons. It reads both
/// phones and changes nothing on either.
pub fn preview(cli: &Cli, from: Option<&str>, to: Option<&str>) -> Result<i32> {
    let (old, new) = open_pair(cli, "check", from, to)?;
    let (source, target) = (old.device(), new.device());
    // As the move does: a phone that is locked or still starting shows too little. Why it
    // waits goes to stderr, also with --json.
    let mut notices = Vec::new();
    wait_for_phones(
        source,
        target,
        None,
        RECONNECT_TIMEOUT,
        &mut |e: &Event| match e {
            Event::Waiting { reason } => output::say(reason),
            Event::Notice { message } => notices.push(message.clone()),
            _ => {}
        },
    )?;
    let plan = plan_transfer(source, target, None, None, &[])?;
    let wanted = |c: CategoryId| plan.restore.wants(c);
    if cli.json {
        let cats: Vec<_> = plan
            .restore
            .states
            .iter()
            .map(|s| {
                let mut v = serde_json::json!({
                    "category": s.category.id(),
                    "label": s.category.label(),
                    "availability": s.availability,
                    "message": s.availability.reason().map(|r| r.message()),
                    "bytes": move_size(&plan, s.category).filter(|_| wanted(s.category)),
                    "default_selected": s.category.default_selected(),
                });
                // All of them: also those of an account, which come back with that account.
                if let Some(n) = plan.restore.counts.get(&s.category) {
                    v["count"] = (*n).into();
                }
                v
            })
            .collect();
        print_json(
            &serde_json::json!({
                "from": source.info(),
                "to": target.info(),
                "categories": cats,
                "apps": plan.restore.apps.len(),
                "notices": notices,
            })
            .to_string(),
        )?;
    } else {
        let name = |d: &dyn phonehop_core::device::Device| {
            format!("{} ({})", d.info().display_name(), d.info().serial)
        };
        for n in &notices {
            output::say(format!("note: {n}"));
        }
        let mut out = Text::default();
        out.line(format!("Move from {} to {}:", name(source), name(target)));
        out.line("");
        let note = |s: &CategoryState| -> Option<String> {
            let size = move_size(&plan, s.category).filter(|_| wanted(s.category));
            match s.category {
                CategoryId::Apps => size
                    .map(|b| format!("{}, {}", apps_word(plan.restore.apps.len()), human_bytes(b))),
                CategoryId::Permissions => {
                    Some(format!("for {}", apps_word(plan.restore.permission_apps())))
                }
                c if plan.restore.counts.contains_key(&c) => {
                    Some(c.entries(plan.restore.counts[&c]))
                }
                c if !c.default_selected() => Some(format!("only with --only {}", c.id())),
                _ => size.map(human_bytes),
            }
        };
        let rows: Vec<_> = plan.restore.states.iter().map(|s| (*s, note(s))).collect();
        out.add(category_lines(&rows));
        out.line("");
        if let Some(way) = another_way(&plan.restore.states) {
            out.line(way);
        }
        out.line(format!("Nothing was moved. {}", not_copied()));
        out.print()?;
    }
    save_fake_phone(&old)?;
    save_fake_phone(&new)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phonehop_core::device::STORAGE_ROOT;
    use phonehop_core::fake_phone::FakeDevice;
    use phonehop_core::model::capability::Availability;

    #[test]
    fn app_media_that_the_phone_could_not_show_is_named() {
        let phone = FakeDevice::android(34);
        let media = format!("{STORAGE_ROOT}/Android/media");
        phone.put_file(&format!("{media}/com.a.chat/a.jpg"), b"1", 1);
        assert!(not_known(&survey(&phone).unwrap()).is_empty());
        let says = format!("find: {media}/com.odd: Permission denied\n");
        let names = format!("{media}/com.a.chat\0");
        phone.answer_next(&format!("find {media} -mindepth"), 1, &names, &says);
        let notices = not_known(&survey(&phone).unwrap());
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("com.odd: Permission denied"));
        assert!(notices[0].contains("size"));
    }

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

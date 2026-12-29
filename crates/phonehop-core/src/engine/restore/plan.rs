//! What a restore takes from a backup, worked out before anything changes.

use std::collections::BTreeMap;

use crate::engine::selection::{root_helps, select};
use crate::format::{AppRecord, Manifest, PartInfo, SeriesKind};
use crate::model::capability::{CategoryState, Reason, restore_states};
use crate::model::category::CategoryId;
use crate::model::package_name::valid_package;
use crate::model::phone::DeviceInfo;
use crate::model::report::{ItemReport, Outcome};
use crate::{Error, Result};

/// From so many picture messages on, phonehop says how long they take: Android wrote about 15 a
/// second on an emulator.
const MANY_PICTURES: u64 = 5000;
const PICTURES_A_MINUTE: u64 = 15 * 60;

/// What a restore will do, worked out before anything changes; the CLI shows it and asks.
#[derive(Debug, Clone)]
pub struct RestorePlan {
    pub states: Vec<CategoryState>,
    pub selected: Vec<CategoryId>,
    pub skipped: Vec<ItemReport>,
    /// Some of it only because the phone has no root.
    pub root_helps: bool,
    /// App records in scope (every app, or those named with --apps).
    pub apps: Vec<AppRecord>,
    /// Photos, files and app media, by series name.
    pub media: Vec<(String, Vec<PartInfo>)>,
    pub wifi: Vec<PartInfo>,
    pub deviceid: Vec<PartInfo>,
    /// Contacts, calls, calendar and messages: the parts of each.
    pub phone_data: BTreeMap<CategoryId, Vec<PartInfo>>,
    /// How many of each the source has, as far as it is known.
    pub counts: BTreeMap<CategoryId, u64>,
    /// About how many of the messages have pictures: those take their time.
    pub picture_messages: u64,
    /// Parts of the selected app series (APK and data), by series name.
    pub app_parts: BTreeMap<String, Vec<PartInfo>>,
    /// Series this phonehop does not know (made by a newer one).
    pub unknown: Vec<(String, CategoryId)>,
    /// Failed items of a damaged or hand-made backup: app records whose package is not a
    /// valid package name, series whose parts name the wrong category. Nothing of them reaches
    /// the phone. (An installer that is no valid name is only left out: `restore_apps`.)
    pub rejected: Vec<ItemReport>,
}

impl RestorePlan {
    pub fn wants(&self, c: CategoryId) -> bool {
        self.selected.contains(&c)
    }

    /// A word for the user when the messages will take a while.
    pub fn slow_messages(&self) -> Option<String> {
        let n = self.picture_messages;
        (n > MANY_PICTURES).then(|| {
            let minutes = n.div_ceil(PICTURES_A_MINUTE);
            format!("About {n} picture messages: writing them takes about {minutes} minutes, or longer on a slow phone. Its screen may be off.")
        })
    }

    pub fn installs(&self) -> usize {
        self.apps_with(CategoryId::Apps).count()
    }

    pub fn permission_apps(&self) -> usize {
        self.apps_with(CategoryId::Permissions).count()
    }

    pub fn data_apps(&self) -> usize {
        self.apps_with(CategoryId::AppData).count()
    }

    /// The apps this restore has something to do for in `c`.
    fn apps_with(&self, c: CategoryId) -> impl Iterator<Item = &AppRecord> {
        let wanted = self.wants(c);
        self.apps.iter().filter(move |a| {
            wanted
                && match c {
                    CategoryId::Apps => self.app_parts.contains_key(&a.apk_series()),
                    CategoryId::Permissions => !a.permissions.is_empty(),
                    CategoryId::AppData => self.app_parts.contains_key(&a.data_series()),
                    _ => false,
                }
        })
    }

    /// Everything the restore will do, in that order: item names and categories.
    pub fn items(&self) -> Vec<(String, CategoryId)> {
        let mut items = Vec::new();
        for c in [
            CategoryId::Apps,
            CategoryId::Permissions,
            CategoryId::AppData,
        ] {
            items.extend(self.apps_with(c).map(|a| (c.item(&a.package), c)));
        }
        for (series, parts) in &self.media {
            let c = parts[0].category;
            items.push((c.folder_item(&folder_of(series)), c));
        }
        let phone_data = CategoryId::PHONE_DATA.into_iter();
        items.extend(
            phone_data
                .filter(|c| self.phone_data.contains_key(c))
                .map(|c| (c.id().to_string(), c)),
        );
        for (c, parts) in [
            (CategoryId::Wifi, &self.wifi),
            (CategoryId::DeviceId, &self.deviceid),
        ] {
            if !parts.is_empty() {
                items.push((c.id().to_string(), c));
            }
        }
        items
    }

    /// Leaves these folders of shared storage out (`restore --skip-folder`): `DCIM`, or
    /// `Android/media/<app>` for one app's media. A folder that the backup does not have is a
    /// mistake, such as a typo, and nobody would notice it.
    pub fn leave_out(&mut self, manifest: &Manifest, folders: &[String]) -> Result<()> {
        for folder in folders {
            let in_backup = manifest
                .series()
                .into_iter()
                .any(|(s, _)| folder_of(&s) == *folder);
            if !in_backup {
                return Err(Error::Usage(format!(
                    "folder {folder} is not in this backup (see `phonehop inspect`)"
                )));
            }
            let Some(at) = self.media.iter().position(|(s, _)| folder_of(s) == *folder) else {
                continue; // its category was not chosen
            };
            let (_, parts) = self.media.remove(at);
            let category = parts[0].category;
            self.skipped.push(ItemReport {
                item: category.folder_item(folder),
                category,
                outcome: Outcome::Skipped {
                    reason: "you chose to leave it out".into(),
                },
                warnings: Vec::new(),
            });
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.media.is_empty()
            && self.installs() == 0
            && self.permission_apps() == 0
            && self.data_apps() == 0
            && self.phone_data.is_empty()
            && self.wifi.is_empty()
            && self.deviceid.is_empty()
    }
}

/// The folder of shared storage that a series holds.
pub(super) fn folder_of(series: &str) -> String {
    let folder = SeriesKind::parse(series).folder();
    folder.unwrap_or_else(|| series.to_string())
}

pub fn plan_restore(
    target: &DeviceInfo,
    manifest: &Manifest,
    encrypted: bool,
    only: Option<&[CategoryId]>,
    apps: Option<&[String]>,
) -> Result<RestorePlan> {
    let facts = manifest.facts(encrypted);
    let states = restore_states(&facts, target);
    let (selected, mut skipped) = select(&states, only);
    if only.is_none() {
        // As in an export: what somebody can miss, but not apps, which no iPhone has.
        let lacks = facts.iphone_lacks.iter();
        let named = lacks.filter(|(_, why)| *why != Reason::NotOnAnIphone);
        skipped.extend(named.map(|(category, why)| ItemReport {
            item: category.id().into(),
            category: *category,
            outcome: Outcome::Skipped {
                reason: why.message().into(),
            },
            warnings: Vec::new(),
        }));
    }
    let root_helps = root_helps(
        &restore_states(&facts, &target.with_root()),
        only,
        &selected,
    );
    // A backup is untrusted input: its package and installer names go into phone commands
    // and root paths, so only valid ones are used.
    let (mut records, mut invalid): (Vec<AppRecord>, Vec<AppRecord>) = manifest
        .apps
        .iter()
        .cloned()
        .partition(|a| invalid_app_reason(a).is_none());
    // A backup of device IDs alone has no app records: its IDs are picked by name later.
    let ids_alone =
        manifest.apps.is_empty() && manifest.parts.iter().any(|p| p.series == "deviceid");
    // Also an app of the phone's maker can have media, and there is no record of those.
    let has_media = |app: &String| {
        let series = SeriesKind::AppMedia { name: app.clone() }.series();
        selected.contains(&CategoryId::AppMedia)
            && manifest.parts.iter().any(|p| p.series == series)
    };
    if let Some(names) = apps {
        invalid.retain(|a| names.contains(&a.package));
        if let Some(n) = names
            .iter()
            .find(|n| !ids_alone && !has_media(n) && !records.iter().any(|a| &a.package == *n))
        {
            return Err(Error::Usage(format!(
                "app {n} is not in this backup (see `phonehop inspect`)"
            )));
        }
        records.retain(|a| names.contains(&a.package));
    }
    let counts = CategoryId::PHONE_DATA
        .into_iter()
        .filter_map(|c| Some((c, manifest.count(c)?)))
        .collect();
    let mut plan = RestorePlan {
        states,
        selected,
        skipped,
        root_helps,
        apps: records,
        media: Vec::new(),
        wifi: Vec::new(),
        deviceid: Vec::new(),
        phone_data: BTreeMap::new(),
        counts,
        picture_messages: 0,
        app_parts: BTreeMap::new(),
        unknown: Vec::new(),
        rejected: Vec::new(),
    };
    for (series, parts) in manifest.series() {
        let category = parts[0].category;
        let wanted = plan.selected.contains(&category);
        let kind = SeriesKind::parse(&series);
        // The category decides what was picked and what is locked, so it must be the true one.
        // A damaged series of a category nobody picked is no reason to fail.
        if !parts.iter().all(|p| kind.allows(p.category)) {
            let claims = parts.iter().map(|p| p.category).chain(kind.category());
            if !claims.into_iter().any(|c| plan.selected.contains(&c)) {
                continue;
            }
            plan.rejected.push(ItemReport {
                item: series.escape_debug().to_string(),
                category,
                outcome: Outcome::Failed {
                    error: "its parts name the wrong category, so nothing of it was sent to the phone (the backup is damaged or was edited)".into(),
                },
                warnings: Vec::new(),
            });
            continue;
        }
        match kind {
            SeriesKind::Unknown => plan.unknown.push((series, category)),
            _ if !wanted => {}
            SeriesKind::AppMedia { name } if apps.is_some_and(|a| !a.contains(&name)) => {}
            SeriesKind::Media { .. } | SeriesKind::AppMedia { .. } => {
                plan.media.push((series, parts));
            }
            SeriesKind::AppApk { .. } | SeriesKind::AppData { .. } => {
                plan.app_parts.insert(series, parts);
            }
            SeriesKind::Wifi => plan.wifi = parts,
            SeriesKind::DeviceId => plan.deviceid = parts,
            SeriesKind::Contacts
            | SeriesKind::Calls
            | SeriesKind::Calendar
            | SeriesKind::Messages => {
                if category == CategoryId::Messages {
                    // Without the number: each has a `message.json`, and most have one file.
                    // The texts are few files.
                    let entries = || parts.iter().map(|p| p.entries).sum::<u64>();
                    let said = manifest.picture_messages();
                    plan.picture_messages = said.unwrap_or_else(|| entries() / 2);
                }
                plan.phone_data.insert(category, parts);
            }
        }
    }
    for rec in &invalid {
        let error = invalid_app_reason(rec).unwrap_or_default();
        for (c, has) in [
            (
                CategoryId::Apps,
                plan.app_parts.contains_key(&rec.apk_series()),
            ),
            (CategoryId::Permissions, !rec.permissions.is_empty()),
            (
                CategoryId::AppData,
                plan.app_parts.contains_key(&rec.data_series()),
            ),
        ] {
            if has && plan.wants(c) {
                plan.rejected.push(ItemReport {
                    item: c.item(&rec.package.escape_debug().to_string()),
                    category: c,
                    outcome: Outcome::Failed {
                        error: error.clone(),
                    },
                    warnings: Vec::new(),
                });
            }
        }
    }
    Ok(plan)
}

/// Why an app record from a backup cannot be used, if it cannot.
fn invalid_app_reason(rec: &AppRecord) -> Option<String> {
    const WHY: &str = "is not a valid Android package name, so nothing of this app was sent to the phone (the backup is damaged or was edited)";
    (!valid_package(&rec.package)).then(|| format!("\"{}\" {WHY}", rec.package.escape_debug()))
}

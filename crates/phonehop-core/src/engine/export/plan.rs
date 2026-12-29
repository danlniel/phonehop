//! What an export takes from a backup, worked out before anything is written.

use std::collections::BTreeSet;

use crate::engine::restore::incomplete::Incomplete;
use crate::format::{Manifest, PartInfo, SeriesKind};
use crate::model::capability::Reason;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};
use crate::{Error, Result};

/// What can be exported, in the order of the job: what is small and hard to replace first.
pub(super) const EXPORTED: [CategoryId; 7] = [
    CategoryId::Contacts,
    CategoryId::Calendar,
    CategoryId::Calls,
    CategoryId::Messages,
    CategoryId::Photos,
    CategoryId::Files,
    CategoryId::AppMedia,
];

/// Why a category stays in the backup; None: it does not.
fn stays(c: CategoryId) -> Option<&'static str> {
    Some(match c {
        CategoryId::Apps | CategoryId::Permissions | CategoryId::DeviceId => {
            "only a phone can use this, so it stays in the backup"
        }
        CategoryId::AppData => "only the app itself can read this, so it stays in the backup",
        CategoryId::Wifi => {
            "these are passwords, and an export is not encrypted, so they stay in the backup"
        }
        _ => return None,
    })
}

/// One item of an export.
pub(super) struct Planned {
    pub item: String,
    pub category: CategoryId,
    /// The folder of the phone that it holds; None for contacts, calls, events and messages.
    pub folder: Option<String>,
    pub parts: Vec<PartInfo>,
    /// How many entries it has, as far as it is known.
    pub entries: u64,
}

impl Planned {
    pub fn bytes(&self) -> u64 {
        let sizes = self.parts.iter().map(|p| p.uncompressed_bytes);
        sizes.fold(0, u64::saturating_add)
    }

    /// The bytes that its progress shows. Contacts and the like are counted instead.
    pub fn shown_bytes(&self) -> u64 {
        self.folder.as_ref().map_or(0, |_| self.bytes())
    }
}

pub(super) struct ExportPlan {
    pub items: Vec<Planned>,
    pub left_out: Vec<ItemReport>,
}

fn skipped(item: &str, category: CategoryId, reason: &str) -> ItemReport {
    ItemReport {
        item: item.into(),
        category,
        outcome: Outcome::Skipped {
            reason: reason.into(),
        },
        warnings: Vec::new(),
    }
}

impl ExportPlan {
    pub fn of(
        manifest: &Manifest,
        only: Option<&[CategoryId]>,
        incomplete: &Incomplete,
    ) -> Result<ExportPlan> {
        for c in only.into_iter().flatten() {
            if let Some(why) = stays(*c) {
                let possible = EXPORTED.map(CategoryId::id).join(", ");
                return Err(Error::Usage(format!(
                    "{} cannot be exported: {why}. Possible are: {possible}",
                    c.id()
                )));
            }
        }
        let wants =
            |c: CategoryId| EXPORTED.contains(&c) && only.is_none_or(|only| only.contains(&c));
        let mut plan = ExportPlan {
            items: Vec::new(),
            left_out: Vec::new(),
        };
        let mut stay = BTreeSet::new();
        if manifest.apps.iter().any(|a| !a.permissions.is_empty()) {
            stay.insert(CategoryId::Permissions);
        }
        for (series, parts) in manifest.series() {
            let kind = SeriesKind::parse(&series);
            let Some(category) = kind.category() else {
                if only.is_none() {
                    let why = "made by a newer phonehop; update phonehop to export it";
                    plan.left_out.push(skipped(&series, parts[0].category, why));
                }
                continue;
            };
            if stays(category).is_some() {
                stay.insert(category);
            }
            if !wants(category) {
                continue;
            }
            let folder = kind.folder();
            let item = match &folder {
                Some(folder) => category.folder_item(folder),
                None => category.id().to_string(),
            };
            if !parts.iter().all(|p| kind.allows(p.category)) {
                let why = "its parts name the wrong category, so nothing of it was exported (the backup is damaged or was edited)";
                plan.left_out.push(ItemReport::failed(
                    &item,
                    category,
                    &Error::Phone(why.into()),
                ));
                continue;
            }
            plan.items.push(Planned {
                item,
                category,
                folder,
                parts,
                entries: manifest.count(category).unwrap_or(0),
            });
        }
        plan.items
            .sort_by_key(|i| EXPORTED.iter().position(|c| *c == i.category));
        if only.is_none() {
            let reasons = stay.into_iter().filter_map(|c| Some((c, stays(c)?)));
            plan.left_out
                .extend(reasons.map(|(c, why)| skipped(c.id(), c, why)));
        }
        let lacks = manifest.iphone_lacks();
        if only.is_none() {
            // Nobody misses apps in the export of an iPhone.
            let named = lacks
                .iter()
                .filter(|(_, why)| *why != Reason::NotOnAnIphone);
            plan.left_out
                .extend(named.map(|(c, why)| skipped(c.id(), *c, why.message())));
        }
        let missing = incomplete.missing.iter().filter(|i| wants(i.category));
        let planned = |item: &str| plan.items.iter().any(|p| p.item == item);
        let missing: Vec<ItemReport> = missing
            .filter(|i| !planned(&i.item))
            .map(Incomplete::as_skipped)
            .collect();
        plan.left_out.extend(missing);
        for c in only.into_iter().flatten() {
            let known = plan.items.iter().any(|i| i.category == *c)
                || plan.left_out.iter().any(|i| i.category == *c);
            if !known {
                let why = lacks.iter().find(|(l, _)| l == c);
                let why = why.map_or("not in this backup", |(_, why)| why.message());
                plan.left_out.push(skipped(c.id(), *c, why));
            }
        }
        Ok(plan)
    }
}

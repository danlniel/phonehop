//! The README.txt of an export: what is where, and what is not in it.

use crate::format::Manifest;
use crate::local_time::Zone;
use crate::model::category::CategoryId;
use crate::model::report::{ItemReport, Outcome};

const WHERE: [(CategoryId, &str); 7] = [
    (
        CategoryId::Contacts,
        "Contacts/   For any address book. Phone.vcf has the phone's own contacts. A file\n            named after an account, such as com.google.vcf, has the contacts of\n            that account: signing in to it brings them back, too.\n",
    ),
    (
        CategoryId::Calendar,
        "Calendar/   For any calendar app: one .ics file for each calendar.\n",
    ),
    (
        CategoryId::Calls,
        "Calls.html  The call history. Open it in a browser.\n",
    ),
    (
        CategoryId::Messages,
        "Messages/   Open index.html in a browser. files/ holds the attachments.\n",
    ),
    (
        CategoryId::Photos,
        "Photos/     Photos and videos: the phone's folders, and in each one folder for\n            each month. The files keep their dates.\n",
    ),
    (
        CategoryId::Files,
        "Files/      Downloads and other files, in the phone's folders.\n",
    ),
    (
        CategoryId::AppMedia,
        "App media/  What apps keep for you, such as chat photos: one folder for each app.\n",
    ),
];

pub(super) fn text(backup: &str, manifest: &Manifest, zone: &Zone, items: &[ItemReport]) -> String {
    let mut t = format!(
        "This folder was made with phonehop from a backup of an Android phone.\n\nBackup:  {backup}\nPhone:   {}\nMade:    {}\n\nIt is NOT encrypted: anyone who can open this folder can read it.\nTimes and months are those of {}.\n\nWhat is where:\n\n",
        manifest.source.display_name(),
        manifest.created_at,
        zone.name(),
    );
    for (category, line) in WHERE {
        let is_here = |i: &ItemReport| {
            i.category == category && !matches!(i.outcome, Outcome::Skipped { .. })
        };
        if items.iter().any(is_here) {
            t.push_str(line);
        }
    }
    let mut lacks = Vec::new();
    for i in items {
        match &i.outcome {
            Outcome::Done { .. } => {}
            Outcome::Skipped { reason: why } | Outcome::Failed { error: why } => {
                lacks.push(format!("- {}: {why}\n", i.item));
            }
        }
        lacks.extend(i.warnings.iter().map(|w| format!("- {}: {w}\n", i.item)));
    }
    if !lacks.is_empty() {
        t.push_str("\nWhat is not here:\n\n");
        t.push_str(&lacks.concat());
    }
    t
}

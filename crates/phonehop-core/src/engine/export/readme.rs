//! The README.txt of an export: what is where, and what is not in it.

use crate::export_dir::ExportDir;
use crate::format::Manifest;
use crate::local_time::Zone;
use crate::model::clean::clean;
use crate::model::report::{ItemReport, Outcome};

/// What can be in an export, and the lines about it.
const WHERE: [(&str, &str); 7] = [
    (
        "Contacts",
        "Contacts/   For any address book. Phone.vcf has the phone's own contacts. A file\n            named after an account, such as com.google.vcf, has the contacts of\n            that account: signing in to it brings them back, too.\n",
    ),
    (
        "Calendar",
        "Calendar/   For any calendar app: one .ics file for each calendar.\n",
    ),
    (
        "Calls.html",
        "Calls.html  The call history. Open it in a browser.\n",
    ),
    (
        "Messages",
        "Messages/   Open index.html in a browser. files/ holds the attachments.\n",
    ),
    (
        "Photos",
        "Photos/     Photos and videos: the phone's folders, and in each one folder for\n            each month. The files keep their dates.\n",
    ),
    (
        "Files",
        "Files/      Downloads and other files, in the phone's folders.\n",
    ),
    (
        "App media",
        "App media/  What apps keep for you, such as chat photos: one folder for each app.\n",
    ),
];

#[allow(clippy::too_many_arguments)]
pub(super) fn text(
    backup: &str,
    of_an_iphone: bool,
    manifest: &Manifest,
    zone: &Zone,
    out: &ExportDir,
    to_know: &[String],
    notices: &[String],
    items: &[ItemReport],
) -> String {
    // Names come from the phone and the backup: none ends its line and adds one of its own.
    let point = |text: &str| format!("- {}\n", clean(text));
    let mut t = format!(
        "This folder was made with phonehop from a backup of {}.\n\nBackup:  {}\nPhone:   {}\nMade:    {}\n\nIt is NOT encrypted: anyone who can open this folder can read it.\nTimes and months are those of {}.\n\nWhat is where:\n\n",
        if of_an_iphone {
            "an iPhone"
        } else {
            "an Android phone"
        },
        clean(backup),
        clean(&manifest.source.display_name()),
        clean(&manifest.created_at),
        clean(zone.name()),
    );
    for (_, line) in WHERE.iter().filter(|(name, _)| out.has(name)) {
        t.push_str(line);
    }
    if !to_know.is_empty() {
        t.push_str("\nWhat to know:\n\n");
        t.extend(to_know.iter().map(|n| point(n)));
    }
    let mut lacks: Vec<String> = notices.iter().map(|n| point(n)).collect();
    for i in items {
        match &i.outcome {
            Outcome::Done { .. } => {}
            Outcome::Skipped { reason: why } | Outcome::Failed { error: why } => {
                lacks.push(point(&format!("{}: {why}", i.item)));
            }
        }
        let warnings = i.warnings.iter();
        lacks.extend(warnings.map(|w| point(&format!("{}: {w}", i.item))));
    }
    if !lacks.is_empty() {
        t.push_str("\nWhat is not here:\n\n");
        t.push_str(&lacks.concat());
    }
    t
}

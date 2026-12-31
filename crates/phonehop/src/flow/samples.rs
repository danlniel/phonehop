//! What the tests of both UIs show.

use phonehop_core::device::parse::ListedDevice;
use phonehop_core::engine::{ItemReport, Outcome, Report};
use phonehop_core::model::capability::{Availability, CategoryState, Reason};
use phonehop_core::model::category::CategoryId;

use super::{Offer, Pick, Row};

pub fn listed(serial: &str, state: &str) -> ListedDevice {
    ListedDevice {
        serial: serial.into(),
        state: state.into(),
        model: Some(format!("Model {serial}")),
    }
}

/// A row as the worker sends it. `on` is left to `Flow`.
pub fn row(category: CategoryId, availability: Availability, note: &str) -> Row {
    Row {
        state: CategoryState {
            category,
            availability,
        },
        note: note.into(),
        on: false,
    }
}

pub fn offer() -> Offer {
    let pick = |name: &str| Pick {
        name: name.into(),
        note: "1.0 MB".into(),
        on: false,
    };
    Offer {
        title: "Google Pixel 7 (Android 14)".into(),
        rows: vec![
            row(CategoryId::Photos, Availability::Available, "1.2 GB"),
            row(CategoryId::AppMedia, Availability::Available, "300.0 MB"),
            row(CategoryId::Apps, Availability::Available, "2 apps, 80.0 MB"),
            row(
                CategoryId::AppData,
                Availability::Locked(Reason::NeedsRootHere),
                "",
            ),
        ],
        apps: vec![pick("com.a.one"), pick("com.b.two")],
        folders: vec![
            pick("DCIM"),
            pick("Movies"),
            pick("Android/media/com.a.one"),
        ],
        warnings: vec![],
        notes: vec![],
        contacts_to_account: false,
        slow_messages: None,
        stays: vec![],
        hidden_photos: 0,
        from_elsewhere: false,
        before_messages: None,
        password: None,
    }
}

/// The offer of a phone that has contacts and messages, too.
pub fn offer_with_contacts() -> Offer {
    let mut o = offer();
    for (c, note) in [
        (CategoryId::Contacts, "2 contacts"),
        (CategoryId::Messages, "3 messages"),
    ] {
        o.rows.push(row(c, Availability::Available, note));
    }
    o
}

pub fn item(name: &str, category: CategoryId, outcome: Outcome) -> ItemReport {
    ItemReport {
        item: name.into(),
        category,
        outcome,
        warnings: vec![],
    }
}

pub fn done() -> Outcome {
    Outcome::Done {
        detail: "ok".into(),
    }
}

pub fn report(job: &str, items: Vec<ItemReport>) -> Report {
    Report {
        job: job.into(),
        device: "d".into(),
        started_at: "a".into(),
        finished_at: "b".into(),
        stopped: None,
        items,
    }
}

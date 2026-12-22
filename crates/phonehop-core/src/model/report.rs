//! The result of a job, item by item.

use serde::{Deserialize, Serialize};

use super::category::CategoryId;
use crate::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Done { detail: String },
    Skipped { reason: String },
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemReport {
    pub item: String,
    pub category: CategoryId,
    #[serde(flatten)]
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub job: String,
    pub device: String,
    pub started_at: String,
    pub finished_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
    pub items: Vec<ItemReport>,
}

impl Report {
    /// Chosen items that were not done: failed, or not reached before the job stopped. Items
    /// skipped on purpose (locked, left out by a rule) are not among them.
    pub fn not_done(&self) -> impl Iterator<Item = &ItemReport> {
        self.items.iter().filter(|i| match &i.outcome {
            Outcome::Failed { .. } => true,
            Outcome::Skipped { reason } => reason == NOT_REACHED,
            Outcome::Done { .. } => false,
        })
    }

    pub fn exit_code(&self) -> i32 {
        if self.stopped.is_some() {
            1
        } else if self
            .items
            .iter()
            .any(|i| matches!(i.outcome, Outcome::Failed { .. }))
        {
            2
        } else {
            0
        }
    }
}

/// Why an item a stopped job never got to was skipped. `verify` finds those items by this
/// text (0.1.0 and 0.2.0 wrote the same), so it must not change.
pub(crate) const NOT_REACHED: &str = "the job stopped before this item";

impl ItemReport {
    pub fn not_reached(item: &str, category: CategoryId) -> Self {
        ItemReport {
            item: item.into(),
            category,
            outcome: Outcome::Skipped {
                reason: NOT_REACHED.into(),
            },
            warnings: vec![],
        }
    }

    pub fn failed(item: &str, category: CategoryId, e: &Error) -> Self {
        ItemReport {
            item: item.into(),
            category,
            outcome: Outcome::Failed {
                error: e.to_string(),
            },
            warnings: vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes() {
        let item = |o: Outcome| ItemReport {
            item: "x".into(),
            category: CategoryId::Photos,
            outcome: o,
            warnings: vec![],
        };
        let mut r = Report {
            job: "backup".into(),
            device: "d".into(),
            started_at: "a".into(),
            finished_at: "b".into(),
            stopped: None,
            items: vec![item(Outcome::Done { detail: "".into() })],
        };
        assert_eq!(r.exit_code(), 0);
        r.items.push(item(Outcome::Failed { error: "e".into() }));
        assert_eq!(r.exit_code(), 2);
        r.stopped = Some("gone".into());
        assert_eq!(r.exit_code(), 1);
        let json = serde_json::to_string(&r.items[1]).unwrap();
        assert_eq!(
            json,
            r#"{"item":"x","category":"photos","outcome":"failed","error":"e"}"#
        );
    }
}

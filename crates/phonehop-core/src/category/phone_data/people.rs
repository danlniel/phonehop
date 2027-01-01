//! Who is in a conversation. Android keeps its people beside each message, and Google Messages
//! may put the name of an RCS group there in their place.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;

use serde_json::Value;

use crate::Result;
use crate::category::phone_data::from_sms_backup::Owner;
use crate::category::phone_data::messages::{Mms, OWN_NUMBER};
use crate::category::phone_data::text_files::{is_ours, read_all, read_text};
use crate::category::phone_data::{Row, keys, number, text};
use crate::sms_backup::records::MOST_PIECES;
use crate::stop::StopFlag;

/// Google Messages names an RCS group so, in place of the people in it. A company is
/// `…@bot.rcs.google.com`, and that is its address.
const RCS_GROUP: &str = "@rcs.google.com";

/// Whether this is an RCS group's own name, which is nobody's address.
pub(super) fn is_rcs_group(address: &str) -> bool {
    address.ends_with(RCS_GROUP)
}

/// Whether this can be somebody in a conversation: not the phone's own number, and not an RCS
/// group's name.
pub(super) fn is_person(address: &str) -> bool {
    !address.is_empty() && address != OWN_NUMBER && !is_rcs_group(address)
}

/// Many numbers, to ask whether one of them is the same as another. Each stands behind its end,
/// because only those with the same end can be: so one is not held against all.
#[derive(Debug, Default, Clone)]
pub(super) struct Numbers(pub(super) BTreeSet<(String, String)>);

impl Numbers {
    pub(super) fn all(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(_, who)| who.as_str())
    }

    pub(super) fn add(&mut self, who: &str, most: usize) {
        if self.0.len() < most {
            self.0.insert((keys::number(who), who.into()));
        }
    }

    pub(super) fn has(&self, who: &str) -> bool {
        let first = (keys::number(who), String::new());
        let mut with_this_end = self
            .0
            .range(&first..)
            .take_while(|(end, _)| *end == first.0);
        with_this_end.any(|(_, there)| keys::same_number(there, who))
    }
}

/// The others in a conversation of these people: each once, and not the phone's own numbers.
/// When nobody is left, somebody writes to their own number.
pub(super) fn the_others(all: &[&str], own: &Numbers) -> Vec<String> {
    let all: Vec<&str> = all.iter().copied().filter(|who| is_person(who)).collect();
    let (mut others, mut there) = (Vec::new(), Numbers::default());
    for who in &all {
        if !own.has(who) && !there.has(who) {
            there.add(who, MOST_PIECES);
            others.push(who.to_string());
        }
    }
    if others.is_empty() {
        others.extend(all.first().map(|who| who.to_string()));
    }
    others
}

/// The RCS group that a message's conversation names in place of its people.
fn group_of(m: &Mms) -> Option<String> {
    let mut names: Vec<&str> = m.thread.iter().map(String::as_str).collect();
    names.retain(|who| is_rcs_group(who));
    names.sort_unstable();
    (!names.is_empty()).then(|| names.join(" "))
}

/// The people that the phone listed for a message's conversation.
fn listed(m: &Mms) -> Vec<String> {
    m.thread
        .iter()
        .filter(|who| is_person(who))
        .cloned()
        .collect()
}

/// The others in the conversations of a backup's picture messages where the phone listed nobody,
/// such as an RCS group under its own name. They take a reading of the whole backup first.
#[derive(Debug, Default)]
pub(super) struct People {
    /// The phone's own numbers.
    own: Numbers,
    /// Of each RCS group: the others in it.
    groups: HashMap<String, Vec<String>>,
}

impl People {
    /// The others in the conversation of this message. Those of an RCS group are everybody in
    /// the addresses of its messages but the phone's owner, so that all of them stay in one
    /// conversation: a sent message lists the people, and a received one the owner among them.
    pub(super) fn of(&self, m: &Mms) -> Vec<String> {
        let listed = listed(m);
        if !listed.is_empty() {
            return listed;
        }
        if let Some(others) = group_of(m).and_then(|group| self.groups.get(&group)) {
            return others.clone();
        }
        let all: Vec<String> = m.addrs.iter().map(|a| text(a, "address")).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        the_others(&all, &self.own)
    }
}

/// What the reading of a backup has found so far.
#[derive(Debug, Default)]
pub(super) struct Reading {
    owner: Owner,
    /// Of each RCS group: everybody in the addresses of its messages.
    groups: HashMap<String, Everybody>,
}

/// Each once, in the order in which they came.
#[derive(Debug, Default)]
struct Everybody {
    all: Vec<String>,
    seen: HashSet<String>,
}

impl Reading {
    /// One file of the messages of a backup.
    pub(super) fn file(&mut self, name: &str, file: &mut dyn Read) -> Result<()> {
        if is_ours(name, "sms", "jsonl") {
            for line in read_text(file)?.lines() {
                let row: Row = serde_json::from_str(line)?;
                let who = text(&row, "address");
                if is_person(&who) {
                    self.owner.talks_alone(&who);
                }
            }
        } else if name.starts_with("mms/") && name.ends_with("/message.json") {
            self.message(&serde_json::from_slice(&read_all(file)?)?);
        } else if name == "sims.json" {
            let sims: Value = serde_json::from_slice(&read_all(file)?)?;
            for sim in sims.as_array().into_iter().flatten() {
                let Some(own) = sim["number"].as_str().filter(|n| is_person(n)) else {
                    continue;
                };
                // Android also lists the SIMs that are in the phone no more, in no slot. The
                // number of such a one can be somebody else's by now.
                match sim["sim_id"].as_i64() {
                    Some(0..) => self.owner.is(own),
                    _ => self.owner.may_be(own),
                }
            }
        }
        Ok(())
    }

    fn message(&mut self, m: &Mms) {
        let addresses: Vec<(String, i64)> = m
            .addrs
            .iter()
            .map(|a| (text(a, "address"), number(a, "type")))
            .filter(|(who, _)| !who.is_empty())
            .collect();
        let people: Vec<(&str, i64)> = addresses.iter().map(|(w, k)| (w.as_str(), *k)).collect();
        let listed = listed(m);
        let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
        self.owner
            .message(Some(number(&m.mms, "msg_box")), &listed, &people);
        let Some(group) = group_of(m).filter(|_| listed.is_empty()) else {
            return;
        };
        let group = self.groups.entry(group).or_default();
        for (who, _) in people {
            if is_person(who) && group.all.len() < MOST_PIECES && group.seen.insert(who.into()) {
                group.all.push(who.into());
            }
        }
    }

    pub(super) fn end(self, stop: &StopFlag) -> Result<People> {
        let own = self.owner.numbers(stop)?;
        let mut groups = HashMap::new();
        for (group, everybody) in self.groups {
            stop.look()?;
            let all: Vec<&str> = everybody.all.iter().map(String::as_str).collect();
            groups.insert(group, the_others(&all, &own));
        }
        Ok(People { own, groups })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_rcs_group_is_nobody_and_a_company_is_somebody() {
        assert!(is_rcs_group("abc123@rcs.google.com"));
        for somebody in ["x@bot.rcs.google.com", "+491705551234", "ada@example.com"] {
            assert!(!is_rcs_group(somebody) && is_person(somebody), "{somebody}");
        }
        for nobody in ["abc123@rcs.google.com", OWN_NUMBER, ""] {
            assert!(!is_person(nobody), "{nobody}");
        }
    }
}

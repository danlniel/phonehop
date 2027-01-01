//! What can be backed up or restored, and why not. Computed once here; every face renders it.

use serde::{Deserialize, Serialize};

use crate::model::category::CategoryId;
use crate::model::phone::DeviceInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    NeedsRootHere,
    TargetNotRooted,
    MadeWithoutRoot,
    NotSelectedAtBackup,
    NotYetSupported,
    NeedsPassword,
    MadeWithoutPassword,
    NeedsNewerAndroid,
    /// phonehop 0.2.0 cannot read a manifest with this reason, so only a category it does not
    /// know may have it (`CategoryId::known_to_v020`).
    NotReadable,
    /// The backup has no record of this category. Never written.
    UnknownToItsMaker,
    /// A transfer: the old phone has no root. Never written.
    OldPhoneNotRooted,
    /// A transfer: the new phone has no root. Never written.
    NewPhoneNotRooted,
    /// A transfer: neither phone has root. Never written.
    NeitherPhoneRooted,
    /// A transfer: the new phone's Android is too old for this. Never written.
    NewPhoneTooOld,
    /// adb's shell cannot read this on an older Android. Never written: a manifest says
    /// `NeedsNewerAndroid`.
    NeedsAndroid12,
    /// The same about the old phone: of a transfer, or the one that a backup was made of. Never
    /// written.
    OldPhoneNeedsAndroid12,
    /// A transfer: the same about the new phone. Never written.
    NewPhoneNeedsAndroid12,
    /// A transfer: the same about both. Never written.
    BothPhonesNeedAndroid12,
    /// The backup of an iPhone: Android has no use for what it has here. Never written.
    NotOnAnIphone,
    /// The backup of an iPhone without a password lacks this. Never written.
    NeedsEncryptedIphoneBackup,
    /// Not in this backup of an iPhone. Never written.
    NotInIphoneBackup,
    /// The backup of an iPhone: photos that are only in iCloud. Never written.
    OnlyInIcloud,
    /// The backup of an iPhone: the photos in it are in the Hidden album, and nobody chose those.
    /// Never written.
    OnlyInTheHiddenAlbum,
    /// Files of SMS Backup & Restore: the app keeps nothing else. Never written.
    OnlyMessagesAndCalls,
    /// The same: none of the files has messages. Never written.
    NoFileWithMessages,
    /// The same: none of the files has calls. Never written.
    NoFileWithCalls,
    /// Any other value: a newer phonehop wrote it. Never written.
    #[serde(other)]
    Other,
}

impl Reason {
    pub fn message(self) -> &'static str {
        match self {
            Reason::NeedsRootHere => "Needs a rooted phone",
            Reason::TargetNotRooted => "This phone isn't rooted, so this can't be restored here",
            Reason::MadeWithoutRoot => "Not in this backup (it was made without root)",
            Reason::NotSelectedAtBackup => "Not in this backup",
            Reason::NotYetSupported => "Coming in a later version of phonehop",
            Reason::NeedsPassword => {
                "Contains passwords and logins: set a backup password to include it"
            }
            Reason::MadeWithoutPassword => "Not in this backup (it was made without a password)",
            Reason::NeedsNewerAndroid => "Needs a newer Android version on this phone",
            Reason::NotReadable => "This phone doesn't let phonehop read it",
            Reason::UnknownToItsMaker => {
                "Not in this backup (made by an older phonehop that could not copy it)"
            }
            Reason::Other => "Not in this backup (a newer version of phonehop can say why)",
            Reason::OldPhoneNotRooted => "The old phone isn't rooted, so this can't be moved",
            Reason::NewPhoneNotRooted => "The new phone isn't rooted, so this can't be moved to it",
            Reason::NeitherPhoneRooted => "Needs root on both phones; neither is rooted",
            Reason::NewPhoneTooOld => "Needs Android 11 or newer on the new phone",
            Reason::NeedsAndroid12 => "Needs Android 12 or newer on this phone",
            Reason::OldPhoneNeedsAndroid12 => "The old phone needs Android 12 or newer for this",
            Reason::NewPhoneNeedsAndroid12 => "The new phone needs Android 12 or newer for this",
            Reason::BothPhonesNeedAndroid12 => "Both phones need Android 12 or newer for this",
            Reason::NotOnAnIphone => "An iPhone backup has nothing that Android can use here",
            Reason::NeedsEncryptedIphoneBackup => {
                "Only an encrypted iPhone backup has it: switch on \"Encrypt local backup\" and back up again"
            }
            Reason::NotInIphoneBackup => "Not in this iPhone backup",
            Reason::OnlyInIcloud => "Not in this iPhone backup: the photos are only in iCloud",
            Reason::OnlyInTheHiddenAlbum => {
                "The only photos in this iPhone backup are in the Hidden album, and those come only when you choose them"
            }
            Reason::OnlyMessagesAndCalls => "SMS Backup & Restore keeps only messages and calls",
            Reason::NoFileWithMessages => {
                "None of these files has messages: the app keeps them in a file of their own, such as sms-….xml"
            }
            Reason::NoFileWithCalls => {
                "None of these files has calls: the app keeps them in a file of their own, such as calls-….xml"
            }
        }
    }

    /// Another program made the backup, and this is why it lacks something.
    pub fn is_of_another_source(self) -> bool {
        matches!(
            self,
            Reason::NotOnAnIphone
                | Reason::NeedsEncryptedIphoneBackup
                | Reason::NotInIphoneBackup
                | Reason::OnlyInIcloud
                | Reason::OnlyInTheHiddenAlbum
                | Reason::OnlyMessagesAndCalls
                | Reason::NoFileWithMessages
                | Reason::NoFileWithCalls
        )
    }

    /// Nobody misses these where they come from, so a report does not name them.
    pub fn is_never_missed(self) -> bool {
        matches!(self, Reason::NotOnAnIphone | Reason::OnlyMessagesAndCalls)
    }

    /// phonehop 0.1.0 can parse this value in a manifest's `reason` field.
    pub fn known_to_v010(self) -> bool {
        matches!(
            self,
            Reason::NeedsRootHere
                | Reason::TargetNotRooted
                | Reason::MadeWithoutRoot
                | Reason::NotSelectedAtBackup
                | Reason::NotYetSupported
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum Availability {
    Available,
    Locked(Reason),
    NotInBackup(Reason),
}

impl Availability {
    pub fn is_available(self) -> bool {
        self == Availability::Available
    }
    pub fn reason(self) -> Option<Reason> {
        match self {
            Availability::Available => None,
            Availability::Locked(r) | Availability::NotInBackup(r) => Some(r),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryState {
    pub category: CategoryId,
    pub availability: Availability,
}

/// States on the source phone. `encrypted`: the backup will have a password.
pub fn backup_states(src: &DeviceInfo, encrypted: bool) -> Vec<CategoryState> {
    backup_states_with(src, encrypted, CategoryId::backup_ready)
}

/// What somebody can do about the calls and messages that the Android of the phone that is read
/// keeps from adb. None: it keeps none, or the new phone of a move could not take them.
pub fn another_way(states: &[CategoryState]) -> Option<&'static str> {
    let kept = |s: &CategoryState| {
        let why = s.availability.reason();
        matches!(
            why,
            Some(Reason::NeedsAndroid12 | Reason::OldPhoneNeedsAndroid12)
        )
    };
    let any = states.iter().any(kept);
    any.then_some("The app SMS Backup & Restore can save call history and messages on an old phone, and phonehop reads the app's files.")
}

/// The states once the phone has refused to show what `category` holds.
pub fn not_readable(states: &mut [CategoryState], category: CategoryId) {
    for s in states.iter_mut().filter(|s| s.category == category) {
        s.availability = Availability::Locked(Reason::NotReadable);
    }
}

pub fn backup_states_with(
    src: &DeviceInfo,
    encrypted: bool,
    ready: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let availability = if !ready(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if c.needs_root() && !src.rooted() {
                Availability::Locked(Reason::NeedsRootHere)
            } else if src.sdk < c.backup_min_sdk() {
                Availability::Locked(Reason::NeedsAndroid12)
            } else if c.holds_secrets() && !encrypted {
                Availability::Locked(Reason::NeedsPassword)
            } else {
                Availability::Available
            };
            CategoryState {
                category: c,
                availability,
            }
        })
        .collect()
}

/// What can move from `source` to `target`: what the old phone can give and the new one can
/// take. The lock names the phone that is in the way. Without a kept copy nothing
/// stays on the computer, so no category needs a password.
pub fn transfer_states(source: &DeviceInfo, target: &DeviceInfo) -> Vec<CategoryState> {
    transfer_states_with(source, target, |c| c.backup_ready() && c.restore_ready())
}

pub fn transfer_states_with(
    source: &DeviceInfo,
    target: &DeviceInfo,
    ready: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let old = !c.needs_root() || source.rooted();
            let new = !c.restore_needs_root() || target.rooted();
            let availability = if !ready(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if !old && !new {
                Availability::Locked(Reason::NeitherPhoneRooted)
            } else if !old {
                Availability::Locked(Reason::OldPhoneNotRooted)
            } else if !new {
                Availability::Locked(Reason::NewPhoneNotRooted)
            } else if source.sdk < c.backup_min_sdk() {
                Availability::Locked(match target.sdk < c.restore_min_sdk() {
                    true => Reason::BothPhonesNeedAndroid12,
                    false => Reason::OldPhoneNeedsAndroid12,
                })
            } else if target.sdk < c.restore_min_sdk() {
                Availability::Locked(match c.of_old_android() {
                    true => Reason::NewPhoneNeedsAndroid12,
                    false => Reason::NewPhoneTooOld,
                })
            } else {
                Availability::Available
            };
            CategoryState {
                category: c,
                availability,
            }
        })
        .collect()
}

/// What a backup holds, as far as restore states need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFacts {
    pub contents: Vec<CategoryId>,
    pub made_with_root: bool,
    pub encrypted: bool,
    /// Categories that the phonehop that made it did not have yet.
    pub unknown_to_maker: Vec<CategoryId>,
    /// Categories that the Android of the phone it was made of does not show.
    pub phone_too_old: Vec<CategoryId>,
    /// What the backup of an iPhone lacks, and why. Empty for a backup that phonehop made.
    pub source_lacks: Vec<(CategoryId, Reason)>,
}

pub fn restore_states(facts: &BackupFacts, target: &DeviceInfo) -> Vec<CategoryState> {
    restore_states_with(facts, target, CategoryId::restore_ready)
}

pub fn restore_states_with(
    facts: &BackupFacts,
    target: &DeviceInfo,
    ready: impl Fn(CategoryId) -> bool,
) -> Vec<CategoryState> {
    CategoryId::ALL
        .into_iter()
        .map(|c| {
            let lacks = facts.source_lacks.iter().find(|(l, _)| *l == c);
            let availability = if let Some((_, why)) = lacks {
                Availability::NotInBackup(*why)
            } else if !ready(c) {
                Availability::Locked(Reason::NotYetSupported)
            } else if !facts.contents.contains(&c) {
                if facts.unknown_to_maker.contains(&c) {
                    Availability::NotInBackup(Reason::UnknownToItsMaker)
                } else if facts.phone_too_old.contains(&c) {
                    Availability::NotInBackup(Reason::OldPhoneNeedsAndroid12)
                } else if c.needs_root() && !facts.made_with_root {
                    Availability::NotInBackup(Reason::MadeWithoutRoot)
                } else if c.holds_secrets() && !facts.encrypted {
                    Availability::NotInBackup(Reason::MadeWithoutPassword)
                } else {
                    Availability::NotInBackup(Reason::NotSelectedAtBackup)
                }
            } else if c.restore_needs_root() && !target.rooted() {
                Availability::Locked(Reason::TargetNotRooted)
            } else if target.sdk < c.restore_min_sdk() {
                Availability::Locked(match c.of_old_android() {
                    true => Reason::NeedsAndroid12,
                    false => Reason::NeedsNewerAndroid,
                })
            } else {
                Availability::Available
            };
            CategoryState {
                category: c,
                availability,
            }
        })
        .collect()
}

/// One item inside a category: an app, for Apps, App permissions and App data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemState {
    pub category: CategoryId,
    pub item: String,
    pub availability: Availability,
    /// The one-line reason with numbers, when the plain reason is not enough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The Android version users know for an SDK level.
pub fn android_release(sdk: u32) -> &'static str {
    match sdk {
        0..=27 => "8 or older",
        28 => "9",
        29 => "10",
        30 => "11",
        31 | 32 => "12",
        33 => "13",
        34 => "14",
        35 => "15",
        36 => "16",
        37 => "17",
        _ => "a newer version",
    }
}

/// An app can only be installed on a phone at least as new as its `minSdk`.
pub fn app_restore_state(
    category: CategoryId,
    package: &str,
    min_sdk: u32,
    target: &DeviceInfo,
) -> ItemState {
    let (availability, detail) = if min_sdk > target.sdk {
        let detail = match min_sdk {
            28..=37 => format!(
                "needs Android {}+, this phone has {}",
                android_release(min_sdk),
                target.android_release
            ),
            _ => format!(
                "needs a newer Android than this phone's {}",
                target.android_release
            ),
        };
        (
            Availability::Locked(Reason::NeedsNewerAndroid),
            Some(detail),
        )
    } else {
        (Availability::Available, None)
    };
    ItemState {
        category,
        item: package.to_string(),
        availability,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::phone::{DeviceInfo, RootMode};

    fn phone(root: RootMode, sdk: u32, release: &str) -> DeviceInfo {
        DeviceInfo {
            serial: "S".into(),
            model: "M".into(),
            manufacturer: "X".into(),
            android_release: release.into(),
            sdk,
            abi: "arm64-v8a".into(),
            root,
        }
    }

    fn p14(root: RootMode) -> DeviceInfo {
        phone(root, 34, "14")
    }

    fn state(v: &[CategoryState], c: CategoryId) -> Availability {
        v.iter().find(|s| s.category == c).unwrap().availability
    }

    fn facts(contents: &[CategoryId], root: bool, encrypted: bool) -> BackupFacts {
        BackupFacts {
            contents: contents.to_vec(),
            made_with_root: root,
            encrypted,
            unknown_to_maker: Vec::new(),
            phone_too_old: Vec::new(),
            source_lacks: Vec::new(),
        }
    }

    const ALL_READY: fn(CategoryId) -> bool = |_| true;

    /// What can move is what the old phone gives and the new one takes; the lock names the
    /// phone in the way.
    #[test]
    fn transfer_states_name_the_phone_in_the_way() {
        let rooted = p14(RootMode::Su);
        let plain = p14(RootMode::None);
        let android10 = phone(RootMode::Su, 29, "10");
        let s = transfer_states(&plain, &plain);
        for c in [
            CategoryId::Photos,
            CategoryId::Files,
            CategoryId::AppMedia,
            CategoryId::Apps,
            CategoryId::Permissions,
        ] {
            assert_eq!(state(&s, c), Availability::Available, "{c:?}");
        }
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::NeitherPhoneRooted)
        );
        for c in CategoryId::PHONE_DATA {
            assert_eq!(state(&s, c), Availability::Available, "{c:?}");
        }
        let s = transfer_states(&plain, &rooted);
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::OldPhoneNotRooted)
        );
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::Locked(Reason::OldPhoneNotRooted)
        );
        let s = transfer_states(&rooted, &plain);
        assert_eq!(
            state(&s, CategoryId::DeviceId),
            Availability::Locked(Reason::NewPhoneNotRooted)
        );
        assert_eq!(state(&s, CategoryId::Wifi), Availability::Available);
        let s = transfer_states(&rooted, &android10);
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::Locked(Reason::NewPhoneTooOld)
        );
        assert_eq!(state(&s, CategoryId::AppData), Availability::Available);
        assert!(Reason::NewPhoneTooOld.message().contains("Android 11"));
    }

    #[test]
    fn non_root_backup_locks_root_categories_but_shows_them() {
        let s = backup_states_with(&p14(RootMode::None), true, ALL_READY);
        assert_eq!(s.len(), CategoryId::ALL.len());
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
        assert_eq!(state(&s, CategoryId::Apps), Availability::Available);
        for c in [CategoryId::AppData, CategoryId::Wifi, CategoryId::DeviceId] {
            assert_eq!(
                state(&s, c),
                Availability::Locked(Reason::NeedsRootHere),
                "{c:?}"
            );
        }
        let s = backup_states_with(&p14(RootMode::Su), true, ALL_READY);
        assert_eq!(state(&s, CategoryId::AppData), Availability::Available);
    }

    #[test]
    fn a_backup_without_password_holds_no_secrets() {
        let s = backup_states_with(&p14(RootMode::Adbd), false, ALL_READY);
        for c in [CategoryId::AppData, CategoryId::Wifi, CategoryId::DeviceId] {
            assert_eq!(
                state(&s, c),
                Availability::Locked(Reason::NeedsPassword),
                "{c:?}"
            );
        }
        assert_eq!(state(&s, CategoryId::Apps), Availability::Available);
        assert_eq!(state(&s, CategoryId::Permissions), Availability::Available);
        // Root comes first: the password would not help a phone without root.
        let s = backup_states_with(&p14(RootMode::None), false, ALL_READY);
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::NeedsRootHere)
        );
    }

    #[test]
    fn restore_root_data_to_unrooted_phone_is_locked() {
        let f = facts(
            &[
                CategoryId::Photos,
                CategoryId::AppData,
                CategoryId::DeviceId,
            ],
            true,
            true,
        );
        let s = restore_states_with(&f, &p14(RootMode::None), ALL_READY);
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::Locked(Reason::TargetNotRooted)
        );
        assert_eq!(
            state(&s, CategoryId::DeviceId),
            Availability::Locked(Reason::TargetNotRooted)
        );
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
    }

    #[test]
    fn wifi_restore_needs_android_11_not_root() {
        let f = facts(&[CategoryId::Wifi], true, true);
        let s = restore_states_with(&f, &phone(RootMode::None, 30, "11"), ALL_READY);
        assert_eq!(state(&s, CategoryId::Wifi), Availability::Available);
        let s = restore_states_with(&f, &phone(RootMode::Su, 29, "10"), ALL_READY);
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::Locked(Reason::NeedsNewerAndroid)
        );
    }

    /// adb's shell may read messages from Android 10 and the call history from 12 (0.4). The words
    /// are the user's choice, also for messages on 9.
    #[test]
    fn calls_and_messages_need_a_newer_android() {
        let locked = Availability::Locked(Reason::NeedsAndroid12);
        let ok = Availability::Available;
        for (sdk, calls, messages) in [
            (28, locked, locked),
            (29, locked, ok),
            (30, locked, ok),
            (31, ok, ok),
        ] {
            let dev = phone(RootMode::Su, sdk, "x");
            let s = backup_states_with(&dev, true, ALL_READY);
            assert_eq!(state(&s, CategoryId::Calls), calls, "{sdk}");
            assert_eq!(state(&s, CategoryId::Messages), messages, "{sdk}");
            assert_eq!(state(&s, CategoryId::Contacts), ok, "{sdk}");
            assert_eq!(state(&s, CategoryId::Calendar), ok, "{sdk}");
            let all = facts(&CategoryId::ALL, true, true);
            let s = restore_states_with(&all, &dev, ALL_READY);
            assert_eq!(state(&s, CategoryId::Calls), calls, "{sdk}");
            assert_eq!(state(&s, CategoryId::Messages), messages, "{sdk}");
        }
        // Wi-Fi keeps its own words.
        let all = facts(&CategoryId::ALL, true, true);
        let s = restore_states_with(&all, &phone(RootMode::None, 29, "10"), ALL_READY);
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::Locked(Reason::NeedsNewerAndroid)
        );
    }

    #[test]
    fn a_move_names_the_phone_that_is_too_old_for_calls() {
        let old = phone(RootMode::None, 30, "11");
        let new = phone(RootMode::None, 34, "14");
        let calls = |a: &DeviceInfo, b: &DeviceInfo| {
            state(&transfer_states_with(a, b, ALL_READY), CategoryId::Calls)
        };
        assert_eq!(
            calls(&old, &new),
            Availability::Locked(Reason::OldPhoneNeedsAndroid12)
        );
        assert_eq!(
            calls(&new, &old),
            Availability::Locked(Reason::NewPhoneNeedsAndroid12)
        );
        assert_eq!(
            calls(&old, &old),
            Availability::Locked(Reason::BothPhonesNeedAndroid12)
        );
        assert_eq!(calls(&new, &new), Availability::Available);
    }

    /// adb gets no calls from Android 9 to 11, and no messages from 9. An app on the phone does.
    #[test]
    fn another_way_for_what_an_old_android_keeps() {
        let of = |sdk, release| phone(RootMode::None, sdk, release);
        let (old, new) = (of(30, "11"), of(34, "14"));
        for (sdk, release, kept) in [(28, "9", true), (30, "11", true), (31, "12", false)] {
            let way = another_way(&backup_states(&of(sdk, release), true));
            assert_eq!(way.is_some(), kept, "{sdk}");
            assert!(way.is_none_or(|w| w.contains("SMS Backup & Restore")));
        }
        // In a move it helps only where the new phone can take what the app saves: messages from
        // Android 10 on, calls from 12.
        let (nine, ten) = (of(28, "9"), of(29, "10"));
        for (from, to, helps) in [
            (&old, &new, true),
            (&nine, &new, true),
            (&nine, &ten, true),
            (&new, &old, false),
            (&old, &old, false),
            (&ten, &old, false),
            (&nine, &nine, false),
        ] {
            let way = another_way(&transfer_states(from, to));
            assert_eq!(
                way.is_some(),
                helps,
                "{} to {}",
                from.android_release,
                to.android_release
            );
        }
    }

    #[test]
    fn restore_reasons_for_missing_categories() {
        let s = restore_states_with(
            &facts(&[CategoryId::Photos], false, true),
            &p14(RootMode::Adbd),
            ALL_READY,
        );
        assert_eq!(
            state(&s, CategoryId::AppData),
            Availability::NotInBackup(Reason::MadeWithoutRoot)
        );
        assert_eq!(
            state(&s, CategoryId::Contacts),
            Availability::NotInBackup(Reason::NotSelectedAtBackup)
        );
        let s = restore_states_with(
            &facts(&[CategoryId::Photos], true, false),
            &p14(RootMode::Adbd),
            ALL_READY,
        );
        assert_eq!(
            state(&s, CategoryId::Wifi),
            Availability::NotInBackup(Reason::MadeWithoutPassword)
        );
    }

    #[test]
    fn categories_this_build_cannot_handle_say_so() {
        let photos_only = |c| c == CategoryId::Photos;
        let phone = p14(RootMode::Su);
        let later = Availability::Locked(Reason::NotYetSupported);
        let s = backup_states_with(&phone, true, photos_only);
        assert_eq!(state(&s, CategoryId::Photos), Availability::Available);
        assert_eq!(state(&s, CategoryId::Contacts), later);
        let contacts = facts(&[CategoryId::Contacts], true, true);
        let s = restore_states_with(&contacts, &phone, photos_only);
        assert_eq!(state(&s, CategoryId::Contacts), later);
        let s = transfer_states_with(&phone, &phone, photos_only);
        assert_eq!(state(&s, CategoryId::Contacts), later);
    }

    /// Everything that has a name here can be copied, so nothing says "in a later version".
    #[test]
    fn this_build_can_handle_every_category() {
        let phone = p14(RootMode::Su);
        let all = facts(&CategoryId::ALL, true, true);
        for states in [
            backup_states(&phone, true),
            restore_states(&all, &phone),
            transfer_states(&phone, &phone),
        ] {
            assert!(states.iter().all(|s| s.availability.is_available()));
        }
    }

    /// The backup knows why it has no calls, and says so on the new phone.
    #[test]
    fn a_backup_of_an_old_android_says_what_it_lacks() {
        let mut f = facts(&[CategoryId::Contacts], false, true);
        f.phone_too_old = vec![CategoryId::Calls];
        let s = restore_states(&f, &p14(RootMode::None));
        let why = |c| state(&s, c).reason();
        assert_eq!(why(CategoryId::Calls), Some(Reason::OldPhoneNeedsAndroid12));
        assert_eq!(why(CategoryId::Messages), Some(Reason::NotSelectedAtBackup));
    }

    /// The backup of an iPhone gives its own reason, before any about root or passwords.
    #[test]
    fn an_iphone_says_what_it_lacks() {
        let mut f = facts(&[CategoryId::Contacts], false, false);
        f.source_lacks = vec![
            (CategoryId::Calls, Reason::NeedsEncryptedIphoneBackup),
            (CategoryId::AppData, Reason::NotOnAnIphone),
            (CategoryId::Wifi, Reason::NotOnAnIphone),
        ];
        let s = restore_states(&f, &p14(RootMode::None));
        let state = |c| state(&s, c);
        assert_eq!(state(CategoryId::Contacts), Availability::Available);
        for (c, why) in &f.source_lacks {
            assert_eq!(state(*c), Availability::NotInBackup(*why));
            assert!(why.is_of_another_source() && !why.known_to_v010());
        }
    }

    #[test]
    fn device_id_is_only_picked_on_purpose() {
        assert!(!CategoryId::DeviceId.default_selected());
        assert!(
            CategoryId::ALL
                .iter()
                .filter(|c| **c != CategoryId::DeviceId)
                .all(|c| c.default_selected())
        );
        assert!(CategoryId::Apps.per_app() && CategoryId::AppData.per_app());
        assert!(CategoryId::AppMedia.per_app());
        assert!(!CategoryId::Wifi.per_app());
    }

    #[test]
    fn an_app_for_a_newer_android_is_locked_with_numbers() {
        let target = phone(RootMode::None, 30, "11");
        let s = app_restore_state(CategoryId::Apps, "com.example.chat", 31, &target);
        assert_eq!(
            s.availability,
            Availability::Locked(Reason::NeedsNewerAndroid)
        );
        assert_eq!(
            s.detail.as_deref(),
            Some("needs Android 12+, this phone has 11")
        );
        let s = app_restore_state(CategoryId::Apps, "com.example.chat", 28, &target);
        assert_eq!(s.availability, Availability::Available);
        assert_eq!(s.detail, None);
    }

    #[test]
    fn only_1a_reasons_are_known_to_v010() {
        for r in [
            Reason::NeedsRootHere,
            Reason::TargetNotRooted,
            Reason::MadeWithoutRoot,
            Reason::NotSelectedAtBackup,
            Reason::NotYetSupported,
        ] {
            assert!(r.known_to_v010());
        }
        for r in [
            Reason::NeedsPassword,
            Reason::MadeWithoutPassword,
            Reason::NeedsNewerAndroid,
            Reason::NotReadable,
            Reason::UnknownToItsMaker,
            Reason::NeedsAndroid12,
        ] {
            assert!(!r.known_to_v010());
        }
    }

    #[test]
    fn json_shape() {
        let v = serde_json::to_string(&CategoryState {
            category: CategoryId::AppData,
            availability: Availability::Locked(Reason::NeedsPassword),
        })
        .unwrap();
        assert_eq!(
            v,
            r#"{"category":"appdata","availability":{"state":"locked","reason":"needs_password"}}"#
        );
        assert_eq!(
            serde_json::to_string(&Availability::Available).unwrap(),
            r#"{"state":"available"}"#
        );
    }

    /// An app for an Android newer than phonehop knows, on an Android 16 phone.
    #[test]
    fn an_app_for_a_newer_android_says_so_in_words() {
        let state = app_restore_state(
            CategoryId::Apps,
            "a.b",
            38,
            &phone(RootMode::None, 36, "16"),
        );
        let detail = state.detail.unwrap();
        assert_eq!(detail, "needs a newer Android than this phone's 16");
        let state = app_restore_state(CategoryId::Apps, "a.b", 35, &p14(RootMode::None));
        assert_eq!(
            state.detail.unwrap(),
            "needs Android 15+, this phone has 14"
        );
    }
}

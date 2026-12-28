//! Android's upper half (the framework): start it again and wait until it is usable. And
//! wait until a phone that restarted can be used.

use std::time::{Duration, Instant};

use crate::device::cmd::Cmd;
use crate::device::parse::parse_ls;
use crate::device::root_shell::run_root;
use crate::device::{Device, STORAGE_ROOT};
use crate::model::phone::RootMode;
use crate::{Error, Result};

/// How long the Android framework may take to come back after `start` (real phones are
/// much slower than emulators).
pub const FRAMEWORK_TIMEOUT: Duration = Duration::from_secs(180);

/// How long to let the phone settle before stopping its framework. The package manager
/// writes what just changed some seconds later (package restrictions 10 s after a change;
/// a grant was still lost ~3 s after `pm grant` on API 31), and `stop` loses what it
/// holds only in memory. There is no shell command that writes it now.
pub const SETTLE_BEFORE_STOP: Duration = Duration::from_secs(15);

/// Why a phone that answers adb is of no use yet, in the order of a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Blocker {
    /// While Android starts, adb can lose the phone once more.
    Gone,
    Starting,
    /// It does not say whether it is locked. To take that for a yes would be wrong for a
    /// locked phone, whose storage looks empty.
    Unclear,
    /// Nobody has entered the PIN since the restart, so photos and app data are encrypted. To
    /// adb the shared storage looks like an empty folder then.
    Locked,
    /// The PIN was right, but the files are not there yet.
    Unlocking,
    /// Android says that it is unlocked, but its shared storage cannot be listed: it has
    /// stopped, for a moment or because the phone is about to restart.
    NoStorage,
    /// Root through adb ends with a restart.
    NoRoot,
}

/// A phone that can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usable {
    /// Root was asked for, and did not come back.
    pub lacks_root: bool,
    /// It was not ready at once.
    pub waited: bool,
    /// It never said whether it is locked, but its storage shows the user's folders.
    pub lock_unclear: bool,
}

/// What to tell the user about such a phone.
/// What phonehop says about `phone` ("the phone", "the old phone") when the phone does not say
/// whether it is locked, and phonehop goes by its storage.
pub fn lock_unclear(phone: &str) -> String {
    format!(
        "phonehop could not read {phone}'s lock state, so it goes by {phone}'s storage: the user's folders are there, so {phone} is unlocked"
    )
}

/// What to do about a phone that adb has lost. phonehop cannot tell a restart from a pulled
/// cable, so this fits both. With Android's USB Protection a locked phone makes no new USB
/// connection, so it has to be unlocked, too.
pub const LOST_PHONE: &str = "If the phone is restarting, leave the cable in. If the cable is out, plug it back in. Then unlock the phone: a locked phone may not connect again.";

/// What becomes of the connection during a step that itself waits for a lost phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    Lost,
    Back,
}

/// What Android says about the user of the phone. `ls` cannot tell a locked phone from an
/// empty one (Android 17 emulator, 2026-12-23: exit 0 and no names until the PIN is entered;
/// all names are there once this says RUNNING_UNLOCKED).
fn user_state() -> Cmd {
    Cmd::new("am").args(["get-started-user-state", "0"])
}

fn list_storage() -> Cmd {
    Cmd::new("ls").args(["-1a", STORAGE_ROOT])
}

/// Whether the shared storage shows the user's folders, as only an unlocked phone does.
/// Android makes `Android` itself, so one more must be there. A phone without `Android` counts as
/// locked here: better to stop than to take a locked phone for an unlocked one.
fn shows_user_folders(dev: &dyn Device) -> Result<bool> {
    let ls = dev.run(&list_storage())?;
    let names = parse_ls(&ls.text()).unwrap_or_default();
    Ok(ls.code == 0 && names.len() > 1 && names.iter().any(|n| n == "Android"))
}

/// Whether the shared storage can be listed at all.
fn storage_answers(dev: &dyn Device) -> Result<bool> {
    let ls = dev.run(&list_storage())?;
    if ls.code == 0 && parse_ls(&ls.text()).is_none() {
        return Err(Error::DeviceGone(dev.info().serial.clone())); // a lost answer
    }
    Ok(ls.code == 0)
}

/// `by_storage`: when the phone does not say whether it is locked, its storage does.
fn blocker(dev: &dyn Device, with_root: bool, by_storage: bool) -> Result<Option<Blocker>> {
    let boot = dev.run(&Cmd::new("getprop").arg("sys.boot_completed"))?;
    if boot.text().trim() != "1" {
        return Ok(Some(Blocker::Starting));
    }
    let user = dev.run(&user_state())?;
    match user.text().trim() {
        "RUNNING_LOCKED" => return Ok(Some(Blocker::Locked)),
        "RUNNING_UNLOCKING" => return Ok(Some(Blocker::Unlocking)),
        "BOOTING" | "STOPPING" | "SHUTDOWN" => return Ok(Some(Blocker::Starting)),
        text if text.starts_with("User is not started")
            || user.stderr.contains("Can't find service") =>
        {
            return Ok(Some(Blocker::Starting));
        }
        "RUNNING_UNLOCKED" => {}
        _ if by_storage && shows_user_folders(dev)? => {}
        // Its service was busy, the answer was lost or never came, or the maker of the phone
        // changed it: ask again.
        _ => return Ok(Some(Blocker::Unclear)),
    }
    if !storage_answers(dev)? {
        return Ok(Some(Blocker::NoStorage));
    }
    if with_root && !dev.root_answers(dev.info().root)? {
        return Ok(Some(Blocker::NoRoot));
    }
    Ok(None)
}

impl Blocker {
    /// A phone without a PIN is locked for a moment, too, and one odd answer means nothing: no
    /// reason to bother the user.
    fn may_pass_at_once(self) -> bool {
        matches!(
            self,
            Blocker::Unclear | Blocker::Locked | Blocker::Unlocking | Blocker::NoStorage
        )
    }

    /// What to tell the user while phonehop waits for `phone` ("phone", "old phone").
    fn waiting(self, root: RootMode, timeout: Duration, phone: &str) -> String {
        let what = match self {
            Blocker::Gone => format!("The {phone} does not answer. {LOST_PHONE}"),
            Blocker::Starting => format!("The {phone} is still starting."),
            Blocker::Unclear => format!(
                "The {phone} does not say whether it is unlocked. Look at its screen, and unlock it if it is locked."
            ),
            Blocker::Locked => format!(
                "The {phone} was restarted and is locked. Unlock it with its PIN, pattern or password: until then nobody can read its files."
            ),
            Blocker::Unlocking => format!("The {phone} is unlocked and gets its files ready."),
            Blocker::NoStorage => format!("The {phone}'s storage does not answer."),
            Blocker::NoRoot if root == RootMode::Adbd => format!(
                "The {phone} was restarted, and adb has no root access any more. Run `adb root`."
            ),
            Blocker::NoRoot => format!(
                "The {phone} does not give root access any more. Look at its screen, or at its root app, and allow it."
            ),
        };
        format!("{what} Waiting up to {} seconds.", timeout.as_secs())
    }

    /// The error when the time is up. None: without root a job can still do a part of its work.
    fn error(self, serial: &str, phone: &str) -> Option<Error> {
        let what = match self {
            Blocker::Gone => return Some(Error::DeviceGone(serial.into())),
            Blocker::NoRoot => return None,
            Blocker::Starting => {
                format!("the {phone} has not finished starting: wait until it has")
            }
            Blocker::Unclear => format!(
                "the {phone} does not say whether it is unlocked: unlock it, or restart it and unlock it"
            ),
            Blocker::Locked => format!(
                "the {phone} is locked since it was restarted, so its files cannot be read: unlock it"
            ),
            Blocker::Unlocking => {
                format!("the {phone} was unlocked, but its files are not ready: wait a moment")
            }
            Blocker::NoStorage => {
                format!("the {phone}'s storage does not answer: restart the {phone}")
            }
        };
        Some(Error::PhoneNotReady(format!("{what}, then run this again")))
    }
}

/// So often a phone may fall back while phonehop waits for it, and still gets new time. A
/// phone that only restarts must not keep a job waiting for ever. One restart can be three of
/// these: Android stops, then adb, and adb once more while Android starts.
const MAX_SETBACKS: u32 = 10;

/// Waits until the phone has started, its user has unlocked it once and, if asked for, root
/// answers. A phone that was only unplugged is ready at once. Every stage gets `timeout`, and
/// when the phone restarts during the wait, it gets that again. `waiting` is called at most
/// once for each stage of a start. `by_storage`: the phone is known not to say whether it
/// is locked (`Usable::lock_unclear` of an earlier wait), so its storage says it at once.
/// `phone` names it in what is said: "phone", or in a move "old phone" or "new phone".
pub fn wait_until_usable(
    dev: &dyn Device,
    phone: &str,
    with_root: bool,
    by_storage: bool,
    timeout: Duration,
    waiting: &mut dyn FnMut(String),
) -> Result<Usable> {
    let mut deadline = Instant::now() + timeout;
    // The furthest stage since the phone started.
    let mut stage: Option<Blocker> = None;
    // What the user knows.
    let mut told: Vec<Blocker> = Vec::new();
    let mut setbacks = 0;
    // Only after the phone had its time to say it. Looked at again each time: while phonehop
    // waits for root, the phone may restart.
    let mut by_storage = by_storage;
    loop {
        let found = match blocker(dev, with_root, by_storage) {
            Ok(None) => {
                return Ok(Usable {
                    lacks_root: false,
                    waited: stage.is_some(),
                    lock_unclear: by_storage,
                });
            }
            Ok(Some(found)) => found,
            Err(Error::DeviceGone(_)) => Blocker::Gone,
            Err(e) => return Err(e),
        };
        // Only a restart leads back, but one odd answer about the lock means nothing.
        let fell_back = stage.is_some_and(|before| found < before)
            && found != Blocker::Unclear
            && setbacks < MAX_SETBACKS;
        if fell_back {
            setbacks += 1;
            // While Android starts, adb comes and goes: nothing new to say. But a phone that
            // was unlocked, or could have been, has to be unlocked again.
            if stage > Some(Blocker::Starting) {
                told.clear();
            }
        }
        let is_new = fell_back || stage.is_none_or(|before| found > before);
        if is_new {
            stage = Some(found);
            deadline = Instant::now() + timeout;
        }
        let is_told = told.contains(&found);
        if stage == Some(found) && !is_told && !(is_new && found.may_pass_at_once()) {
            told.push(found);
            waiting(found.waiting(dev.info().root, timeout, phone));
        }
        if !is_new && Instant::now() >= deadline {
            if found == Blocker::Unclear && !by_storage {
                by_storage = true;
                continue;
            }
            return match found.error(&dev.info().serial, phone) {
                Some(e) => Err(e),
                None => Ok(Usable {
                    lacks_root: true,
                    waited: true,
                    lock_unclear: by_storage,
                }),
            };
        }
        let pause = (timeout / 100).clamp(Duration::from_millis(1), Duration::from_secs(1));
        std::thread::sleep(pause);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    Unlocked,
    /// Locked since its restart, or its storage is as empty as if it was.
    Locked,
    /// The phone does not say it. Its storage shows the user's folders (`lock_unclear`).
    Unclear,
}

/// The lock state right now, without a wait. A phone that is still starting cannot be looked
/// at: an error.
pub fn lock_state(dev: &dyn Device) -> Result<LockState> {
    match blocker(dev, false, false)? {
        None => Ok(LockState::Unlocked),
        Some(Blocker::Unclear) if shows_user_folders(dev)? => Ok(LockState::Unclear),
        Some(Blocker::Unclear | Blocker::Locked | Blocker::Unlocking) => Ok(LockState::Locked),
        Some(other) => {
            let error = other.error(&dev.info().serial, "phone");
            error.map_or(Ok(LockState::Unlocked), Err)
        }
    }
}

/// Can the phone's files be read right now? One look, after a command that failed: a phone
/// that restarts stops its storage first and adb last.
pub fn is_usable(dev: &dyn Device) -> Result<bool> {
    match lock_state(dev) {
        Ok(state) => Ok(state != LockState::Locked),
        Err(Error::DeviceGone(_) | Error::PhoneNotReady(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// How long to wait for the media of a phone that has just started.
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(20);

/// Whether the phone has no shared storage for its media yet. Only a clear no: a phone may
/// answer this in its own way.
fn lacks_media(dev: &dyn Device) -> Result<bool> {
    let out = dev.run(&Cmd::new("content").args([
        "query",
        "--uri",
        "content://media/external_primary/file",
        "--projection",
        "_id",
        "--where",
        "_id=0",
    ]))?;
    // `content` prints an exception and still ends with 0.
    let text = out.text();
    Ok([text.as_ref(), out.stderr.as_str()].iter().any(|said| {
        said.contains("IllegalArgumentException: Volume ")
            || said.contains("Could not find provider")
    }))
}

/// Can files go to the shared storage now? Ask right before they do, when the phone was not
/// looked at for a while. It may have restarted: a `tar` that it refuses at first can end
/// minutes later, when nothing tells of the restart any more. Ok(false): it is not usable.
///
/// Android 17 says that it is unlocked and lists its storage, but refuses every new file for
/// 1 to 1.5 seconds more ("Operation not permitted", emulator, 2026-12-23). From Android 11
/// on, the storage depends on the media provider, so that is asked. After `timeout` the files
/// go anyway: then the copy itself shows whether the phone takes them.
pub fn takes_files(dev: &dyn Device, timeout: Duration) -> Result<bool> {
    if !is_usable(dev)? {
        return Ok(false);
    }
    let deadline = Instant::now() + timeout;
    while dev.info().sdk >= 30 && lacks_media(dev)? && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200).min(timeout));
    }
    Ok(true)
}

/// Waits until `sys.boot_completed` is 1, the package manager answers and the settings
/// provider is installed (after `stop` the property stays 1, so the services are what
/// tell). The package manager answers a moment before settings do; until then
/// `dumpsys package` prints only an exception and settings cannot be put back.
pub fn wait_for_framework(dev: &dyn Device, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let settings = Cmd::new("settings").args(["get", "global", "device_provisioned"]);
    loop {
        let booted = dev
            .run(&Cmd::new("getprop").arg("sys.boot_completed"))?
            .text()
            .trim()
            == "1";
        if booted
            && dev.run(&Cmd::new("pm").args(["path", "android"]))?.code == 0
            && dev.run(&settings)?.code == 0
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Phone(format!(
                "the phone's Android framework did not come back within {} seconds; restart the phone",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(200).min(timeout));
    }
}

/// The device IDs, which the settings provider writes from memory while Android runs. The
/// new file waits next to the old one; the journal removes one that was left there.
pub const SSAID_PATH: &str = "/data/system/users/0/settings_ssaid.xml";
pub const SSAID_NEW: &str = "/data/system/users/0/settings_ssaid.xml.phonehop-new";

/// Moves file 1 over file 2 while Android is stopped. All in one command, so that a pulled
/// cable or a refused root cannot leave the phone with a black screen: without adb the phone
/// still finishes it (Android 17 emulator, 2026-12-23; without the `trap` it did not).
pub const SWAP_SCRIPT: &str = "trap '' HUP PIPE; echo @stopping; stop; r=$?; i=0; while [ $r = 0 ] && pidof system_server >/dev/null; do i=$((i+1)); if [ $i -gt 10 ]; then echo 'Android did not stop' >&2; r=75; else sleep 1; fi; done; if [ $r = 0 ]; then mv \"$1\" \"$2\"; r=$?; fi; start && echo @started; exit $r";

pub fn swap_cmd(from: &str, to: &str) -> Cmd {
    Cmd::new("sh")
        .args(["-c", SWAP_SCRIPT, "sh", from, to])
        .root()
}

#[derive(Debug)]
pub enum Swap {
    /// Android runs. Ok: the file is in its place.
    Finished(Result<()>),
    /// The phone was lost, or its answer: Android may be stopped.
    Unknown,
}

pub fn swap_while_stopped(dev: &dyn Device, from: &str, to: &str) -> Swap {
    let cmd = swap_cmd(from, to);
    let Ok(out) = dev.run(&cmd) else {
        return Swap::Unknown;
    };
    let text = out.text();
    // Refused before it began, or finished. A phone that refuses says why. adb can lose the
    // phone without a word, and end with 255 or, if it is older, with 0.
    let refused = out.code > 0 && !text.contains("@stopping") && !out.stderr.trim().is_empty();
    if refused || text.contains("@started") {
        // The command is long, and says nothing to the user.
        let why = out.stderr.lines().next().unwrap_or("no reason given");
        return Swap::Finished(match out.code {
            0 => Ok(()),
            code => Err(Error::Phone(format!(
                "the new file could not be put in place: {why} (exit code {code})"
            ))),
        });
    }
    Swap::Unknown
}

/// Starts the framework, also when the cable was pulled meanwhile: a phone left without it
/// shows a black screen. Starting one that runs changes nothing. `tell` is called before and
/// after the wait for a lost phone.
pub fn start_framework(
    dev: &dyn Device,
    reconnect: Duration,
    tell: &mut dyn FnMut(Connection),
) -> Result<()> {
    run_root(dev, &["start"]).or_else(|e| {
        let lost = matches!(e, Error::DeviceGone(_));
        if lost {
            tell(Connection::Lost);
        }
        dev.wait_until_back(reconnect)?;
        if lost {
            tell(Connection::Back);
        }
        run_root(dev, &["start"])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_phone::FakeDevice;
    use crate::model::phone::RootMode;

    /// After `start` the package manager answers a moment before the settings provider is
    /// installed; until then `dumpsys package` prints only an exception and settings
    /// cannot be read or put back (API 37 emulator, 2026-12-22; much longer on CI).
    #[test]
    fn the_framework_is_back_only_when_settings_answer_too() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.settings_late_after_start(3);
        dev.run(&Cmd::new("stop").root()).unwrap();
        dev.run(&Cmd::new("start").root()).unwrap();
        wait_for_framework(&dev, Duration::from_secs(5)).unwrap();
        let get = Cmd::new("settings").args(["get", "global", "device_provisioned"]);
        assert_eq!(dev.run(&get).unwrap().code, 0, "{:?}", dev.log());
    }

    #[test]
    fn a_framework_that_does_not_come_back_is_an_error() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.run(&Cmd::new("stop").root()).unwrap();
        let err = wait_for_framework(&dev, Duration::from_millis(50))
            .unwrap_err()
            .to_string();
        assert!(err.contains("restart the phone"), "{err}");
    }

    fn waits(dev: &FakeDevice, timeout: Duration) -> (Result<Usable>, Vec<String>) {
        let mut said = Vec::new();
        let result = wait_until_usable(dev, "phone", false, false, timeout, &mut |w| said.push(w));
        (result, said)
    }

    #[test]
    fn a_phone_without_a_pin_is_not_called_locked() {
        let dev = FakeDevice::android(34);
        dev.unlocks_itself_after(1);
        let (result, said) = waits(&dev, Duration::from_secs(5));
        let ready = Usable {
            lacks_root: false,
            waited: true,
            lock_unclear: false,
        };
        assert_eq!((result.unwrap(), said), (ready, vec![]));
    }

    /// The user enters the PIN near the end of the wait, and unlocking takes its time.
    #[test]
    fn a_pin_that_was_just_entered_is_waited_for() {
        let dev = FakeDevice::android(34);
        dev.lock();
        dev.unlocks_slowly(u32::MAX);
        let user = dev.clone();
        let user = std::thread::spawn(move || {
            // Each of the two takes less than the wait, both together take longer.
            std::thread::sleep(Duration::from_millis(2_400));
            user.unlock();
            std::thread::sleep(Duration::from_millis(2_400));
            user.unlocks_slowly(0);
        });
        let (result, said) = waits(&dev, Duration::from_secs(4));
        user.join().unwrap();
        assert!(!result.unwrap().lacks_root, "{said:?}");
    }

    /// The user restarts the phone, or it does so by itself, while phonehop waits for the PIN.
    #[test]
    fn a_second_restart_during_the_wait_gets_its_own_time() {
        let dev = FakeDevice::android(34);
        dev.lock();
        let user = dev.clone();
        let user = std::thread::spawn(move || {
            // Each of the three takes less than the wait, any two together take longer.
            let step = Duration::from_millis(2_400);
            std::thread::sleep(step);
            user.is_starting(u32::MAX);
            std::thread::sleep(step);
            user.is_starting(0);
            std::thread::sleep(step);
            user.unlock();
        });
        let (result, said) = waits(&dev, Duration::from_secs(4));
        user.join().unwrap();
        assert!(result.is_ok(), "{result:?} {said:?}");
        let about: Vec<bool> = said.iter().map(|w| w.contains("Unlock")).collect();
        assert_eq!(about, [true, false, true], "{said:?}");
    }

    #[test]
    fn a_phone_that_only_restarts_is_not_waited_for_for_ever() {
        let dev = FakeDevice::android(34);
        dev.lock();
        let mut restarts = 0;
        let result = wait_until_usable(
            &dev,
            "phone",
            false,
            false,
            Duration::from_millis(100),
            &mut |w| {
                if w.contains("Unlock") {
                    restarts += 1;
                    dev.is_starting(2);
                }
            },
        );
        assert!(matches!(result, Err(Error::PhoneNotReady(_))), "{result:?}");
        assert!(restarts <= MAX_SETBACKS + 1, "{restarts}");
    }

    /// The storage shows the user's folders all the time: here only the answer counts.
    #[test]
    fn a_phone_that_starts_stops_or_unlocks_is_not_ready() {
        for (code, stdout, stderr) in [
            (0, "RUNNING_LOCKED\n", ""),
            (0, "RUNNING_UNLOCKING\n", ""),
            (0, "BOOTING\n", ""),
            (0, "STOPPING\n", ""),
            (0, "SHUTDOWN\n", ""),
            (0, "User is not started: 0\n", ""),
            (20, "", "cmd: Can't find service: activity\n"),
        ] {
            let dev = FakeDevice::android(34);
            dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), b"a", 1);
            dev.is_unclear_about_its_user(1, code, stdout, stderr);
            assert!(!is_usable(&dev).unwrap(), "{stdout}{stderr}");
            assert!(is_usable(&dev).unwrap());
        }
    }

    /// Android may be stopped then. Only a phone that says why it refuses has not begun.
    #[test]
    fn a_swap_without_an_answer_is_not_called_refused() {
        for (code, stderr, refused) in [
            (-1, "timed out", false),
            (255, "", false),
            (0, "", false),
            (1, "su: Permission denied", true),
        ] {
            let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
            dev.fail_next("sh -c", code, stderr);
            let swap = swap_while_stopped(&dev, SSAID_NEW, SSAID_PATH);
            let was_refused = matches!(swap, Swap::Finished(Err(_)));
            assert_eq!(was_refused, refused, "{code}: {swap:?}");
        }
    }

    /// What a locked phone shows is not known for every maker and version.
    #[test]
    fn a_storage_shows_the_users_folders_only_with_android_and_one_more() {
        let dev = FakeDevice::android(34);
        assert!(!shows_user_folders(&dev).unwrap(), "only Android");
        dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), b"a", 1);
        assert!(shows_user_folders(&dev).unwrap());
        dev.cut_next_answer_to("ls -1a", usize::MAX, 1);
        assert!(!shows_user_folders(&dev).unwrap(), "ls failed");
        dev.put_file(&format!("{STORAGE_ROOT}/Music/a.mp3"), b"a", 1);
        let android = format!("{STORAGE_ROOT}/Android");
        dev.run(&Cmd::new("rm").args(["-rf", &android])).unwrap();
        assert!(!shows_user_folders(&dev).unwrap(), "no Android");
    }

    /// Otherwise a phone whose service is busy now and then would be asked for the PIN again
    /// and again.
    #[test]
    fn one_odd_answer_about_the_lock_is_no_restart() {
        let dev = FakeDevice::android(34);
        dev.lock();
        let mut asked = 0;
        let result = wait_until_usable(
            &dev,
            "phone",
            false,
            false,
            Duration::from_millis(500),
            &mut |w| {
                assert!(w.contains("Unlock"), "{w}");
                asked += 1;
                dev.is_unclear_about_its_user(1, 0, "", "");
            },
        );
        assert!(matches!(result, Err(Error::PhoneNotReady(_))), "{result:?}");
        assert_eq!(asked, 1);
    }

    #[test]
    fn a_storage_that_never_answers_is_an_error() {
        let dev = FakeDevice::android(34);
        dev.has_no_storage_for(u32::MAX);
        let (result, said) = waits(&dev, Duration::from_millis(50));
        let error = result.unwrap_err();
        assert!(matches!(error, Error::PhoneNotReady(_)), "{error:?}");
        assert!(error.to_string().contains("restart the phone"), "{error}");
        assert!(said.len() == 1 && said[0].contains("storage"), "{said:?}");
        assert!(!is_usable(&dev).unwrap());
    }

    #[test]
    fn a_phone_takes_files_once_its_media_are_there() {
        let soon = Duration::from_secs(5);
        let dev = FakeDevice::android(34);
        dev.takes_no_new_files_for(3);
        assert!(takes_files(&dev, soon).unwrap());
        let asked = |dev: &FakeDevice| {
            let log = dev.log();
            log.iter()
                .filter(|c| c.starts_with("content query"))
                .count()
        };
        assert_eq!(asked(&dev), 4);
        // Before Android 11 the shared storage does not depend on them.
        let old = FakeDevice::android(29);
        old.takes_no_new_files_for(u32::MAX);
        assert!(takes_files(&old, soon).unwrap());
        assert_eq!(asked(&old), 0);
        // A locked phone, or one that starts, is not asked.
        dev.lock();
        assert!(!takes_files(&dev, soon).unwrap());
        let starting = FakeDevice::android(34);
        starting.is_starting(1);
        assert!(!takes_files(&starting, soon).unwrap());
        assert_eq!((asked(&dev), asked(&starting)), (4, 0));
    }

    /// It may only answer differently. Then the copy shows whether it takes files.
    #[test]
    fn a_phone_that_never_has_its_media_gets_the_files_in_the_end() {
        let dev = FakeDevice::android(34);
        dev.takes_no_new_files_for(u32::MAX);
        assert!(takes_files(&dev, Duration::from_millis(50)).unwrap());
        for (code, stderr) in [
            (0, "java.lang.SecurityException: Permission Denial"),
            (0, ""),
            (127, "content: not found"),
        ] {
            let dev = FakeDevice::android(34);
            dev.fail_next("content query", code, stderr);
            assert!(takes_files(&dev, Duration::from_secs(5)).unwrap());
            let log = dev.log();
            let asked = log.iter().filter(|c| c.starts_with("content query"));
            assert_eq!(asked.count(), 1, "{code} {stderr}");
        }
    }

    /// adb before 35.0.1 ends with 0 when it loses the phone.
    #[test]
    fn a_lost_answer_about_the_storage_is_a_lost_phone() {
        let dev = FakeDevice::android(34);
        dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), b"a", 1);
        dev.cut_next_answer_to("ls -1a", 0, 0);
        assert!(!is_usable(&dev).unwrap());
        assert!(is_usable(&dev).unwrap());
        dev.cut_next_answer_to("ls -1a", 0, 0);
        let (result, _) = waits(&dev, Duration::from_secs(5));
        assert!(result.unwrap().waited);
    }

    /// Its storage showed the user's folders once. While phonehop waits for root, it restarts.
    #[test]
    fn a_storage_that_showed_folders_is_looked_at_again() {
        let dev = FakeDevice::android(34).with_root(RootMode::Adbd);
        dev.put_file(&format!("{STORAGE_ROOT}/DCIM/a.jpg"), b"a", 1);
        dev.is_unclear_about_its_user(u32::MAX, 0, "", "");
        dev.end_adb_root();
        let result = wait_until_usable(
            &dev,
            "phone",
            true,
            false,
            Duration::from_millis(100),
            &mut |w| {
                if w.contains("adb root") {
                    dev.lock();
                    dev.adb_root_again();
                }
            },
        );
        assert!(matches!(result, Err(Error::PhoneNotReady(_))), "{result:?}");
    }

    /// The script itself, with stand-ins for the phone's programs. Returns its exit code, what
    /// it printed, and what it did.
    #[cfg(unix)]
    fn swap_with(stop: &str, pidof: &str, start: &str) -> (i32, String, String) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().display();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for (name, body) in [
            ("stop", stop),
            ("pidof", pidof),
            ("start", start),
            ("sleep", ""),
        ] {
            let path = bin.join(name);
            let log = format!("[ {name} = pidof ] || echo {name} >> '{dir}/log'");
            crate::fake_phone::make_program(&path, &format!("#!/bin/sh\n{log}\n{body}\n"));
        }
        std::fs::write(tmp.path().join("new"), "new").unwrap();
        std::fs::write(tmp.path().join("old"), "old").unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", SWAP_SCRIPT, "sh", "new", "old"])
            .current_dir(tmp.path())
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        let mut did = std::fs::read_to_string(tmp.path().join("log")).unwrap();
        did.push_str(&std::fs::read_to_string(tmp.path().join("old")).unwrap());
        let said = String::from_utf8_lossy(&out.stdout).to_string();
        (out.status.code().unwrap(), said, did.replace('\n', " "))
    }

    /// Whatever goes wrong, Android is started again, and the file is moved only while it is
    /// stopped.
    #[cfg(unix)]
    #[test]
    fn the_swap_script_always_starts_android_again() {
        const BOTH: &str = "@stopping\n@started\n";
        let gone = "exit 1";
        // Stops after two looks.
        let slow = "echo x >> looks; [ $(wc -l < looks) -le 2 ]";
        for (stop, pidof, start, want) in [
            ("", gone, "", (0, BOTH, "stop start new")),
            ("", slow, "", (0, BOTH, "stop sleep sleep start new")),
            ("exit 3", gone, "", (3, BOTH, "stop start old")),
            ("rm new", gone, "", (1, BOTH, "stop start old")),
            ("", gone, "exit 1", (0, "@stopping\n", "stop start new")),
            // The cable is pulled: adb is gone, and its shell gets a hangup.
            ("kill -HUP $PPID", gone, "", (0, BOTH, "stop start new")),
        ] {
            let (code, said, did) = swap_with(stop, pidof, start);
            assert_eq!(
                (code, said.as_str(), did.as_str()),
                want,
                "{stop} {pidof} {start}"
            );
        }
        let (code, said, did) = swap_with("", "exit 0", "");
        assert_eq!((code, said.as_str()), (75, BOTH), "{did}");
        assert!(
            did.ends_with("sleep start old"),
            "never while Android runs: {did}"
        );
    }
}

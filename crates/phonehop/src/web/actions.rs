//! The one page there is: what it shows, and what each press does. The flow decides; this only
//! turns a request into one of its actions, and refuses what this screen does not have.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use phonehop_core::device::parse::ListedDevice;
use serde_json::{Map, Value, json};

use super::folders::{self, Listing};
use super::html;
use super::http::{BAD_REQUEST, STALE, Status};
use crate::flow::work::{Leave, Work};
use crate::flow::{Ask, Command, Face, Flow, HOME, Message, Opt, Pick, Screen, all_or_none};

/// How often the phones are looked for while Home is in sight.
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// What was typed. No `Debug`: passwords.
#[derive(Default)]
struct Fields {
    path: String,
    password: String,
    repeat: String,
    excludes: Option<String>,
    level: Option<i32>,
}

/// One press on the page. No `Debug`: it holds the fields.
pub struct Press {
    /// The HTML that the page shows.
    pub seen: u64,
    /// The screen that it was meant for.
    step: u64,
    act: String,
    id: String,
    on: bool,
    fields: Fields,
}

/// A JSON object with exactly these keys.
fn object(body: &[u8], keys: &[&str]) -> Option<Map<String, Value>> {
    let Value::Object(o) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    let same = o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k));
    same.then_some(o)
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

/// The body of `/api/screen`.
pub fn seen_in(body: &[u8]) -> Option<u64> {
    object(body, &["seen"])?["seen"].as_u64()
}

/// The body of `/api/open`.
pub fn code_in(body: &[u8]) -> Option<String> {
    text(&object(body, &["code"])?["code"])
}

impl Press {
    /// The body of `/api/do`.
    pub fn parse(body: &[u8]) -> Option<Press> {
        let o = object(body, &["seen", "step", "act", "id", "on", "fields"])?;
        let mut fields = Fields::default();
        for (name, value) in o["fields"].as_object()? {
            let value = text(value)?;
            match name.as_str() {
                "path" => fields.path = value,
                "password" => fields.password = value,
                "repeat" => fields.repeat = value,
                "excludes" => fields.excludes = Some(value),
                "level" => fields.level = Some(value.parse().ok()?),
                _ => return None,
            }
        }
        Some(Press {
            seen: o["seen"].as_u64()?,
            step: o["step"].as_u64()?,
            act: text(&o["act"])?,
            id: html::name_in(o["id"].as_str()?)?,
            on: o["on"].as_bool()?,
            fields,
        })
    }
}

pub struct Page {
    pub flow: Flow,
    work: Work,
    /// On the two screens that ask for a folder or a file.
    listing: Option<Listing>,
    /// Home, the terminal's folder and connected drives.
    find_places: fn() -> Vec<(String, PathBuf)>,
    places: Vec<(String, PathBuf)>,
    /// The HTML of the screen, and how many there were: a page that has it does not get it again.
    html: String,
    draw: u64,
    looked: Instant,
    /// The last look for phones failed.
    look_failed: bool,
    /// What `flow.error` says when it is about the list of phones: another list ends it.
    about_phones: Option<String>,
    /// The folder that was picked to save in.
    save_to: Option<PathBuf>,
}

impl Page {
    pub fn new(phones: Vec<ListedDevice>, save_to: PathBuf, now: Instant) -> Self {
        Page {
            flow: Flow::new(Face::Page, phones, save_to),
            work: Work::default(),
            listing: None,
            find_places: folders::places,
            places: Vec::new(),
            html: String::new(),
            draw: 0,
            looked: now,
            look_failed: false,
            about_phones: None,
            save_to: None,
        }
    }

    /// A command went to the worker.
    pub fn sent(&mut self, c: &Command) {
        self.work.sent(c);
    }

    pub fn message(&mut self, m: Message, now: Instant) {
        self.work.got(&m);
        self.flow.tick(now);
        match m {
            Message::Phones(found) => self.phones(found),
            // The page looks for phones by itself while Home is in sight.
            m => {
                self.flow.message(m);
            }
        }
    }

    /// Nobody asked for this list, so it takes away nothing that a press or a job has said.
    fn phones(&mut self, found: Result<Vec<ListedDevice>, String>) {
        let f = &mut self.flow;
        let may_say =
            f.screen == Screen::Home && (f.error.is_none() || f.error == self.about_phones);
        let failed = found.is_err();
        match found {
            // "No phone is ready" has had its time once the list is another one.
            Ok(phones) => {
                if may_say && (self.look_failed || phones != f.phones) {
                    f.error = None;
                }
                f.phones = phones;
            }
            Err(e) if may_say => {
                self.about_phones = Some(e.clone());
                f.error = Some(e);
            }
            Err(_) => {}
        }
        self.look_failed = failed;
    }

    /// Phones come and go while Home is in sight: nobody has to press anything.
    pub fn look_again(&mut self, now: Instant) -> Option<Command> {
        let due = self.flow.screen == Screen::Home
            && self.work.leave() == Leave::Now
            && now.saturating_duration_since(self.looked) >= LOOK_EVERY;
        if !due {
            return None;
        }
        self.looked = now;
        Some(Command::ListPhones)
    }

    /// Somebody waits for something: phonehop does not end by itself.
    pub fn busy(&self) -> bool {
        matches!(
            self.flow.screen,
            Screen::Busy(_) | Screen::Running | Screen::Done
        )
    }

    /// What the page needs to know. `seen`: the HTML that it has.
    pub fn view(&mut self, seen: u64, now: Instant) -> Value {
        self.flow.tick(now);
        if !self.asks_for_a_folder() {
            self.listing = None;
        } else if self.listing.is_none() {
            // Where backups are saved: the one to restore is probably there.
            self.listing = Some(folders::list(&self.flow.spec.save_to));
            // A drive may have been plugged in since the last time.
            self.places = (self.find_places)();
        }
        let html = html::screen(&self.flow, self.listing.as_ref(), &self.places);
        if html != self.html {
            self.html = html;
            self.draw += 1;
        }
        let again = match self.flow.screen {
            Screen::Running => 1000,
            Screen::Busy(_) => 500,
            Screen::Home => 3000,
            _ => 60_000,
        };
        let mut v = json!({
            "step": self.flow.step(),
            "draw": self.draw,
            "title": html::title(&self.flow),
            "again_ms": again,
        });
        if self.flow.screen == Screen::Running {
            v["live"] = html::live(&self.flow);
        }
        if seen != self.draw {
            v["html"] = self.html.clone().into();
        }
        v
    }

    fn asks_for_a_folder(&self) -> bool {
        matches!(
            self.flow.screen,
            Screen::Text(Ask::BackupPath | Ask::SaveTo)
        )
    }

    /// Does one press. The command goes to the worker; `Quit` and `Stop` are the caller's.
    pub fn press(&mut self, p: &Press, now: Instant) -> Result<Option<Command>, Status> {
        self.flow.tick(now);
        // A page can show an older choice of this very screen: a second tab, or a press that got
        // lost. Start does only what was in sight.
        let older = p.act == "start" && p.seen != self.draw;
        if p.step != self.flow.step() || older {
            return Err(STALE);
        }
        self.flow.error = None;
        self.act(p)
    }

    fn act(&mut self, p: &Press) -> Result<Option<Command>, Status> {
        let id = p.id.as_str();
        let act = p.act.as_str();
        if self.asks_for_a_folder() {
            let command = match act {
                "folder" => {
                    self.listing = Some(folders::list(Path::new(id)));
                    return Ok(None);
                }
                "use" if !id.is_empty() => self.flow.answer_path(id.into()),
                "answer" if p.fields.path.trim().is_empty() => {
                    let what = match self.flow.screen {
                        Screen::Text(Ask::SaveTo) => "Pick a folder, or type one.",
                        _ => "Pick a folder or a file, or type its path.",
                    };
                    self.flow.error = Some(what.into());
                    return Ok(None);
                }
                "answer" => self.flow.answer(p.fields.path.clone()),
                "back" => return Ok(self.flow.back()),
                _ => return Err(BAD_REQUEST),
            };
            if let Screen::Choose(_) = self.flow.screen {
                self.saves_here();
            }
            return Ok(command);
        }
        let f = &mut self.flow;
        match (f.screen.clone(), act) {
            (Screen::Home, "begin") => {
                let mut kinds = HOME.iter().filter_map(|(_, kind)| *kind);
                let kind = kinds.find(|k| html::kind_id(*k) == id).ok_or(BAD_REQUEST)?;
                let command = f.begin(kind);
                if let Some(folder) = &self.save_to {
                    f.spec.save_to = folder.clone();
                }
                self.about_phones = f.error.clone();
                return Ok(command);
            }
            (Screen::Home | Screen::Done, "quit") => return Ok(Some(Command::Quit)),
            (Screen::Phone { .. }, "phone") => return Ok(f.pick_phone(id)),
            (Screen::Text(Ask::OpenPassword), "answer") => {
                return Ok(f.answer(p.fields.password.clone()));
            }
            // The terminal asks twice; the page has both fields on one screen.
            (Screen::Text(Ask::NewPassword), "answer") => {
                f.answer(p.fields.password.clone());
                if f.screen == Screen::Text(Ask::RepeatPassword) {
                    f.answer(p.fields.repeat.clone());
                }
            }
            (Screen::Choose(_), _) => return self.choose(p),
            (Screen::Confirm, "agree") => {
                let mut consents = f.consents().into_iter();
                let consent = consents.find(|c| html::consent_id(*c) == id);
                f.agree(consent.ok_or(BAD_REQUEST)?, p.on);
            }
            (Screen::Confirm, "start") => return Ok(f.start()),
            (Screen::Running, "ask_stop") => f.ask_stop(),
            (Screen::Running, "go_on") => f.dont_stop(),
            (Screen::Running, "stop") => return Ok(f.stop()),
            (Screen::Busy(_), "back") if f.reads_a_backup() => return Ok(f.back()),
            (Screen::Phone { .. } | Screen::Text(_) | Screen::Confirm | Screen::Done, "back") => {
                return Ok(f.back());
            }
            _ => return Err(BAD_REQUEST),
        }
        Ok(None)
    }

    /// A folder to save in was picked: the page shows all of its path, and the next job begins
    /// with it.
    fn saves_here(&mut self) {
        let folder = &mut self.flow.spec.save_to;
        if let Ok(whole) = std::path::absolute(&*folder) {
            *folder = whole;
        }
        self.save_to = Some(folder.clone());
    }

    fn choose(&mut self, p: &Press) -> Result<Option<Command>, Status> {
        let id = p.id.as_str();
        let f = &mut self.flow;
        // Typed since the last press: every one brings the fields along.
        if let Some(level) = p.fields.level {
            f.set_level(level);
        }
        if let Some(paths) = &p.fields.excludes {
            f.set_excludes(paths);
        }
        let tick = |list: &mut [Pick]| -> Result<(), Status> {
            let found = list.iter_mut().find(|x| x.name == id);
            found.ok_or(BAD_REQUEST)?.on = p.on;
            Ok(())
        };
        match p.act.as_str() {
            "row" => {
                let mut rows = f.offer.rows.iter();
                let at = rows.position(|r| r.state.category.id() == id);
                f.pick_row(at.ok_or(BAD_REQUEST)?, p.on);
            }
            "app" => tick(&mut f.offer.apps)?,
            "dir" => tick(&mut f.offer.folders)?,
            "all" if id == "apps" => all_or_none(&mut f.offer.apps),
            "all" if id == "dirs" => all_or_none(&mut f.offer.folders),
            "option" => {
                let mut options = f.options().into_iter();
                let option = options.find(|o| html::option_id(*o) == id);
                f.set_option(option.ok_or(BAD_REQUEST)?, p.on);
            }
            "more" => f.more(p.on),
            "edit" if f.options().contains(&Opt::SaveTo) => f.edit(Opt::SaveTo),
            "next" => return Ok(f.go_on()),
            "back" => return Ok(f.back()),
            _ => return Err(BAD_REQUEST),
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use phonehop_core::engine::Event;
    use phonehop_core::html::escape;

    use super::*;
    use crate::flow::Kind;
    use crate::flow::samples::{done, item, listed, offer, report};
    use crate::flow::{LoadError, READ_CONFIRM};
    use phonehop_core::model::capability::{Availability, Reason};
    use phonehop_core::model::category::CategoryId;

    /// A page, and its clock, which only moves when a test says so.
    struct Test {
        page: Page,
        now: Instant,
    }

    impl Test {
        fn new(serials: &[&str]) -> Self {
            let now = Instant::now();
            let phones = serials.iter().map(|s| listed(s, "device")).collect();
            let mut page = Page::new(phones, "backups".into(), now);
            // Those of this computer are in no golden file.
            page.find_places = Vec::new;
            Test { page, now }
        }

        /// As the page's script sends it.
        fn send(&mut self, press: Value) -> Result<Option<Command>, Status> {
            let press = Press::parse(press.to_string().as_bytes()).ok_or(BAD_REQUEST)?;
            self.page.press(&press, self.now)
        }

        /// The HTML of now, as a page has it that shows the newest state.
        fn draw(&mut self) -> u64 {
            self.page.view(0, self.now)["draw"].as_u64().unwrap()
        }

        fn press(&mut self, act: &str, id: &str, on: bool, fields: Value) -> Option<Command> {
            let (seen, step) = (self.draw(), self.page.flow.step());
            let press = json!({"seen": seen, "step": step, "act": act, "id": id, "on": on, "fields": fields});
            self.send(press)
                .unwrap_or_else(|s| panic!("{act} {id}: {s:?}"))
        }

        /// A press that this screen may not have.
        fn send_act(&mut self, act: &str, id: &str) -> Result<Option<Command>, Status> {
            let (seen, step) = (self.draw(), self.page.flow.step());
            self.send(
                json!({"seen": seen, "step": step, "act": act, "id": id, "on": false, "fields": {}}),
            )
        }

        fn click(&mut self, act: &str, id: &str) -> Option<Command> {
            self.press(act, id, false, json!({}))
        }

        fn got(&mut self, m: Message) {
            self.page.message(m, self.now);
        }

        fn html(&mut self) -> String {
            self.page.view(0, self.now)["html"]
                .as_str()
                .unwrap()
                .to_string()
        }

        /// Everything the page is told, as one text.
        fn all(&mut self) -> String {
            self.page.view(0, self.now).to_string()
        }
    }

    /// The Choose screen of a backup of A.
    fn choosing() -> Test {
        let mut t = Test::new(&["A"]);
        assert!(matches!(t.click("begin", "backup"), Some(Command::Load(_))));
        t.got(Message::Loaded(Ok(offer())));
        t
    }

    fn confirming() -> Test {
        let mut t = choosing();
        t.click("next", "");
        t.press(
            "answer",
            "",
            false,
            json!({"password": "s3cret", "repeat": "s3cret"}),
        );
        assert_eq!(t.page.flow.screen, Screen::Confirm);
        t
    }

    fn running() -> Test {
        let mut t = confirming();
        t.now += READ_CONFIRM;
        assert!(matches!(t.click("start", ""), Some(Command::Start(_))));
        t.got(Message::Job(Event::Notice {
            message: "Keep it <plugged> in.".into(),
        }));
        t
    }

    fn finished() -> Test {
        let mut t = running();
        let r = report(
            "backup",
            vec![item("photos:DCIM", CategoryId::Photos, done())],
        );
        t.got(Message::Ended(Ok(vec![r])));
        t
    }

    #[test]
    fn a_backup_with_the_mouse() {
        let mut t = choosing();
        t.press("row", "apps", false, json!({}));
        t.press("more", "", true, json!({}));
        t.press(
            "dir",
            "Movies",
            false,
            json!({"level": "5", "excludes": "*.iso, tmp"}),
        );
        t.click("next", "");
        assert!(t.html().contains("id=\"repeat\""));
        t.press("answer", "", false, json!({"password": "a", "repeat": "b"}));
        assert!(t.html().contains("don't match") || t.html().contains("don&#39;t match"));
        t.press("answer", "", false, json!({"password": "", "repeat": ""}));
        assert!(
            t.html().contains("More choices"),
            "says how to go without one"
        );
        t.press(
            "answer",
            "",
            false,
            json!({"password": "s3cret", "repeat": "s3cret"}),
        );
        assert!(t.click("start", "").is_none(), "too early to have read it");
        assert!(t.html().contains("press Start again"));
        t.now += READ_CONFIRM;
        let Some(Command::Start(s)) = t.click("start", "") else {
            panic!("not started");
        };
        assert_eq!(s.only, [CategoryId::Photos, CategoryId::AppMedia]);
        assert_eq!(
            (s.level, s.excludes),
            (5, vec!["*.iso".into(), "tmp".into()])
        );
        assert_eq!(s.skip_folders, ["Movies"]);
        assert!(s.encrypt && s.password.is_some());
    }

    #[test]
    fn what_was_meant_for_an_earlier_screen_is_not_done() {
        let mut t = confirming();
        t.now += READ_CONFIRM;
        let (seen, step) = (t.draw(), t.page.flow.step());
        let start = json!({"seen": seen, "step": step, "act": "start", "id": "", "on": false, "fields": {}});
        assert!(matches!(t.send(start.clone()), Ok(Some(Command::Start(_)))));
        assert!(
            matches!(t.send(start), Err(STALE)),
            "a double click starts one job"
        );
    }

    /// A second tab, or a page whose last press got lost, shows an older choice: nothing starts.
    #[test]
    fn start_does_only_what_the_page_showed() {
        let mut t = confirming();
        t.page.flow.spec.kind = Kind::Restore;
        t.now += READ_CONFIRM;
        let step = t.page.flow.step();
        let older = t.draw();
        t.press("agree", "play_protect", false, json!({}));
        let newest = t.draw();
        let start = |seen: u64| json!({"seen": seen, "step": step, "act": "start", "id": "", "on": false, "fields": {}});
        for seen in [0, older] {
            assert!(matches!(t.send(start(seen)), Err(STALE)), "seen {seen}");
        }
        assert!(
            matches!(t.send(start(newest)), Ok(Some(Command::Start(s))) if !s.pause_play_protect)
        );
    }

    /// Photos of an iPhone that are all hidden have a box that can be ticked, and the choice
    /// under "More choices" is the same tick.
    #[test]
    fn photos_that_are_all_hidden_are_not_locked() {
        let mut t = Test::new(&["A"]);
        t.click("begin", "restore");
        t.press("answer", "", false, json!({"path": "/iphone"}));
        let mut o = offer();
        o.hidden_photos = 2;
        let photos = o.rows.iter_mut();
        let row = photos.filter(|r| r.state.category == CategoryId::Photos);
        for r in row {
            r.state.availability = Availability::NotInBackup(Reason::OnlyInTheHiddenAlbum);
            r.note = "only in the Hidden album (2)".into();
        }
        t.got(Message::Loaded(Ok(o)));
        let box_of = |t: &mut Test, id: &str| {
            let html = t.html();
            let at = html.find(&format!("data-id=\"{id}\"")).expect(id);
            let start = html[..at].rfind('<').unwrap();
            let end = at + html[at..].find('>').unwrap();
            html[start..end].to_string()
        };
        t.press("more", "", true, json!({}));
        for (act, id) in [("row", "photos"), ("option", "hidden_photos")] {
            for on in [true, false] {
                t.press(act, id, on, json!({}));
                for id in ["photos", "hidden_photos"] {
                    let tag = box_of(&mut t, id);
                    assert_eq!(tag.contains(" checked"), on, "{tag}");
                    assert!(!tag.contains("disabled"), "{tag}");
                }
            }
        }
        assert!(t.html().contains("only in the Hidden album (2)"));
    }

    #[test]
    fn stopping_asks_first() {
        let mut t = running();
        t.click("ask_stop", "");
        assert!(t.html().contains("Stop after this file?"));
        t.click("go_on", "");
        assert!(!t.html().contains("Stop after this file?"));
        t.click("ask_stop", "");
        assert!(matches!(t.click("stop", ""), Some(Command::Stop)));
        assert!(t.html().contains("Ctrl-C"), "how to leave at once");
        assert!(t.click("stop", "").is_none(), "only once");
    }

    /// The numbers change each second. The HTML does not, so the focus stays where it is.
    #[test]
    fn progress_changes_texts_and_not_the_page() {
        let mut t = running();
        let draw = t.draw();
        t.got(Message::Job(Event::Started {
            job: "backup".into(),
            device: "d".into(),
            items: vec!["photos:DCIM".into()],
            total_bytes: 1000,
        }));
        t.got(Message::Job(Event::ItemStarted {
            item: "photos:DCIM".into(),
            bytes_total: 1000,
        }));
        t.got(Message::Job(Event::Progress {
            item: "photos:DCIM".into(),
            bytes_done: 500,
            bytes_total: 1000,
        }));
        let v = t.page.view(draw, t.now);
        assert!(v.get("html").is_none(), "{v}");
        assert_eq!(v["live"]["percent"], "50");
        assert_eq!(v["live"]["title"], "Back up: 50% done");
        assert_eq!(v["live"]["item"], "Item 1 of 1: photos:DCIM");
        assert_eq!(
            v["live"]["notes"], "Keep it <plugged> in.",
            "set as text, not as HTML"
        );
        assert_eq!(v["again_ms"], 1000);
    }

    #[test]
    fn a_password_is_in_nothing_that_the_page_is_told() {
        let mut t = choosing();
        t.click("next", "");
        t.press(
            "answer",
            "",
            false,
            json!({"password": "s3cret", "repeat": "zweites"}),
        );
        assert!(!t.all().contains("s3cret") && !t.all().contains("zweites"));
        for mut t in [confirming(), running(), finished()] {
            assert!(!t.all().contains("s3cret"));
        }
        let mut t = Test::new(&["A"]);
        t.click("begin", "restore");
        t.press("answer", "", false, json!({"path": "b"}));
        t.got(Message::Loaded(Err(LoadError::NeedsPassword {
            wrong: false,
            iphone: false,
        })));
        t.press("answer", "", false, json!({"password": "s3cret"}));
        t.got(Message::Loaded(Err(LoadError::NeedsPassword {
            wrong: true,
            iphone: false,
        })));
        assert!(t.html().contains("Wrong password") && !t.all().contains("s3cret"));
    }

    #[test]
    fn folders_are_listed_only_where_one_is_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("inside")).unwrap();
        let path = tmp.path().to_str().unwrap();
        let mut t = Test::new(&["A"]);
        let step = t.page.flow.step();
        let press = json!({"seen": 0, "step": step, "act": "folder", "id": path, "on": false, "fields": {}});
        assert!(matches!(t.send(press), Err(BAD_REQUEST)));
        t.click("begin", "restore");
        t.click("folder", path);
        assert!(t.html().contains("inside"));
        t.press("answer", "", false, json!({"path": " "}));
        assert!(t.html().contains("Pick a folder"));
        assert!(matches!(t.click("use", path), Some(Command::Load(s)) if s.backup == tmp.path()));
        assert!(!t.html().contains("inside"));
    }

    /// The files that somebody can choose, one by one or all of a folder, for the two jobs that
    /// read a backup.
    #[test]
    fn files_are_shown_where_a_backup_is_asked_for() {
        use crate::web::folders::sample_with_files;
        let one = "/home/me/Backups/sms-20260101020000.xml";
        let all = "Use all files of SMS Backup &amp; Restore here";
        for kind in ["restore", "export"] {
            for path in [one, "/home/me/Backups"] {
                let mut t = Test::new(&["A"]);
                t.click("begin", kind);
                t.page.listing = Some(sample_with_files());
                let html = t.html();
                assert!(
                    html.contains(all) && html.contains("Or type the path"),
                    "{html}"
                );
                assert!(
                    html.contains(&format!("data-act=\"use\" data-id=\"{path}\"")),
                    "{html}"
                );
                let load = t.click("use", path);
                assert!(
                    matches!(&load, Some(Command::Load(s)) if s.backup == Path::new(path)),
                    "{load:?}"
                );
            }
        }
        // To save in, only folders count.
        let mut t = choosing();
        t.press("more", "", true, json!({}));
        t.click("edit", "save_to");
        t.page.listing = Some(sample_with_files());
        let html = t.html();
        assert!(!html.contains(".xml") && !html.contains(all), "{html}");
        assert!(html.contains("Or type the folder"), "{html}");
    }

    /// A backup in the folder itself wins, so the button would not do what it says.
    #[test]
    fn a_folder_that_is_a_backup_is_not_offered_for_its_files() {
        let mut listing = crate::web::folders::sample_with_files();
        listing.is_backup = true;
        listing.more_files = true;
        let mut t = Test::new(&["A"]);
        t.click("begin", "restore");
        t.page.listing = Some(listing);
        let html = t.html();
        assert!(
            html.contains("Use this backup") && !html.contains("all-files"),
            "{html}"
        );
        assert!(html.contains("more files here"), "{html}");
    }

    /// Whatever its name is, the page shows it as text, and a press names this very file.
    #[test]
    fn a_file_with_an_odd_name_is_the_one_that_is_pressed() {
        use crate::web::folders::{ListedFile, sample_with_files};
        for name in [
            "sms \"1\" <b>&amp;.xml",
            "sms-\u{202e}lmx.exe.xml",
            "sms%0a\n1.xml",
            "sms' data-act='quit.xml",
        ] {
            let mut listing = sample_with_files();
            let path = listing.here.join(name);
            listing.files = vec![ListedFile {
                name: name.into(),
                path: path.clone(),
            }];
            let mut t = Test::new(&["A"]);
            t.click("begin", "export");
            t.page.listing = Some(listing);
            let html = t.html();
            assert!(
                !html.contains("<b>") && !shown(&html).contains('\u{202e}'),
                "{html}"
            );
            assert_eq!(html.matches("id=\"file-").count(), 1, "{html}");
            // As a browser reads an attribute.
            let mut id = id_of(&html, "file-0");
            for (written, c) in [
                ("&quot;", "\""),
                ("&#39;", "'"),
                ("&lt;", "<"),
                ("&gt;", ">"),
            ] {
                id = id.replace(written, c);
            }
            let id = id.replace("&amp;", "&");
            assert!(
                matches!(t.click("use", &id), Some(Command::Load(s)) if s.backup == path),
                "{name:?}"
            );
        }
    }

    /// It says which one it is and why, and nothing can be pressed. To save in, it is a folder
    /// like any other.
    #[test]
    fn a_backup_that_cannot_be_read_cannot_be_chosen() {
        let mut listing = crate::web::folders::sample();
        listing.folders[1].backup = None;
        listing.folders[1].unreadable = Some("iPhone 4 · damaged".into());
        let path = listing.folders[1].path.display().to_string();
        let mut t = Test::new(&["A"]);
        t.click("begin", "restore");
        t.page.listing = Some(listing);
        assert!(t.html().contains("iPhone 4 · damaged"));
        assert!(!t.html().contains(&path), "{}", t.html());
        t.page.flow.screen = Screen::Text(Ask::SaveTo);
        let html = t.html();
        assert!(html.contains(&path) && !html.contains("damaged"), "{html}");
    }

    /// The page may have been open for hours when somebody plugs one in.
    #[test]
    fn drives_are_looked_for_each_time_a_folder_is_asked_for() {
        let mut t = Test::new(&["A"]);
        t.click("begin", "restore");
        assert!(!t.html().contains("USB stick"));
        t.click("back", "");
        t.page.find_places = || vec![("USB stick".into(), "/Volumes/USB stick".into())];
        t.click("begin", "restore");
        assert!(t.html().contains(">USB stick</button>"), "{}", t.html());
        t.click("back", "");
        t.page.find_places = Vec::new;
        t.click("begin", "restore");
        assert!(!t.html().contains("USB stick"), "and it is gone again");
    }

    #[test]
    fn phones_are_looked_for_on_home_only_and_one_at_a_time() {
        let mut t = Test::new(&[]);
        assert!(t.page.look_again(t.now).is_none(), "the list is new");
        t.now += Duration::from_secs(3);
        let list = t.page.look_again(t.now).unwrap();
        assert!(matches!(list, Command::ListPhones));
        t.page.sent(&list);
        t.now += Duration::from_secs(3);
        assert!(
            t.page.look_again(t.now).is_none(),
            "the last one has not answered"
        );
        // A phone that appears takes back the sentence that there is none.
        t.click("begin", "backup");
        assert!(t.html().contains("No phone is ready"));
        t.got(Message::Phones(Ok(vec![listed("A", "device")])));
        assert!(!t.html().contains("No phone is ready"));
        let mut t = running();
        t.now += Duration::from_secs(60);
        assert!(t.page.look_again(t.now).is_none());
        assert!(t.page.busy() && finished().page.busy() && !Test::new(&[]).page.busy());
    }

    /// Nobody asked for the list, so it does not take away what a press or a load has said.
    #[test]
    fn a_list_of_phones_that_comes_late_hides_nothing() {
        let failed = || Message::Loaded(Err(LoadError::Other("the cable came off".into())));
        for list in [
            Err("adb is gone".to_string()),
            Ok(vec![]),
            Ok(vec![listed("B", "device")]),
        ] {
            let mut t = Test::new(&["A"]);
            t.click("begin", "backup");
            t.got(failed());
            t.got(Message::Phones(list));
            assert!(t.html().contains("the cable came off"), "{}", t.html());
        }
        let mut t = Test::new(&["A"]);
        t.click("begin", "backup");
        t.got(Message::Phones(Err("adb is gone".into())));
        t.got(Message::Loaded(Ok(offer())));
        assert!(!t.html().contains("adb is gone"), "it is of another screen");
        // On Home it is said, until the next list comes.
        t.click("back", "");
        t.got(Message::Phones(Err("adb is gone".into())));
        assert!(t.html().contains("adb is gone"));
        t.got(Message::Phones(Ok(vec![listed("A", "device")])));
        assert!(!t.html().contains("adb is gone"));
    }

    #[test]
    fn the_folder_to_save_in_is_a_whole_path_and_is_kept() {
        let here = std::env::current_dir().unwrap();
        let whole = here.join("mine").display().to_string();
        let mut t = choosing();
        t.click("edit", "");
        t.press("answer", "", false, json!({"path": "mine"}));
        assert!(t.html().contains(&escape(&whole)), "{}", t.html());
        // The next backup goes there too, and the one to restore is looked for there.
        t.click("back", "");
        t.click("begin", "backup");
        t.got(Message::Loaded(Ok(offer())));
        assert!(t.html().contains(&escape(&whole)), "{}", t.html());
        t.click("back", "");
        t.click("begin", "restore");
        t.html();
        assert_eq!(t.page.listing.as_ref().unwrap().here, here.join("mine"));
        assert!(
            matches!(t.send_act("use", ""), Err(BAD_REQUEST)),
            "no folder"
        );
    }

    /// Only what changed on a phone is cleaned up by the next start.
    #[test]
    fn leaving_at_once_says_what_is_left_behind() {
        for (kind, says) in [
            (Kind::Backup, "the next start cleans up"),
            (Kind::Export, "the export is then unfinished"),
        ] {
            let mut t = running();
            t.page.flow.spec.kind = kind;
            t.click("ask_stop", "");
            t.click("stop", "");
            assert!(t.html().contains(says), "{}", t.html());
        }
    }

    /// It can wait for a phone for minutes, and that screen has no button.
    #[test]
    fn a_move_that_gets_ready_says_how_to_leave() {
        let mut t = Test::new(&["A", "B"]);
        t.click("begin", "move");
        t.click("phone", "A");
        assert!(matches!(t.page.flow.screen, Screen::Busy(_)));
        let says = "To leave, press Ctrl-C in the terminal.";
        assert!(t.html().contains(says), "{}", t.html());
    }

    /// Files of many GB take minutes, so there is a button that leads back.
    #[test]
    fn the_reading_of_a_backup_has_a_way_back() {
        for kind in ["restore", "export"] {
            let mut t = Test::new(&["A"]);
            t.click("begin", kind);
            let load = t.click("use", "/home/me/Backups");
            assert!(matches!(load, Some(Command::Load(_))), "{load:?}");
            assert!(t.html().contains("data-act=\"back\""), "{}", t.html());
            assert!(matches!(t.click("back", ""), Some(Command::Stop)));
            let html = t.html();
            assert!(
                html.contains("Stopping") && !html.contains("data-act"),
                "{html}"
            );
            t.got(Message::Loaded(Ok(offer())));
            assert_eq!(
                (&t.page.flow.screen, &t.page.flow.error),
                (&Screen::Home, &None)
            );
        }
        // A phone answers when it does.
        let mut t = Test::new(&["A"]);
        t.click("begin", "backup");
        assert!(!t.html().contains("data-act"), "{}", t.html());
    }

    /// Nobody ends phonehop from the page while something runs or is read.
    #[test]
    fn quit_is_on_home_and_done_only() {
        let mut busy = Test::new(&["A"]);
        busy.click("begin", "backup");
        for mut t in [busy, choosing(), confirming(), running()] {
            assert!(matches!(t.send_act("quit", ""), Err(BAD_REQUEST)));
        }
        for mut t in [Test::new(&[]), finished()] {
            assert!(matches!(t.click("quit", ""), Some(Command::Quit)));
        }
    }

    #[test]
    fn what_was_wrong_is_said_until_the_next_press() {
        let mut t = choosing();
        for row in ["photos", "appmedia", "apps"] {
            t.click("row", row);
        }
        t.click("next", "");
        assert!(t.html().contains("Nothing is picked"));
        t.press("row", "photos", true, json!({}));
        assert!(!t.html().contains("Nothing is picked"));
    }

    /// What this job does not have is refused, and nothing changes.
    #[test]
    fn choose_takes_only_what_it_shows() {
        let mut t = choosing();
        for (act, id) in [
            ("row", "nothing"),
            ("app", "com.c.three"),
            ("dir", "com.a.one"),
            ("option", "overwrite"),
            ("option", "nothing"),
            ("all", "nothing"),
            ("agree", "app_data"),
            ("start", ""),
        ] {
            assert!(
                matches!(t.send_act(act, id), Err(BAD_REQUEST)),
                "{act} {id}"
            );
        }
        assert!(t.page.flow.offer.apps.iter().all(|a| a.on));
        // A restore saves nothing on this computer.
        t.page.flow.spec.kind = Kind::Restore;
        assert!(matches!(t.send_act("edit", ""), Err(BAD_REQUEST)));
    }

    /// Lines are in groups, and no group is an empty one.
    #[test]
    fn a_screen_has_no_empty_list() {
        for (name, mut t) in screens() {
            assert!(!t.html().contains("<ul class=\"lines\">\n</ul>"), "{name}");
        }
        let mut t = running();
        t.got(Message::Ended(Err("no phone".into())));
        assert!(
            t.html().contains("no phone") && !t.html().contains("<ul"),
            "{}",
            t.html()
        );
        let mut unnamed = listed("A", "device");
        unnamed.model = None;
        let mut t = Test::new(&[]);
        t.got(Message::Phones(Ok(vec![unnamed])));
        assert!(t.html().contains("<li>A: ready</li>"), "{}", t.html());
    }

    #[test]
    fn takes_only_what_the_page_sends() {
        for bad in [
            "",
            "[]",
            "{}",
            "{\"seen\": 0}",
            r#"{"seen":0,"step":0,"act":"quit","id":"","on":false}"#,
            r#"{"seen":0,"step":0,"act":"quit","id":"","on":false,"fields":{},"x":1}"#,
            r#"{"seen":0,"step":-1,"act":"quit","id":"","on":false,"fields":{}}"#,
            r#"{"seen":0,"step":0,"act":"quit","id":"","on":"no","fields":{}}"#,
            r#"{"seen":0,"step":0,"act":"quit","id":"","on":false,"fields":{"x":"1"}}"#,
            r#"{"seen":0,"step":0,"act":"quit","id":"","on":false,"fields":{"path":1}}"#,
        ] {
            assert!(Press::parse(bad.as_bytes()).is_none(), "{bad}");
        }
        assert!(
            Press::parse(&b"[".repeat(60_000)).is_none(),
            "deep, and no crash"
        );
        assert_eq!(seen_in(b"{\"seen\": 7}"), Some(7));
        assert_eq!(seen_in(b"{\"seen\": 7, \"x\": 1}"), None);
        assert_eq!(code_in(b"{\"code\": \"ab\"}").as_deref(), Some("ab"));
        let mut t = Test::new(&["A"]);
        for (act, id) in [("begin", "x"), ("start", ""), ("stop", ""), ("nothing", "")] {
            let press =
                json!({"seen": 0, "step": 0, "act": act, "id": id, "on": false, "fields": {}});
            assert!(matches!(t.send(press), Err(BAD_REQUEST)), "{act} {id}");
        }
    }

    /// Each screen that has a file in `tests/fixtures/gui`.
    fn screens() -> Vec<(&'static str, Test)> {
        let mut home = Test::new(&["A"]);
        home.got(Message::Phones(Ok(vec![
            listed("A", "device"),
            listed("B", "unauthorized"),
        ])));
        let mut phones = Test::new(&["A", "B"]);
        phones.click("begin", "move");
        let mut folder = Test::new(&["A"]);
        folder.click("begin", "restore");
        folder.page.listing = Some(crate::web::folders::sample());
        let mut files = Test::new(&["A"]);
        files.click("begin", "restore");
        files.page.listing = Some(crate::web::folders::sample_with_files());
        let mut password = choosing();
        password.click("next", "");
        let mut more = choosing();
        more.press("more", "", true, json!({}));
        let mut asked = running();
        asked.click("ask_stop", "");
        vec![
            ("home", home),
            ("phones", phones),
            ("folder", folder),
            ("folder_files", files),
            ("new_password", password),
            ("choose", choosing()),
            ("choose_more", more),
            ("confirm", confirming()),
            ("running", asked),
            ("done", finished()),
        ]
    }

    /// A change of the page shows in the diff. `PHONEHOP_WRITE_GOLDEN=1` writes the files.
    #[test]
    fn the_screens_are_as_written_down() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gui");
        for (name, mut t) in screens() {
            let file = format!("{dir}/{name}.html");
            let html = t.html();
            if std::env::var_os("PHONEHOP_WRITE_GOLDEN").is_some() {
                std::fs::create_dir_all(dir).unwrap();
                std::fs::write(&file, &html).unwrap();
            }
            let want = std::fs::read_to_string(&file).unwrap_or_default();
            assert_eq!(html, want.replace("\r\n", "\n"), "{file}");
        }
    }

    fn attributes<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
        let start = format!(" {name}=\"");
        let after = html.split(start.as_str()).skip(1);
        after.map(|rest| rest.split('"').next().unwrap()).collect()
    }

    /// Whatever can be pressed is understood, and has an `id` of its own for the focus.
    #[test]
    fn everything_on_a_screen_can_be_pressed() {
        for at in 0..screens().len() {
            let (name, mut t) = screens().remove(at);
            let html = t.html();
            let mut ids = attributes(&html, "id");
            let all = ids.len();
            ids.sort_unstable();
            ids.dedup();
            assert_eq!(ids.len(), all, "{name}: an id twice");
            assert!(ids.contains(&"title"), "{name}");
            for tag in html.split('<').filter(|t| t.contains(" data-act=\"")) {
                assert!(tag.contains(" id=\""), "{name}: {tag}");
                let act = attributes(tag, "data-act")[0];
                let id = attributes(tag, "data-id")
                    .first()
                    .copied()
                    .unwrap_or_default();
                let (_, mut t) = screens().remove(at);
                t.press(act, id, false, json!({}));
            }
        }
    }

    /// The `data-id` of the control that has this `id`.
    fn id_of(html: &str, control: &str) -> String {
        let has = format!(" id=\"{control}\"");
        let tag = html.split('<').find(|t| t.contains(&has)).unwrap();
        attributes(tag, "data-id")[0].to_string()
    }

    /// Some names differ only in characters that nobody sees.
    #[test]
    fn a_press_means_one_name_and_no_other() {
        let names = [
            "ab", "a\u{1}b", "a\rb", "a\nb", "a\u{7f}b", "a\u{9f}b", "a%01b", "a%2501b", "a%b",
            "100%", "ä%C3",
        ];
        let mut o = offer();
        let pick = |name: &str| Pick {
            name: name.into(),
            note: String::new(),
            on: false,
        };
        o.folders = names.map(pick).into();
        let mut t = Test::new(&["A"]);
        t.click("begin", "backup");
        t.got(Message::Loaded(Ok(o)));
        t.press("more", "", true, json!({}));
        for (at, name) in names.iter().enumerate() {
            let id = id_of(&t.html(), &format!("dir-{at}"));
            assert!(!id.contains(char::is_control), "{name:?}: {id:?}");
            t.press("dir", &id, false, json!({}));
            let folders = t.page.flow.offer.folders.iter();
            let off: Vec<&str> = folders.filter(|f| !f.on).map(|f| f.name.as_str()).collect();
            assert_eq!(off, [*name], "{id}");
            t.press("dir", &id, true, json!({}));
        }
        // Nothing that the page would send.
        for bad in ["%", "a%0", "%zz", "%+1", "%é1"] {
            assert!(matches!(t.send_act("dir", bad), Err(BAD_REQUEST)), "{bad}");
        }
    }

    /// The same for the folders of this computer. Windows has no such names.
    #[cfg(unix)]
    #[test]
    fn a_folder_opens_itself_and_not_its_double() {
        let tmp = tempfile::tempdir().unwrap();
        let doubles = [("a\u{1}b", "inside-1"), ("ab", "inside-2")];
        for (name, inside) in doubles {
            std::fs::create_dir_all(tmp.path().join(name).join(inside)).unwrap();
        }
        let path = tmp.path().to_str().unwrap();
        let mut t = Test::new(&["A"]);
        t.click("begin", "restore");
        for (at, (name, inside)) in doubles.iter().enumerate() {
            t.click("folder", path);
            let id = id_of(&t.html(), &format!("folder-{at}"));
            t.click("folder", &id);
            assert!(t.html().contains(inside), "{name:?}: {}", t.html());
        }
    }

    /// What the page shows, without its tags.
    fn shown(html: &str) -> String {
        let after = html
            .split('<')
            .map(|t| t.split_once('>').map_or(t, |(_, text)| text));
        after.collect()
    }

    /// Names that differ only in what nobody sees look different, wherever a name can be.
    #[test]
    fn names_show_what_they_are() {
        let odd = "a\u{202e}b\u{1}c\u{200b}d\ne";
        let clear = "a&lt;U+202E&gt;b&lt;U+0001&gt;c&lt;U+200B&gt;d&lt;U+000A&gt;e";
        let mut t = Test::new(&[odd, "B"]);
        let mut seen = vec![("Home", t.html())];
        t.click("begin", "backup");
        seen.push(("the phones", t.html()));
        t.click("phone", "B");
        let mut o = offer();
        o.title = odd.into();
        o.warnings = vec![odd.into()];
        o.folders[0].name = odd.into();
        t.got(Message::Loaded(Ok(o)));
        t.press("more", "", true, json!({}));
        t.page.flow.spec.save_to = odd.into();
        let title = t.page.view(0, t.now)["title"].to_string();
        assert!(title.contains("a<U+202E>b"), "{title}");
        let choose = t.html();
        assert_eq!(shown(&choose).matches(clear).count(), 3, "{choose}");
        seen.push(("Choose", choose));
        t.click("edit", "");
        let mut listing = crate::web::folders::sample();
        listing.here = odd.into();
        listing.folders[0].name = odd.into();
        listing.error = Some(odd.into());
        t.page.listing = Some(listing);
        t.page.places = vec![(odd.into(), "x".into())];
        let folders = t.html();
        assert_eq!(shown(&folders).matches(clear).count(), 4, "{folders}");
        t.click("back", "");
        t.press("option", "encrypt", false, json!({}));
        t.click("next", "");
        seen.push(("Confirm", t.html()));
        t.now += READ_CONFIRM;
        t.click("start", "");
        t.got(Message::Job(Event::Notice {
            message: odd.into(),
        }));
        t.got(Message::Job(Event::Notice {
            message: "two".into(),
        }));
        t.got(Message::Job(Event::ItemStarted {
            item: odd.into(),
            bytes_total: 1,
        }));
        let live = t.page.view(0, t.now)["live"].clone();
        let as_text = "a<U+202E>b<U+0001>c<U+200B>d<U+000A>e";
        assert_eq!(live["notes"], format!("{as_text}\ntwo"));
        assert!(live["item"].as_str().unwrap().ends_with(as_text), "{live}");
        t.got(Message::Ended(Err(odd.into())));
        seen.push(("Done", t.html()));
        for (screen, html) in seen {
            assert!(shown(&html).contains(clear), "{screen}: {html}");
        }
    }

    /// Letters that are read from right to left stay as they are. Each piece of them is isolated,
    /// so the numbers and marks beside it, and the folders of a path, keep their places.
    #[test]
    fn a_name_cannot_turn_the_text_around_it() {
        let mut o = offer();
        o.folders[0].name = "صور العائلة 2024".into();
        o.folders[1].name = "a/תמונות/גיבוי (2).jpg".into();
        o.folders[2].name = "می\u{200c}خواهم".into();
        o.title = "هاتف (Android 14)".into();
        let mut t = Test::new(&["A"]);
        t.click("begin", "backup");
        t.got(Message::Loaded(Ok(o)));
        t.press("more", "", true, json!({}));
        let html = t.html();
        for isolated in [
            ">Back up: <bdi>هاتف</bdi> (Android 14)</h1>",
            "><bdi>صور العائلة</bdi> 2024 <span",
            ">a/<bdi>תמונות</bdi>/<bdi>גיבוי</bdi> (2).jpg <span",
            "><bdi>می\u{200c}خواهم</bdi> <span",
        ] {
            assert!(html.contains(isolated), "{isolated}\n{html}");
        }
        // The press still means the folder by its real name.
        t.press("dir", "می\u{200c}خواهم", false, json!({}));
        assert!(!t.page.flow.offer.folders[2].on);

        // Text that is no HTML gets marks that do the same.
        let mut t = running();
        t.got(Message::Job(Event::ItemStarted {
            item: "photos:صور".into(),
            bytes_total: 1,
        }));
        t.got(Message::Job(Event::Notice {
            message: "صور, גיבוי: 2 files".into(),
        }));
        let live = t.page.view(0, t.now)["live"].clone();
        let item = live["item"].as_str().unwrap();
        assert!(item.ends_with("photos:\u{2068}صور\u{2069}"), "{item:?}");
        let notes = live["notes"].as_str().unwrap();
        let isolated = "\n\u{2068}صور\u{2069}, \u{2068}גיבוי\u{2069}: 2 files";
        assert!(notes.ends_with(isolated), "{notes:?}");
    }

    /// Names come from phones and backups, and anybody can choose one.
    #[test]
    fn names_stay_text() {
        let bad = "<img src=x onerror=alert(1)>\"'&";
        let mut t = Test::new(&[bad, "B"]);
        let mut o = offer();
        o.title = bad.into();
        o.warnings = vec![bad.into()];
        o.apps[0].name = bad.into();
        o.folders[0].name = bad.into();
        o.rows[0].note = bad.into();
        let mut seen = vec![t.html()];
        t.click("begin", "backup");
        seen.push(t.html());
        t.click("phone", "B");
        t.got(Message::Loaded(Ok(o)));
        t.press("more", "", true, json!({"excludes": bad}));
        t.page.flow.spec.save_to = bad.into();
        seen.push(t.html());
        t.click("edit", "");
        let mut listing = crate::web::folders::sample();
        listing.here = bad.into();
        listing.folders[0].name = bad.into();
        listing.folders[0].path = bad.into();
        listing.error = Some(bad.into());
        t.page.listing = Some(listing);
        t.page.places = vec![(bad.into(), bad.into())];
        seen.push(t.html());
        t.click("back", "");
        t.press("app", bad, false, json!({}));
        assert!(!t.page.flow.offer.apps[0].on, "and still names what it is");
        t.press("option", "encrypt", false, json!({}));
        t.click("next", "");
        seen.push(t.html());
        t.now += READ_CONFIRM;
        t.click("start", "");
        t.got(Message::Ended(Err(bad.into())));
        seen.push(t.html());
        for html in seen {
            assert!(
                !html.contains("<img") && !html.contains("onerror=alert(1)>\""),
                "{html}"
            );
        }
    }
}

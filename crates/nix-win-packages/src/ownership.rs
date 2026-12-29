//! Whose an app is, over many runs in which reads fail or leave an app out, installs fail or are killed,
//! dependencies come along, and other hands add and remove apps. winget can miss an app everywhere until it
//! installs that app itself, and its installers can replace the copy that was there.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use serde_json::json;

use crate::testing::{Fake, Lists, Random, exit, listed, ok, uninstalled_by};
use crate::{Action, AppRecord, Change, Cmd, Manager, Output, npm, winget};

const NAMES: [&str; 5] = ["A.One", "A.Two", "A.Three", "A.Four", "A.Five"];
const NOT_FOUND: i32 = 0x8A15_0014_u32 as i32;

#[derive(Debug, Clone, Copy, PartialEq)]
enum By {
    NixWin,
    /// winget's install for nix-win, which failed all the same.
    Failed,
    Beside,
    Hand,
}

/// An entry in Windows' lists.
#[derive(Debug, Clone)]
struct Key {
    id: String,
    name: String,
    folder: String,
    /// The path of the program that uninstalls it.
    uninstaller: String,
}

#[derive(Debug, Clone)]
struct App {
    version: String,
    by: By,
    /// winget knows the last one.
    keys: Vec<Key>,
    /// Nobody can tell this one from the one that nix-win brought, which went while nix-win didn't look.
    is_swapped: bool,
    /// It came beside another app in a run whose every read was whole, or nix-win tried to install it over
    /// another hand's copy.
    must_be_named: bool,
}

struct Pc {
    random: Random,
    apps: BTreeMap<String, App>,
    /// Left out by every export of winget.
    hidden: Vec<String>,
    /// Only found in an export of winget, and not by id.
    only_exported: Vec<String>,
    /// Not recognised by winget in any way, until its own install of the app.
    unknown: BTreeSet<String>,
    /// Apps of other hands that an installer took away.
    taken: BTreeSet<String>,
    /// Apps that a plan found on the PC, so a rollback knows that they were there before.
    found: BTreeSet<String>,
    missed: BTreeSet<String>,
    keys: usize,
    is_npm: bool,
    /// The run ends during this install.
    is_killed: bool,
    /// Reads tell the truth, and no other hand is at work.
    is_calm: bool,
    a_read_failed: bool,
    brought: BTreeSet<String>,
    seen_gone: BTreeSet<String>,
    was_ever_there: BTreeSet<String>,
    events: Vec<String>,
}

impl Pc {
    fn new(seed: u64) -> Self {
        let mut random =
            Random(0x9E37_79B9_7F4A_7C15 ^ (seed + 1).wrapping_mul(0xA24B_AED4_963E_E407));
        let hidden = random.some(&NAMES, 30);
        let mut only_exported = random.some(&NAMES, 30);
        only_exported.retain(|name| !hidden.contains(name));
        let mut pc = Self {
            hidden,
            only_exported,
            random,
            apps: BTreeMap::new(),
            unknown: BTreeSet::new(),
            taken: BTreeSet::new(),
            found: BTreeSet::new(),
            missed: BTreeSet::new(),
            keys: 0,
            is_npm: false,
            is_killed: false,
            is_calm: false,
            a_read_failed: false,
            brought: BTreeSet::new(),
            seen_gone: BTreeSet::new(),
            was_ever_there: BTreeSet::new(),
            events: Vec::new(),
        };
        for name in pc.random.some(&NAMES, 20) {
            pc.arrive(&name, "1.0.0", By::Hand);
        }
        pc
    }

    /// Some installers always use the same key. A Store app has one with its version.
    fn new_key(&mut self, name: &str, version: &str) -> Key {
        self.keys += self.random.below(2);
        let id = match name {
            "A.Five" => format!(r"MSIX\{name}_{version}_x64__abc"),
            _ => format!(r"ARP\User\X64\{name}-{}", self.keys),
        };
        Key {
            id,
            name: format!("{name} {version}"),
            folder: String::new(),
            uninstaller: match self.random.below(4) {
                0 => String::new(),
                1 => "MsiExec.exe".into(),
                _ => format!(r"C:\Apps\{name}\uninstall.exe"),
            },
        }
    }

    /// The installer runs over the copy that is there.
    fn replace(&mut self, name: &str, version: &str) {
        let mut key = self.new_key(name, version);
        // npm changes a package where it is.
        let way = match self.is_npm {
            true => 0,
            // Most take the old copy away first.
            false if self.is_killed => 5,
            false => self.random.below(7),
        };
        self.events.push(format!("over {name}, way {way}, {key:?}"));
        let app = self.apps.get_mut(name).unwrap();
        app.version = version.into();
        app.must_be_named |= !self.is_npm
            && app.by == By::Hand
            && self.missed.contains(name)
            && !self.taken.contains(name)
            && !self.found.contains(name);
        match way {
            0 | 1 => {}
            2 => app.keys = vec![key],
            3 | 4 => {
                // Another name, and only one thing that tells whose files they are.
                let old = &app.keys[0];
                key.folder = old.folder.to_uppercase();
                key.uninstaller = match old.folder.is_empty() {
                    true => old.uninstaller.to_uppercase().replace('\\', "/"),
                    false => String::new(),
                };
                app.keys.push(key);
            }
            _ => {
                if app.by == By::Hand {
                    self.taken.insert(name.into());
                }
                self.apps.remove(name);
            }
        }
    }

    fn arrive(&mut self, name: &str, version: &str, by: By) {
        self.events.push(format!("{by:?} brings {name}"));
        if self.apps.contains_key(name) {
            self.replace(name, version);
            return;
        }
        let by = match by {
            By::NixWin if self.taken.contains(name) => By::Hand,
            by => by,
        };
        if matches!(by, By::Hand | By::Beside) && self.random.chance(40) {
            self.unknown.insert(name.into());
        }
        let is_seen = !self.unknown.contains(name) && !self.hidden.iter().any(|h| h == name);
        let mut key = self.new_key(name, version);
        if matches!(by, By::Hand | By::Beside) && self.random.chance(50) {
            // An older installer, or the one of another app, has another name for it.
            key.name = format!("Former {name}");
            match self.random.chance(50) {
                true => key.folder = format!(r"C:\Apps\{name}\"),
                false => key.uninstaller = format!(r"C:\Apps\{name}\uninstall.exe"),
            }
        }
        let is_new = self.was_ever_there.insert(name.into());
        let app = App {
            version: version.into(),
            by,
            keys: vec![key],
            is_swapped: self.brought.contains(name) && !self.seen_gone.contains(name),
            must_be_named: is_new && (by == By::Failed || by == By::Beside && is_seen),
        };
        self.apps.insert(name.into(), app);
        if by == By::NixWin {
            self.brought.insert(name.into());
        }
    }

    fn other_hands(&mut self) {
        if self.random.chance(60) {
            return;
        }
        let name = NAMES[self.random.below(NAMES.len())];
        if self.apps.remove(name).is_some() {
            self.seen_gone.remove(name);
            self.events.push(format!("Hand removes {name}"));
        } else {
            self.arrive(name, "1.0.0", By::Hand);
        }
    }

    fn fails(&mut self, percent: usize) -> bool {
        let fails = !self.is_calm && self.random.chance(percent);
        self.a_read_failed |= fails;
        fails
    }

    fn install(&mut self, name: &str, version: &str) -> Output {
        let works = self.random.chance(65);
        self.is_killed = self.random.chance(12);
        self.events.push(format!("install {name}: {works}"));
        if works || self.random.chance(30) {
            self.unknown.remove(name);
            // Of npm and Scoop, nix-win owns what a failed install left.
            let by = match works || self.is_npm {
                true => By::NixWin,
                false => By::Failed,
            };
            self.arrive(name, version, by);
        }
        let other = NAMES[self.random.below(NAMES.len())];
        if !self.is_npm && self.random.chance(30) && !self.apps.contains_key(other) && other != name
        {
            self.arrive(other, "1.0.0", By::Beside);
        }
        if std::mem::take(&mut self.is_killed) {
            self.events.push("killed".into());
            // Unlike a panic, this prints nothing.
            std::panic::resume_unwind(Box::new(Killed));
        }
        exit(i32::from(!works), "")
    }

    fn uninstall(&mut self, name: &str) -> Output {
        if self.random.chance(20) {
            return exit(1, "error");
        }
        self.events.push(format!("uninstall {name}"));
        self.apps.remove(name);

        self.seen_gone.insert(name.into());
        ok("")
    }

    fn winget(&mut self, cmd: &Cmd) -> Output {
        let value = |name: &str| {
            let at = cmd.args.iter().position(|arg| arg == name);
            at.map_or("", |at| cmd.args[at + 1].as_str())
        };
        match cmd.args[0].as_str() {
            "export" => {
                if self.fails(25) {
                    return exit(1, "error");
                }
                let mut listed = Vec::new();
                for (name, app) in self.apps.clone() {
                    let is_exported = self.only_exported.contains(&name) || !self.fails(10);
                    let is_known = !self.unknown.contains(&name) && !self.hidden.contains(&name);
                    if is_known && is_exported {
                        listed.push(json!({ "PackageIdentifier": name, "Version": app.version }));
                    }
                }
                let source = json!({ "Packages": listed, "SourceDetails": { "Name": "winget" } });
                let export = json!({ "Sources": [source] }).to_string();
                std::fs::write(&cmd.args[2], export).unwrap();
                ok("")
            }
            "list" if self.fails(25) => exit(1, "error"),
            "list" if cmd.args[1] == "--details" => {
                let mut names: Vec<_> = self.apps.keys().collect();
                names.retain(|name| !self.unknown.contains(*name) && !self.hidden.contains(name));
                ok(&names
                    .into_iter()
                    .map(|name| format!("(1/9) {}", self.details(name)))
                    .collect::<String>())
            }
            "list" => {
                let id = value("--id");
                let is_missed =
                    self.unknown.contains(id) || self.only_exported.iter().any(|only| only == id);
                match self.apps.get(id) {
                    Some(_) if is_missed => exit(NOT_FOUND, ""),
                    Some(_) if cmd.args.contains(&"--details".into()) => ok(&self.details(id)),
                    Some(app) => ok(&format!("Name Id Version\n---\nApp {id} {}\n", app.version)),
                    None => exit(NOT_FOUND, ""),
                }
            }
            "install" => self.install(value("--id"), value("--version")),
            "uninstall" => self.uninstall(value("--id")),
            other => panic!("winget {other}"),
        }
    }

    fn details(&self, name: &str) -> String {
        let key = self.apps[name].keys.last().unwrap();
        format!("App [{name}]\nVersion: 1\nLocal Identifier: {}\n", key.id)
    }

    fn lists(&mut self) -> anyhow::Result<Vec<winget::Entry>> {
        anyhow::ensure!(!self.fails(15), "access denied");
        let keys = self.apps.values().flat_map(|app| &app.keys);
        let entries = keys.map(|key| {
            let command = format!("\"{}\" /S", key.uninstaller);
            uninstalled_by(&command, listed(&key.id, &key.name, &key.folder))
        });
        Ok(entries.collect())
    }

    fn npm(&mut self, cmd: &Cmd) -> Output {
        match cmd.args[0].as_str() {
            "ls" => {
                if self.fails(15) {
                    return exit(1, "npm error offline");
                }
                let is_whole = !self.fails(15);
                let mut listed = json!({});
                for (name, app) in self.apps.clone() {
                    if is_whole || self.random.chance(50) {
                        listed[name] = json!({ "version": app.version });
                    }
                }
                exit(
                    i32::from(!is_whole),
                    &json!({ "dependencies": listed }).to_string(),
                )
            }
            "install" => {
                let (name, version) = cmd.args[2].split_once('@').unwrap();
                self.install(name, version)
            }
            "uninstall" => self.uninstall(&cmd.args[2]),
            other => panic!("npm {other}"),
        }
    }
}

struct Killed;

/// What a run leaves in the record, which is only the plan's when the run is killed.
fn unless_killed(
    pc: &RefCell<Pc>,
    expected: AppRecord,
    apply: impl FnOnce() -> AppRecord,
) -> AppRecord {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(apply)) {
        Ok(record) => record,
        Err(why) if why.is::<Killed>() => {
            pc.borrow_mut().a_read_failed = true;
            expected
        }
        Err(why) => std::panic::resume_unwind(why),
    }
}

/// What one manager does with the names that are wanted, not wanted, and left.
trait Subject {
    const MANAGER: Manager;
    fn switch(&self, wanted: &[String], absent: &[String], pc: &RefCell<Pc>) -> Option<AppRecord>;
    fn go_back(&self, gone: Vec<String>, left: BTreeMap<String, String>) -> Vec<Change>;
}

fn before_apply(pc: &RefCell<Pc>, plan: &crate::Plan) {
    let mut pc = pc.borrow_mut();
    pc.missed.clear();
    for change in &plan.changes {
        pc.events.push(format!("plan {change}"));
        if matches!(change.action, Action::Install { .. }) {
            pc.seen_gone.insert(change.name.clone());
            pc.missed.insert(change.name.clone());
        } else if change.is_change() {
            pc.found.insert(change.name.clone());
        }
    }
    pc.other_hands();
}

impl Subject for winget::Winget<'_> {
    const MANAGER: Manager = Manager::Winget;

    fn switch(&self, wanted: &[String], absent: &[String], pc: &RefCell<Pc>) -> Option<AppRecord> {
        let package = |id: &String| winget::Package {
            id: id.clone(),
            version: Some(["1.0.0", "2.0.0"][pc.borrow_mut().random.below(2)].into()),
            source: "winget".into(),
            allow_downgrade: true,
        };
        let desired = winget::Desired {
            packages: wanted.iter().map(package).collect(),
            absent: absent.to_vec(),
            ..winget::Desired::default()
        };
        let plan = winget::compare(&desired, &self.read(&desired).ok()?).unwrap();
        before_apply(pc, &plan);
        Some(unless_killed(pc, plan.expected(), || {
            self.apply(&plan, &|_| pc.borrow_mut().other_hands()).apps
        }))
    }

    fn go_back(&self, absent: Vec<String>, left: BTreeMap<String, String>) -> Vec<Change> {
        let desired = winget::Desired {
            absent,
            left,
            ..winget::Desired::default()
        };
        let plan = winget::compare(&desired, &self.read(&desired).unwrap()).unwrap();
        assert_eq!(plan.problems, []);
        plan.changes.clone()
    }
}

impl Subject for npm::Npm<'_> {
    const MANAGER: Manager = Manager::Npm;

    fn switch(&self, wanted: &[String], absent: &[String], pc: &RefCell<Pc>) -> Option<AppRecord> {
        let package = |name: &String| npm::Package {
            name: name.clone(),
            version: ["1.0.0", "2.0.0"][pc.borrow_mut().random.below(2)].into(),
        };
        let desired = npm::Desired {
            packages: wanted.iter().map(package).collect(),
            retired: absent.to_vec(),
            ..npm::Desired::default()
        };
        let plan = npm::compare(&desired, &self.read().ok()?).unwrap();
        before_apply(pc, &plan);
        Some(unless_killed(pc, plan.expected(), || {
            self.apply(&plan, &|_| pc.borrow_mut().other_hands()).apps
        }))
    }

    fn go_back(&self, retired: Vec<String>, left: BTreeMap<String, String>) -> Vec<Change> {
        let desired = npm::Desired {
            retired,
            left,
            ..npm::Desired::default()
        };
        let plan = npm::compare(&desired, &self.read().unwrap()).unwrap();
        assert_eq!(plan.problems, []);
        plan.changes.clone()
    }
}

/// How many apps a rollback would remove and leave.
fn live<S: Subject>(manager: &S, pc: &RefCell<Pc>) -> (usize, usize) {
    let mut records = Vec::new();
    for _ in 0..3 {
        let (wanted, absent) = {
            let mut pc = pc.borrow_mut();
            pc.a_read_failed = false;
            pc.events.push("run".into());
            pc.other_hands();
            let wanted = pc.random.some(&NAMES, 50);
            let mut absent = pc.random.some(&NAMES, 10);
            absent.retain(|name| !wanted.contains(name));
            (wanted, absent)
        };
        let there_before: Vec<_> = pc.borrow().apps.keys().cloned().collect();
        if let Some(record) = manager.switch(&wanted, &absent, pc) {
            let apps = serde_json::to_string(&record).unwrap();
            pc.borrow_mut().events.push(format!("record {apps}"));
            records.push(serde_json::from_str::<AppRecord>(&apps).unwrap());
        }
        let mut pc = pc.borrow_mut();
        let is_whole = !pc.a_read_failed;
        for (name, app) in &mut pc.apps {
            app.must_be_named &= is_whole || there_before.contains(name);
        }
    }
    pc.borrow_mut().is_calm = true;
    let since = AppRecord::since(&records, S::MANAGER);
    let changes = manager.go_back(since.ours, since.left);
    let pc = pc.borrow();
    let story = || format!("{changes:#?}\n{:#?}\n{}", pc.apps, pc.events.join("\n"));
    let goes = |change: &&Change| change.action == Action::Uninstall;
    for change in changes.iter().filter(goes) {
        let app = &pc.apps[&change.name];
        assert!(
            app.by == By::NixWin || app.is_swapped,
            "{}: {}",
            change.name,
            story()
        );
    }
    for (name, _) in pc.apps.iter().filter(|(_, app)| app.must_be_named) {
        let is_left = |c: &Change| c.name == *name && matches!(c.action, Action::Leave { .. });
        assert!(changes.iter().any(is_left), "{name}: {}", story());
    }
    let gone = changes.iter().filter(goes).count();
    (gone, changes.len() - gone)
}

fn for_many_pcs(live: impl Fn(&Rc<RefCell<Pc>>) -> (usize, usize)) {
    let (mut gone, mut left) = (0, 0);
    for seed in 0..500 {
        let counts = live(&Rc::new(RefCell::new(Pc::new(seed))));
        gone += counts.0;
        left += counts.1;
    }
    assert!(gone > 50 && left > 50, "{gone} removed and {left} left");
}

#[test]
fn a_rollback_removes_only_winget_apps_that_nix_win_was_seen_to_bring() {
    let temp = tempfile::tempdir().unwrap();
    for_many_pcs(|pc| {
        let world = pc.clone();
        let runner = Fake::new(move |cmd| world.borrow_mut().winget(cmd));
        let world = pc.clone();
        let windows = Lists::new(move || world.borrow_mut().lists());
        let winget = winget::Winget {
            runner: &runner,
            windows: &windows,
            program: "winget".into(),
            scratch: temp.path().into(),
            scoop_apps: vec![temp.path().join("scoop/apps")],
        };
        live(&winget, pc)
    });
}

#[test]
fn a_rollback_removes_only_npm_packages_that_nix_win_was_seen_to_bring() {
    for_many_pcs(|pc| {
        pc.borrow_mut().is_npm = true;
        let world = pc.clone();
        let runner = Fake::new(move |cmd| world.borrow_mut().npm(cmd));
        let npm = npm::Npm {
            runner: &runner,
            program: "npm".into(),
            env: Vec::new(),
        };
        live(&npm, pc)
    });
}

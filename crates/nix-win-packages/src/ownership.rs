//! Whose an app is, over many runs in which reads fail or leave an app out, installs fail, dependencies come
//! along, and other hands add and remove apps.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;

use serde_json::json;

use crate::testing::{Fake, Random, exit, ok};
use crate::{Action, AppRecord, Change, Cmd, Manager, Output, Report, npm, winget};

const NAMES: [&str; 5] = ["A.One", "A.Two", "A.Three", "A.Four", "A.Five"];
const NOT_FOUND: i32 = 0x8A15_0014_u32 as i32;

#[derive(Debug, Clone, Copy, PartialEq)]
enum By {
    NixWin,
    Beside,
    Hand,
}

#[derive(Debug, Clone)]
struct App {
    version: String,
    by: By,
    /// Nobody can tell this one from the one that nix-win brought, which went while nix-win didn't look.
    is_swapped: bool,
    /// Every read of the run that brought it beside another app was whole.
    must_be_named: bool,
}

struct Pc {
    random: Random,
    apps: BTreeMap<String, App>,
    /// Left out by every export of winget.
    hidden: Vec<String>,
    /// Only found in an export of winget, and not by id.
    only_exported: Vec<String>,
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

    fn arrive(&mut self, name: &str, version: &str, by: By) {
        self.events.push(format!("{by:?} brings {name}"));
        if let Some(app) = self.apps.get_mut(name) {
            app.version = version.into();
            return;
        }
        let is_new = self.was_ever_there.insert(name.into());
        let app = App {
            version: version.into(),
            by,
            is_swapped: self.brought.contains(name) && !self.seen_gone.contains(name),
            must_be_named: by == By::Beside && is_new && !self.hidden.iter().any(|h| h == name),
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

    fn install(&mut self, name: &str, version: &str, can_bring_more: bool) -> Output {
        let works = self.random.chance(65);
        self.events.push(format!("install {name}: {works}"));
        if works || self.random.chance(30) {
            self.arrive(name, version, By::NixWin);
        }
        let other = NAMES[self.random.below(NAMES.len())];
        if can_bring_more
            && self.random.chance(30)
            && !self.apps.contains_key(other)
            && other != name
        {
            self.arrive(other, "1.0.0", By::Beside);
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
        if cmd.program == Path::new("powershell.exe") {
            return ok("App\tC:\\App\\uninstall.exe\n");
        }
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
                    if !self.hidden.contains(&name) && is_exported {
                        listed.push(json!({ "PackageIdentifier": name, "Version": app.version }));
                    }
                }
                let source = json!({ "Packages": listed, "SourceDetails": { "Name": "winget" } });
                let export = json!({ "Sources": [source] }).to_string();
                std::fs::write(&cmd.args[2], export).unwrap();
                ok("")
            }
            "list" if cmd.args[1] == "--details" => {
                let names = self.apps.keys();
                ok(&names
                    .map(|name| format!("(1/9) App [{name}]\nX: 1\n"))
                    .collect::<String>())
            }
            "list" if self.fails(25) => exit(1, "error"),
            "list" if self.only_exported.iter().any(|id| id == value("--id")) => {
                exit(NOT_FOUND, "")
            }
            "list" => match self.apps.get(value("--id")) {
                Some(app) => ok(&format!(
                    "Name Id Version\n---\nApp {} {}\n",
                    value("--id"),
                    app.version
                )),
                None => exit(NOT_FOUND, ""),
            },
            "install" => self.install(value("--id"), value("--version"), true),
            "uninstall" => self.uninstall(value("--id")),
            other => panic!("winget {other}"),
        }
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
                self.install(name, version, false)
            }
            "uninstall" => self.uninstall(&cmd.args[2]),
            other => panic!("npm {other}"),
        }
    }
}

/// What one manager does with the names that are wanted, not wanted, and left.
trait Subject {
    const MANAGER: Manager;
    fn switch(&self, wanted: &[String], absent: &[String], pc: &RefCell<Pc>) -> Option<Report>;
    fn go_back(&self, gone: Vec<String>, left: BTreeMap<String, String>) -> Vec<Change>;
}

fn before_apply(pc: &RefCell<Pc>, plan: &crate::Plan) {
    let mut pc = pc.borrow_mut();
    for change in &plan.changes {
        pc.events.push(format!("plan {change}"));
        if matches!(change.action, Action::Install { .. }) {
            pc.seen_gone.insert(change.name.clone());
        }
    }
    pc.other_hands();
}

impl Subject for winget::Winget<'_> {
    const MANAGER: Manager = Manager::Winget;

    fn switch(&self, wanted: &[String], absent: &[String], pc: &RefCell<Pc>) -> Option<Report> {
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
        Some(self.apply(&plan, &|_| pc.borrow_mut().other_hands()))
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

    fn switch(&self, wanted: &[String], absent: &[String], pc: &RefCell<Pc>) -> Option<Report> {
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
        Some(self.apply(&plan, &|_| pc.borrow_mut().other_hands()))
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
        let report = manager.switch(&wanted, &absent, pc);
        if let Some(report) = &report {
            let apps = serde_json::to_string(&report.apps).unwrap();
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
        let winget = winget::Winget {
            runner: &runner,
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
        let world = pc.clone();
        let runner = Fake::new(move |cmd| world.borrow_mut().npm(cmd));
        let npm = npm::Npm {
            runner: &runner,
            program: "npm".into(),
        };
        live(&npm, pc)
    });
}

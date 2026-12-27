use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use nix_win_system::elevate::{Pretend, pretend};
use nix_win_system::testing::{FakePc, FakeService, Random};
use nix_win_system::{Key, RawValue, StartType, nova_nix_takes};
use serde_json::json;

use super::*;
use crate::state::Disk;
use crate::wanted::Want;

/// A PC, everything a switch works with on it, and the state that was saved last.
struct Bench {
    fake: FakePc,
    user: FakeNova,
    administrator: FakeAdministrator,
    apps: FakeApps,
    saved: Rc<RefCell<String>>,
    replaced: Rc<RefCell<Vec<Vec<u8>>>>,
    said: RefCell<Vec<String>>,
}

struct MemoryDisk {
    fake: FakePc,
    saved: Rc<RefCell<String>>,
    replaced: Rc<RefCell<Vec<Vec<u8>>>>,
}

impl Disk for MemoryDisk {
    fn save(&self, state: &str) -> Result<()> {
        self.fake.wrote()?;
        *self.saved.borrow_mut() = state.to_string();
        Ok(())
    }

    fn keep_replaced(&self, path: &Path, contents: &[u8]) -> Result<PathBuf> {
        self.replaced.borrow_mut().push(contents.to_vec());
        Ok(path.to_path_buf())
    }
}

struct FakeAdministrator {
    how: Cell<Pretend>,
    prompts: Cell<usize>,
}

impl Administrator for FakeAdministrator {
    fn run(&self, pc: &Pc, operations: Vec<Operation>) -> Result<Elevated> {
        self.prompts.set(self.prompts.get() + 1);
        pretend(pc, operations, self.how.get())
    }
}

type Place = (Key, String, Option<RawValue>);
type Book = Vec<(Setting, Record)>;

/// Does with registry values what nova-nix does: all or nothing, and a run that was stopped is
/// taken back by the next one.
struct FakeNova {
    fake: FakePc,
    plans: RefCell<BTreeMap<PathBuf, Vec<RegistryValue>>>,
    book: RefCell<Book>,
    stopped: RefCell<Option<(Vec<Place>, Book)>>,
    calls: RefCell<Vec<&'static str>>,
}

impl FakeNova {
    fn take_back(&self) -> Result<()> {
        let stopped = self.stopped.borrow().clone();
        if let Some((places, book)) = stopped {
            let pc = self.fake.pc();
            for (key, name, value) in places {
                match value {
                    Some(value) => pc.registry.set(&key, &name, &value)?,
                    None => pc.registry.delete_value(&key, &name)?,
                }
            }
            *self.book.borrow_mut() = book;
            *self.stopped.borrow_mut() = None;
        }
        Ok(())
    }

    fn edited(&self) -> Vec<String> {
        let pc = self.fake.pc();
        let book = self.book.borrow();
        let edited = book.iter().filter(|(setting, _)| !is_so(setting, &pc));
        edited.map(|(setting, _)| setting.target()).collect()
    }

    fn go_to(&self, wanted: &[RegistryValue]) -> Result<()> {
        self.take_back()?;
        let pc = self.fake.pc();
        let held = self.book.borrow().clone();
        let wanted: Vec<Setting> = wanted.iter().cloned().map(Setting::Registry).collect();
        let all = held.iter().map(|(setting, _)| setting).chain(&wanted);
        let mut places = Vec::new();
        for setting in all {
            let Setting::Registry(value) = setting else {
                unreachable!()
            };
            let found = pc.registry.get(&value.key, &value.name)?;
            places.push((value.key.clone(), value.name.clone(), found));
        }
        *self.stopped.borrow_mut() = Some((places, held.clone()));
        let work = || -> Result<Book> {
            let mut book = Vec::new();
            for (setting, mut record) in held.iter().cloned().rev() {
                match wanted.iter().any(|want| want.key() == setting.key()) {
                    true => book.insert(0, (setting, record)),
                    false => drop(setting.undo(&pc, &mut record)?),
                }
            }
            for want in &wanted {
                let at = book.iter().position(|(held, _)| held.key() == want.key());
                let mut record = want.record(&pc, at.map(|at| &book[at].1))?;
                want.apply(&pc, &mut record)?;
                match at {
                    Some(at) => book[at] = (want.clone(), record),
                    None => book.push((want.clone(), record)),
                }
            }
            Ok(book)
        };
        match work() {
            Ok(book) => {
                *self.book.borrow_mut() = book;
                *self.stopped.borrow_mut() = None;
                Ok(())
            }
            Err(error) => {
                self.take_back()?;
                Err(error)
            }
        }
    }
}

impl UserPart for FakeNova {
    fn changes(&self, _: &Path, force: bool) -> Result<String> {
        // Like nova-nix, this looks at the PC as it is once a stopped run is taken back.
        if self.stopped.borrow().is_none() && !force && !self.edited().is_empty() {
            bail!("nova-nix refuses: {:?}", self.edited());
        }
        Ok(String::new())
    }

    fn switch(&self, plan: &Path, force: bool) -> Result<String> {
        self.calls.borrow_mut().push("switch");
        self.changes(plan, force)?;
        let wanted = self.plans.borrow()[plan].clone();
        self.go_to(&wanted)?;
        Ok(String::new())
    }

    fn remove(&self) -> Result<String> {
        self.calls.borrow_mut().push("remove");
        self.go_to(&[])?;
        Ok(String::new())
    }
}

/// A package manager that only knows names. An app called `broken` fails.
#[derive(Clone)]
struct FakeApps {
    fake: FakePc,
    plans: Rc<RefCell<BTreeMap<PathBuf, BTreeSet<String>>>>,
    installed: Rc<RefCell<BTreeSet<String>>>,
    since: Rc<RefCell<Vec<Value>>>,
}

struct FakeChanges {
    apps: FakeApps,
    install: Vec<String>,
    remove: Vec<String>,
}

impl Apps for FakeApps {
    fn compare(&self, plan: &Path, goal: AppsGoal) -> Result<Box<dyn AppChanges>> {
        let wanted = self.plans.borrow().get(plan).cloned().unwrap_or_default();
        let installed = self.installed.borrow();
        let since = match goal {
            AppsGoal::Switch => Vec::new(),
            AppsGoal::Rollback(since) => since,
        };
        let added: BTreeSet<&str> = since
            .iter()
            .flat_map(|record| record["installed"].as_array().unwrap())
            .filter_map(Value::as_str)
            .collect();
        let remove = installed.iter().filter(|app| added.contains(app.as_str()));
        let remove = remove.filter(|app| !wanted.contains(*app));
        let changes = FakeChanges {
            apps: self.clone(),
            remove: remove.cloned().collect(),
            install: wanted.difference(&installed).cloned().collect(),
        };
        *self.since.borrow_mut() = since;
        Ok(Box::new(changes))
    }
}

impl AppChanges for FakeChanges {
    fn lines(&self) -> Vec<String> {
        self.install
            .iter()
            .map(|app| format!("install {app}"))
            .collect()
    }

    fn problems(&self) -> Vec<String> {
        Vec::new()
    }

    fn expected(&self) -> Value {
        json!({ "installed": self.install, "expected": true })
    }

    fn apply(&self, _: &dyn Fn(&str)) -> (Value, Result<()>) {
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for app in &self.install {
            if app == "broken" || self.apps.fake.wrote().is_err() {
                failed.push(app.clone());
            } else {
                self.apps.installed.borrow_mut().insert(app.clone());
                done.push(app.clone());
            }
        }
        for app in &self.remove {
            match self.apps.fake.wrote() {
                Ok(()) => drop(self.apps.installed.borrow_mut().remove(app)),
                Err(_) => failed.push(app.clone()),
            }
        }
        let result = match failed.as_slice() {
            [] => Ok(()),
            failed => Err(anyhow::anyhow!("these apps failed: {}", failed.join(", "))),
        };
        (json!({ "installed": done }), result)
    }
}

fn bench() -> Bench {
    let fake = FakePc::default();
    let saved = Rc::new(RefCell::new(
        serde_json::to_string(&State::default()).unwrap(),
    ));
    Bench {
        user: FakeNova {
            fake: fake.clone(),
            plans: RefCell::default(),
            book: RefCell::default(),
            stopped: RefCell::default(),
            calls: RefCell::default(),
        },
        administrator: FakeAdministrator {
            how: Cell::new(Pretend::Agree),
            prompts: Cell::new(0),
        },
        apps: FakeApps {
            fake: fake.clone(),
            plans: Rc::default(),
            installed: Rc::default(),
            since: Rc::default(),
        },
        fake,
        saved,
        replaced: Rc::default(),
        said: RefCell::default(),
    }
}

impl Bench {
    /// A plan of these settings, split between nova-nix and win-rebuild as a real one is.
    fn plan(&self, name: &str, settings: Vec<Setting>) -> Wanted {
        let path = PathBuf::from(format!("plans/{name}/plan.json"));
        let pc = self.fake.pc();
        let (mut by_nova_nix, mut own) = (Vec::new(), Vec::new());
        for setting in settings {
            match setting {
                Setting::Registry(value) if nova_nix_takes(&value) => by_nova_nix.push(value),
                setting => own.extend(setting.parts(&pc).unwrap()),
            }
        }
        let mut plans = self.user.plans.borrow_mut();
        plans.insert(path.clone(), by_nova_nix.clone());
        let want = |setting: Setting| Want {
            option: format!("option of {}", setting.target()),
            setting,
        };
        Wanted {
            path,
            user: None,
            by_nova_nix: by_nova_nix.len(),
            user_registry: by_nova_nix,
            settings: own.into_iter().map(want).collect(),
            not_applied: Vec::new(),
        }
    }

    fn with_apps(&self, wanted: &Wanted, apps: &[&str]) {
        let apps = apps.iter().map(|app| app.to_string()).collect();
        self.apps
            .plans
            .borrow_mut()
            .insert(wanted.path.clone(), apps);
    }

    fn state(&self) -> State {
        State::parse(&self.saved.borrow()).unwrap()
    }

    // As a new process does: with the state that was saved, and nothing else.
    fn run<T>(&self, work: impl FnOnce(&Engine, &mut Open) -> T) -> T {
        let pc = self.fake.pc();
        let say = |text: &str| self.said.borrow_mut().push(text.to_string());
        let engine = Engine {
            pc: &pc,
            user: &self.user,
            administrator: &self.administrator,
            apps: Some(&self.apps),
            say: &say,
        };
        let disk = MemoryDisk {
            fake: self.fake.clone(),
            saved: self.saved.clone(),
            replaced: self.replaced.clone(),
        };
        work(
            &engine,
            &mut Open::new(self.state(), Box::new(disk)).unwrap(),
        )
    }

    fn try_switch(&self, wanted: &Wanted, target: Target, force: bool) -> Result<Done> {
        self.run(|engine, open| engine.switch(open, None, wanted, target, force))
    }

    fn switch(&self, wanted: &Wanted) -> Done {
        self.try_switch(wanted, Target::Config, false).unwrap()
    }

    fn rollback(&self, wanted: &Wanted, to: u64) -> Done {
        let target = Target::Generation(to);
        self.try_switch(wanted, target, false).unwrap()
    }

    fn restore(&self) -> Done {
        self.run(|engine, open| engine.restore(open)).unwrap()
    }
}

fn setting(kind: &str, value: Value) -> Setting {
    serde_json::from_value(json!({ "kind": kind, "value": value })).unwrap()
}

fn registry(key: &str, name: &str, value: Value) -> Setting {
    setting(
        "registry",
        json!({ "key": key, "name": name, "value": value }),
    )
}

fn add_service(fake: &FakePc, name: &str, startup_type: StartType, running: bool) {
    let service = FakeService {
        startup_type,
        running,
        driver: false,
    };
    fake.world().services.insert(name.into(), service);
}

const POLICIES: &str = "HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\Explorer";

const TARGETS: usize = 20;

// One of the settings, by a number that stays with its target.
fn random_setting(random: &mut Random, target: usize) -> Setting {
    let on = random.chance();
    let data = |random: &mut Random| {
        let values = [
            json!(1),
            json!("text"),
            json!({ "type": "absent" }),
            json!({ "type": "binary", "value": "0102" }),
        ];
        random.pick(&values).clone()
    };
    match target {
        // nova-nix takes some of their values, and win-rebuild the others.
        0 => registry("HKCU\\Software\\N", "A", data(random)),
        1 => registry("HKCU\\Software\\N\\In", "B", data(random)),
        2 => registry("HKCU\\Software\\N", "C", json!(random.below(3))),
        3 => registry("HKLM\\SOFTWARE\\M\\In", "V", data(random)),
        4 => registry("HKLM\\SOFTWARE\\M", "W", data(random)),
        5 | 6 => {
            let start = *random.pick(&["automatic", "manual", "disabled"]);
            let name = if target == 5 { "a" } else { "b" };
            let mut value = json!({ "name": name, "startupType": start });
            if random.chance() {
                value["running"] = json!(on && start != "disabled");
            }
            setting("service", value)
        }
        7 => {
            let value = *random.pick(&["a", "%b%"]);
            setting("machineVariable", json!({ "name": "X", "value": value }))
        }
        8 => setting("machinePathEntry", json!({ "entry": "C:\\New" })),
        9 | 10 => {
            let name = if target == 9 { "f" } else { "g" };
            let contents = *random.pick(&["", "YQ==", "YmI="]);
            let path = format!("D:\\data\\new\\{name}");
            setting("file", json!({ "path": path, "contents": contents }))
        }
        11 => setting("optionalFeature", json!({ "name": "wsl", "enable": on })),
        12 => setting("hibernate", json!({ "enable": on })),
        13 => {
            let program = *random.pick(&["a.exe", "b.exe"]);
            let create = json!({ "program": program, "triggers": [{ "type": "logon" }] });
            let value = json!({ "path": "\\x\\y\\T", "enable": on, "create": create });
            setting("scheduledTask", value)
        }
        14 | 15 => {
            let value = json!({ "name": "s", "text": "x", "admin": target == 15 });
            setting("activationScript", value)
        }
        16 => registry(POLICIES, "DisableSearchBoxSuggestions", json!(1)),
        17 => setting("taskbar", json!({ "pins": ["C:\\arke.exe"] })),
        18 => {
            let link = json!({ "target": random.pick(&["C:\\x.exe", "C:\\y.exe"]) });
            let value = json!({ "path": "C:\\menu\\new\\a.lnk", "link": link });
            setting("shortcut", value)
        }
        _ => setting(
            "service",
            json!({ "name": "none", "startupType": "manual" }),
        ),
    }
}

fn random_pc(random: &mut Random) -> Bench {
    let bench = bench();
    let fake = &bench.fake;
    for name in ["a", "b"] {
        let start = *random.pick(&[StartType::Automatic, StartType::Manual, StartType::Disabled]);
        let running = random.chance() && start != StartType::Disabled;
        add_service(fake, name, start, running);
    }
    fake.world().features.insert("wsl".into(), random.chance());
    fake.world().hibernate = random.chance();
    let pc = fake.pc();
    pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
    let path = "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
    put(&pc, path, "Path", "C:\\Windows");
    for (key, name) in [
        ("HKCU\\Software\\N", "A"),
        ("HKCU\\Software\\N", "C"),
        ("HKLM\\SOFTWARE\\M\\In", "V"),
    ] {
        if random.chance() {
            put(&pc, key, name, "theirs");
        }
    }
    if random.chance() {
        pc.files
            .write("D:\\data\\new\\f".as_ref(), b"theirs")
            .unwrap();
    }
    bench
}

fn put(pc: &Pc, key: &str, name: &str, text: &str) {
    let value = RawValue::text(text);
    let key = Key::parse(key).unwrap();
    pc.registry.set(&key, name, &value).unwrap();
}

// What each setting finds, without the empty keys and folders around it.
fn seen(pc: &Pc, settings: &BTreeMap<String, Setting>) -> BTreeMap<String, Value> {
    let read = |setting: &Setting| {
        let mut state = setting.read(pc).unwrap();
        if let Some(state) = state.as_object_mut() {
            state.retain(|name, _| !name.starts_with("missing"));
        }
        state
    };
    let found = settings.values().map(|s| (s.target(), read(s)));
    found.collect()
}

fn waits(done: &Done, kept: &Kept) -> bool {
    let target = kept.setting.target();
    done.waits.iter().any(|why| why.starts_with(&target))
}

fn assert_reached(bench: &Bench, wanted: &Wanted, done: &Done, context: &str) {
    let pc = bench.fake.pc();
    let own = wanted.settings.iter().map(|want| want.setting.clone());
    let user = wanted.user_registry.iter().cloned().map(Setting::Registry);
    for setting in own.chain(user).filter(|setting| !is_script(setting)) {
        let live = setting.read(&pc).unwrap();
        let compared = setting.compare(&live).unwrap();
        assert!(
            matches!(compared, Comparison::Same | Comparison::NotHere(_)),
            "{context}\n{setting:?}: {compared:?}"
        );
    }
    let state = bench.state();
    let keys: BTreeSet<String> = wanted.settings.iter().map(|w| w.setting.key()).collect();
    for kept in &state.settings {
        assert!(
            keys.contains(&kept.setting.key()) || waits(done, kept),
            "{context}\n{kept:?}"
        );
    }
    let kept: BTreeSet<String> = state.settings.iter().map(|k| k.setting.key()).collect();
    assert!(kept.is_superset(&keys), "{context}");
}

#[test]
fn any_failure_or_kill_leaves_a_pc_that_switches_rolls_back_and_restores() {
    let seeds = match std::env::var("NIX_WIN_SEEDS") {
        Ok(range) => {
            let (from, to) = range.split_once("..").unwrap();
            from.parse().unwrap()..to.parse().unwrap()
        }
        Err(_) => 0..300,
    };
    for seed in seeds {
        let random = &mut Random::new(seed);
        let bench = random_pc(random);
        let pc = bench.fake.pc();
        let mut generations: Vec<Wanted> = Vec::new();
        let mut settings: BTreeMap<String, Setting> = BTreeMap::new();
        let mut steps = Vec::new();
        let mut last: BTreeMap<usize, Setting> = BTreeMap::new();
        let mut plans: Vec<(String, Vec<Setting>)> = Vec::new();
        for number in 0..2 + random.below(3) {
            last.retain(|_, _| random.below(3) > 0);
            for _ in 0..random.below(6) {
                let target = random.below(TARGETS);
                last.insert(target, random_setting(random, target));
            }
            plans.push((number.to_string(), last.values().cloned().collect()));
        }
        for (_, wanted) in &plans {
            for part in wanted.iter().flat_map(|s| s.clone().parts(&pc).unwrap()) {
                settings.insert(part.key(), part);
            }
        }
        let before = seen(&pc, &settings);

        for (name, wanted) in plans {
            let wanted = bench.plan(&name, wanted);
            let how = [
                Pretend::Agree,
                Pretend::Agree,
                Pretend::Decline,
                Pretend::EndAfter(random.below(3)),
                Pretend::LoseResults,
            ];
            bench.administrator.how.set(*random.pick(&how));
            let (writes, for_good) = (random.below(60), random.chance());
            bench.fake.refuse_after(writes, for_good);
            let numbers = bench.state().generations;
            let older = random.below(4) == 0 && !numbers.is_empty();
            let done = if random.below(8) == 0 {
                steps.push("restore".to_string());
                bench.run(|engine, open| engine.restore(open))
            } else if older {
                let generation = random.pick(&numbers).clone();
                let plan = generations
                    .iter()
                    .find(|w| w.path.ends_with(format!("{}/plan.json", generation.plan)));
                steps.push(format!("rollback to {}", generation.number));
                let target = Target::Generation(generation.number);
                bench.try_switch(plan.unwrap(), target, false)
            } else {
                let wants = wanted.settings.iter().map(|want| &want.setting);
                let wants = wants
                    .chain(
                        wanted
                            .user_registry
                            .iter()
                            .cloned()
                            .map(Setting::Registry)
                            .collect::<Vec<_>>()
                            .iter(),
                    )
                    .map(|s| serde_json::to_string(s).unwrap())
                    .collect::<Vec<_>>();
                steps.push(format!("switch to\n    {}", wants.join("\n    ")));
                bench.try_switch(&wanted, Target::Config, false)
            };
            let refused = bench.fake.refuse_none();
            steps.push(format!(
                "{:?}, {writes} writes, for good {for_good}, refused {refused}: {done:#?}",
                bench.administrator.how.get()
            ));
            generations.push(wanted);
        }

        bench.administrator.how.set(Pretend::Agree);
        let context = |steps: &Vec<String>| format!("seed {seed}\n{}", steps.join("\n"));
        for at in [generations.len() - 1, random.below(generations.len())] {
            let done = bench.try_switch(&generations[at], Target::Config, false);
            steps.push(format!("then to {at}: {done:#?}"));
            let done = done.unwrap_or_else(|e| panic!("{e:#}\n{}", context(&steps)));
            assert_eq!(done.problems, Vec::<String>::new(), "{}", context(&steps));
            assert_reached(&bench, &generations[at], &done, &context(&steps));
        }
        let state = bench.state();
        let older = random.pick(&state.generations).clone();
        let wanted = generations
            .iter()
            .find(|w| w.path.ends_with(format!("{}/plan.json", older.plan)))
            .unwrap();
        let done = bench.rollback(wanted, older.number);
        steps.push(format!("rollback to {}: {done:#?}", older.number));
        assert_eq!(done.problems, Vec::<String>::new(), "{}", context(&steps));
        assert_reached(&bench, wanted, &done, &context(&steps));

        let done = bench.restore();
        steps.push(format!("restore: {done:#?}"));
        assert_eq!(done.problems, Vec::<String>::new(), "{}", context(&steps));
        let left = bench.said.borrow();
        for (target, was) in &before {
            let now = &seen(&pc, &settings)[target];
            assert!(
                now == was || left.iter().any(|left| left.contains(target)),
                "{target} was {was}, now {now}\n{}",
                context(&steps)
            );
        }
        let state = bench.state();
        assert!(
            state.settings.iter().all(|kept| waits(&done, kept)),
            "{}",
            context(&steps)
        );
        assert!(!state.nova_nix && state.current.is_none());
    }
}

fn binary(name: &str, hex: &str) -> Setting {
    let value = json!({ "type": "binary", "value": hex });
    registry("HKCU\\Software\\N", name, value)
}

fn live(bench: &Bench, setting: &Setting) -> Value {
    setting.read(&bench.fake.pc()).unwrap()["value"].clone()
}

#[test]
fn a_hand_edit_stops_the_switch_until_it_is_forced() {
    let bench = bench();
    let file = setting("file", json!({ "path": "D:\\data\\f", "contents": "YQ==" }));
    let newer = setting("file", json!({ "path": "D:\\data\\f", "contents": "YmI=" }));
    bench.switch(&bench.plan("1", vec![file]));
    let pc = bench.fake.pc();
    pc.files.write("D:\\data\\f".as_ref(), b"mine").unwrap();
    let saved = bench.state();

    let next = bench.plan("2", vec![newer, binary("A", "01")]);
    let refusal = bench.try_switch(&next, Target::Config, false).unwrap_err();
    assert!(refusal.to_string().contains("D:\\data\\f"), "{refusal}");
    assert_eq!(bench.state(), saved);
    assert_eq!(live(&bench, &binary("A", "01")), json!("absent"));

    let done = bench.try_switch(&next, Target::Config, true).unwrap();
    assert_eq!(done.problems, Vec::<String>::new());
    assert_eq!(*bench.replaced.borrow(), [b"mine".to_vec()]);
    assert_eq!(
        pc.files.read("D:\\data\\f".as_ref()).unwrap().unwrap(),
        b"bb"
    );
}

#[test]
fn a_value_moves_between_nova_nix_and_win_rebuild_and_its_original_comes_back() {
    let bench = bench();
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "theirs");
    let theirs = live(&bench, &binary("A", "01"));
    let text = |text: &str| registry("HKCU\\Software\\N", "A", json!(text));
    for (name, wanted) in [
        ("1", text("one")),
        ("2", binary("A", "02")),
        ("3", text("three")),
        ("4", binary("A", "04")),
    ] {
        let plan = bench.plan(name, vec![wanted]);
        assert_eq!(bench.switch(&plan).problems, Vec::<String>::new());
        let left_to_us = bench.state().settings.len();
        assert_eq!(left_to_us + plan.by_nova_nix, 1);
    }
    bench.restore();
    assert_eq!(live(&bench, &binary("A", "01")), theirs);
}

#[test]
fn a_declined_prompt_leaves_the_rest_done_and_the_next_switch_completes_it() {
    let bench = bench();
    let machine = registry("HKLM\\SOFTWARE\\M", "W", json!(1));
    let plan = bench.plan("1", vec![machine.clone(), binary("A", "01")]);
    bench.administrator.how.set(Pretend::Decline);
    let done = bench.switch(&plan);
    assert!(done.problems[0].contains("declined"), "{done:?}");
    assert_eq!(live(&bench, &machine), json!("absent"));
    assert_ne!(live(&bench, &binary("A", "01")), json!("absent"));
    let ended = &bench.state().generations[0].ended;
    assert!(matches!(ended, Ended::Partial(_)), "{ended:?}");

    bench.administrator.how.set(Pretend::Agree);
    let done = bench.switch(&plan);
    assert_eq!((done.generation, done.problems.len()), (Some(1), 0));
    assert_eq!(bench.state().generations[0].ended, Ended::Finished);
    assert_ne!(live(&bench, &machine), json!("absent"));
}

#[test]
fn the_same_plan_again_makes_no_generation_and_changes_nothing() {
    let bench = bench();
    let machine = registry("HKLM\\SOFTWARE\\M", "W", json!(1));
    let plan = bench.plan("1", vec![machine, binary("A", "01")]);
    bench.switch(&plan);
    let saved = bench.state();
    let lines = bench.run(|engine, open| {
        let changes = engine.compare(&open.state, None, &plan, Target::Config, false);
        changes.unwrap().lines()
    });
    assert_eq!(lines, Vec::<String>::new());
    bench.said.borrow_mut().clear();
    assert_eq!(bench.switch(&plan).generation, Some(1));
    assert_eq!(bench.state().generations.len(), 1);
    assert_eq!(bench.state().settings, saved.settings);
    let said = bench.said.borrow();
    assert!(!said.iter().any(|text| text.contains("administrator")));
}

#[test]
fn a_rollback_takes_the_apps_that_came_since_and_makes_no_generation() {
    let bench = bench();
    let plans = [bench.plan("1", vec![]), bench.plan("2", vec![])];
    bench.with_apps(&plans[0], &["git"]);
    bench.with_apps(&plans[1], &["git", "vim"]);
    for plan in &plans {
        bench.switch(plan);
    }
    bench.apps.installed.borrow_mut().insert("theirs".into());
    let done = bench.rollback(&plans[0], 1);
    assert_eq!(done.generation, Some(1));
    let installed: Vec<String> = bench.apps.installed.borrow().iter().cloned().collect();
    assert_eq!(installed, ["git", "theirs"]);
    let state = bench.state();
    assert_eq!((state.current, state.generations.len()), (Some(1), 2));
    assert_eq!(bench.apps.since.borrow().len(), 1);
}

#[test]
fn an_app_that_fails_is_named_and_the_settings_are_still_applied() {
    let bench = bench();
    let plan = bench.plan("1", vec![binary("A", "01")]);
    bench.with_apps(&plan, &["broken", "git"]);
    let done = bench.switch(&plan);
    assert_eq!(done.problems, ["these apps failed: broken"]);
    assert_ne!(live(&bench, &binary("A", "01")), json!("absent"));
}

#[test]
fn what_nova_nix_refuses_ends_the_switch_before_the_prompt() {
    let bench = bench();
    let machine = registry("HKLM\\SOFTWARE\\M", "W", json!(1));
    let text = |text: &str| registry("HKCU\\Software\\N", "A", json!(text));
    bench.switch(&bench.plan("1", vec![text("one")]));
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "mine");
    let next = bench.plan("2", vec![text("two"), machine]);
    let refused = bench.try_switch(&next, Target::Config, false);
    assert!(refused.unwrap_err().to_string().contains("nova-nix"));
    assert_eq!(bench.administrator.prompts.get(), 0);
    assert_eq!(bench.state().generations.len(), 1);
}

#[test]
fn dry_run_tells_what_goes_and_what_comes() {
    let bench = bench();
    bench.switch(&bench.plan("1", vec![binary("A", "01")]));
    let next = bench.plan("2", vec![registry("HKLM\\SOFTWARE\\M", "W", json!(1))]);
    let before = bench.state();
    let lines = bench.run(|engine, open| {
        let changes = engine.compare(&open.state, None, &next, Target::Config, false);
        changes.unwrap().lines()
    });
    assert!(
        lines[0].starts_with("put back HKCU\\Software\\N"),
        "{lines:?}"
    );
    assert!(lines[1].contains("as administrator"), "{lines:?}");
    assert_eq!(bench.state(), before);
}

#[test]
fn what_an_elevated_step_did_before_the_run_was_killed_is_put_back() {
    let bench = bench();
    let machine = registry("HKLM\\SOFTWARE\\M", "W", json!(1));
    put(&bench.fake.pc(), "HKLM\\SOFTWARE\\M", "W", "theirs");
    let theirs = live(&bench, &machine);
    bench.administrator.how.set(Pretend::LoseResults);
    let plan = bench.plan("1", vec![machine.clone()]);
    assert_eq!(bench.switch(&plan).problems.len(), 1);
    assert_ne!(live(&bench, &machine), theirs);

    bench.administrator.how.set(Pretend::Agree);
    let done = bench.restore();
    assert_eq!((done.problems.len(), done.left.len()), (0, 0));
    assert_eq!(live(&bench, &machine), theirs);
}

#[test]
fn a_dropped_taskbar_goes_in_the_same_switch_as_its_policies() {
    let bench = bench();
    let pc = bench.fake.pc();
    pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
    let taskbar = setting("taskbar", json!({ "pins": ["C:\\arke.exe"] }));
    bench.switch(&bench.plan("1", vec![taskbar]));
    assert_eq!(bench.state().settings.len(), 3);
    bench.switch(&bench.plan("2", vec![]));
    assert_eq!(bench.state().settings, []);
}

#[test]
fn nova_nix_never_takes_over_what_win_rebuild_could_not_put_back() {
    let bench = bench();
    bench.switch(&bench.plan("1", vec![binary("A", "01")]));
    let next = bench.plan("2", vec![registry("HKCU\\Software\\N", "A", json!("two"))]);
    let mut stopped = 0;
    for writes in 0.. {
        bench.fake.refuse_after(writes, false);
        let done = bench.try_switch(&next, Target::Config, false);
        let refused = bench.fake.refuse_none();
        let ours = !bench.state().settings.is_empty();
        assert!(!ours || bench.user.book.borrow().is_empty());
        stopped += usize::from(ours && done.is_ok());
        bench.restore();
        assert_eq!(live(&bench, &binary("A", "01")), json!("absent"));
        if !refused {
            break;
        }
        bench.switch(&bench.plan("1", vec![binary("A", "01")]));
    }
    assert!(stopped > 0);
}

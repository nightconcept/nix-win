use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use nix_win_system::elevate::outlived::{Outlived, wait_in};
use nix_win_system::elevate::{Pretend, pretend};
use nix_win_system::testing::{FakePc, FakeService, Random, World};
use nix_win_system::{Contents, Key, RawValue, StartType, nova_nix_takes};
use serde_json::json;

use super::*;
use crate::state::Disk;
use crate::wanted::Want;

/// A PC, everything a switch works with on it, and the state that was saved last.
struct Bench {
    /// With the lock of the state, and in place of the folder below Program Files.
    temp: tempfile::TempDir,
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
    fn load(&self) -> Result<State> {
        State::parse(&self.saved.borrow())
    }

    fn save(&self, state: &str) -> Result<()> {
        self.fake.wrote()?;
        *self.saved.borrow_mut() = state.to_string();
        Ok(())
    }

    fn keep_replaced(&self, name: &str, contents: &[u8]) -> Result<PathBuf> {
        self.replaced.borrow_mut().push(contents.to_vec());
        Ok(name.into())
    }
}

struct FakeAdministrator {
    fake: FakePc,
    root: PathBuf,
    how: Cell<Pretend>,
    /// The next step stands still after this many writes, and the run that asked for it is killed.
    outlives: Cell<Option<usize>>,
    /// That step.
    late: RefCell<Option<Outlived>>,
    waited: Cell<usize>,
    prompts: Cell<usize>,
}

impl FakeAdministrator {
    fn finish_late(&self) -> bool {
        let late = self.late.take();
        let any = late.is_some();
        late.into_iter().for_each(Outlived::finish);
        any
    }
}

impl Administrator for FakeAdministrator {
    fn run(&self, pc: &Pc, operations: Vec<Operation>, turn: &Turn) -> Result<Elevated> {
        self.prompts.set(self.prompts.get() + 1);
        if let Some(writes) = self.outlives.take() {
            let late = Outlived::start(&self.fake, operations, turn, &self.root, writes)?;
            self.fake.refuse_after(0, true);
            self.late.replace(late);
            bail!("this run was killed");
        }
        pretend(pc, operations, self.how.get())
    }

    fn wait_for_earlier(&self, _: &dyn Fn(&str)) -> Result<()> {
        wait_in(&self.root, &self.fake.pc().user_sid, &|_| {
            self.waited.set(self.waited.get() + 1);
            let late = self.late.borrow();
            late.as_ref().expect("a step to wait for").go_on();
        })
    }

    fn is_at_work(&self) -> Result<bool> {
        Ok(self.late.borrow().is_some())
    }
}

type Place = (Key, String, Option<RawValue>);
type Book = Vec<(Setting, Record)>;
/// The places it was to write, the keys that weren't there, and its book.
type Stopped = (Vec<Place>, Vec<Key>, Book);

/// Does with registry values what nova-nix does: all or nothing, and a run that was stopped is
/// taken back by the next one.
struct FakeNova {
    fake: FakePc,
    plans: RefCell<BTreeMap<PathBuf, Vec<RegistryValue>>>,
    book: RefCell<Book>,
    stopped: RefCell<Option<Stopped>>,
    calls: RefCell<Vec<&'static str>>,
    /// It fails after its dry run, before it changes anything.
    fails: Cell<bool>,
}

impl FakeNova {
    fn take_back(&self) -> Result<()> {
        let stopped = self.stopped.borrow().clone();
        if let Some((places, missing, book)) = stopped {
            let pc = self.fake.pc();
            for (key, name, value) in places {
                match value {
                    Some(value) => pc.registry.set(&key, &name, &value)?,
                    None => pc.registry.delete_value(&key, &name)?,
                }
            }
            for key in missing.iter().rev() {
                pc.registry.delete_key_if_empty(key)?;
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
        let (mut places, mut missing) = (Vec::new(), Vec::new());
        for setting in all {
            let Setting::Registry(value) = setting else {
                unreachable!()
            };
            for key in value.key.chain() {
                if !pc.registry.key_exists(&key)? && !missing.contains(&key) {
                    missing.push(key);
                }
            }
            let found = pc.registry.get(&value.key, &value.name)?;
            places.push((value.key.clone(), value.name.clone(), found));
        }
        *self.stopped.borrow_mut() = Some((places, missing, held.clone()));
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
        if self.fails.get() {
            bail!("it failed");
        }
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
    let temp = tempfile::tempdir().unwrap();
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
            fails: Cell::default(),
        },
        administrator: FakeAdministrator {
            fake: fake.clone(),
            root: temp.path().join("elevated"),
            how: Cell::new(Pretend::Agree),
            outlives: Cell::default(),
            late: RefCell::default(),
            waited: Cell::default(),
            prompts: Cell::default(),
        },
        temp,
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
        let folder = self.temp.path().join("state");
        let open = Open::new(&folder, Box::new(disk), &self.administrator, &say);
        let mut open = open.unwrap();
        let earlier = self.administrator.late.take();
        let done = work(&engine, &mut open);
        // If the run didn't wait for it, it does its harm now.
        earlier.into_iter().for_each(Outlived::finish);
        done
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
        self.run(|engine, open| engine.restore(open, None)).unwrap()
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

const ENVIRONMENT: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";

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
    put(&pc, ENVIRONMENT, "Path", "C:\\Windows");
    for software in ["hkcu\\software", "hklm\\software"] {
        let mut world = fake.world();
        world.registry.entry(software.into()).or_default();
    }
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
fn seen_of(pc: &Pc, setting: &Setting) -> Value {
    let mut state = setting.read(pc).unwrap();
    if let Some(state) = state.as_object_mut() {
        state.retain(|name, _| !name.starts_with("missing"));
    }
    state
}

fn seen(pc: &Pc, settings: &BTreeMap<String, Setting>) -> BTreeMap<String, Value> {
    let found = settings.values().map(|s| (s.target(), seen_of(pc, s)));
    found.collect()
}

/// What someone else wrote last at the place of a setting.
struct Edit {
    setting: Setting,
    wrote: Value,
}

fn holds(all: &Value, part: &Value) -> bool {
    all == part
        || match all {
            Value::Array(items) => items.iter().any(|item| holds(item, part)),
            Value::Object(fields) => fields.values().any(|field| holds(field, part)),
            _ => false,
        }
}

impl Bench {
    // Someone else writes what no config has. nova-nix answers for the values that it holds.
    fn edit(&self, setting: &Setting, number: usize) -> Option<Edit> {
        let pc = self.fake.pc();
        let text = format!("mine {number}");
        let field = match setting {
            Setting::Registry(value) => {
                let mut book = self.user.book.borrow().clone().into_iter();
                let held = book.any(|(held, _)| held.key() == setting.key());
                if held || self.user.stopped.borrow().is_some() {
                    return None;
                }
                put(&pc, &value.key.to_string(), &value.name, &text);
                "value"
            }
            Setting::MachineVariable(variable) => {
                put(&pc, ENVIRONMENT, &variable.name, &text);
                "value"
            }
            Setting::File(file) => {
                pc.files.write(&file.path, text.as_bytes()).unwrap();
                "contents"
            }
            Setting::Shortcut(shortcut) => {
                pc.files.write(&shortcut.path, text.as_bytes()).unwrap();
                "file"
            }
            Setting::Service(service) if service.name != "none" => {
                let start = StartType::Other(100 + number as u32);
                pc.services.set_start_type(&service.name, start).unwrap();
                "startupType"
            }
            _ => return None,
        };
        Some(Edit {
            setting: setting.clone(),
            wrote: setting.read(&pc).unwrap()[field].clone(),
        })
    }

    // Whether it is still there, or a record or a copy has it.
    fn has(&self, edit: &Edit) -> bool {
        let live = edit.setting.read(&self.fake.pc()).unwrap();
        let state = self.state();
        let book = self.user.book.borrow();
        let records = state.settings.iter().map(|kept| &kept.record);
        let records = records.chain(book.iter().map(|(_, record)| record));
        let originals = records.map(|record| json!(record)["original"].clone());
        let copies = self.replaced.borrow();
        let copies = copies.iter().map(|copy| {
            let as_file = || json!(Contents(copy.clone()));
            serde_json::from_slice(copy).unwrap_or_else(|_| as_file())
        });
        // What a run of nova-nix that was stopped puts back first.
        let stopped = self.user.stopped.borrow().clone();
        let stopped = json!(stopped.map(|(places, ..)| places));
        let mut all = originals.chain(copies).chain([live, stopped]);
        all.any(|found| holds(&found, &edit.wrote))
    }
}

/// What a seed did so far.
struct Story<'a> {
    bench: &'a Bench,
    steps: Vec<String>,
    places: Vec<Setting>,
    edits: BTreeMap<String, Edit>,
    /// Everything that someone else ever wrote, with its target.
    wrote: Vec<(String, Value)>,
}

impl Story<'_> {
    fn others_edit(&mut self, random: &mut Random) {
        // An edit at the very moment of a write is lost with any program.
        self.bench.administrator.finish_late();
        for _ in 0..random.below(3) {
            if self.places.is_empty() {
                return;
            }
            let place = random.pick(&self.places);
            if let Some(edit) = self.bench.edit(place, self.wrote.len()) {
                let step = format!("someone else sets {} to {}", place.target(), edit.wrote);
                self.steps.push(step);
                self.wrote.push((place.target(), edit.wrote.clone()));
                self.edits.insert(place.key(), edit);
            }
        }
    }

    fn ran(&mut self, what: &str, done: &Result<Done>) {
        self.steps.push(format!("{what}: {done:#?}"));
        for edit in self.edits.values() {
            let gone = format!("{} at {} is gone", edit.wrote, edit.setting.target());
            assert!(self.bench.has(edit), "{gone}\n{self}");
        }
        if let Err(error) = done {
            let refused = error.to_string().contains("no longer as nix-win");
            assert!(!refused || !self.edits.is_empty(), "nobody edited\n{self}");
        }
    }

    // As a user who reads the refusal and then insists.
    fn goes_to(&mut self, wanted: &Wanted, target: Target) -> Done {
        let mut done = self.bench.try_switch(wanted, target, false);
        self.ran(&format!("then to {target:?} {:?}", wanted.path), &done);
        if done.is_err() {
            done = self.bench.try_switch(wanted, target, true);
            self.ran("with --force", &done);
        }
        let done = done.unwrap_or_else(|e| panic!("{e:#}\n{self}"));
        assert_eq!(done.problems, Vec::<String>::new(), "{self}");
        assert_reached(self.bench, wanted, &done, &self.to_string());
        done
    }
}

impl std::fmt::Display for Story<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.steps.join("\n"))
    }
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
        let world = bench.fake.world().clone();
        let mut story = Story {
            bench: &bench,
            steps: vec![format!("seed {seed}")],
            places: settings.values().cloned().collect(),
            edits: BTreeMap::new(),
            wrote: Vec::new(),
        };
        // Half of them have nobody else, to see that none of nix-win's own work looks like it.
        let others = random.chance();

        for (name, wanted) in plans {
            let wanted = bench.plan(&name, wanted);
            if others {
                story.others_edit(random);
            }
            let force = random.below(4) == 0;
            let how = [
                Pretend::Agree,
                Pretend::Agree,
                Pretend::Decline,
                Pretend::EndAfter(random.below(3)),
                Pretend::LoseResults,
            ];
            bench.administrator.how.set(*random.pick(&how));
            let outlives = (random.below(6) == 0).then(|| random.below(4));
            bench.administrator.outlives.set(outlives);
            let (writes, for_good) = (random.below(60), random.chance());
            bench.fake.refuse_after(writes, for_good);
            let numbers = bench.state().generations;
            let older = random.below(4) == 0 && !numbers.is_empty();
            let (what, done) = if random.below(8) == 0 {
                let done = bench.run(|engine, open| engine.restore(open, None));
                ("restore".to_string(), done)
            } else if older {
                let generation = random.pick(&numbers).clone();
                let plan = generations
                    .iter()
                    .find(|w| w.path.ends_with(format!("{}/plan.json", generation.plan)));
                let target = Target::Generation(generation.number);
                let done = bench.try_switch(plan.unwrap(), target, force);
                (format!("rollback to {}", generation.number), done)
            } else {
                let own = wanted.settings.iter().map(|want| json!(want.setting));
                let user = wanted.user_registry.iter().map(|value| json!(value));
                let wants: Vec<String> = own.chain(user).map(|s| format!("\n    {s}")).collect();
                let done = bench.try_switch(&wanted, Target::Config, force);
                (format!("switch to{}\n ", wants.concat()), done)
            };
            let refused = bench.fake.refuse_none();
            let outlived = outlives.filter(|_| bench.administrator.outlives.take().is_none());
            let how = bench.administrator.how.get();
            let what = format!(
                "{what} (force {force}, {how:?}, {writes} writes, for good {for_good}, refused {refused}, the step outlived it after {outlived:?} writes)"
            );
            story.ran(&what, &done);
            generations.push(wanted);
        }

        bench.administrator.how.set(Pretend::Agree);
        for at in [generations.len() - 1, random.below(generations.len())] {
            if others {
                story.others_edit(random);
            }
            story.goes_to(&generations[at], Target::Config);
        }
        let state = bench.state();
        let older = random.pick(&state.generations).clone();
        let wanted = generations
            .iter()
            .find(|w| w.path.ends_with(format!("{}/plan.json", older.plan)))
            .unwrap();
        story.goes_to(wanted, Target::Generation(older.number));
        if others {
            story.others_edit(random);
        }

        let done = bench.restore();
        story.ran("restore", &Ok(done.clone()));
        assert_eq!(done.problems, Vec::<String>::new(), "{story}");
        let said = bench.said.borrow();
        let left = |target| {
            let mut said = said.iter().filter(|text| text.contains("stays as it is"));
            said.any(|text| text.contains(target))
        };
        for (target, was) in &before {
            let now = &seen(&pc, &settings)[target];
            let mut wrote = story.wrote.iter();
            let is_theirs = wrote.any(|(at, wrote)| at == target && holds(now, wrote));
            assert!(
                now == was || is_theirs || left(target),
                "{target} was {was}, now {now}\n{story}"
            );
        }
        let state = bench.state();
        assert!(
            state.settings.iter().all(|kept| waits(&done, kept)),
            "{story}"
        );
        assert!(!state.nova_nix && state.current.is_none());
        if !others && state.settings.is_empty() && done.left.is_empty() {
            assert_eq!(left_behind(&world, &bench.fake.world()), [""; 0], "{story}");
        }
    }
}

// The empty keys and folders that a restore forgot. A key that both nova-nix and win-rebuild wrote
// in can stay, since neither knows which of them made it for the other. So can a folder of tasks,
// after a kill between the making of two.
fn left_behind(before: &World, now: &World) -> Vec<String> {
    let is_new = |key: &&String| {
        !before.registry.contains_key(*key) && !key.starts_with("hkcu\\software\\n")
    };
    let keys = now.registry.keys().filter(is_new);
    let folders = now.folders.difference(&before.folders);
    // After a kill nix-win's own cache may keep the folder of the taskbar's layout.
    let folders = folders.filter(|folder| !folder.starts_with("c:\\users"));
    keys.chain(folders).cloned().collect()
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
    bench.replaced.borrow_mut().clear();
    assert_eq!(
        pc.files.read("D:\\data\\f".as_ref()).unwrap().unwrap(),
        b"bb"
    );
}

// Two generations of a machine value, a user value, a file, a shortcut and a value for nova-nix.
fn two_generations(bench: &Bench) -> [Wanted; 2] {
    [(1, "YQ==", "x"), (2, "YmI=", "y")].map(|(number, contents, program)| {
        let link = json!({ "target": format!("C:\\{program}.exe") });
        let settings = vec![
            registry("HKLM\\SOFTWARE\\M", "W", json!(number)),
            binary("A", &format!("0{number}")),
            registry("HKCU\\Software\\N", "C", json!(number)),
            setting(
                "file",
                json!({ "path": "D:\\data\\f", "contents": contents }),
            ),
            setting(
                "shortcut",
                json!({ "path": "C:\\menu\\a.lnk", "link": link }),
            ),
        ];
        bench.plan(&number.to_string(), settings)
    })
}

#[test]
fn an_edit_after_a_switch_that_did_not_finish_is_refused_or_kept() {
    type Prepare = fn(&Bench);
    let ways: [(&str, Prepare); 5] = [
        ("declined", |bench| {
            bench.administrator.how.set(Pretend::Decline)
        }),
        ("no result", |bench| {
            bench.administrator.how.set(Pretend::LoseResults)
        }),
        ("ended early", |bench| {
            bench.administrator.how.set(Pretend::EndAfter(0))
        }),
        ("nova-nix failed", |bench| bench.user.fails.set(true)),
        ("killed at its first write", |bench| {
            bench.fake.refuse_after(1, true)
        }),
    ];
    for (way, prepare) in ways {
        let bench = bench();
        let [one, two] = two_generations(&bench);
        bench.switch(&one);
        prepare(&bench);
        let done = bench.try_switch(&two, Target::Config, false);
        assert!(done.is_err() || !done.unwrap().problems.is_empty(), "{way}");
        bench.administrator.how.set(Pretend::Agree);
        bench.user.fails.set(false);
        bench.fake.refuse_none();

        for (number, want) in two.settings.iter().enumerate() {
            let edit = bench.edit(&want.setting, number).unwrap();
            for wanted in [&one, &two] {
                let before = bench.fake.world().clone();
                let refusal = bench.try_switch(wanted, Target::Config, false);
                let refusal = refusal.unwrap_err().to_string();
                assert!(refusal.contains(&want.setting.target()), "{way}: {refusal}");
                assert_eq!(*bench.fake.world(), before, "{way}");
            }
            let done = bench.try_switch(&two, Target::Config, true).unwrap();
            assert_eq!(done.problems, Vec::<String>::new(), "{way}");
            assert_eq!(bench.replaced.borrow().len(), number + 1, "{way}");
            assert!(bench.has(&edit), "{way}");
        }
        bench.restore();
        for want in &two.settings {
            let undone = seen_of(&bench.fake.pc(), &want.setting);
            assert!(!undone.to_string().contains("REG") && !undone.to_string().contains("target"));
        }
    }
}

#[test]
fn a_run_waits_for_the_step_that_the_run_before_it_left_behind() {
    let machine = |name: &str| registry("HKLM\\SOFTWARE\\M", name, json!(1));
    type Next = fn(&Bench) -> Done;
    let ways: [(&str, Next); 3] = [
        ("restore", Bench::restore),
        ("switch", |bench| bench.switch(&bench.plan("3", vec![]))),
        ("rollback", |bench| {
            bench.rollback(&bench.plan("1", vec![]), 1)
        }),
    ];
    for (way, next) in ways {
        for writes in 0..3 {
            let bench = bench();
            put(&bench.fake.pc(), "HKLM\\SOFTWARE\\M", "V", "theirs");
            let before = bench.fake.world().clone();
            bench.switch(&bench.plan("1", vec![]));
            bench.administrator.outlives.set(Some(writes));
            let wanted = bench.plan("2", ["V", "W", "X"].map(machine).to_vec());
            assert!(bench.try_switch(&wanted, Target::Config, false).is_err());
            bench.fake.refuse_none();

            let done = next(&bench);
            assert_eq!((done.problems.len(), done.left.len()), (0, 0), "{way}");
            assert_eq!(bench.administrator.waited.get(), 1, "{way}");
            assert_eq!(*bench.fake.world(), before, "{way} after {writes}");
            assert_eq!(bench.state().settings, [], "{way}");
        }
    }
}

#[test]
fn a_symbolic_link_is_refused_also_with_force_and_restore_leaves_it() {
    let link = json!({ "path": "D:\\data\\a.lnk", "link": { "target": "C:\\x.exe" } });
    let file = |contents| json!({ "path": "D:\\data\\f", "contents": contents });
    for (path, first, next) in [
        (
            "d:\\data\\f",
            setting("file", file("YQ==")),
            Some(setting("file", file("YmI="))),
        ),
        ("d:\\data\\a.lnk", setting("shortcut", link), None),
    ] {
        let bench = bench();
        bench
            .fake
            .world()
            .files
            .insert(path.into(), (path.into(), b"theirs".to_vec()));
        bench.fake.world().symbolic_links.insert(path.into());
        let before = bench.fake.world().clone();
        let plan = bench.plan("1", vec![binary("A", "01"), first.clone()]);
        for force in [false, true] {
            let refusal = bench.try_switch(&plan, Target::Config, force).unwrap_err();
            assert!(refusal.to_string().contains("symbolic link"), "{refusal}");
            assert_eq!(*bench.fake.world(), before);
        }

        // Someone moves our file away and links to it.
        bench.fake.world().symbolic_links.clear();
        bench.switch(&plan);
        bench.fake.world().symbolic_links.insert(path.into());
        assert_eq!(bench.switch(&plan).problems, Vec::<String>::new());
        if let Some(next) = next {
            let next = bench.plan("2", vec![next]);
            assert!(bench.try_switch(&next, Target::Config, true).is_err());
        }
        let linked = bench.fake.world().files[path].clone();
        let done = bench.restore();
        assert_eq!((done.problems.len(), done.left.len()), (0, 1), "{done:?}");
        assert_eq!(bench.fake.world().files[path], linked);
    }
}

#[test]
fn an_edit_that_the_config_took_over_can_be_changed_by_the_config() {
    let bench = bench();
    let value = |number: u32| registry("HKLM\\SOFTWARE\\M", "W", json!(number));
    let plan = |name: &str, number| bench.plan(name, vec![value(number)]);
    bench.switch(&plan("1", 1));
    value(2)
        .apply(
            &bench.fake.pc(),
            &mut value(2).record(&bench.fake.pc(), None).unwrap(),
        )
        .unwrap();
    bench.switch(&plan("2", 2));
    let done = bench.switch(&plan("3", 3));
    assert_eq!(done.problems, Vec::<String>::new());
    assert!(is_so(&value(3), &bench.fake.pc()));
}

#[test]
fn an_edited_value_that_goes_to_nova_nix_is_refused_too() {
    let bench = bench();
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "theirs");
    let theirs = live(&bench, &binary("A", "01"));
    bench.switch(&bench.plan("1", vec![binary("A", "01")]));
    let edit = bench.edit(&binary("A", "01"), 1).unwrap();
    let next = bench.plan("2", vec![registry("HKCU\\Software\\N", "A", json!("two"))]);
    assert!(bench.try_switch(&next, Target::Config, false).is_err());
    let done = bench.try_switch(&next, Target::Config, true).unwrap();
    assert_eq!((done.problems.len(), done.left.len()), (0, 0));
    assert!(bench.has(&edit));
    bench.restore();
    assert_eq!(live(&bench, &binary("A", "01")), theirs);
}

#[test]
fn a_layout_of_the_taskbar_that_was_edited_is_written_again_and_a_copy_is_kept() {
    let bench = bench();
    let pc = bench.fake.pc();
    pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
    let pinned =
        |pins: &[&str]| bench.plan(pins[0], vec![setting("taskbar", json!({ "pins": pins }))]);
    bench.switch(&pinned(&["C:\\arke.exe"]));
    let layout = pc.folders.taskbar.join("LayoutModification.xml");
    pc.files.write(&layout, b"mine").unwrap();
    bench.switch(&pinned(&["App.Id"]));
    assert_ne!(pc.files.read(&layout).unwrap().unwrap(), b"mine");
    let kept = String::from_utf8(bench.replaced.borrow()[0].clone()).unwrap();
    assert!(kept.contains("bWluZQ=="), "{kept}");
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
fn an_undo_that_has_to_wait_keeps_its_record_until_it_is_done() {
    let bench = bench();
    let pc = bench.fake.pc();
    pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
    bench.fake.world().shell.taskbar_process = 1;
    let before = bench.fake.world().clone();
    let taskbar = setting("taskbar", json!({ "pins": ["C:\\arke.exe"] }));
    bench.switch(&bench.plan("1", vec![taskbar]));
    let is_kept = |bench: &Bench| {
        let settings = bench.state().settings;
        let mut settings = settings.iter().map(|kept| &kept.setting);
        settings.any(|setting| matches!(setting, Setting::Taskbar(_)))
    };
    // While its policies are set, Windows would read the layout again.
    bench.administrator.how.set(Pretend::Decline);
    let next = bench.plan("2", vec![]);
    for _ in 0..2 {
        assert_eq!(bench.switch(&next).waits.len(), 1);
        assert!(is_kept(&bench));
    }
    assert_eq!(bench.restore().waits.len(), 1);
    assert!(is_kept(&bench));
    bench.administrator.how.set(Pretend::Agree);
    assert_eq!(bench.restore().waits, [""; 0]);
    assert!(!is_kept(&bench));
    assert_eq!(*bench.fake.world(), before);
}

#[test]
fn what_was_set_last_is_put_back_first() {
    let files = ["f", "g"].map(|name| {
        let path = format!("D:\\data\\{name}");
        setting("file", json!({ "path": path, "contents": "YQ==" }))
    });
    let machine = ["V", "W"].map(|name| registry("HKLM\\SOFTWARE\\M", name, json!(1)));
    let mut half_way = [0, 0];
    for writes in 0..40 {
        let bench = bench();
        for number in 1..3 {
            let settings = [&files[..number], &machine[..number]].concat();
            bench.switch(&bench.plan(&number.to_string(), settings));
        }
        bench.fake.refuse_after(writes, true);
        let _ = bench.run(|engine, open| engine.restore(open, None));
        let pc = bench.fake.pc();
        for (both, half_way) in [&files, &machine].into_iter().zip(&mut half_way) {
            let [first, second] = both.each_ref().map(|setting| is_so(setting, &pc));
            assert!(first || !second, "{writes}");
            *half_way += usize::from(first && !second);
        }
    }
    assert!(half_way.iter().all(|count| *count > 0), "{half_way:?}");
}

#[test]
fn whoever_goes_last_takes_the_folders_and_keys_away() {
    let file = |name: &str| {
        let path = format!("D:\\data\\new\\{name}");
        setting("file", json!({ "path": path, "contents": "YQ==" }))
    };
    let machine = |name: &str| registry("HKLM\\SOFTWARE\\New\\Key", name, json!(1));
    let link = json!({ "path": "D:\\data\\new\\a.lnk", "link": { "target": "C:\\x.exe" } });
    // The first of each kind makes the folder and the key.
    let first = [file("f"), machine("V")];
    let second = [file("g"), machine("W"), setting("shortcut", link)];
    let both = [&first[..], &second[..]].concat();
    for last in [
        None,
        Some(vec![]),
        Some(first.to_vec()),
        Some(second.to_vec()),
    ] {
        let bench = bench();
        let before = bench.fake.world().clone();
        bench.switch(&bench.plan("1", first.to_vec()));
        bench.switch(&bench.plan("2", both.clone()));
        if let Some(last) = last {
            bench.switch(&bench.plan("3", last));
        }
        bench.restore();
        assert_eq!(*bench.fake.world(), before);
    }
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
fn restore_restarts_explorer_for_what_nova_nix_puts_back() {
    let advanced = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
    for (key, calls) in [
        (advanced, &["exit", "start"][..]),
        ("HKCU\\Software\\N", &[]),
    ] {
        let bench = bench();
        bench.fake.world().shell.taskbar_process = 1;
        let mut plan = bench.plan("1", vec![registry(key, "HideFileExt", json!(0))]);
        plan.path = bench.temp.path().join("plan.json");
        let change = json!({ "kind": "registry", "key": key, "name": "HideFileExt",
            "type": "dword", "value": 0 });
        let part = json!({ "changes": [change] });
        std::fs::write(bench.temp.path().join("pc.json"), part.to_string()).unwrap();
        let mut plans = bench.user.plans.borrow_mut();
        plans.insert(plan.path.clone(), plan.user_registry.clone());
        drop(plans);
        bench.switch(&plan);
        let before = bench.fake.calls().len();
        bench.run(|engine, open| engine.restore(open, Some(&plan.path)).unwrap());
        assert_eq!(bench.fake.calls()[before..], *calls, "{key}");
        assert!(!bench.state().explorer);
    }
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

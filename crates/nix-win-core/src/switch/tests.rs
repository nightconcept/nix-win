use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use nix_win_system::elevate::outlived::{Outlived, wait_in};
use nix_win_system::elevate::{Pretend, pretend};
use nix_win_system::testing::{
    FakePc, FakeService, Fault, Pinning, Random, World, band, pins_of, set_pins,
};
use nix_win_system::{Contents, Key, RawValue, StartType, StartupSource, nova_nix_takes};
use serde_json::json;

use self::apps::{FakeApps, npm_entries};
use super::*;
use crate::packages;
use crate::state::Disk;
use crate::wanted::Want;

mod any_failure;
mod apps;
mod apps_story;
mod edits;
mod folders;

/// A PC, everything a switch works with on it, and the state that was saved last.
struct Bench {
    /// With the lock of the state, and in place of the folder below Program Files.
    temp: tempfile::TempDir,
    fake: FakePc,
    explorer: Pinning,
    /// An Explorer read a layout while no run could write down what became of the pins.
    unseen: Cell<bool>,
    user: FakeNova,
    administrator: FakeAdministrator,
    apps: FakeApps,
    /// The PC as the engine sees it.
    seen: FakePc,
    meanwhile: Meanwhile,
    saved: Rc<RefCell<String>>,
    replaced: Rc<RefCell<Vec<Vec<u8>>>>,
    /// The copies of the pins from before nix-win.
    folders: Rc<RefCell<Vec<Folder>>>,
    said: RefCell<Vec<String>>,
}

/// When someone else does something while a switch runs.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Moment {
    Apps,
    NovaNix,
    Prompt,
}

type Work = Box<dyn FnOnce()>;

#[derive(Clone, Default)]
struct Meanwhile(Rc<RefCell<Option<(Moment, Work)>>>);

impl Meanwhile {
    fn at(&self, moment: Moment, work: impl FnOnce() + 'static) {
        *self.0.borrow_mut() = Some((moment, Box::new(work)));
    }

    fn reached(&self, moment: Moment) {
        let due = self.0.borrow_mut().take_if(|(at, _)| *at == moment);
        if let Some((_, work)) = due {
            work();
        }
    }
}

type Folder = BTreeMap<PathBuf, Vec<u8>>;

struct MemoryDisk {
    fake: FakePc,
    saved: Rc<RefCell<String>>,
    replaced: Rc<RefCell<Vec<Vec<u8>>>>,
    folders: Rc<RefCell<Vec<Folder>>>,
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

    fn keep_folder(&self, name: &str, files: &Folder) -> Result<PathBuf> {
        self.fake.wrote()?;
        self.folders.borrow_mut().push(files.clone());
        Ok(name.into())
    }
}

struct FakeAdministrator {
    fake: FakePc,
    meanwhile: Meanwhile,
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
        self.meanwhile.reached(Moment::Prompt);
        if let Some(writes) = self.outlives.take() {
            let late = Outlived::start(&self.fake, operations, turn, &self.root, writes)?;
            self.fake.refuse_after(0, true);
            self.late.replace(late);
            bail!("this run was killed");
        }
        let administrator = self.fake.as_administrator().pc();
        pretend(pc, &administrator, operations, self.how.get())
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
    meanwhile: Meanwhile,
    plans: RefCell<BTreeMap<PathBuf, Vec<RegistryValue>>>,
    book: Rc<RefCell<Book>>,
    stopped: Rc<RefCell<Option<Stopped>>>,
    /// Its entries in the user's Path, and the files that someone else changed.
    path: RefCell<Vec<String>>,
    edited_files: Rc<RefCell<Vec<String>>>,
    calls: RefCell<Vec<&'static str>>,
    /// A switch fails after its dry run, before it changes anything, and a removal at its end.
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

    // It lets pass what it wrote last, what the plan wants there now, and the original of what the
    // plan drops.
    fn edited(&self, wanted: &[RegistryValue]) -> Vec<UserEdit> {
        let pc = self.fake.pc();
        let book = self.book.borrow();
        let edited = book.iter().filter(|(setting, record)| {
            let user = wanted.iter().find(|value| place(value) == setting.key());
            let live = setting.read(&pc).unwrap();
            let is_edited = match user {
                Some(user) => !is_so_registry(user, &pc),
                None => setting.plan_undo(&live, record).unwrap() == Undo::ChangedByHand,
            };
            is_edited && !is_so(setting, &pc)
        });
        let values = edited.map(|(setting, record)| {
            let Setting::Registry(value) = setting else {
                unreachable!()
            };
            let original = json!(record)["original"]["value"].clone();
            UserEdit {
                key: value.key.clone(),
                name: value.name.clone(),
                held: Held::Value {
                    original: serde_json::from_value(original).ok(),
                    written: value.value.to_raw().unwrap(),
                },
            }
        });
        let mut edited: Vec<UserEdit> = values.collect();
        let key = Key::parse("HKCU\\Environment").unwrap();
        let path = pc.registry.get(&key, "Path").unwrap();
        let path = path.and_then(|path| path.as_text()).unwrap_or_default();
        for entry in self.path.borrow().iter() {
            if !path.split(';').any(|one| one == entry) {
                edited.push(UserEdit {
                    key: key.clone(),
                    name: "Path".into(),
                    held: Held::PathEntry(entry.clone()),
                });
            }
        }
        edited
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
    fn changes(&self, plan: &Path) -> Result<UserChanges> {
        // Like nova-nix, this says nothing of edits while a stopped run isn't taken back yet.
        Ok(match self.stopped.borrow().is_some() {
            true => UserChanges::default(),
            false => UserChanges {
                text: String::new(),
                edited: self.edited(&self.plans.borrow()[plan]),
                edited_files: self.edited_files.borrow().clone(),
            },
        })
    }

    fn switch(&self, plan: &Path, force: bool) -> Result<String> {
        self.calls.borrow_mut().push("switch");
        self.meanwhile.reached(Moment::NovaNix);
        self.take_back()?;
        let changes = self.changes(plan)?;
        let is_edited = !changes.edited.is_empty() || !changes.edited_files.is_empty();
        if is_edited && !force {
            bail!("nova-nix refuses: {changes:?}");
        }
        if self.fails.get() {
            bail!("it failed");
        }
        let wanted = self.plans.borrow()[plan].clone();
        self.go_to(&wanted)?;
        self.edited_files.take();
        Ok(String::new())
    }

    fn remove(&self) -> Result<String> {
        self.calls.borrow_mut().push("remove");
        self.take_back()?;
        // The real one fails when it leaves something, and keeps that in its record.
        let left = self.edited(&[]).into_iter();
        let left: Vec<String> = left
            .map(|edit| left_as_it_is(&edit.setting().target()))
            .collect();
        self.go_to(&[])?;
        if self.fails.get() {
            bail!("these stay as they are: {}", left.join("; "));
        }
        Ok(left.join("\n"))
    }
}

fn bench() -> Bench {
    let temp = tempfile::tempdir().unwrap();
    let fake = FakePc::default();
    let seen = fake.with_reads_of_its_own();
    let meanwhile = Meanwhile::default();
    let saved = Rc::new(RefCell::new(
        serde_json::to_string(&State::default()).unwrap(),
    ));
    Bench {
        explorer: Pinning::new(&seen),
        unseen: Cell::default(),
        user: FakeNova {
            fake: fake.clone(),
            meanwhile: meanwhile.clone(),
            plans: RefCell::default(),
            book: Rc::default(),
            stopped: Rc::default(),
            path: RefCell::default(),
            edited_files: Rc::default(),
            calls: RefCell::default(),
            fails: Cell::default(),
        },
        administrator: FakeAdministrator {
            fake: fake.clone(),
            meanwhile: meanwhile.clone(),
            root: temp.path().join("elevated"),
            how: Cell::new(Pretend::Agree),
            outlives: Cell::default(),
            late: RefCell::default(),
            waited: Cell::default(),
            prompts: Cell::default(),
        },
        apps: FakeApps::new(&fake, temp.path(), &meanwhile),
        temp,
        fake,
        seen,
        meanwhile,
        saved,
        replaced: Rc::default(),
        folders: Rc::default(),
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
            user_places: by_nova_nix.iter().map(place).collect(),
            user_registry: by_nova_nix,
            settings: own.into_iter().map(want).collect(),
            not_applied: Vec::new(),
        }
    }

    /// Each app as `name version`.
    fn with_apps(&self, wanted: &Wanted, cleanup: &str, apps: &[&str]) {
        let (apps, errors) = packages::Wanted::of_entries(&npm_entries(cleanup, apps));
        assert_eq!(errors, [""; 0]);
        let mut plans = self.apps.plans.borrow_mut();
        plans.insert(wanted.path.clone(), apps);
    }

    fn state(&self) -> State {
        State::parse(&self.saved.borrow()).unwrap()
    }

    // As a new process does: with the state that was saved, and nothing else.
    fn run<T>(&self, work: impl FnOnce(&Engine, &mut Open) -> T) -> T {
        let pc = self.explorer.pc();
        let pins = || pins_of(&self.fake.pc());
        let (before, starts) = (pins(), self.starts());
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
            folders: self.folders.clone(),
        };
        let folder = self.temp.path().join("state");
        let open = Open::new(&folder, Box::new(disk), &self.administrator, &say);
        let mut open = open.unwrap();
        let earlier = self.administrator.late.take();
        let done = work(&engine, &mut open);
        let restarts = self.starts() - starts;
        assert!(restarts < 2, "Explorer restarted {restarts} times");
        let was_killed = open.state != self.state();
        if was_killed && self.starts() > starts && pins() != before {
            self.unseen.set(true);
        }
        if self.explorer.is_down() {
            self.explorer_starts();
        }
        // If the run didn't wait for it, it does its harm now.
        earlier.into_iter().for_each(Outlived::finish);
        done
    }

    fn starts(&self) -> usize {
        let calls = self.fake.calls();
        calls.into_iter().filter(|call| *call == "start").count()
    }

    // Not by nix-win.
    fn explorer_starts(&self) {
        let read = self.explorer.sign_in();
        self.unseen.set(self.unseen.get() || read);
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

impl Bench {
    /// What was said to have changed since nix-win set it.
    fn changed(&self) -> Vec<String> {
        let said = self.said.take().into_iter();
        let after = said.skip_while(|text| text != CHANGED).skip(1);
        after.take_while(|text| text.starts_with("  ")).collect()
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

const RUN: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";

// Those for Arke include those for any other program.
fn all_values_of_a_file_manager() -> Vec<RegistryValue> {
    let arke = json!({ "program": "C:\\arke.exe" });
    match setting("fileManager", arke) {
        Setting::FileManager(arke) => arke.values().unwrap(),
        _ => unreachable!(),
    }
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

/// What someone else wrote last at the place of a setting.
#[derive(Clone)]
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

/// Someone else at this PC.
#[derive(Clone)]
struct Hands {
    fake: FakePc,
    stopped: Rc<RefCell<Option<Stopped>>>,
}

impl Hands {
    // They write what no config has. None when what was written can't be known again.
    fn edit(&self, setting: &Setting, number: usize) -> Option<Edit> {
        let pc = self.fake.pc();
        let text = format!("mine {number}");
        let value = |key: &str, name: &str| {
            if self.stopped.borrow().is_some() {
                return None;
            }
            put(&pc, key, name, &text);
            Some(json!(RawValue::text(&text)))
        };
        let file = |path: &Path| {
            pc.files.write(path, text.as_bytes()).unwrap();
            Some(json!(Contents(text.clone().into_bytes())))
        };
        let world = || self.fake.world();
        let wrote = match setting {
            Setting::Registry(wanted) => value(&wanted.key.to_string(), &wanted.name),
            Setting::MachineVariable(variable) => value(ENVIRONMENT, &variable.name),
            Setting::File(wanted) => file(&wanted.path),
            Setting::Shortcut(shortcut) => file(&shortcut.path),
            Setting::Service(service) if world().services.contains_key(&service.name) => {
                let start = StartType::Other(100 + number as u32);
                pc.services.set_start_type(&service.name, start).unwrap();
                Some(json!(start))
            }
            // Also when the config of today doesn't ask for it.
            Setting::Startup(startup)
                if number.is_multiple_of(2) && startup.from == StartupSource::Hkcu =>
            {
                value(RUN, &startup.name)
            }
            Setting::Startup(startup) => {
                let mut other = startup.clone();
                (other.enable, other.command) = (number % 4 < 2, None);
                let other = Setting::Startup(other);
                let mut record = other.record(&pc, None).unwrap();
                other.apply(&pc, &mut record).unwrap();
                None
            }
            Setting::FileManager(_) => {
                let values = all_values_of_a_file_manager();
                let one = &values[number % values.len()];
                value(&one.key.to_string(), &one.name)
            }
            Setting::Taskbar(_) => {
                let mut pins = pins_of(&pc);
                pins.push(format!("Mine{number}"));
                set_pins(&pc, &pins);
                None
            }
            Setting::OptionalFeature(_) => {
                world().features.values_mut().for_each(|on| *on = !*on);
                None
            }
            Setting::Hibernate(_) => {
                let mut world = world();
                world.hibernate = !world.hibernate;
                None
            }
            Setting::ScheduledTask(_) => {
                for task in world().tasks.values_mut() {
                    match number.is_multiple_of(2) {
                        true => task.enabled = !task.enabled,
                        false => task.xml = task.xml.replace(".exe", "2.exe"),
                    }
                }
                None
            }
            _ => None,
        };
        wrote.map(|wrote| Edit {
            setting: setting.clone(),
            wrote,
        })
    }
}

impl Bench {
    fn hands(&self) -> Hands {
        Hands {
            fake: self.fake.of_windows(),
            stopped: self.user.stopped.clone(),
        }
    }

    fn edit(&self, setting: &Setting, number: usize) -> Option<Edit> {
        self.hands().edit(setting, number)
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

fn binary(name: &str, hex: &str) -> Setting {
    let value = json!({ "type": "binary", "value": hex });
    registry("HKCU\\Software\\N", name, value)
}

fn live(bench: &Bench, setting: &Setting) -> Value {
    setting.read(&bench.fake.pc()).unwrap()["value"].clone()
}

#[test]
fn an_edited_file_stops_the_switch_until_it_is_forced() {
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
fn an_edit_after_a_switch_that_did_not_finish_is_never_lost() {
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
            let is_file = file_of(&want.setting).is_some();
            for wanted in [&one, &two].into_iter().filter(|_| is_file) {
                let before = bench.fake.world().clone();
                let refusal = bench.try_switch(wanted, Target::Config, false);
                let refusal = refusal.unwrap_err().to_string();
                assert!(refusal.contains(&want.setting.target()), "{way}: {refusal}");
                assert_eq!(*bench.fake.world(), before, "{way}");
            }
            let done = bench.try_switch(&two, Target::Config, is_file).unwrap();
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
fn restore_leaves_a_symbolic_link_that_leads_nowhere() {
    let link = json!({ "path": "D:\\new\\a.lnk", "link": { "target": "C:\\x.exe" } });
    let file = json!({ "path": "D:\\new\\f", "contents": "YQ==" });
    for (path, wanted) in [
        ("d:\\new\\f", setting("file", file)),
        ("d:\\new\\a.lnk", setting("shortcut", link)),
    ] {
        let bench = bench();
        bench.switch(&bench.plan("1", vec![wanted]));
        bench.fake.world().files.remove(path).unwrap();
        bench.fake.world().symbolic_links.insert(path.into());
        let done = bench.restore();
        assert_eq!((done.problems.len(), done.left.len()), (0, 1), "{done:?}");
        assert!(bench.fake.world().symbolic_links.contains(path));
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
fn an_edited_value_that_goes_to_nova_nix_gets_its_first_original_back() {
    let bench = bench();
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "theirs");
    let theirs = live(&bench, &binary("A", "01"));
    bench.switch(&bench.plan("1", vec![binary("A", "01")]));
    let edit = bench.edit(&binary("A", "01"), 1).unwrap();
    let next = bench.plan("2", vec![registry("HKCU\\Software\\N", "A", json!("two"))]);
    let done = bench.switch(&next);
    assert_eq!((done.problems.len(), done.left.len()), (0, 0));
    assert!(bench.has(&edit));
    let line = "  HKCU\\Software\\N\\A: \"mine 1\" -> \"two\" (";
    assert!(bench.changed().iter().any(|said| said.starts_with(line)));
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
        let changes = engine.compare(&open.state, None, &plan, Target::Config);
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
fn a_file_of_nova_nix_that_someone_edited_stops_the_switch_until_it_is_forced() {
    let bench = bench();
    let machine = registry("HKLM\\SOFTWARE\\M", "W", json!(1));
    let text = |text: &str| registry("HKCU\\Software\\N", "A", json!(text));
    bench.switch(&bench.plan("1", vec![text("one")]));
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "mine");
    let edited = |name: &str| bench.user.edited_files.borrow_mut().push(name.into());
    edited("the file .gitconfig");
    let next = bench.plan("2", vec![text("two"), machine]);
    let (before, saved) = (bench.fake.world().registry.clone(), bench.state());
    let refused = bench.try_switch(&next, Target::Config, false).unwrap_err();
    let refused = refused.to_string();
    assert!(refused.contains("the file .gitconfig (your settings, by nova-nix)"));
    assert!(!refused.contains("HKCU"), "{refused}");
    assert_eq!(bench.administrator.prompts.get(), 0);
    assert_eq!((bench.state(), bench.replaced.borrow().len()), (saved, 0));
    assert_eq!(bench.fake.world().registry, before);

    let done = bench.try_switch(&next, Target::Config, true).unwrap();
    assert_eq!(done.problems, [""; 0]);
    assert!(is_so(&text("two"), &bench.fake.pc()));
}

#[test]
fn a_file_of_nova_nix_that_someone_edits_while_a_switch_runs_is_never_replaced() {
    let text = |text: &str| registry("HKCU\\Software\\N", "A", json!(text));
    for (moment, force) in [
        (Moment::Apps, false),
        (Moment::Apps, true),
        (Moment::NovaNix, false),
    ] {
        let bench = bench();
        bench.switch(&bench.plan("1", vec![text("one")]));
        put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "mine");
        if force {
            let mut files = bench.user.edited_files.borrow_mut();
            files.push("the file seen".into());
        }
        let files = bench.user.edited_files.clone();
        bench.meanwhile.at(moment, move || {
            files.borrow_mut().push("the file .gitconfig".into());
        });
        let next = bench.plan("2", vec![text("two")]);
        let done = bench.try_switch(&next, Target::Config, force).unwrap();
        assert!(done.problems[0].contains(".gitconfig"), "{done:?}");
        assert!(!bench.user.edited_files.borrow().is_empty());
    }
}

#[test]
fn an_entry_that_someone_took_out_of_the_users_path_is_added_again() {
    let bench = bench();
    let text = |text: &str| registry("HKCU\\Software\\N", "A", json!(text));
    bench.switch(&bench.plan("1", vec![text("one")]));
    put(&bench.fake.pc(), "HKCU\\Environment", "Path", "C:\\a;");
    bench.user.path.borrow_mut().push("C:\\ours".into());
    let done = bench.switch(&bench.plan("2", vec![text("two")]));
    assert_eq!((done.problems, done.left), (vec![], vec![]));
    let line = "  add C:\\ours to your Path (your settings, by nova-nix)";
    assert_eq!(bench.changed(), [line]);
    let path = registry("HKCU\\Environment", "Path", json!("C:\\a;C:\\ours;"));
    assert!(is_so(&path, &bench.fake.pc()));
    assert_eq!(bench.fake.calls(), ["announce"]);
}

#[test]
fn an_edit_that_nova_nix_only_sees_once_it_took_back_a_stopped_run_is_set_again() {
    let text = |text: &str| registry("HKCU\\Software\\N", "A", json!(text));
    let bench = bench();
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "theirs");
    bench.switch(&bench.plan("1", vec![text("one")]));
    put(&bench.fake.pc(), "HKCU\\Software\\N", "A", "mine");
    let stopped = (Vec::new(), Vec::new(), bench.user.book.borrow().clone());
    *bench.user.stopped.borrow_mut() = Some(stopped);
    let done = bench.switch(&bench.plan("2", vec![text("two")]));
    assert_eq!((done.problems, done.left), (vec![], vec![]));
    assert!(is_so(&text("two"), &bench.fake.pc()));
    bench.restore();
    assert!(is_so(&text("theirs"), &bench.fake.pc()));
}

#[test]
fn dry_run_tells_what_goes_and_what_comes() {
    let bench = bench();
    bench.switch(&bench.plan("1", vec![binary("A", "01")]));
    let next = bench.plan("2", vec![registry("HKLM\\SOFTWARE\\M", "W", json!(1))]);
    let before = bench.state();
    let lines = bench.run(|engine, open| {
        let changes = engine.compare(&open.state, None, &next, Target::Config);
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
    set_pins(&pc, &["Firefox".into()]);
    let before = bench.fake.world().files.clone();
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
    assert_eq!(pins_of(&pc), ["Firefox"]);
    assert_eq!(bench.fake.world().files, before);
}

#[test]
fn a_restart_for_something_else_that_reads_the_layout_loses_no_pins() {
    let bench = bench();
    let pc = bench.fake.pc();
    pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
    bench.fake.world().shell.taskbar_process = 1;
    set_pins(&pc, &["Firefox".into()]);
    let taskbar = setting("taskbar", json!({ "pins": ["C:\\arke.exe"] }));
    let advanced = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
    let advanced = registry(advanced, "V", json!({ "type": "binary", "value": "01" }));
    bench.fake.world().shell.folder_windows = 1;
    bench.switch(&bench.plan("1", vec![taskbar, advanced]));
    bench.fake.world().shell.folder_windows = 0;
    // The policies stay, so the Explorer that starts for the other value reads the layout.
    bench.administrator.how.set(Pretend::Decline);
    let starts = bench.starts();
    assert_eq!(bench.restore().waits.len(), 1);
    assert!(bench.starts() > starts);
    bench.administrator.how.set(Pretend::Agree);
    assert_eq!(bench.restore().left, [""; 0]);
    assert_eq!(pins_of(&pc), ["Firefox"]);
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
fn a_step_without_a_result_still_restarts_explorer() {
    let bench = bench();
    bench.fake.world().shell.taskbar_process = 1;
    let wanted = bench.plan("1", vec![registry(POLICIES, "V", json!(1))]);
    bench.administrator.how.set(Pretend::EndAfter(0));
    assert_eq!(bench.switch(&wanted).problems.len(), 1);
    assert_eq!(bench.fake.calls(), ["exit", "start"]);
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

#[test]
fn a_value_that_equals_the_plan_is_the_users_when_nix_win_wrote_nothing() {
    let machine = registry("HKLM\\SOFTWARE\\M", "W", json!(1));
    for nova_nix_fails in [true, false] {
        let bench = bench();
        put(&bench.fake.pc(), "HKLM\\SOFTWARE\\M", "W", "before");
        let user = registry("HKCU\\Software\\N", "A", json!(1));
        let plan = bench.plan("1", vec![user, machine.clone()]);
        bench.user.fails.set(nova_nix_fails);
        bench.administrator.how.set(Pretend::Decline);
        assert_eq!(bench.switch(&plan).problems.len(), 1);
        // The user sets the same by hand.
        let pc = bench.fake.pc();
        let mut mine = machine.record(&pc, None).unwrap();
        machine.apply(&pc, &mut mine).unwrap();
        let mine = live(&bench, &machine);
        bench.user.fails.set(false);
        bench.administrator.how.set(Pretend::Agree);
        bench.switch(&plan);
        assert_eq!(bench.restore().left, [""; 0]);
        assert_eq!(live(&bench, &machine), mine);
    }
}

#[test]
fn a_machine_value_changes_its_kind_in_two_switches() {
    let bench = bench();
    let key = "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
    let raw = registry(key, "App", json!({ "type": "binary", "value": "0300" }));
    let before = bench.fake.world().clone();
    let entry = setting(
        "startup",
        json!({ "name": "App", "enable": false, "from": "hklm" }),
    );
    let (raw, entry) = (bench.plan("1", vec![raw]), bench.plan("2", vec![entry]));
    bench.switch(&raw);
    let refused = bench.try_switch(&entry, Target::Config, true).unwrap_err();
    let refused = refused.to_string();
    assert!(refused.contains("take both out of the config"), "{refused}");
    bench.switch(&bench.plan("3", Vec::new()));
    assert!(bench.switch(&entry).problems.is_empty());
    bench.restore();
    assert_eq!(*bench.fake.world(), before);
}

#[test]
fn a_kill_while_a_value_of_explorer_goes_back_does_not_forget_the_restart() {
    let advanced = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
    for writes in 0.. {
        let bench = bench();
        bench.fake.world().shell.taskbar_process = 1;
        let value = json!({ "type": "binary", "value": "01" });
        bench.switch(&bench.plan("1", vec![registry(advanced, "V", value)]));
        let starts = bench.starts();
        let next = bench.plan("2", vec![]);
        bench.fake.refuse_after(writes, true);
        let _ = bench.try_switch(&next, Target::Config, false);
        if !bench.fake.refuse_none() {
            break;
        }
        bench.switch(&next);
        assert!(bench.starts() > starts, "killed after {writes} writes");
    }
}

const ADVANCED: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";

// Win-rebuild's own, since nova-nix takes no binary value.
fn read_by_explorer() -> Setting {
    let value = json!({ "type": "binary", "value": "01" });
    registry(ADVANCED, "V", value)
}

fn pinned(pins: &[&str]) -> Setting {
    setting("taskbar", json!({ "pins": pins }))
}

fn with_a_taskbar() -> Bench {
    let bench = bench();
    let pc = bench.fake.pc();
    pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
    bench.fake.world().shell.taskbar_process = 1;
    set_pins(&pc, &["Firefox".into()]);
    bench
}

#[test]
fn explorer_restarts_once_for_all_that_a_run_changes() {
    let all = || vec![pinned(&["C:\\arke.exe"]), read_by_explorer()];
    type Run = fn(&Bench) -> Done;
    let ways: [(&str, Run); 3] = [
        ("all goes", |bench| bench.switch(&bench.plan("2", vec![]))),
        ("the pins go", |bench| {
            bench.switch(&bench.plan("2", vec![read_by_explorer()]))
        }),
        ("restore", Bench::restore),
    ];
    for (way, run) in ways {
        let bench = with_a_taskbar();
        bench.switch(&bench.plan("1", all()));
        assert_eq!(bench.starts(), 1);
        let done = run(&bench);
        assert_eq!((done.problems.len(), done.waits.len()), (0, 0), "{way}");
        assert_eq!(bench.starts(), 2, "{way}");
        assert_eq!(pins_of(&bench.fake.pc()), ["Firefox"], "{way}");
        assert!(!bench.state().explorer, "{way}");
    }
}

#[test]
fn explorer_restarts_once_also_when_the_user_pins_something_meanwhile() {
    for restores in [false, true] {
        let bench = with_a_taskbar();
        bench.switch(&bench.plan("1", vec![pinned(&["One"]), read_by_explorer()]));
        bench.explorer.next_has(Fault::PinsAsItExits);
        let done = match restores {
            true => bench.restore(),
            false => bench.switch(&bench.plan("2", vec![])),
        };
        assert_eq!((done.left.len(), done.waits.len()), (1, 0));
        assert_eq!(bench.starts(), 2);
        assert!(!bench.state().explorer_waits());
        assert_eq!(pins_of(&bench.fake.pc()), ["One", "Mine"]);
    }
}

#[test]
fn explorer_starts_with_what_nova_nix_and_the_other_undos_put_back() {
    for restores in [false, true] {
        let bench = with_a_taskbar();
        let by_nova_nix = registry(ADVANCED, "N", json!(1));
        let settings = vec![pinned(&["One"]), read_by_explorer(), by_nova_nix];
        let settings = [settings, vec![registry("HKLM\\SOFTWARE\\M", "V", json!(1))]].concat();
        let plan = bench.plan("1", settings);
        assert_eq!(plan.by_nova_nix, 1);
        bench.switch(&plan);
        let (fake, starts) = (bench.fake.clone(), Arc::new(Mutex::new(0)));
        let counted = starts.clone();
        bench.explorer.at_each_start(move || {
            let world = fake.world();
            let mut values = world.registry.values().flat_map(|values| values.keys());
            assert!(!values.any(|name| ["n", "v"].contains(&name.as_str())));
            *counted.lock().unwrap() += 1;
        });
        let done = match restores {
            true => bench.restore(),
            false => bench.switch(&bench.plan("2", vec![])),
        };
        assert_eq!(*starts.lock().unwrap(), 1);
        // It was the start of the undo of the taskbar, which left nothing for another run.
        assert_eq!((done.problems, done.waits), (vec![], vec![]));
        assert_eq!(pins_of(&bench.fake.pc()), ["Firefox"]);
        assert_eq!(bench.state().settings, []);
    }
}

#[test]
fn a_run_that_fails_restarts_explorer_no_second_time() {
    let mut put_off = 0;
    for writes in 0.. {
        let bench = with_a_taskbar();
        let settings = vec![pinned(&["C:\\arke.exe"]), read_by_explorer()];
        bench.switch(&bench.plan("1", settings));
        let nothing = bench.plan("2", vec![]);
        bench.fake.refuse_after(writes, false);
        let done = bench.try_switch(&nothing, Target::Config, false);
        let refused = bench.fake.refuse_none();
        let waits = done.iter().flat_map(|done| &done.waits);
        put_off += waits
            .filter(|why| why.contains("couldn't be put back"))
            .count();
        assert_eq!(bench.switch(&nothing).waits, [""; 0]);
        assert!(!bench.state().explorer_waits());
        assert_eq!(pins_of(&bench.fake.pc()), ["Firefox"]);
        if !refused {
            break;
        }
    }
    assert!(put_off > 0);
}

#[test]
fn a_restart_for_the_pins_that_was_put_off_is_known_until_it_is_done() {
    let bench = with_a_taskbar();
    bench.switch(&bench.plan("1", vec![pinned(&["One"])]));
    bench.fake.world().shell.folder_windows = 1;
    let plan = bench.plan("2", vec![pinned(&["Two"])]);
    let done = bench.switch(&plan);
    assert!(done.waits[0].contains("a File Explorer window is open"));
    let is_due = |bench: &Bench| {
        let changes = bench.run(|engine, open| {
            let changes = engine.compare(&open.state, None, &plan, Target::Config);
            changes.unwrap()
        });
        assert_eq!(changes.lines(), [""; 0]);
        assert_eq!(changes.restarts_explorer, bench.state().explorer_waits());
        changes.restarts_explorer
    };
    assert!(is_due(&bench));
    assert_eq!((bench.switch(&plan).waits.len(), bench.starts()), (1, 1));
    assert!(is_due(&bench));
    bench.fake.world().shell.folder_windows = 0;
    assert_eq!((bench.switch(&plan).waits.len(), bench.starts()), (0, 2));
    assert_eq!(pins_of(&bench.fake.pc()), ["Two"]);
    assert!(!is_due(&bench));
}

#[test]
fn a_pin_that_the_user_adds_after_a_killed_restore_is_there_after_the_next() {
    let mut kills = 0;
    for writes in 0.. {
        let bench = with_a_taskbar();
        bench.switch(&bench.plan("1", vec![pinned(&["One"])]));
        bench.fake.refuse_after(writes, true);
        bench.run(|engine, open| drop(engine.restore(open, None)));
        if !bench.fake.refuse_none() {
            break;
        }
        if pins_of(&bench.fake.pc()) != ["Firefox"] {
            continue;
        }
        set_pins(&bench.fake.pc(), &["Mine".into()]);
        bench.switch(&bench.plan("2", vec![pinned(&["Two"])]));
        bench.restore();
        let pins = pins_of(&bench.fake.pc());
        assert!(pins.contains(&"Mine".into()), "{writes}: {pins:?}");
        kills += 1;
    }
    assert!(kills > 4);
}

// What someone who wants their pins of before finds in the copy.
fn links_in_the_copy(copy: &Folder) -> Folder {
    let links = copy.iter().filter_map(|(path, bytes)| {
        let link = path.strip_prefix("User Pinned").ok()?;
        Some((link.to_path_buf(), bytes.clone()))
    });
    links.collect()
}

fn pins_in_the_copy(bench: &Bench) -> Vec<String> {
    let folders = bench.folders.borrow();
    let links = folders
        .iter()
        .flat_map(|copy| links_in_the_copy(copy).into_keys());
    let links = links.filter_map(|link| Some(link.strip_prefix("TaskBar").ok()?.to_path_buf()));
    links.map(|link| link.display().to_string()).collect()
}

#[test]
fn the_first_pins_are_kept_when_the_user_changed_the_taskbar() {
    type Run = fn(&Bench) -> Done;
    let ways: [(&str, Run); 3] = [
        ("restore", Bench::restore),
        ("switch", |bench| bench.switch(&bench.plan("3", vec![]))),
        ("rollback", |bench| {
            bench.rollback(&bench.plan("1", vec![]), 1)
        }),
    ];
    for (way, run) in ways {
        for unseen in [false, true] {
            let bench = with_a_taskbar();
            bench.switch(&bench.plan("1", vec![]));
            bench.fake.world().shell.folder_windows = u32::from(unseen);
            bench.switch(&bench.plan("2", vec![pinned(&["One"])]));
            bench.fake.world().shell.folder_windows = 0;
            match unseen {
                true => bench.explorer_starts(),
                false => set_pins(&bench.fake.pc(), &["One".into(), "Mine".into()]),
            }
            let pins = pins_of(&bench.fake.pc());
            assert_eq!(pins_in_the_copy(&bench), [""; 0]);
            let done = run(&bench);
            assert_eq!(done.problems, [""; 0], "{way}");
            assert!(
                done.left
                    .iter()
                    .any(|left| left.contains("are in the taskbar pins"))
            );
            assert_eq!(pins_of(&bench.fake.pc()), pins, "{way}");
            assert_eq!(pins_in_the_copy(&bench)[0], "Firefox.lnk", "{way}");
            // And that was all: nothing is left to nag about.
            assert_eq!(bench.state().settings, []);
            assert!(!bench.state().explorer_waits());
        }
    }
}

// What an app or Explorer does to a link of the pins, and what it leaves there.
type Rewrite = (&'static str, Option<&'static [u8]>);

/// Which Explorer reads the layout.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Reads {
    /// The one that nix-win starts.
    Seen,
    /// That of a sign-in, while no win-rebuild runs.
    Unseen,
    /// The same, and then one that nix-win starts.
    Twice,
    /// The same as `Unseen`, and then a switch that asks for other pins and restarts none.
    Later,
}

#[test]
fn the_first_links_are_kept_when_one_of_them_is_another_by_now() {
    type Run = fn(&Bench) -> Done;
    let ways: [(&str, Run); 3] = [
        ("restore", Bench::restore),
        ("switch", |bench| bench.switch(&bench.plan("3", vec![]))),
        ("rollback", |bench| {
            bench.rollback(&bench.plan("1", vec![]), 1)
        }),
    ];
    let rewrites: [Option<Rewrite>; 4] = [
        None,
        Some(("TaskBar\\Firefox.lnk", Some(b"firefox updated"))),
        Some((
            "ImplicitAppShortcuts\\a1\\Notes.lnk",
            Some(b"notes updated"),
        )),
        Some(("ImplicitAppShortcuts\\a1\\Notes.lnk", None)),
    ];
    for (way, run) in ways {
        let reads = [Reads::Seen, Reads::Unseen, Reads::Twice, Reads::Later];
        for (rewrite, reads) in rewrites.iter().flat_map(|one| reads.map(|how| (one, how))) {
            let case = format!("{way}, {rewrite:?}, {reads:?}");
            let unseen = reads != Reads::Seen;
            let bench = with_a_taskbar();
            let pc = bench.fake.pc();
            let folder = pc.folders.pinned.clone();
            for (link, bytes) in [
                ("TaskBar\\Firefox.lnk", &b"firefox -P work"[..]),
                ("ImplicitAppShortcuts\\a1\\Notes.lnk", b"notes"),
            ] {
                pc.files.write(&folder.join(link), bytes).unwrap();
            }
            let first = pc.files.list(&folder).unwrap();
            bench.switch(&bench.plan("1", vec![]));
            // With only Firefox, an Explorer that reads this unseen leaves the same list of pins.
            let pins = [&["Firefox", "One"][..], &["Firefox"]][usize::from(unseen)];
            bench.fake.world().shell.folder_windows = u32::from(unseen);
            bench.switch(&bench.plan("2", vec![pinned(pins)]));
            if unseen {
                bench.explorer_starts();
            }
            if reads == Reads::Later {
                bench.switch(&bench.plan("2b", vec![pinned(&["Firefox", "One"])]));
            }
            bench.fake.world().shell.folder_windows = 0;
            if reads == Reads::Twice {
                bench.switch(&bench.plan("2", vec![pinned(pins)]));
            }
            if let Some((link, bytes)) = rewrite {
                let link = folder.join(link);
                match bytes {
                    Some(bytes) => pc.files.write(&link, bytes).unwrap(),
                    None => pc.files.remove(&link).unwrap(),
                }
            }
            let done = run(&bench);
            assert_eq!((done.problems, done.waits), (vec![], vec![]), "{case}");
            assert_eq!(bench.state().settings, [], "{case}");
            assert_eq!(pins_of(&pc), ["Firefox"], "{case}");
            let now = pc.files.list(&folder).unwrap();
            let copies = bench.folders.borrow();
            if rewrite.is_none() && !unseen {
                assert_eq!((now, done.left), (first, vec![]), "{case}");
                assert_eq!(copies.len(), 0, "{case}");
                continue;
            }
            // What they left there stays, and all of the first links are in the copy that is named.
            if let Some((link, bytes)) = rewrite {
                let left = now.get(Path::new(link)).map(Vec::as_slice);
                assert_eq!(left, *bytes, "{case}");
            }
            assert_eq!(done.left.len(), 1, "{case}: {:?}", done.left);
            assert!(done.left[0].contains("are in the taskbar pins"), "{case}");
            assert_eq!(links_in_the_copy(&copies[0]), first, "{case}");
            assert_eq!(copies.len(), 1, "{case}");
        }
    }
}

#[test]
fn the_record_of_the_first_pins_goes_only_once_their_copy_is_there() {
    for for_good in [false, true] {
        let mut refused = 0;
        for writes in 0.. {
            let bench = with_a_taskbar();
            bench.switch(&bench.plan("1", vec![pinned(&["One"])]));
            set_pins(&bench.fake.pc(), &["One".into(), "Mine".into()]);
            bench.fake.refuse_after(writes, for_good);
            bench.run(|engine, open| drop(engine.restore(open, None)));
            if !bench.fake.refuse_none() {
                break;
            }
            let kept = bench.state().settings;
            let is_known = kept.iter().any(|kept| is_taskbar(&kept.setting));
            let has_copy = !pins_in_the_copy(&bench).is_empty();
            assert!(is_known || has_copy, "{writes}");
            bench.restore();
            assert!(!pins_in_the_copy(&bench).is_empty(), "{writes}");
            assert_eq!(bench.state().settings, [], "{writes}");
            refused += 1;
        }
        assert!(refused > 8);
    }
}

#[test]
fn a_restore_that_was_killed_and_a_new_explorer_lose_neither_pins_nor_their_links() {
    let mut kills = 0;
    for writes in 0.. {
        let bench = with_a_taskbar();
        let pc = bench.fake.pc();
        let links = pc.files.list(&pc.folders.pinned).unwrap();
        bench.switch(&bench.plan("1", vec![pinned(&["Firefox", "One"])]));
        bench.fake.refuse_after(writes, true);
        // `Bench::run` starts Explorer again when the kill came while it was down.
        bench.run(|engine, open| drop(engine.restore(open, None)));
        if !bench.fake.refuse_none() {
            break;
        }
        bench.restore();
        assert_eq!(pins_of(&pc), ["Firefox"], "{writes}");
        assert_eq!(
            pc.files.list(&pc.folders.pinned).unwrap(),
            links,
            "{writes}"
        );
        assert_eq!(bench.state().settings, [], "{writes}");
        kills += 1;
    }
    assert!(kills > 15);
}

#[test]
fn no_restart_makes_explorer_read_a_pin_that_is_gone() {
    for other in [false, true] {
        let bench = with_a_taskbar();
        let pc = bench.fake.pc();
        let arke = Path::new("C:\\arke.exe");
        bench.fake.world().shell.folder_windows = 1;
        let mut settings = vec![pinned(&["C:\\arke.exe", "One"])];
        let plan = bench.plan("1", settings.clone());
        assert_eq!(bench.switch(&plan).waits.len(), 1);
        bench.fake.world().shell.folder_windows = 0;
        pc.files.remove(arke).unwrap();
        if other {
            settings.push(read_by_explorer());
        }
        let plan = bench.plan("2", settings);
        for _ in 0..2 {
            let done = bench.switch(&plan);
            assert_eq!(done.problems.len(), 1, "{done:?}");
            assert!(
                done.problems[0].contains("arke.exe isn't there"),
                "{done:?}"
            );
            assert!(done.problems[0].contains("out of taskbar.pins"), "{done:?}");
        }
        assert_eq!((bench.starts(), pins_of(&pc)), (0, vec!["Firefox".into()]));
        assert!(bench.state().explorer_waits());
        pc.files.write(arke, b"").unwrap();
        let done = bench.switch(&plan);
        assert_eq!((done.problems, done.waits), (vec![], vec![]));
        assert_eq!((bench.starts(), pins_of(&pc).len()), (1, 2));
        // An app that goes once Explorer has read its pin is in nobody's way.
        pc.files.remove(arke).unwrap();
        assert_eq!(bench.switch(&plan).problems, [""; 0]);
    }
}

#[test]
fn the_policies_of_the_taskbar_wait_for_its_layout() {
    let bench = with_a_taskbar();
    let pc = bench.fake.pc();
    let machine = registry("HKLM\\SOFTWARE\\M", "V", json!(1));
    let plan = bench.plan("1", vec![pinned(&["C:\\gone.exe"]), machine.clone()]);
    let done = bench.switch(&plan);
    assert_eq!(done.problems.len(), 1, "{done:?}");
    assert!(!Taskbar::policy_is_on(&pc).unwrap());
    assert!(is_so(&machine, &pc));

    // The layout is there, and its pin goes before Windows may read it.
    pc.files.write("C:\\gone.exe".as_ref(), b"").unwrap();
    bench.administrator.how.set(Pretend::Decline);
    bench.switch(&plan);
    pc.files.remove("C:\\gone.exe".as_ref()).unwrap();
    bench.administrator.how.set(Pretend::Agree);
    let done = bench.switch(&plan);
    assert!(
        done.problems[0].contains("gone.exe isn't there"),
        "{done:?}"
    );
    assert!(!Taskbar::policy_is_on(&pc).unwrap());
    pc.files.write("C:\\gone.exe".as_ref(), b"").unwrap();
    let done = bench.switch(&plan);
    assert_eq!((done.problems, done.waits), (vec![], vec![]));
    assert!(Taskbar::policy_is_on(&pc).unwrap());
}

#[test]
fn a_pin_comes_after_the_shortcut_and_the_app_that_it_points_at() {
    let bench = with_a_taskbar();
    let own = "C:\\menu\\Tool.lnk";
    let link = json!({ "target": "C:\\tool.exe", "appId": "Tool.1" });
    let settings = || {
        vec![
            pinned(&[own, "C:\\tool.exe"]),
            setting("fileManager", json!({ "program": "C:\\tool.exe" })),
            setting("startup", json!({ "name": "T", "command": "C:\\tool.exe" })),
            setting("shortcut", json!({ "path": own, "link": link })),
        ]
    };
    let plan = bench.plan("1", settings());
    let missing = bench.switch(&plan);
    assert_eq!(missing.problems.len(), 2, "{missing:?}");
    assert!(
        missing
            .problems
            .iter()
            .all(|why| why.contains("isn't there"))
    );

    let not_there = pinned(&["C:\\menu\\gone.lnk"]);
    let missing = bench.switch(&bench.plan("2", vec![not_there]));
    assert!(missing.problems[0].contains("isn't there"), "{missing:?}");

    // A first switch, where the app comes in the same run.
    let bench = with_a_taskbar();
    let fake = bench.fake.of_windows();
    bench.meanwhile.at(Moment::Apps, move || {
        let pc = fake.pc();
        pc.files.write("C:\\tool.exe".as_ref(), b"").unwrap();
    });
    let plan = bench.plan("1", settings());
    bench.with_apps(&plan, "none", &["tool 1.0.0"]);
    let done = bench.switch(&plan);
    assert_eq!((done.problems, done.waits), (vec![], vec![]));
    assert_eq!(bench.starts(), 1);
    assert_eq!(pins_of(&bench.fake.pc())[0], own);
}

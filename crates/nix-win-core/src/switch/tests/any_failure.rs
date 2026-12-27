//! Random generations with a failure or a kill at any write, while someone else edits the PC, and
//! while parts of it change by themselves.
//!
//! At the end each thing on the PC has what it had before nix-win, or what someone else left at
//! that very thing. nix-win's own word for it doesn't count.

use super::setting as setting_of;
use super::*;

const TARGETS: usize = 24;

const RUN: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";

const APPROVED: &str =
    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

const TASKBAND: &str = "hkcu\\software\\microsoft\\windows\\currentversion\\explorer\\taskband";

const FOLDERS: &str = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";

const LINK: &str = "D:\\data\\new\\h.lnk";

fn hex(key: &str, name: &str, hex: &str) -> Setting {
    registry(key, name, json!({ "type": "binary", "value": hex }))
}

// What sets one target, by a number that stays with it. Some targets change their kind, and with it
// whether nova-nix or win-rebuild has them.
fn random_settings(random: &mut Random, target: usize) -> Vec<Setting> {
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
    let app = *random.pick(&["a.exe", "b.exe"]);
    let one = match target {
        // nova-nix takes some of their values, and win-rebuild the others.
        0 => registry("HKCU\\Software\\N", "A", data(random)),
        1 => registry("HKCU\\Software\\N\\In", "B", data(random)),
        2 => registry("HKCU\\Software\\N", "C", json!(random.below(3))),
        3 => registry("HKLM\\SOFTWARE\\M\\In", "V", data(random)),
        4 => registry("HKLM\\SOFTWARE\\M", "W", data(random)),
        5 | 6 => {
            let start = *random.pick(&["automatic", "automatic-delayed", "manual", "disabled"]);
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
            let create = json!({ "program": app, "triggers": [{ "type": "logon" }] });
            let value = json!({ "path": "\\x\\y\\T", "enable": on, "create": create });
            setting("scheduledTask", value)
        }
        14 | 15 => {
            let value = json!({ "name": "s", "text": "x", "admin": target == 15 });
            setting("activationScript", value)
        }
        16 => registry(POLICIES, "DisableSearchBoxSuggestions", json!(1)),
        17 => {
            let pins = [&["C:\\arke.exe"][..], &["MSEdge"], &["MSEdge", "Other"]];
            setting("taskbar", json!({ "pins": random.pick(&pins) }))
        }
        18 => {
            let link = json!({ "target": random.pick(&["C:\\x.exe", "C:\\y.exe"]) });
            let value = json!({ "path": "C:\\menu\\new\\a.lnk", "link": link });
            setting("shortcut", value)
        }
        19 => setting(
            "service",
            json!({ "name": "none", "startupType": "manual" }),
        ),
        20 | 21 => {
            let entry = |command: Option<&str>| {
                let mut value = json!({ "name": "App", "enable": on });
                if let Some(command) = command {
                    value["command"] = json!(command);
                }
                setting("startup", value)
            };
            match random.below(6) {
                0 => registry(RUN, "App", json!(app)),
                1 => hex(RUN, "App", "0102"),
                2 => hex(APPROVED, "App", if on { "0200" } else { "0300" }),
                3 => entry(None),
                4 => return vec![entry(None), registry(RUN, "App", json!(app))],
                _ => entry(Some(app)),
            }
        }
        22 => match random.below(4) {
            0 => registry(FOLDERS, "", json!(app)),
            1 => hex(FOLDERS, "DelegateExecute", "0102"),
            _ => {
                let program = *random.pick(&["C:\\arke.exe", "C:\\other.exe"]);
                setting("fileManager", json!({ "program": program }))
            }
        },
        _ => match on {
            true => setting("file", json!({ "path": LINK, "contents": "YQ==" })),
            false => {
                let link = json!({ "target": format!("C:\\{app}") });
                setting("shortcut", json!({ "path": LINK, "link": link }))
            }
        },
    };
    vec![one]
}

fn random_pc(random: &mut Random) -> Bench {
    let bench = bench();
    let fake = &bench.fake;
    for name in ["a", "b"] {
        let start = *random.pick(&[
            StartType::Automatic,
            StartType::AutomaticDelayed,
            StartType::Manual,
            StartType::Disabled,
        ]);
        add_service(fake, name, start, random.chance());
    }
    fake.world().features.insert("wsl".into(), random.chance());
    fake.world().hibernate = random.chance();
    fake.world().shell.taskbar_process = u32::from(random.below(4) > 0);
    let pc = fake.pc();
    for program in ["C:\\arke.exe", "C:\\other.exe"] {
        pc.files.write(program.as_ref(), b"").unwrap();
    }
    put(&pc, ENVIRONMENT, "Path", "C:\\Windows");
    for software in ["hkcu\\software", "hklm\\software"] {
        let mut world = fake.world();
        world.registry.entry(software.into()).or_default();
    }
    for (key, name) in [
        ("HKCU\\Software\\N", "A"),
        ("HKCU\\Software\\N", "C"),
        ("HKLM\\SOFTWARE\\M\\In", "V"),
        (RUN, "App"),
        (FOLDERS, ""),
        (FOLDERS, "DelegateExecute"),
    ] {
        if random.chance() {
            put(&pc, key, name, "theirs");
        }
    }
    if random.chance() {
        approve(&pc, random.chance(), random);
    }
    for file in ["D:\\data\\new\\f", LINK] {
        if random.chance() {
            pc.files.write(file.as_ref(), b"theirs").unwrap();
        }
    }
    set_pins(&pc, &["Firefox".into()]);
    bench
}

// As Task Manager does it, with the time beside it.
fn approve(pc: &Pc, on: bool, random: &mut Random) {
    let time = random.below(200) as u8;
    let value = RawValue::binary(&[if on { 2 } else { 3 }, 0, 0, 0, time, 1]);
    let key = Key::parse(APPROVED).unwrap();
    pc.registry.set(&key, "App", &value).unwrap();
}

type Atoms = BTreeMap<String, String>;

fn value_atom(key: &str, name: &str) -> String {
    format!("{key} {name}").to_lowercase()
}

fn file_atom(path: &Path) -> String {
    format!("file {}", path.display()).to_lowercase()
}

// Everything on the PC that someone may want back, one thing at a time. Windows keeps a time beside
// its "on" and "off" of a startup entry, and Explorer has notes of its own beside the pins.
fn atoms(fake: &FakePc) -> Atoms {
    let mut atoms = Atoms::new();
    atoms.insert("pins".into(), format!("{:?}", pins_of(&fake.pc())));
    let world = fake.world();
    let values = world.registry.iter().flat_map(|(key, values)| {
        let values = values.iter();
        values.map(move |(name, (_, value))| (key, name, value))
    });
    for (key, name, value) in values.filter(|(key, ..)| !key.starts_with(TASKBAND)) {
        if key.contains("startupapproved") {
            if value.bytes.first().is_some_and(|byte| byte % 2 == 1) {
                atoms.insert(value_atom(key, name), "off".into());
            }
        } else if name == "path" {
            for entry in value.as_text().unwrap().split(';') {
                atoms.insert(format!("path {}", entry.to_lowercase()), String::new());
            }
        } else {
            atoms.insert(value_atom(key, name), value.to_string());
        }
    }
    let files = world.files.iter();
    for (path, (_, bytes)) in files.filter(|(path, _)| !path.starts_with("c:\\users")) {
        let bytes = String::from_utf8_lossy(bytes).into_owned();
        atoms.insert(format!("file {path}"), bytes);
    }
    for (name, service) in &world.services {
        let start = format!("{:?}", service.startup_type);
        atoms.insert(format!("service {name} starts"), start);
        atoms.insert(format!("service {name} runs"), service.running.to_string());
    }
    for (name, on) in &world.features {
        atoms.insert(format!("feature {name}"), on.to_string());
    }
    for (path, task) in &world.tasks {
        atoms.insert(format!("task {path} is on"), task.enabled.to_string());
        atoms.insert(format!("task {path}"), task.xml.clone());
    }
    atoms.insert("hibernation".into(), world.hibernate.to_string());
    atoms
}

// The things that a setting may write.
fn atoms_of(setting: &Setting) -> Vec<String> {
    let value = |value: &RegistryValue| value_atom(&value.key.to_string(), &value.name);
    match setting {
        Setting::Registry(wanted) => vec![value(wanted)],
        Setting::MachineVariable(variable) => vec![value_atom(ENVIRONMENT, &variable.name)],
        Setting::File(file) => vec![file_atom(&file.path)],
        Setting::Shortcut(shortcut) => vec![file_atom(&shortcut.path)],
        Setting::Service(service) => vec![format!("service {} starts", service.name)],
        Setting::Startup(_) => vec![value_atom(RUN, "App"), value_atom(APPROVED, "App")],
        Setting::FileManager(_) => {
            let arke = json!({ "program": "C:\\arke.exe" });
            let Setting::FileManager(arke) = setting_of("fileManager", arke) else {
                unreachable!()
            };
            arke.values().unwrap().iter().map(value).collect()
        }
        Setting::Taskbar(_) => vec!["pins".into()],
        Setting::ScheduledTask(task) => {
            let task = format!("task {}", task.path.to_lowercase());
            vec![format!("{task} is on"), task]
        }
        Setting::OptionalFeature(feature) => vec![format!("feature {}", feature.name)],
        Setting::Hibernate(_) => vec!["hibernation".into()],
        _ => Vec::new(),
    }
}

/// What a seed did so far.
struct Story<'a> {
    bench: &'a Bench,
    steps: Vec<String>,
    places: Vec<Setting>,
    /// What someone else wrote last, by the thing that it is.
    edits: BTreeMap<String, Edit>,
    /// Everything that wasn't nix-win's, with what it was then. `None` is gone.
    not_ours: Vec<(String, Option<String>)>,
    /// The things that someone else changed. The others may have changed by themselves.
    by_hand: BTreeSet<String>,
}

impl Story<'_> {
    fn without_nix_win(&mut self, what: &str, work: impl FnOnce(&Pc)) -> Vec<String> {
        let before = atoms(&self.bench.fake);
        work(&self.bench.fake.pc());
        let after = atoms(&self.bench.fake);
        let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
        let changed = names
            .into_iter()
            .filter(|n| before.get(*n) != after.get(*n));
        let changed: Vec<String> = changed.cloned().collect();
        for name in &changed {
            let now = after.get(name).cloned();
            self.steps.push(format!("{what}: {name} is {now:?}"));
            self.not_ours.push((name.clone(), now));
        }
        changed
    }

    fn others_edit(&mut self, random: &mut Random) {
        // An edit at the very moment of a write is lost with any program.
        self.bench.administrator.finish_late();
        for _ in 0..random.below(3) {
            if self.places.is_empty() {
                return;
            }
            let place = random.pick(&self.places).clone();
            let (bench, number) = (self.bench, self.not_ours.len());
            let mut edit = None;
            let changed = self.without_nix_win("someone else", |_| {
                edit = bench.edit(&place, number);
            });
            self.by_hand.extend(changed.iter().cloned());
            if let (Some(edit), Setting::Registry(_)) = (&edit, &place) {
                // Whatever the config wants of it, its very bytes are others now.
                for name in atoms_of(&place) {
                    let now = atoms(&bench.fake).remove(&name);
                    self.not_ours.push((name.clone(), now));
                    self.edits.insert(name.clone(), edit.clone());
                    self.by_hand.insert(name);
                }
            }
            for name in changed {
                match edit.clone() {
                    Some(edit) => drop(self.edits.insert(name, edit)),
                    None => drop(self.edits.remove(&name)),
                }
            }
            // One "off" of a startup entry is as good as another.
            self.edits.remove(&value_atom(APPROVED, "App"));
        }
    }

    // Nobody means anything by it, and nobody is to be told.
    fn time_passes(&mut self, random: &mut Random) {
        self.bench.administrator.finish_late();
        for name in ["a", "b"] {
            if random.below(3) == 0 {
                self.without_nix_win("by itself", |_| {
                    let mut world = self.bench.fake.world();
                    let service = world.services.get_mut(name).unwrap();
                    service.running =
                        !service.running && service.startup_type != StartType::Disabled;
                });
            }
        }
        let pc = self.bench.fake.pc();
        let key = Key::parse(APPROVED).unwrap();
        let approved = pc.registry.get(&key, "App").unwrap();
        let run = Key::parse(RUN).unwrap();
        let is_there = pc.registry.get(&run, "App").unwrap().is_some();
        if random.below(3) == 0 && (approved.is_some() || is_there) {
            let on = approved.is_none_or(|value| value.bytes[0] % 2 == 0);
            self.steps.push("Windows notes a time".into());
            approve(&pc, on, random);
            // Whoever wants its very bytes finds that someone else wrote others.
            let name = value_atom(APPROVED, "App");
            let mut places = self.places.iter();
            if places.any(|s| matches!(s, Setting::Registry(_)) && atoms_of(s)[0] == name) {
                let now = atoms(&self.bench.fake).remove(&name);
                self.not_ours.push((name.clone(), now));
                self.by_hand.insert(name);
            }
        }
        let explorer = &self.bench.explorer;
        if self.bench.fake.world().shell.taskbar_process != 0 {
            band(&pc, "", "FavoritesChanges", &[random.below(200) as u8]);
            if random.below(4) == 0 {
                self.steps.push("the user signs in".into());
                self.bench.explorer_starts();
            }
        }
        assert!(!explorer.is_down());
        self.bench.fake.world().shell.folder_windows = u32::from(random.below(4) == 0);
    }

    fn is_by_hand(&self, told: &str) -> bool {
        let named = self.places.iter().filter(|s| told.contains(&s.target()));
        let mut atoms = named.flat_map(atoms_of);
        atoms
            .any(|name| self.by_hand.contains(&name) || (name == "pins" && self.bench.unseen.get()))
    }

    fn ran(&mut self, what: &str, done: &Result<Done>) {
        self.steps.push(format!("{what}: {done:#?}"));
        for edit in self.edits.values() {
            let gone = format!("{} at {} is gone", edit.wrote, edit.setting.target());
            assert!(self.bench.has(edit), "{gone}\n{self}");
        }
        for told in self.bench.said.borrow().iter() {
            let is_true = !told.contains("stays as it is") || self.is_by_hand(told);
            assert!(is_true, "nobody else changed this: {told}\n{self}");
        }
        if let Err(error) = done {
            let refused = error.to_string().contains("nothing was changed");
            assert!(
                !refused || !self.by_hand.is_empty(),
                "nobody edited\n{self}"
            );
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

    fn assert_is_back(&self, before: &Atoms) {
        let after = atoms(&self.bench.fake);
        let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
        for name in names {
            let (was, now) = (before.get(name), after.get(name));
            let left_by_others = |name: &str| {
                let mut not_ours = self.not_ours.iter();
                not_ours.any(|(at, left)| at == name && left.as_ref() == after.get(name))
            };
            // A task that someone changed stays with its on or off.
            let is_theirs = left_by_others(name.trim_end_matches(" is on"));
            let is_told =
                name == "pins" && (self.bench.unseen.get() || self.by_hand.contains(name));
            assert!(
                now == was || is_theirs || is_told,
                "{name} was {was:?}, now {now:?}\n{self}"
            );
        }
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
        run_seed(seed);
    }
}

fn run_seed(seed: u64) {
    let random = &mut Random::new(seed);
    let bench = random_pc(random);
    let pc = bench.fake.pc();
    let mut generations: Vec<Wanted> = Vec::new();
    let mut settings: BTreeMap<String, Setting> = BTreeMap::new();
    let mut last: BTreeMap<usize, Vec<Setting>> = BTreeMap::new();
    let mut plans: Vec<(String, Vec<Setting>)> = Vec::new();
    for number in 0..2 + random.below(3) {
        last.retain(|_, _| random.below(3) > 0);
        for _ in 0..random.below(6) {
            // Two numbers for one target would set it twice.
            let target = match random.below(TARGETS) {
                21 => 20,
                target => target,
            };
            last.insert(target, random_settings(random, target));
        }
        plans.push((
            number.to_string(),
            last.values().flatten().cloned().collect(),
        ));
    }
    for (_, wanted) in &plans {
        for part in wanted.iter().flat_map(|s| s.clone().parts(&pc).unwrap()) {
            settings.insert(part.key(), part);
        }
    }
    let before = atoms(&bench.fake);
    let world = bench.fake.world().clone();
    let mut story = Story {
        bench: &bench,
        steps: vec![format!("seed {seed}")],
        places: settings.values().cloned().collect(),
        edits: BTreeMap::new(),
        not_ours: Vec::new(),
        by_hand: BTreeSet::new(),
    };
    // Half of them have nobody else, to see that none of nix-win's own work looks like it.
    let others = random.chance();

    for (name, wanted) in plans {
        let wanted = bench.plan(&name, wanted);
        story.time_passes(random);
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
        bench.user.fails.set(random.below(8) == 0);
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
        let fails = bench.user.fails.replace(false);
        let refused = bench.fake.refuse_none();
        let outlived = outlives.filter(|_| bench.administrator.outlives.take().is_none());
        let how = bench.administrator.how.get();
        let what = format!(
            "{what} (force {force}, {how:?}, {writes} writes, for good {for_good}, refused {refused}, nova-nix fails {fails}, the step outlived it after {outlived:?} writes)"
        );
        story.ran(&what, &done);
        generations.push(wanted);
    }

    bench.administrator.how.set(Pretend::Agree);
    for at in [generations.len() - 1, random.below(generations.len())] {
        story.time_passes(random);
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
    story.time_passes(random);
    if others {
        story.others_edit(random);
    }
    bench.fake.world().shell.folder_windows = 0;

    let done = bench.restore();
    story.ran("restore", &Ok(done.clone()));
    assert_eq!(done.problems, Vec::<String>::new(), "{story}");
    story.assert_is_back(&before);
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

// The empty keys and folders that a restore forgot. A key that both nova-nix and win-rebuild wrote
// in can stay, since neither knows which of them made it for the other.
fn left_behind(before: &World, now: &World) -> Vec<String> {
    let shared = [
        "hkcu\\software\\n",
        TASKBAND,
        "hkcu\\software\\microsoft",
        "hkcu\\software\\classes",
    ];
    let is_new = |key: &&String| {
        !before.registry.contains_key(*key) && !shared.iter().any(|at| key.starts_with(at))
    };
    let keys = now.registry.keys().filter(is_new);
    let folders = now.folders.difference(&before.folders);
    // After a kill nix-win's own cache may keep the folder of the taskbar's layout.
    let folders = folders.filter(|folder| !folder.starts_with("c:\\users"));
    let of_tasks = now.task_folders.difference(&before.task_folders);
    keys.chain(folders).chain(of_tasks).cloned().collect()
}

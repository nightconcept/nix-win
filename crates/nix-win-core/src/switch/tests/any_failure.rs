//! Random generations with a failure or a kill at any write, while someone else edits the PC, and
//! while parts of it come, go and change by themselves.
//!
//! [`Truth`] knows of each thing on the PC who left it as it is, from what the PC was before and
//! after each of them had it. nix-win's own word for that doesn't count.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nix_win_system::FoundTask;
use nix_win_system::testing::opens_folders;

use super::apps_story::{AppsStory, Ran};
use super::*;

/// These found something that none of the first seeds did, before there were apps.
const FOUND: [u64; 19] = [
    1_087_861, 3_014_917, 3_018_181, 3_048_188, 4_030_129, 31_005_591, 31_006_956, 31_008_626,
    31_017_147, 32_000_981, 33_003_000, 33_004_835, 33_005_207, 33_006_125, 33_055_200, 33_064_072,
    33_086_969, 33_184_089, 33_186_364,
];

/// The same of those that have apps.
const FOUND_WITH_APPS: [u64; 8] = [
    33_203_398, 33_206_753, 33_210_478, 33_232_216, 33_234_151, 33_508_744, 33_622_976, 33_633_162,
];

/// The same of those with more of the desktop.
const FOUND_WITH_THE_DESKTOP: [u64; 4] = [541, 33_928_673, 33_977_632, 34_036_785];

const TARGETS: usize = 24;

const APPROVED: &str =
    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

const TASKBAND: &str = "hkcu\\software\\microsoft\\windows\\currentversion\\explorer\\taskband";

const FOLDERS: &str = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";

const CLASS: &str =
    "HKCU\\Software\\Classes\\CLSID\\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\\LocalServer32";

/// Where another program keeps its startup entry `Late`, for every user.
const LATE_RUN: &str = "HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Run";

const LATE_APPROVED: &str =
    "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run32";

const LINK: &str = "D:\\data\\new\\h.lnk";

fn hex(key: &str, name: &str, hex: &str) -> Setting {
    registry(key, name, json!({ "type": "binary", "value": hex }))
}

fn absent(key: &str, name: &str) -> Setting {
    registry(key, name, json!({ "type": "absent" }))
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
            let mut value = json!({ "path": "\\x\\y\\T", "enable": on });
            if random.below(4) > 0 {
                value["create"] = json!({ "program": app, "triggers": [{ "type": "logon" }] });
            }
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
            match random.below(9) {
                0 => registry(RUN, "App", json!(app)),
                1 => hex(RUN, "App", "0102"),
                2 => hex(APPROVED, "App", if on { "0200" } else { "0300" }),
                3 => entry(None),
                4 => return vec![entry(None), registry(RUN, "App", json!(app))],
                5 => return vec![entry(None), hex(RUN, "App", "0102")],
                6 => return vec![entry(None), absent(RUN, "App")],
                _ => entry(Some(app)),
            }
        }
        22 => {
            let manager = |program: &str| setting("fileManager", json!({ "program": program }));
            match random.below(7) {
                0 => registry(FOLDERS, "", json!(app)),
                1 => hex(FOLDERS, "DelegateExecute", "0102"),
                2 => return vec![manager("C:\\other.exe"), hex(CLASS, "", "0102")],
                3 => return vec![manager("C:\\other.exe"), absent(CLASS, "")],
                4 => manager("C:\\other.exe"),
                _ => manager("C:\\arke.exe"),
            }
        }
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

/// How many things there are that come and go by themselves.
const COMERS: usize = 4;

fn a_comer(random: &mut Random, number: usize) -> Setting {
    let on = random.chance();
    match number {
        0 => {
            let start = *random.pick(&["disabled", "manual"]);
            setting("service", json!({ "name": "c", "startupType": start }))
        }
        1 => setting("optionalFeature", json!({ "name": "late", "enable": on })),
        2 => setting(
            "scheduledTask",
            json!({ "path": "\\theirs\\T", "enable": on }),
        ),
        _ => setting("removeApp", json!({ "name": "App" })),
    }
}

const PROGRAMS: [&str; 2] = ["C:\\arke.exe", "C:\\other.exe"];

/// The number in `come_or_go` of what happens to the startup entry of another program.
const LATE: usize = 100;

// More of the desktop: that entry, and pins with a generation or by a shortcut of the same plan, which
// the plan has only after them.
fn more_of_the_desktop(random: &mut Random, wanted: &mut Vec<Setting>) {
    if random.chance() {
        let value = json!({ "name": "Late", "enable": random.chance(), "from": "hklm32" });
        wanted.push(setting("startup", value));
    }
    let mut taskbars = wanted.iter_mut();
    let taskbar = taskbars.find(|setting| is_taskbar(setting));
    if let Some(taskbar) = taskbar.filter(|_| random.below(4) > 0) {
        let own = "C:\\menu\\own\\Own.lnk";
        let generation = 1 + random.below(2);
        let pin = |target| json!({ "target": target, "generation": generation });
        let by_shortcut = random.chance();
        let pins = match by_shortcut {
            true => vec![pin(own), json!("MSEdge")],
            false => vec![pin("MSEdge")],
        };
        *taskbar = setting("taskbar", json!({ "pins": pins }));
        if by_shortcut {
            let id = *random.pick(&["", "Arke.1"]);
            let link = json!({ "target": "C:\\arke.exe", "appId": id });
            wanted.push(setting("shortcut", json!({ "path": own, "link": link })));
        }
    }
}

/// What an app, an update or Windows does, whoever uses the PC. The version of a Store app is new.
fn come_or_go(fake: &FakePc, what: usize, number: usize) {
    let pc = fake.pc();
    let text = format!("updated {number}");
    let mut world = fake.world();
    match what {
        0 if world.services.remove("c").is_none() => {
            drop(world);
            add_service(fake, "c", StartType::Automatic, false);
        }
        1 if world.features.remove("late").is_none() => {
            world.features.insert("late".into(), true);
        }
        2 if world.tasks.remove("\\theirs\\t").is_none() => {
            let xml = "<Task><Settings></Settings></Task>".into();
            let task = FoundTask { enabled: true, xml };
            world.tasks.insert("\\theirs\\t".into(), task);
        }
        3 => {
            let package = format!("App_{number}_x64__h");
            world.installed = BTreeSet::from([package.clone()]);
            world.provisioned = BTreeSet::from([package]);
        }
        4 => {
            if let Some(service) = world.services.get_mut("c") {
                service.startup_type = StartType::Automatic;
            }
        }
        5 => {
            drop(world);
            put(&pc, "HKLM\\SOFTWARE\\M", "W", &text);
        }
        6 => {
            drop(world);
            put(&pc, ENVIRONMENT, "X", &text);
        }
        7 => {
            drop(world);
            let key = Key::parse(ENVIRONMENT).unwrap();
            let path = pc.registry.get(&key, "Path").unwrap().unwrap();
            let path = format!("{};C:\\{text}", path.as_text().unwrap());
            put(&pc, ENVIRONMENT, "Path", &path);
        }
        LATE => {
            drop(world);
            let run = Key::parse(LATE_RUN).unwrap();
            let is_there = pc.registry.get(&run, "Late").unwrap().is_some();
            match is_there && number.is_multiple_of(2) {
                true => pc.registry.delete_value(&run, "Late").unwrap(),
                false => put(&pc, LATE_RUN, "Late", &text),
            }
            // Windows keeps the time of its "on" or "off".
            let approved = Key::parse(LATE_APPROVED).unwrap();
            let value = pc.registry.get(&approved, "Late").unwrap();
            if let Some(mut value) = value.filter(|_| number.is_multiple_of(3)) {
                value.bytes[4] = number as u8;
                pc.registry.set(&approved, "Late", &value).unwrap();
            }
        }
        _ => {}
    }
}

fn is_a_file(name: &str) -> bool {
    name.starts_with("the file ")
}

fn is_store_app(name: &str) -> bool {
    name.starts_with("store app")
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
        if random.below(4) == 0 {
            fake.world().hidden_services.insert(name.into());
        }
    }
    fake.world().features.insert("wsl".into(), random.chance());
    fake.world().hibernate = random.chance();
    fake.world().shell.taskbar_process = u32::from(random.below(4) > 0);
    let pc = fake.pc();
    for program in PROGRAMS {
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
        (CLASS, ""),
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
    let implicit = pc
        .folders
        .pinned
        .join("ImplicitAppShortcuts\\a1\\Notes.lnk");
    pc.files.write(&implicit, b"notes").unwrap();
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
    format!("{key}\\\\{name}").to_lowercase()
}

fn file_atom(path: &Path) -> String {
    format!("the file {}", path.display()).to_lowercase()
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
                let entry = format!("machine path entry {}", entry.to_lowercase());
                atoms.insert(entry, String::new());
            }
        } else {
            atoms.insert(value_atom(key, name), value.to_string());
        }
    }
    let files = world.files.iter();
    for (path, (_, bytes)) in files.filter(|(path, _)| !path.starts_with("c:\\users")) {
        let bytes = String::from_utf8_lossy(bytes).into_owned();
        atoms.insert(format!("the file {path}"), bytes);
    }
    for (name, service) in &world.services {
        let start = format!("{:?}", service.startup_type);
        atoms.insert(format!("service {name}"), start);
        atoms.insert(format!("service {name} runs"), service.running.to_string());
    }
    for (name, on) in &world.features {
        atoms.insert(format!("feature {name}"), on.to_string());
    }
    for (path, task) in &world.tasks {
        atoms.insert(format!("task {path} is on"), task.enabled.to_string());
        let turned = [true, false].map(|on| format!("<Enabled>{on}</Enabled>"));
        let xml = turned
            .iter()
            .fold(task.xml.clone(), |xml, on| xml.replace(on, ""));
        atoms.insert(format!("task {path}"), xml);
    }
    atoms.insert("hibernation".into(), world.hibernate.to_string());
    for (packages, name) in [
        (&world.installed, "store app app"),
        (&world.provisioned, "store app app for new users"),
    ] {
        if !packages.is_empty() {
            atoms.insert(name.into(), String::new());
        }
    }
    atoms
}

fn on_of_task(atom: &str) -> String {
    format!("{atom} is on")
}

/// What a setting asks for, each with the words by which nix-win names it.
fn asks(setting: &Setting) -> Vec<(String, String)> {
    let target = setting.target();
    let value = |value: &RegistryValue| value_atom(&value.key.to_string(), &value.name);
    let all = |atom: String| vec![(atom, target.clone())];
    match setting {
        Setting::Registry(wanted) => all(value(wanted)),
        Setting::MachineVariable(variable) => all(value_atom(ENVIRONMENT, &variable.name)),
        Setting::File(file) => all(file_atom(&file.path)),
        Setting::Shortcut(shortcut) => all(file_atom(&shortcut.path)),
        Setting::Service(service) => all(format!("service {}", service.name)),
        Setting::Startup(_) => {
            let names = ["the on or off", "the command"].map(|what| format!("{what} of {target}"));
            setting.places().into_iter().zip(names).collect()
        }
        Setting::FileManager(manager) => {
            let values = manager.values().unwrap().into_iter();
            let name = |wanted: &RegistryValue| {
                let label = Setting::Registry(wanted.clone()).target();
                format!("{label}, for {target}")
            };
            values.map(|one| (value(&one), name(&one))).collect()
        }
        Setting::Taskbar(_) => all("pins".into()),
        Setting::ScheduledTask(task) => {
            let atom = format!("task {}", task.path.to_lowercase());
            let on = (on_of_task(&atom), format!("the on or off of {target}"));
            let whole = task.create.is_some().then_some((atom, target));
            [on].into_iter().chain(whole).collect()
        }
        Setting::MachinePathEntry(entry) => {
            all(format!("machine path entry {}", entry.entry.to_lowercase()))
        }
        Setting::OptionalFeature(feature) => all(format!("feature {}", feature.name)),
        Setting::Hibernate(_) => all("hibernation".into()),
        Setting::RemoveApp(_) | Setting::DeprovisionApp(_) => all(setting.key()),
        _ => Vec::new(),
    }
}

// What any setting of its target may ask for.
fn may_ask(setting: &Setting) -> Vec<(String, String)> {
    let mut widest = setting.clone();
    match &mut widest {
        Setting::Startup(startup) if startup.from == StartupSource::Hkcu => {
            startup.command = Some("any.exe".into());
        }
        Setting::FileManager(manager) => manager.program = "C:\\arke.exe".into(),
        Setting::ScheduledTask(task) if task.create.is_none() => {
            let create = json!({ "program": "any.exe", "triggers": [] });
            task.create = serde_json::from_value(create).unwrap();
        }
        _ => {}
    }
    asks(&widest)
}

type Was = Option<String>;

/// An edit by someone else of what nix-win had set.
#[derive(Debug, Clone)]
struct Mine {
    left: Was,
    /// It was there before nix-win looked at the PC in this run.
    is_old: bool,
    /// They changed what may have been the original, so nix-win need not have had anything there.
    was_back: bool,
}

/// What nix-win had where it no longer is.
#[derive(Debug, Clone)]
struct Unseen {
    left: Was,
    originals: Vec<Was>,
}

/// A write of a file by nix-win that told no end.
#[derive(Debug)]
struct Doubted {
    originals: Vec<Was>,
    /// What it was to write. `None` for a shortcut, which nobody else writes just so.
    wanted: Option<Was>,
}

/// The list of the pins, and the bytes of all links beside them.
type Pins = (Vec<String>, Folder);

fn pins_and_links(pc: &Pc) -> Pins {
    (pins_of(pc), pc.files.list(&pc.folders.pinned).unwrap())
}

// Whether a copy gives back just these. Its file for the registry has the list as hex digits.
fn is_copy_of(copy: &Folder, (list, links): &Pins) -> bool {
    let text = copy[Path::new("Taskband.reg")].chunks(2);
    let text: Vec<u16> = text
        .map(|two| u16::from_le_bytes([two[0], two[1]]))
        .collect();
    let text = String::from_utf16(&text).unwrap().replace("\\\r\n  ", "");
    let list = serde_json::to_vec(list).unwrap().into_iter();
    let list: Vec<String> = list.map(|byte| format!("{byte:02x}")).collect();
    text.contains(&format!("\"Favorites\"=hex(3):{}\r\n", list.join(",")))
        && links_in_the_copy(copy) == *links
}

/// What nix-win has to be able to give back of the pins, whatever became of them since.
#[derive(Debug)]
struct FirstPins {
    /// The pins from before an Explorer read a layout of nix-win.
    all: BTreeSet<Pins>,
    /// The mark of the layout that Explorer had read by then.
    mark: Option<RawValue>,
    /// How many copies of pins there were.
    copies: usize,
}

fn mark_of_the_pins(pc: &Pc) -> Option<RawValue> {
    let key = Key::parse(TASKBAND).unwrap();
    pc.registry.get(&key, "LayoutXMLLastModified").unwrap()
}

// The startup entries that nix-win turned on: Windows notes a time beside that.
fn turned_on_by_nix_win(fake: &FakePc) -> Vec<String> {
    let approved = [(APPROVED, "App"), (LATE_APPROVED, "Late")].into_iter();
    let world = fake.world();
    let is_ours = |(key, name): &(&str, &str)| {
        let values = world.registry.get(&key.to_lowercase());
        let value = values.and_then(|values| values.get(&name.to_lowercase()));
        value.is_some_and(|(_, value)| {
            value.bytes[0] == 2 && value.bytes[1..].iter().all(|byte| *byte == 0)
        })
    };
    let ours = approved.filter(is_ours);
    ours.map(|(key, name)| value_atom(key, name)).collect()
}

/// Who left each thing on the PC as it is.
#[derive(Debug, Default)]
struct Truth {
    /// `None` while nix-win has nothing to do with them.
    first_pins: Option<FirstPins>,
    last: Atoms,
    /// What nix-win has, with what was there before it. More than one when it was told to replace
    /// what may have been an edit of its own.
    ours: BTreeMap<String, Vec<Was>>,
    mine: BTreeMap<String, Mine>,
    /// The things that someone else wrote and nix-win didn't since.
    by_hand: BTreeSet<String>,
    /// The startup entries that nix-win turned on, also when Windows noted a time beside that since.
    turned_on: BTreeSet<String>,
    /// What this run wrote after anyone else.
    written: BTreeSet<String>,
    /// What nix-win said that it leaves.
    told: BTreeSet<String>,
    /// What became another while the prompt of this run was open.
    too_late: BTreeSet<String>,
    /// All that others wrote over while nix-win didn't have it.
    earlier: BTreeMap<String, Vec<Was>>,
    /// The edits that this run wrote over.
    replaced: Vec<(String, Mine)>,
    /// What nix-win had where someone else wrote since, or an undo that told no end.
    unseen_edits: BTreeMap<String, Unseen>,
    /// What was there before an undo that told no end and that this run did again.
    half_undone: BTreeMap<String, Vec<Was>>,
    may_be_back: BTreeSet<String>,
    /// What each file that nix-win has a record of was when nix-win last wrote it, or finished
    /// with it as it was. Anything else there is an edit, whoever's it was before. More than one
    /// when someone else changed it while the first run that looked at it was going.
    files: BTreeMap<String, Vec<Was>>,
    /// The files that someone else changed while the run was going, and those that it then wrote.
    late_files: BTreeMap<String, Was>,
    overwritten: BTreeMap<String, Was>,
    /// What the run asked for and may have found before someone else changed it.
    found_files: BTreeMap<String, Was>,
    /// Whoever puts back what was there before such a write can't be told from a write that never
    /// came, and whoever writes what it was to write not from one that did. The record has the
    /// original, and the config the other.
    doubted_files: BTreeMap<String, Doubted>,
    /// What `--force` was given for in a run that was then stopped. It holds for the next one too.
    forced: BTreeMap<String, Was>,
    /// The tasks of someone else that nix-win wrote over where it had none.
    lost_tasks: Vec<String>,
    is_running: bool,
    has_raw_approval: bool,
    /// The PC when the run began.
    at_first: Atoms,
    /// What the running switch asks for.
    asked: BTreeSet<String>,
    asked_files: BTreeMap<String, String>,
    /// Whether it asks for a task that is on.
    task_on: Option<bool>,
    /// The pins can't be known.
    unseen: bool,
    steps: Vec<String>,
}

// Of the only two states that there are, so nobody can tell whose it is.
fn is_a_switch(name: &str, value: &Was) -> bool {
    match value.as_deref() {
        Some(value) => matches!(value, "true" | "false" | "off"),
        None => name.contains("startupapproved"),
    }
}

fn changed(before: &Atoms, after: &Atoms) -> Vec<(String, Was, Was)> {
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let both = names
        .into_iter()
        .map(|n| (n.clone(), before.get(n).cloned(), after.get(n).cloned()));
    both.filter(|(_, was, is)| was != is).collect()
}

// The pins that someone else made.
fn added(pins: &Was) -> Vec<String> {
    let pins = pins.as_deref().unwrap_or_default().split('"');
    let mine = pins.filter(|pin| pin.starts_with("Mine"));
    mine.map(str::to_string).collect()
}

impl Truth {
    /// Whatever changed since the last look is the work of nix-win.
    fn nix_win_worked(&mut self, fake: &FakePc) {
        let now = atoms(fake);
        let all = changed(&self.last, &now);
        // nova-nix works with what it wrote there last, and then they get theirs back.
        for (name, _, is) in &all {
            let is_it = |(of, mine): &mut (String, Mine)| of == name && mine.left == *is;
            let of_user = name.starts_with("hkcu") && is.is_some();
            for (name, mine) in self.replaced.extract_if(.., |one| of_user && is_it(one)) {
                self.written.remove(&name);
                self.last.extend(is.clone().map(|is| (name.clone(), is)));
                self.mine.insert(name, mine);
            }
        }
        let all = changed(&self.last, &now);
        for (name, was, is) in &all {
            // A service stops and starts by itself too, and is looked at only at the end.
            if name.ends_with(" runs") || (name == "pins" && self.unseen) {
                continue;
            }
            if let Some(mine) = self.mine.get(name).cloned() {
                // It lets the user's own pins be among those that it makes.
                let is_kept = name == "pins" && {
                    let kept = added(is);
                    added(was).iter().all(|pin| kept.contains(pin))
                };
                // Whoever turned off what nix-win made didn't make it theirs.
                let maker = name.trim_end_matches(" is on");
                let goes = is.is_none() && maker != name && !self.mine.contains_key(maker);
                if is_kept {
                    continue;
                } else if !goes {
                    self.replaced.push((name.clone(), mine));
                }
            }
            self.written.insert(name.clone());
            if let Some(theirs) = self.late_files.get(name) {
                self.overwritten.insert(name.clone(), theirs.clone());
            }
            if !self.ours.contains_key(name) {
                let is_theirs = was.as_ref().is_some_and(|xml| !xml.contains("nix-win"));
                if is_theirs && name.starts_with("task ") && !name.ends_with(" is on") {
                    self.lost_tasks.push(format!("{name}: {was:?}"));
                }
                self.ours.insert(name.clone(), vec![was.clone()]);
                if let Some(unseen) = self.unseen_edits.get(name) {
                    self.half_undone
                        .insert(name.clone(), unseen.originals.clone());
                }
            }
        }
        for (name, was, is) in all {
            if name != "pins" || !self.mine.contains_key(&name) {
                self.mine.remove(&name);
            }
            self.unseen_edits.remove(&name);
            self.turned_on.remove(&name);
            let is_replaced = self.replaced.iter().any(|(of, _)| *of == name);
            let is_back = self.ours.get(&name).is_some_and(|of| *of == [is.clone()]);
            // Whoever replaces an edit may say that it was the original.
            if is_back && !is_replaced {
                self.may_be_unseen(&name, was);
                self.release(&name);
            }
        }
        self.last = now;
    }

    fn is_back(&self, name: &str) -> bool {
        let is = self.last.get(name).cloned();
        self.ours.get(name).is_some_and(|of| of.contains(&is))
    }

    fn not_back(&self) -> impl Iterator<Item = (&String, &Vec<Was>)> {
        self.ours.iter().filter(|(name, _)| !self.is_back(name))
    }

    fn may_be_unseen(&mut self, name: &str, left: Was) {
        if let Some(of) = self.ours.get(name) {
            let unseen = Unseen {
                left,
                originals: of.clone(),
            };
            self.unseen_edits.entry(name.into()).or_insert(unseen);
        }
    }

    fn release(&mut self, name: &str) {
        self.ours.remove(name);
        self.mine.remove(name);
    }

    /// Nobody asked for it. What nix-win wrote only goes away with what it belongs to, or becomes
    /// the original again: anything else is an edit of it, whoever made it.
    fn changes_by_itself(&mut self, fake: &FakePc, what: usize, number: usize) {
        self.nix_win_worked(fake);
        let before = fake.world().clone();
        come_or_go(fake, what, number);
        let edits = changed(&self.last, &atoms(fake))
            .into_iter()
            .any(|(name, _, is)| {
                let is_original = |of: &Vec<Was>| of.contains(&is) && !is_store_app(&name);
                let of = self.ours.get(&name);
                of.is_some_and(|of| is.is_some() && !is_original(of))
            });
        *fake.world() = before;
        if !edits {
            self.others_work(fake, "by itself", false, || come_or_go(fake, what, number));
        }
    }

    /// Someone else does something now. With `by_hand` they mean it.
    fn others_work(&mut self, fake: &FakePc, what: &str, by_hand: bool, work: impl FnOnce()) {
        self.nix_win_worked(fake);
        self.turned_on.extend(turned_on_by_nix_win(fake));
        work();
        self.look_at_the_pins(fake);
        let now = atoms(fake);
        for (name, was, is) in changed(&self.last, &now) {
            self.steps.push(format!("{what}: {name} is {is:?}"));
            let was_turned_on = self.turned_on.remove(&name);
            self.written.remove(&name);
            self.may_be_unseen(&name, was.clone());
            // It is an edit only where nix-win has something. An entry that it made is on without a
            // value, and that is its own too.
            let is_ours = self.ours.contains_key(&name)
                || self.unseen_edits.contains_key(&name)
                || self.files.contains_key(&name)
                || (self.is_running && is_a_file(&name) && self.asked.contains(&name));
            if self.is_running && self.files.contains_key(&name) {
                self.late_files.insert(name.clone(), is.clone());
            } else if was.is_some() && was.as_ref() == self.asked_files.get(&name) {
                self.found_files.insert(name.clone(), was.clone());
            }
            if by_hand && (is_ours || name == "pins" || name.contains("startupapproved")) {
                self.by_hand.insert(name.clone());
            }
            // Whether a task is on goes with it, and is no edit of its own.
            let whole = name.trim_end_matches(" is on");
            if by_hand && is.is_none() && whole != name && !self.ours.contains_key(whole) {
                self.release(&name);
                continue;
            }
            // Nobody can see that they wrote what nix-win had there, so either is right.
            if let Some(unseen) = self.unseen_edits.get(&name)
                && unseen.left == is
            {
                let unseen = unseen.clone();
                self.mine.remove(&name);
                if !self.is_running {
                    self.unseen_edits.remove(&name);
                }
                let known = self.ours.remove(&name).unwrap_or_default();
                let either = [unseen.originals, known, vec![is]].concat();
                self.ours.insert(name, either);
                continue;
            }
            // The switch that runs may take the very value it was about to write for its own.
            let is_asked = self.is_running && self.asked.contains(&name);
            if is_asked && !self.ours.contains_key(&name) && is_a_switch(&name, &is) {
                self.ours.insert(name, vec![was, is]);
                continue;
            }
            // It was on before nix-win too, so to `atoms` that was back. If the config then asks for
            // off, an undo turns it on, and otherwise it is left off.
            if !self.ours.contains_key(&name) && was_turned_on {
                self.ours.insert(name, vec![was, is]);
                continue;
            }
            let before = self.may_be_back.contains(&name)
                || self.mine.get(&name).is_some_and(|mine| mine.was_back);
            match self.ours.get(&name) {
                // As good as never touched.
                Some(of) if *of == [is.clone()] => self.release(&name),
                Some(of) if of.contains(&is) => drop(self.mine.remove(&name)),
                Some(of) => {
                    let mine = Mine {
                        left: is,
                        is_old: false,
                        was_back: before || of.contains(&was),
                    };
                    self.mine.insert(name, mine);
                }
                None => self.earlier.entry(name).or_default().push(was),
            }
        }
        self.last = now;
    }

    fn look_at_the_pins(&mut self, fake: &FakePc) {
        let pc = fake.pc();
        if let Some(first) = &mut self.first_pins
            && first.mark == mark_of_the_pins(&pc)
        {
            first.all.insert(pins_and_links(&pc));
        }
    }

    fn asks(&mut self, wanted: &Wanted) {
        self.asked = asked(wanted);
        let settings = wanted.settings.iter();
        let files = settings.filter_map(|want| contents_of(&want.setting));
        self.asked_files = files.collect();
        self.task_on = wanted.settings.iter().find_map(|want| match &want.setting {
            Setting::ScheduledTask(task) => Some(task.enable),
            _ => None,
        });
    }

    fn begin(&mut self, fake: &FakePc) {
        self.nix_win_worked(fake);
        self.asked.clear();
        self.asked_files.clear();
        self.late_files.clear();
        self.overwritten.clear();
        self.found_files.clear();
        self.at_first = self.last.clone();
        self.is_running = true;
        self.mine.values_mut().for_each(|mine| mine.is_old = true);
    }
}

/// What a seed did so far.
struct Story<'a> {
    bench: &'a Bench,
    /// The PC before any run.
    before: Atoms,
    places: Vec<Setting>,
    truth: Rc<RefCell<Truth>>,
    edits: usize,
    /// A run ended before it knew what became of all it began.
    lost_a_word: bool,
    /// What such runs asked for.
    unfinished: BTreeSet<String>,
    /// The startup entries of which nix-win said that it replaces the "on" or "off".
    replaced_approval: BTreeSet<String>,
    /// What the runs that ended like that said they replace. Their step may do it later.
    told: BTreeSet<String>,
    /// The same of an Explorer that it restarted for its layout.
    lost_the_pins: bool,
    /// Every state in which a service was left by itself.
    runs: BTreeSet<(String, Was)>,
    /// What comes and goes by itself, in the seeds that have that.
    comers: Option<Random>,
    /// Nothing fails and nobody edits, so nothing may be in a switch's way.
    is_calm: bool,
    finds_more: bool,
    /// The seeds with more of the desktop have random numbers of their own for it.
    desktop: Option<Random>,
    /// The apps, in the seeds that have some.
    apps: Option<AppsStory>,
    /// How many runs got as far as the apps.
    runs_of_apps: usize,
    /// In the seeds where the programs of the file managers go and come back.
    programs: Option<Random>,
    /// For the apps that write a link of the pins again. It has random numbers of its own.
    links: Random,
}

impl Story<'_> {
    fn note(&self, step: String) {
        self.truth.borrow_mut().steps.push(step);
    }

    fn begin(&mut self, wanted: &Wanted, target: Target) {
        self.the_apps_begin(wanted, target.into());
        let mut truth = self.truth.borrow_mut();
        truth.begin(&self.bench.fake);
        truth.asks(wanted);
    }

    fn the_apps_begin(&mut self, wanted: &Wanted, ran: Ran) {
        if let Some(apps) = &mut self.apps {
            apps.begin(&wanted.path, ran);
        }
    }

    fn the_apps_ran(&mut self, done: &Result<Done>) {
        let runs = self.bench.state().runs;
        let run = (runs.len() > self.runs_of_apps).then(|| runs[runs.len() - 1].generation);
        self.runs_of_apps = runs.len();
        if let Some(apps) = &mut self.apps {
            let said = self.bench.said.borrow();
            let note = |step| self.truth.borrow_mut().steps.push(step);
            let checked = apps.ran(&self.bench.apps, &said, run, done, note);
            checked.unwrap_or_else(|why| panic!("{why}\n{self}"));
        }
    }

    fn others_work(&mut self, what: &str, by_hand: bool, work: impl FnOnce(&Pc)) {
        let fake = self.bench.fake.of_windows();
        let mut truth = self.truth.borrow_mut();
        truth.unseen = self.bench.unseen.get();
        truth.others_work(&fake, what, by_hand, || work(&fake.pc()));
    }

    // An edit of one of the places. The very bytes of a raw value are others then, whatever they
    // say to the eye of `atoms`.
    fn an_edit(&mut self, random: &mut Random) -> Option<impl FnOnce() + 'static> {
        if self.places.is_empty() {
            return None;
        }
        let place = random.pick(&self.places).clone();
        self.edits += 1;
        let (hands, number) = (self.bench.hands(), self.edits);
        let truth = self.truth.clone();
        let original = file_of(&place).and_then(|path| self.before.get(&file_atom(path)));
        let original = original.cloned();
        let unpins = self.desktop.is_some() && number.is_multiple_of(2);
        let puts_back = self.finds_more && number.is_multiple_of(2);
        let makes_again = self.finds_more && !number.is_multiple_of(2);
        Some(move || {
            let fake = hands.fake.clone();
            let mut truth = truth.borrow_mut();
            if let Setting::ScheduledTask(task) = &place
                && makes_again
            {
                truth.others_work(&fake, "someone else", true, || {
                    let mine = format!("<Task><!-- mine {number} --><Settings></Settings></Task>");
                    let (enabled, xml) = (number % 4 == 1, mine);
                    let task_of_theirs = FoundTask { enabled, xml };
                    let path = task.path.to_lowercase();
                    fake.world().tasks.insert(path, task_of_theirs);
                });
                return;
            }
            truth.others_work(&fake, "someone else", true, || match file_of(&place) {
                Some(path) if puts_back => match original {
                    Some(original) => fake.pc().files.write(path, original.as_bytes()).unwrap(),
                    None => fake.pc().files.remove(path).unwrap(),
                },
                _ => {
                    if unpins && is_taskbar(&place) {
                        let pc = fake.pc();
                        set_pins(&pc, pins_of(&pc).get(1..).unwrap_or_default());
                    }
                    drop(hands.edit(&place, number));
                }
            });
            if let Setting::Registry(_) = place {
                for (name, _) in asks(&place) {
                    truth.written.remove(&name);
                    if name.contains("startupapproved") {
                        truth.by_hand.insert(name);
                    }
                }
            }
        })
    }

    fn others_edit(&mut self, random: &mut Random) {
        // An edit at the very moment of a write is lost with any program.
        self.bench.administrator.finish_late();
        for _ in 0..random.below(3) {
            if let Some(edit) = self.an_edit(random) {
                edit();
            }
        }
    }

    // While the next switch runs.
    fn others_will_edit(&mut self, random: &mut Random) {
        let moment = *random.pick(&[Moment::Apps, Moment::NovaNix, Moment::Prompt]);
        if let Some(edit) = self.an_edit(random) {
            self.note(format!("then someone else, during {moment:?}"));
            self.during(moment, edit);
        }
    }

    // The administrator's step has its records when the prompt opens, and leaves what is new to them.
    fn during(&self, moment: Moment, work: impl FnOnce() + 'static) {
        let (truth, fake) = (self.truth.clone(), self.bench.fake.of_windows());
        self.bench.meanwhile.at(moment, move || {
            let before = atoms(&fake);
            work();
            if moment == Moment::Prompt {
                let new = changed(&before, &atoms(&fake)).into_iter();
                truth.borrow_mut().too_late = new.map(|(name, ..)| name).collect();
            }
        });
    }

    fn come_and_go(&mut self) {
        if let Some(desktop) = &mut self.desktop
            && desktop.chance()
        {
            self.edits += 1;
            let fake = self.bench.fake.of_windows();
            let mut truth = self.truth.borrow_mut();
            truth.unseen = self.bench.unseen.get();
            truth.changes_by_itself(&fake, LATE, self.edits);
        }
        let Some(comers) = &mut self.comers else {
            return;
        };
        let fake = self.bench.fake.of_windows();
        for _ in 0..comers.below(4) {
            self.edits += 1;
            let what = comers.below(COMERS + 4);
            let mut truth = self.truth.borrow_mut();
            truth.unseen = self.bench.unseen.get();
            truth.changes_by_itself(&fake, what, self.edits);
        }
    }

    // The pins from before nix-win are there with the very same links, or in a copy, once its record of
    // them is gone.
    fn assert_the_first_pins_are_known(&self) {
        let state = self.bench.state();
        if state.settings.iter().any(|kept| is_taskbar(&kept.setting)) {
            return;
        }
        let pc = self.bench.fake.pc();
        let folders = self.bench.folders.borrow();
        let first = FirstPins {
            all: BTreeSet::from([pins_and_links(&pc)]),
            mark: mark_of_the_pins(&pc),
            copies: folders.len(),
        };
        let Some(first) = self.truth.borrow_mut().first_pins.replace(first) else {
            return;
        };
        let copied = &folders[first.copies..];
        let now = pins_and_links(&pc);
        let is_there = |(list, links): &Pins| {
            let mut links = links.iter();
            *list == now.0 && links.all(|(path, link)| now.1.get(path) == Some(link))
        };
        let is_known = first
            .all
            .iter()
            .any(|pins| is_there(pins) || copied.iter().any(|copy| is_copy_of(copy, pins)));
        assert!(
            is_known,
            "the pins from before are lost: {first:?}, copies {copied:?}\n{self}"
        );
    }

    fn assert_folders_open(&self) {
        let ways = opens_folders(&self.bench.fake.pc());
        let is_open = ways.iter().all(Option::is_some);
        assert!(is_open, "folders open in {ways:?}\n{self}");
    }

    fn programs_come_and_go(&mut self) {
        let Some(random) = &mut self.programs else {
            return;
        };
        let are_there = PROGRAMS.map(|_| random.chance());
        let (goes, with_an_app) = (*random.pick(&PROGRAMS), random.chance());
        self.programs_are(are_there);
        if with_an_app && self.bench.meanwhile.0.borrow().is_none() {
            self.note(format!("then {goes} goes with its app"));
            let (truth, fake) = (self.truth.clone(), self.bench.fake.of_windows());
            self.during(Moment::Apps, move || {
                let mut truth = truth.borrow_mut();
                truth.others_work(&fake, "an app", false, || {
                    fake.pc().files.remove(goes.as_ref()).unwrap()
                });
            });
        }
    }

    fn programs_are(&mut self, there: [bool; 2]) {
        let pc = self.bench.fake.pc();
        let now = PROGRAMS.map(|program| pc.files.is_file(program.as_ref()).unwrap());
        if now == there {
            return;
        }
        self.others_work("an app", false, |pc| {
            for (program, is_there) in PROGRAMS.into_iter().zip(there) {
                match is_there {
                    true => pc.files.write(program.as_ref(), b"").unwrap(),
                    false => pc.files.remove(program.as_ref()).unwrap(),
                }
            }
        });
    }

    // While the next switch runs, unless someone else does something then.
    fn will_come_or_go(&mut self) {
        let Some(comers) = &mut self.comers else {
            return;
        };
        let moment = *comers.pick(&[Moment::Apps, Moment::NovaNix, Moment::Prompt]);
        if comers.chance() || self.bench.meanwhile.0.borrow().is_some() {
            return;
        }
        self.edits += 1;
        let (what, number) = (comers.below(COMERS + 4), self.edits);
        self.note(format!("then by itself, during {moment:?}"));
        let (truth, fake) = (self.truth.clone(), self.bench.fake.of_windows());
        self.during(moment, move || {
            let mut truth = truth.borrow_mut();
            truth.changes_by_itself(&fake, what, number);
        });
    }

    // Nobody means anything by it, and nobody is to be told.
    fn time_passes(&mut self, random: &mut Random) {
        if let Some(apps) = &mut self.apps
            && let Some(step) = apps.time_passes(&self.bench.apps)
        {
            self.note(step);
        }
        self.bench.administrator.finish_late();
        self.come_and_go();
        for name in ["a", "b"] {
            if random.below(3) == 0 {
                self.others_work("by itself", false, |_| {
                    let mut world = self.bench.fake.world();
                    let service = world.services.get_mut(name).unwrap();
                    service.running =
                        !service.running && service.startup_type != StartType::Disabled;
                });
            }
        }
        let now = atoms(&self.bench.fake).into_iter();
        let runs = now.filter(|(name, _)| name.ends_with(" runs"));
        self.runs.extend(runs.map(|(name, is)| (name, Some(is))));
        let pc = self.bench.fake.pc();
        if self.links.below(4) == 0 {
            let links: Vec<PathBuf> = pins_and_links(&pc).1.into_keys().collect();
            let link = pc.folders.pinned.join(self.links.pick(&links));
            let number = self.links.below(1000);
            self.note(format!("an app writes {} again: {number}", link.display()));
            self.others_work("an app", false, |pc| {
                let text = format!("updated {number}");
                pc.files.write(&link, text.as_bytes()).unwrap();
            });
            // While nobody knows whether Explorer read the layout, it may be a link of that.
            let state = self.bench.state();
            if state.settings.iter().any(|kept| is_taskbar(&kept.setting)) {
                self.truth.borrow_mut().by_hand.insert("pins".into());
            }
        }
        let approved = pc.registry.get(&Key::parse(APPROVED).unwrap(), "App");
        let approved = approved.unwrap();
        let entry = pc.registry.get(&Key::parse(RUN).unwrap(), "App").unwrap();
        let is_moot = self.is_calm && self.truth.borrow().has_raw_approval;
        if random.below(3) == 0 && (approved.is_some() || entry.is_some()) && !is_moot {
            let on = approved.is_none_or(|value| value.bytes[0] % 2 == 0);
            self.others_work("Windows notes a time", false, |pc| approve(pc, on, random));
            // Whoever wants its very bytes finds that someone else wrote others.
            let name = value_atom(APPROVED, "App");
            if self.truth.borrow().has_raw_approval {
                self.truth.borrow_mut().by_hand.insert(name);
            }
        }
        if self.bench.fake.world().shell.taskbar_process != 0 {
            band(&pc, "", "FavoritesChanges", &[random.below(200) as u8]);
            if random.below(4) == 0 {
                let bench = self.bench;
                self.note("the user signs in".into());
                self.lost_the_pins |= bench
                    .state()
                    .settings
                    .iter()
                    .any(|kept| is_taskbar(&kept.setting));
                self.others_work("with that", false, |_| bench.explorer_starts());
                self.truth.borrow_mut().unseen = bench.unseen.get();
            }
        }
        assert!(!self.bench.explorer.is_down());
        self.bench.fake.world().shell.folder_windows = u32::from(random.below(4) == 0);
    }

    // What nix-win names in a sentence, by the longest words that fit.
    fn named(&self, told: &str) -> BTreeSet<String> {
        let all = self.places.iter().flat_map(may_ask);
        let named: Vec<_> = all.filter(|(_, words)| told.contains(words)).collect();
        let is_longest = |words: &str| {
            let mut others = named.iter();
            !others.any(|(_, other)| other.len() > words.len() && other.contains(words))
        };
        let longest = named.iter().filter(|(_, words)| is_longest(words));
        longest.map(|(name, _)| name.clone()).collect()
    }

    // A record can also have what another setting writes, such as the command of a startup entry
    // that is only turned on.
    fn is_original(&self, name: &str, shown: &str) -> bool {
        let text = shown.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
        let wrote = match text {
            Some(text) => json!(RawValue::text(text)),
            None => json!(STANDARD.encode(shown)),
        };
        let state = self.bench.state();
        let book = self.bench.user.book.borrow();
        let own = state.settings.iter().map(|k| (&k.setting, &k.record));
        let held = own.chain(book.iter().map(|(setting, record)| (setting, record)));
        let mut of_it = held.filter(|(of, _)| asks(of).iter().any(|(atom, _)| atom == name));
        of_it.any(|(_, record)| {
            let original = &json!(record)["original"];
            let start = serde_json::from_value::<StartType>(original["startupType"].clone());
            holds(original, &wrote) || start.is_ok_and(|start| format!("{start:?}") == shown)
        })
    }

    // A task that is someone else's from now on may still be wanted on or off, and is then theirs
    // as it was found.
    fn is_left_on(&self, truth: &mut Truth, name: &str) {
        let on = on_of_task(name);
        let was = truth.at_first.get(&on).cloned();
        match truth.ours.get_mut(&on) {
            Some(of) if self.is_held(&on) => of.push(was),
            _ => truth.release(&on),
        }
    }

    // Where an apply that told no end was to write what was there before nix-win.
    fn may_be_back(&self) -> BTreeSet<String> {
        let state = self.bench.state();
        let doubted = state.settings.iter().filter(|kept| {
            let stage = &json!(kept.record)["stage"];
            stage == "open" || stage == "unclear"
        });
        let parts = doubted.flat_map(|kept| {
            let original = &json!(kept.record)["original"];
            kept.setting.parts_of(original, &kept.record).unwrap()
        });
        let same = parts.filter(|part| part.is_wanted == Some(true));
        same.map(|part| part.place).collect()
    }

    // Whether nix-win still answers for it.
    fn is_held(&self, name: &str) -> bool {
        let state = self.bench.state();
        let mut held = state.settings.iter().flat_map(|kept| held(kept).unwrap());
        let whole = name.trim_end_matches(" is on");
        let book = self.bench.user.book.borrow();
        held.any(|place| place == name || place == whole)
            || book.iter().any(|(held, _)| held.key() == name)
            || (name == "pins" && state.settings.iter().any(|kept| is_taskbar(&kept.setting)))
    }

    // A run ended before it told what it did with it, so nix-win may take its own work for that of
    // someone else, or the other way round.
    fn is_unsure(&self, name: &str) -> bool {
        self.lost_a_word && self.unfinished.contains(name)
    }

    // Whether someone edited one of the settings that a line names.
    fn is_edit(&self, truth: &Truth, line: &str) -> bool {
        let of = self.places.iter().filter(|s| {
            let place = s.key().replace("\\\\", "\\");
            line.contains(&s.target()) || line.starts_with(&place)
        });
        let mut names = of.flat_map(may_ask).map(|(name, _)| name);
        names.any(|name| truth.by_hand.contains(&name) || self.is_unsure(&name))
    }

    // Only an edited file is in the way of a switch, and what became another while the prompt was
    // open.
    fn assert_no_edit_is_made_up(&self, done: &Result<Done>) {
        let problems = done.as_ref().map_or(&[][..], |done| &done.problems);
        for problem in problems.iter().filter(|p| p.contains(CHANGED_MEANWHILE)) {
            let truth = self.truth.borrow();
            let named = self.named(problem);
            let is_late = |name: &String| {
                let on = on_of_task(name);
                truth.too_late.contains(name) || truth.too_late.contains(&on)
            };
            let is_late = named.iter().any(is_late);
            let is_file = named.iter().all(|name| is_a_file(name));
            let is_true = is_late || (is_file && self.is_edit(&truth, problem));
            drop(truth);
            assert!(is_true, "it was in the way: {problem}\n{self}");
        }
        if self.is_calm {
            let is_late = !self.truth.borrow().too_late.is_empty();
            let is_done = matches!(done, Ok(done) if done.problems.is_empty() || is_late);
            assert!(is_done, "nothing was in its way\n{self}");
        }
    }

    // It needs no word of nix-win's: the PC, and which files have a record.
    fn assert_no_edited_file_is_replaced(&self, force: bool, is_finished: bool) {
        let truth = &mut *self.truth.borrow_mut();
        let doubted_files = std::mem::take(&mut truth.doubted_files);
        for (name, doubted) in &doubted_files {
            let was = truth.at_first.get(name).cloned();
            if doubted.wanted.as_ref() == Some(&was) && !doubted.originals.contains(&was) {
                truth.files.insert(name.clone(), vec![was]);
                // Unless it was put back and someone else then took its place.
                if self.is_held(name) || !truth.too_late.contains(name) {
                    truth.ours.insert(name.clone(), doubted.originals.clone());
                }
            }
        }
        let edited = truth.files.iter().filter(|(name, left)| {
            let was = truth.at_first.get(*name).cloned();
            let doubted = doubted_files.get(*name);
            let is_known = doubted.is_none_or(|of| !of.originals.contains(&was));
            let is_allowed = truth.forced.get(*name) == Some(&was);
            is_known && !is_allowed && !left.contains(&was) && truth.last.get(*name) != was.as_ref()
        });
        let mut edited: BTreeSet<&String> = edited.map(|(name, _)| name).collect();
        edited.retain(|name| !force && truth.written.contains(*name));
        // When its place was free by then, it is the original of what has the place now. Nobody can
        // see that someone wrote what nix-win had left there.
        let lost = truth.overwritten.iter().filter(|(name, theirs)| {
            let is_ours = truth.files.get(*name).is_some_and(|of| of.contains(theirs));
            let theirs = theirs.as_deref();
            !is_ours && theirs.is_some_and(|theirs| !self.is_original(name, theirs))
        });
        edited.extend(lost.map(|(name, _)| name));
        edited.extend(&truth.lost_tasks);
        assert!(
            edited.is_empty(),
            "edited files were replaced: {edited:?}\n{}",
            truth.steps.join("\n")
        );
        if is_finished {
            truth.forced.clear();
        } else if force {
            let was = |name: &String| (name.clone(), truth.at_first.get(name).cloned());
            truth.forced = truth.files.keys().map(was).collect();
        }
        let state = self.bench.state();
        let held = state
            .settings
            .iter()
            .filter_map(|kept| file_of(&kept.setting));
        let held: BTreeSet<String> = held.map(file_atom).collect();
        truth.files.retain(|name, _| held.contains(name));
        // An undo that told no end has to be taken for whoever put the original back.
        let files = state.settings.iter();
        let files = files.filter(|kept| file_of(&kept.setting).is_some());
        let undone = files.filter(|kept| {
            let live = seen_of(&self.bench.fake.pc(), &kept.setting);
            let record = json!(kept.record);
            let mut live = live.as_object().unwrap().iter();
            record["stage"] == "undoing" && live.all(|(name, is)| record["original"][name] == *is)
        });
        let undone = undone.filter_map(|kept| file_of(&kept.setting));
        let undone: BTreeSet<String> = undone.map(file_atom).collect();
        let begun = state.settings.iter();
        let begun = begun.filter(|kept| {
            // Nor from an undo that was to come next.
            let stage = &json!(kept.record)["stage"];
            stage == "open" || stage == "undoing"
        });
        let doubted = begun.filter_map(|kept| {
            let name = file_atom(file_of(&kept.setting)?);
            let is = || vec![truth.last.get(&name).cloned()];
            // A run that was refused left the record as it was.
            let earlier = doubted_files.get(&name).map(|of| of.originals.clone());
            let known = truth.ours.get(&name).cloned().or(earlier);
            let originals = known.unwrap_or_else(is);
            let wanted = contents_of(&kept.setting).map(|(_, contents)| Some(contents));
            Some((name, Doubted { originals, wanted }))
        });
        truth.doubted_files = doubted.collect();
        for name in held {
            // Also a run that ended early may have found it as its config asks.
            let is = truth.last.get(&name);
            let is_found = is.is_some() && is == truth.asked_files.get(&name);
            let is_known = is_finished
                || is_found
                || truth.written.contains(&name)
                || undone.contains(&name)
                || !truth.files.contains_key(&name);
            if is_known && !truth.late_files.contains_key(&name) {
                let is = truth.last.get(&name).cloned();
                let found = truth.found_files.remove(&name);
                truth
                    .files
                    .insert(name, [is].into_iter().chain(found).collect());
            }
        }
    }

    fn ran(&mut self, what: &str, done: &Result<Done>) {
        self.bench.meanwhile.0.take();
        self.note(format!("{what}: {done:#?}"));
        self.the_apps_ran(done);
        self.assert_no_edit_is_made_up(done);
        self.assert_the_first_pins_are_known();
        // Unless something that nix-win tried was refused, which it names.
        let is_through = done.as_ref().is_ok_and(|done| {
            let mut problems = done.problems.iter();
            !problems.any(|why| why.contains("refused") || why.contains("failed"))
        });
        if is_through {
            self.assert_folders_open();
        }
        let mut truth = self.truth.borrow_mut();
        truth.unseen = self.bench.unseen.get();
        truth.nix_win_worked(&self.bench.fake);
        let said = self.bench.said.take();
        drop(truth);
        let is_finished = matches!(done, Ok(done) if done.problems.is_empty());
        self.assert_no_edited_file_is_replaced(
            what.contains("force true") || what == "with --force",
            is_finished,
        );
        let replaces = said
            .iter()
            .filter(|text| text.contains("; what was there is in "));
        let mut told: BTreeSet<String> = replaces
            .flat_map(|text| {
                let of = self.places.iter().filter(|s| text.starts_with(&s.target()));
                of.flat_map(may_ask).map(|(atom, _)| atom)
            })
            .collect();
        told.append(&mut self.told);
        let is_told = |name: &str| told.contains(name);
        {
            let truth = &mut *self.truth.borrow_mut();
            for (name, originals) in std::mem::take(&mut truth.half_undone) {
                if let Some(of) = truth.ours.get_mut(&name)
                    && is_told(&name)
                {
                    of.extend(originals);
                }
            }
            // An "on" or "off" of nix-win and one with a time of Windows look the same here.
            let approved = [(APPROVED, "App"), (LATE_APPROVED, "Late")];
            for approved in approved.map(|(key, name)| value_atom(key, name)) {
                if is_told(&approved) {
                    self.replaced_approval.insert(approved.clone());
                }
                if let Some(of) = truth.ours.get_mut(&approved)
                    && self.replaced_approval.contains(&approved)
                {
                    of.extend([None, Some("off".into())]);
                }
            }
        }
        let replaced = std::mem::take(&mut self.truth.borrow_mut().replaced);
        for (name, mine) in &replaced {
            let why = format!("{name}: {mine:?} is gone without a word");
            // A task is on when it is made, and turned off only after that.
            let is_as_made = name.ends_with(" is on") && mine.left.as_deref() == Some("true");
            // A run that ended early may have done what it was asked.
            let is_as_asked = self.unfinished.contains(name) && is_a_switch(name, &mine.left);
            let is_known = is_told(name) || (is_as_made && self.lost_a_word) || is_as_asked;
            // nix-win had left it to them, so to another setting it is the original.
            let was_left = !is_told(name) && self.truth.borrow().told.contains(name);
            // Its place was free by then, so who has it now has the edit as its original. It was
            // also free if what nix-win was to write there last was the original.
            if was_left
                || (!mine.is_old || mine.was_back)
                    && mine
                        .left
                        .as_deref()
                        .is_some_and(|left| self.is_original(name, left))
            {
                let left = vec![mine.left.clone()];
                self.truth.borrow_mut().ours.insert(name.clone(), left);
                continue;
            }
            // It is on for a moment when it is made, also where they had turned it off just before.
            let is_same = name.ends_with(" is on")
                && mine.left == self.truth.borrow().task_on.map(|on| on.to_string());
            // What came after nix-win looked is replaced too, if it isn't a file.
            let is_seen = mine.is_old || !is_a_file(name);
            assert!(is_same || (is_seen && is_known), "{why}\n{self}");
            if mine.was_back
                && let Some(of) = self.truth.borrow_mut().ours.get_mut(name)
            {
                of.push(mine.left.clone());
            }
        }
        {
            // After a run that ended without a word nobody knows whether someone changed what
            // nix-win had written there or what was there before. Either is right.
            let truth = &mut *self.truth.borrow_mut();
            let written: Vec<String> = truth.written.iter().cloned().collect();
            for name in written {
                let mut earlier = truth.earlier.remove(&name).unwrap_or_default();
                let replaced = replaced.iter().filter(|(of, _)| *of == name);
                earlier.extend(replaced.map(|(_, mine)| mine.left.clone()));
                // Nor whether it wrote the only other value that there is.
                let mut all = earlier.iter();
                let is_one_of_two = all.all(|was| is_a_switch(&name, was));
                if let Some(of) = truth.ours.get_mut(&name)
                    && self.lost_a_word
                    && (is_told(&name) || is_one_of_two)
                {
                    of.extend(earlier);
                }
            }
        }
        self.lost_the_pins |= match done {
            Ok(done) => done
                .problems
                .iter()
                .any(|why| why.starts_with("Explorer") || why.starts_with("the taskbar pins")),
            Err(error) => !error.to_string().contains("nothing was changed"),
        };
        let lost_a_word = match done {
            Ok(done) => done
                .problems
                .iter()
                .any(|why| why.contains("the administrator's step")),
            Err(error) => !error.to_string().contains("nothing was changed"),
        };
        self.lost_a_word |= lost_a_word;
        if !is_finished {
            self.told = told;
            let truth = self.truth.borrow();
            self.unfinished.extend(truth.asked.iter().cloned());
            let state = self.bench.state();
            let held = state.settings.iter().flat_map(|kept| held(kept).unwrap());
            self.unfinished.extend(held);
        }
        let may_be_back = self.may_be_back();
        {
            let truth = &mut *self.truth.borrow_mut();
            for (name, mine) in &mut truth.mine {
                mine.was_back |= may_be_back.contains(name);
            }
            truth.may_be_back = may_be_back;
        }
        let stays =
            |text: &&String| text.contains("stays as it is") || text.contains("stay as they are");
        // nova-nix tells it in the error with which a removal ends.
        let problems = done.iter().flat_map(|done| &done.problems);
        let problems = problems.filter(|why| why.starts_with("nova-nix: "));
        for told in said.iter().chain(problems).filter(stays) {
            for name in self.named(told) {
                let mut truth = self.truth.borrow_mut();
                let was_gone = [&truth.at_first, &truth.last];
                let was_gone = was_gone.iter().any(|atoms| !atoms.contains_key(&name));
                let is_gone = self.comers.is_some() && was_gone;
                let is_true = truth.by_hand.contains(&name)
                    || is_gone
                    || self.is_unsure(&name)
                    || (name == "pins" && (truth.unseen || self.lost_the_pins));
                if !is_true {
                    drop(truth);
                    panic!("nobody else changed {name}: {told}\n{self}");
                }
                // Until its record is settled nix-win may still answer for it.
                if !self.is_held(&name) {
                    truth.release(&name);
                }
                self.is_left_on(&mut truth, &name);
                truth.told.insert(name);
            }
        }
        if let Err(error) = done {
            let refused = error.to_string();
            let mut truth = self.truth.borrow_mut();
            let listed = refused.lines().filter(|line| line.contains("(option of "));
            let mut edited: Vec<&str> = listed.collect();
            edited.retain(|line| {
                let is_file = self.named(line).iter().any(|name| is_a_file(name));
                let is_read_error = line.contains("this read failed");
                let is_refused_task = line.contains("a task that nix-win didn't make");
                !(is_read_error || is_refused_task || is_file && self.is_edit(&truth, line))
            });
            let is_edit = refused.contains("no longer as nix-win left them");
            let is_untouched = truth.at_first == truth.last;
            truth.steps.push(String::new());
            drop(truth);
            assert!(
                !is_edit || edited.is_empty(),
                "no edited file, but in the way: {edited:?}\n{self}"
            );
            assert!(!is_edit || is_untouched, "refused halfway\n{self}");
        }
        let mut truth = self.truth.borrow_mut();
        if is_finished {
            // The config took over what someone turned on or off as it asks now.
            let Truth {
                mine,
                asked,
                ours,
                told,
                written,
                ..
            } = &mut *truth;
            for name in asked.iter() {
                let is_switch = |mine: &Mine| is_a_switch(name, &mine.left);
                if is_a_file(name) {
                    // It is in the config, so a later one may replace it.
                    mine.remove(name);
                    // A shortcut became a file, or the other way round, and the edit that the old one
                    // was left with is just what the new one asks for. So that is its original.
                    if told.contains(name) && !written.contains(name) {
                        ours.remove(name);
                    }
                } else if mine.get(name).is_some_and(is_switch)
                    && let Some(mine) = mine.remove(name)
                {
                    ours.entry(name.clone()).or_default().push(mine.left);
                }
            }
        }
        let written = std::mem::take(&mut truth.written);
        let mut told = std::mem::take(&mut truth.told);
        told.retain(|name| !written.contains(name));
        for name in told.extract_if(.., |name| !self.is_held(name)) {
            truth.release(&name);
            self.is_left_on(&mut truth, &name);
        }
        // An app that is removed stays away.
        let is_done = |name: &String| is_store_app(name) && !self.is_held(name);
        truth.ours.retain(|name, _| !is_done(name));
        truth.told = told;
        truth.too_late.clear();
        truth.by_hand.retain(|name| !written.contains(name));
        truth.is_running = false;
        truth.turned_on.retain(|name| self.is_held(name));
        // What the user's part wrote is known even when the administrator's step told no end.
        let is_known = |name: &String| {
            let is_users = done.is_ok() && name.starts_with("hkcu");
            let has_failed = |why: &String| {
                let mut of = self.places.iter().filter(|s| why.contains(&s.target()));
                of.any(|s| may_ask(s).iter().any(|(atom, _)| atom == name))
            };
            let is_done = matches!(done, Ok(done) if !done.problems.iter().any(has_failed));
            written.contains(name) && (is_users || !lost_a_word) && is_done
        };
        let unseen = &mut truth.unseen_edits;
        unseen.retain(|name, _| self.is_held(name) && !is_known(name));
        let back = truth.ours.keys().filter(|name| !self.is_held(name));
        let back: Vec<String> = back.cloned().collect();
        for name in back {
            if truth.is_back(&name) {
                truth.release(&name);
            }
        }
        // Whoever turned off what nix-win made didn't make it theirs.
        let run = value_atom(RUN, "App");
        let is_gone = |atom: &str| !truth.last.contains_key(atom);
        let moot = (is_gone(&run), value_atom(APPROVED, "App"));
        let mine: Vec<_> = truth
            .mine
            .iter()
            .map(|(n, m)| (n.clone(), m.was_back))
            .collect();
        drop(truth);
        for (name, was_back) in mine {
            if self.is_held(&name) || (name == "pins" && self.bench.unseen.get()) {
                continue;
            }
            // What came by itself went by itself, with what nix-win had set of it.
            let is_gone = self.comers.is_some() && !self.truth.borrow().last.contains_key(&name);
            assert!(
                was_back || is_gone || (moot.0 && name == moot.1),
                "{name} was left without a word\n{self}"
            );
            self.truth.borrow_mut().release(&name);
        }
    }

    // As a user who reads the refusal and then insists.
    fn goes_to(&mut self, wanted: &Wanted, target: Target) -> Done {
        self.begin(wanted, target);
        let mut done = self.bench.try_switch(wanted, target, false);
        self.ran(&format!("then to {target:?} {:?}", wanted.path), &done);
        let is_theirs = |why: &anyhow::Error| why.to_string().contains("rename yours or delete");
        if done.as_ref().is_err_and(is_theirs) {
            self.others_work("someone deletes theirs", true, |pc| {
                pc.tasks.delete("\\x\\y\\T").unwrap()
            });
            self.begin(wanted, target);
            done = self.bench.try_switch(wanted, target, false);
            self.ran("again", &done);
        }
        if done.is_err() {
            self.begin(wanted, target);
            done = self.bench.try_switch(wanted, target, true);
            self.ran("with --force", &done);
        }
        let done = done.unwrap_or_else(|e| panic!("{e:#}\n{self}"));
        assert_eq!(done.problems, Vec::<String>::new(), "{self}");
        assert_reached(self.bench, wanted, &done, &self.to_string());
        let asked = asked(wanted);
        let truth = self.truth.borrow();
        for (name, of) in truth.not_back() {
            let is_known = asked.contains(name) || truth.told.contains(name);
            assert!(
                is_known
                    || !done.waits.is_empty()
                    || name == "pins"
                    || self.may_have_been_so(&truth, name, of),
                "nothing asks for {name} any more, was {of:?}, now {:?}\n{self}",
                truth.last.get(name)
            );
        }
        drop(truth);
        done
    }

    // It went and came, or someone else turned it after a run that told no end. So what it is now
    // may be how it was.
    fn may_have_been_so(&self, truth: &Truth, name: &str, was: &[Was]) -> bool {
        let first = self.before.get(name);
        // Someone else may have made a task only later.
        let is_first = first.is_none() || truth.last.get(name) == first;
        (self.comers.is_some() || is_first)
            && is_a_switch(name, was.last().unwrap())
            && self.is_unsure(name)
    }

    fn assert_is_back(&self) {
        let truth = self.truth.borrow();
        for (name, was) in truth.not_back() {
            assert!(
                (name == "pins" && truth.unseen) || self.may_have_been_so(&truth, name, was),
                "{name} was {was:?}, now {:?}\n{self}",
                truth.last.get(name)
            );
        }
        for (name, was, is) in changed(&self.before, &truth.last) {
            let is_hidden = || {
                let world = self.bench.fake.world();
                let mut hidden = world.hidden_services.iter();
                hidden.any(|service| name == format!("service {service} runs"))
            };
            assert!(
                !name.ends_with(" runs")
                    || name == "service c runs"
                    || self.runs.contains(&(name.clone(), is.clone()))
                    || is_hidden(),
                "{name} was {was:?}, now {is:?}\n{self}"
            );
        }
    }
}

fn contents_of(setting: &Setting) -> Option<(String, String)> {
    let Setting::File(file) = setting else {
        return None;
    };
    let contents = String::from_utf8_lossy(&file.contents.0).into_owned();
    Some((file_atom(&file.path), contents))
}

fn asked(wanted: &Wanted) -> BTreeSet<String> {
    let own = wanted.settings.iter().map(|want| want.setting.clone());
    let user = wanted.user_registry.iter().cloned().map(Setting::Registry);
    let asked = own.chain(user).flat_map(|setting| asks(&setting));
    asked.map(|(name, _)| name).collect()
}

impl std::fmt::Display for Story<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Who asks may be changing it.
        match self.truth.try_borrow() {
            Ok(truth) => write!(f, "{}", truth.steps.join("\n")),
            Err(_) => write!(f, "(no steps)"),
        }
    }
}

fn waits(done: &Done, kept: &Kept) -> bool {
    let target = kept.setting.target();
    done.waits.iter().any(|why| why.starts_with(&target))
}

fn assert_reached(bench: &Bench, wanted: &Wanted, done: &Done, context: &str) {
    let pc = bench.fake.as_administrator().pc();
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
            (from.parse().unwrap()..to.parse().unwrap()).collect()
        }
        Err(_) => (0..200)
            .chain(FOUND)
            .chain(FOUND_WITH_APPS)
            .chain(FOUND_WITH_THE_DESKTOP)
            .collect::<Vec<u64>>(),
    };
    let red: Vec<u64> = seeds
        .into_iter()
        .filter(|seed| std::panic::catch_unwind(|| run_seed(*seed)).is_err())
        .collect();
    assert!(red.is_empty(), "{} red seeds: {red:?}", red.len());
}

fn run_seed(seed: u64) {
    let random = &mut Random::new(seed);
    let bench = random_pc(random);
    let pc = bench.fake.pc();
    // Files may be as the config asks before nix-win has any, someone puts back what was there,
    // and makes a task again.
    let finds_more = matches!(seed % 10, 2..=4);
    if finds_more {
        for file in ["D:\\data\\new\\f", "D:\\data\\new\\g", LINK] {
            pc.files.write(file.as_ref(), b"a").unwrap();
        }
    }
    let mut generations: Vec<Wanted> = Vec::new();
    let mut settings: BTreeMap<String, Setting> = BTreeMap::new();
    let mut last: BTreeMap<usize, Vec<Setting>> = BTreeMap::new();
    let mut plans: Vec<(String, Vec<Setting>)> = Vec::new();
    // In half of the seeds things come and go by themselves. They have random numbers of their own,
    // so that the other seeds stay what they were.
    let mut comers = (seed % 4 > 1).then(|| Random::new(!seed));
    let is_calm = comers.as_mut().is_some_and(Random::chance);
    if comers.is_some() {
        // An update may write there, and its key then stays.
        let mut world = bench.fake.world();
        world
            .registry
            .entry("hklm\\software\\m".into())
            .or_default();
    }
    for what in 0..COMERS {
        if comers.as_mut().is_some_and(Random::chance) {
            come_or_go(&bench.fake, what, 0);
        }
    }
    let is_known = FOUND.contains(&seed) || FOUND_WITH_APPS.contains(&seed);
    let mut desktop = (seed / 20 % 2 == 1 && !is_known).then(|| Random::new(seed ^ 0xde5c));
    if desktop.is_some() {
        // Windows has the first of these keys, and the other stays when the program goes.
        for key in [LATE_APPROVED, LATE_RUN] {
            put(&pc, key, "Late", "");
            let key = Key::parse(key).unwrap();
            pc.registry.delete_value(&key, "Late").unwrap();
        }
    }
    let mut last_comers: BTreeMap<usize, Setting> = BTreeMap::new();
    for number in 0..2 + random.below(3) {
        if let Some(comers) = &mut comers {
            last_comers.retain(|_, _| comers.below(3) > 0);
            for _ in 0..comers.below(4) {
                let which = comers.below(COMERS);
                last_comers.insert(which, a_comer(comers, which));
            }
        }
        last.retain(|_, _| random.below(3) > 0);
        for _ in 0..random.below(6) {
            // Two numbers for one target would set it twice.
            let target = match random.below(TARGETS) {
                21 => 20,
                target => target,
            };
            last.insert(target, random_settings(random, target));
        }
        let wanted = last.values().flatten().chain(last_comers.values());
        let mut wanted: Vec<Setting> = wanted.cloned().collect();
        if let Some(desktop) = &mut desktop {
            more_of_the_desktop(desktop, &mut wanted);
        }
        plans.push((number.to_string(), wanted));
    }
    for (_, wanted) in &plans {
        for part in wanted.iter().flat_map(|s| s.clone().parts(&pc).unwrap()) {
            settings.insert(part.key(), part);
        }
    }
    let before = atoms(&bench.fake);
    let world = bench.fake.world().clone();
    let mut values = settings.values().filter_map(|setting| match setting {
        Setting::Registry(value) => Some(value),
        _ => None,
    });
    let truth = Truth {
        has_raw_approval: values.any(|value| value.key.to_string() == APPROVED),
        last: before.clone(),
        steps: vec![format!("seed {seed}")],
        ..Truth::default()
    };
    let runs = before
        .iter()
        .map(|(name, is)| (name.clone(), Some(is.clone())));
    // They have random numbers of their own too.
    let has_apps = seed / 10 % 2 == 1 && !FOUND.contains(&seed);
    let apps = has_apps.then(|| AppsStory::new(seed, is_calm, &bench.apps));
    let mut story = Story {
        bench: &bench,
        places: settings.values().cloned().collect(),
        truth: Rc::new(RefCell::new(truth)),
        edits: 0,
        lost_a_word: false,
        unfinished: BTreeSet::new(),
        replaced_approval: BTreeSet::new(),
        told: BTreeSet::new(),
        lost_the_pins: false,
        runs: runs.collect(),
        before,
        comers,
        is_calm,
        finds_more,
        desktop,
        apps,
        runs_of_apps: 0,
        links: Random::new(seed ^ 0x117c),
        programs: (seed / 5 % 2 == 1 && !is_known && !is_calm).then(|| Random::new(seed ^ 0xa23e)),
    };
    story.assert_the_first_pins_are_known();
    // Half of them have nobody else, to see that none of nix-win's own work looks like it.
    let others = random.chance() && !is_calm;

    for (name, wanted) in plans {
        let wanted = bench.plan(&name, wanted);
        if let Some(apps) = &mut story.apps {
            apps.declare(&bench, &wanted);
        }
        story.time_passes(random);
        if others {
            story.others_edit(random);
        }
        story.programs_come_and_go();
        let force = random.below(4) == 0 && !is_calm;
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
        let reads = (random.below(4) == 0).then(|| random.below(200));
        let numbers = bench.state().generations;
        let older = random.below(4) == 0 && !numbers.is_empty();
        story.truth.borrow_mut().begin(&bench.fake);
        story.truth.borrow_mut().asks(&wanted);
        if others && random.chance() {
            story.others_will_edit(random);
        }
        story.will_come_or_go();
        if is_calm {
            bench.administrator.how.set(Pretend::Agree);
            bench.administrator.outlives.set(None);
            bench.user.fails.set(false);
            bench.fake.refuse_none();
        }
        if let Some(apps) = &mut story.apps {
            apps.goes_wrong(&bench.apps);
        }
        bench.seen.fail_read_after(reads.filter(|_| !is_calm));
        let (what, done) = if random.below(8) == 0 {
            story.the_apps_begin(&wanted, Ran::Restore);
            let done = bench.run(|engine, open| engine.restore(open, None));
            ("restore".to_string(), done)
        } else if older {
            let generation = random.pick(&numbers).clone();
            let plan = generations
                .iter()
                .find(|w| w.path.ends_with(format!("{}/plan.json", generation.plan)));
            let target = Target::Generation(generation.number);
            story.truth.borrow_mut().asks(plan.unwrap());
            story.the_apps_begin(plan.unwrap(), target.into());
            let done = bench.try_switch(plan.unwrap(), target, force);
            (format!("rollback to {}", generation.number), done)
        } else {
            let own = wanted.settings.iter().map(|want| json!(want.setting));
            let user = wanted.user_registry.iter().map(|value| json!(value));
            let wants: Vec<String> = own.chain(user).map(|s| format!("\n    {s}")).collect();
            story.the_apps_begin(&wanted, Ran::Switch);
            let done = bench.try_switch(&wanted, Target::Config, force);
            (format!("switch to{}\n ", wants.concat()), done)
        };
        bench.seen.fail_read_after(None);
        let fails = bench.user.fails.replace(false);
        let refused = bench.fake.refuse_none();
        let outlived = outlives.filter(|_| bench.administrator.outlives.take().is_none());
        let how = bench.administrator.how.get();
        let what = format!(
            "{what} (force {force}, {how:?}, {writes} writes, for good {for_good}, refused {refused}, the read after {reads:?} fails, nova-nix fails {fails}, the step outlived it after {outlived:?} writes)"
        );
        story.ran(&what, &done);
        generations.push(wanted);
    }

    bench.administrator.how.set(Pretend::Agree);
    story.programs_are([true; 2]);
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
    let target = Target::Generation(older.number);
    if let Some(apps) = &mut story.apps {
        apps.goes_wrong(&bench.apps);
        story.begin(wanted, target);
        let done = bench.try_switch(wanted, target, false);
        story.ran("a first try, where apps can fail", &done);
    }
    story.goes_to(wanted, target);
    story.time_passes(random);
    if others {
        story.others_edit(random);
    }
    bench.fake.world().shell.folder_windows = 0;
    story.programs_come_and_go();

    story.truth.borrow_mut().begin(&bench.fake);
    story.the_apps_begin(wanted, Ran::Restore);
    let done = bench.restore();
    story.ran("restore", &Ok(done.clone()));
    assert_eq!(done.problems, Vec::<String>::new(), "{story}");
    story.assert_is_back();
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

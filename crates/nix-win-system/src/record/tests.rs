use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::service::StartType;
use crate::testing::{FakePc, FakeService, Random};
use crate::{Key, Outcome, Pc, RawValue, Setting};

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

fn setting(kind: &str, value: Value) -> Setting {
    serde_json::from_value(json!({ "kind": kind, "value": value })).unwrap()
}

type Kept = Option<Record>;

fn try_switch(pc: &Pc, setting: &Setting, kept: &mut Kept) -> Result<Outcome> {
    let mut record = setting.record(pc, kept.as_ref())?;
    let done = setting.apply(pc, &mut record);
    *kept = Some(record);
    done
}

// As it is saved right before an apply that then ends without a word.
fn begun(pc: &Pc, setting: &Setting) -> Record {
    let mut record = setting.record(pc, None).unwrap();
    setting.open(pc, &mut record).unwrap();
    record
}

fn switch(pc: &Pc, setting: &Setting, kept: &mut Kept) -> Outcome {
    try_switch(pc, setting, kept).unwrap()
}

fn try_undo(pc: &Pc, setting: &Setting, kept: &mut Kept) -> Result<Outcome> {
    setting.undo(pc, kept.as_mut().unwrap())
}

fn undo(pc: &Pc, setting: &Setting, kept: &mut Kept) -> Outcome {
    try_undo(pc, setting, kept).unwrap()
}

fn put(pc: &Pc, key: &str, name: &str, value: &str) {
    let value = json!({ "key": key, "name": name, "value": value });
    setting("registry", value).apply_once(pc).unwrap();
}

fn get(pc: &Pc, key: &str, name: &str) -> Option<String> {
    let found = pc.registry.get(&Key::parse(key).unwrap(), name).unwrap();
    found.map(|value| value.to_string())
}

fn remove(pc: &Pc, key: &str, name: &str) {
    let key = Key::parse(key).unwrap();
    pc.registry.delete_value(&key, name).unwrap();
}

fn add_service(fake: &FakePc, name: &str, startup_type: StartType, running: bool) {
    let service = FakeService {
        startup_type,
        running,
        driver: false,
    };
    fake.world().services.insert(name.into(), service);
}

fn startup(from: &str, enable: bool) -> Setting {
    let value = json!({ "name": "Discord", "enable": enable, "from": from });
    setting("startup", value)
}

#[test]
fn a_program_that_updates_its_startup_entry_between_switches_keeps_it() {
    for (from, hive) in [("hkcu", "HKCU"), ("hklm", "HKLM")] {
        let run = format!("{hive}\\{RUN}");
        for (later, updated) in [
            (startup(from, false), Some("app-2")),
            (startup(from, false), None),
            (startup(from, true), Some("app-2")),
            (startup(from, true), None),
        ] {
            let pc = FakePc::default().pc();
            put(&pc, &run, "Discord", "app-1");
            let mut kept = None;
            switch(&pc, &startup(from, false), &mut kept);
            match updated {
                Some(command) => put(&pc, &run, "Discord", command),
                None => remove(&pc, &run, "Discord"),
            }
            let entry = get(&pc, &run, "Discord");
            switch(&pc, &later, &mut kept);
            switch(&pc, &later, &mut kept);
            let undone = undo(&pc, &later, &mut kept);
            assert_eq!(get(&pc, &run, "Discord"), entry, "{later:?}");
            assert_eq!(undone.changed_by_hand, None, "{later:?}");
            let approved = startup(from, true).read(&pc).unwrap()["approved"].clone();
            assert_eq!(approved["value"], json!("absent"), "{later:?}");
        }
    }
}

#[test]
fn a_class_that_arke_registers_itself_between_switches_stays() {
    let class =
        "HKCU\\Software\\Classes\\CLSID\\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\\LocalServer32";
    let folder = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";
    let pc = FakePc::default().pc();
    pc.files.write("C:\\other.exe".as_ref(), b"").unwrap();
    let manager = setting("fileManager", json!({ "program": "C:\\other.exe" }));
    let mut kept = None;
    switch(&pc, &manager, &mut kept);
    put(&pc, class, "", "arke.exe");
    let registered = get(&pc, class, "");
    switch(&pc, &manager, &mut kept);
    assert!(undo(&pc, &manager, &mut kept).changed);
    assert_eq!(get(&pc, class, ""), registered);
    assert_eq!(get(&pc, folder, ""), None);
}

#[test]
fn a_lost_apply_is_known_by_what_it_left() {
    let key = "HKLM\\SOFTWARE\\M";
    let one = json!({ "key": key, "name": "W", "value": 1 });
    let one = setting("registry", one);
    let theirs = |pc: &Pc| {
        put(pc, key, "W", "theirs");
        get(pc, key, "W")
    };
    let pc = FakePc::default().pc();
    let before = theirs(&pc);
    let mut lost = begun(&pc, &one);
    let mut unwritten = lost.clone();
    one.settle(&pc, &mut unwritten).unwrap();
    assert!(lost.in_doubt() && !unwritten.is_ours());
    one.apply(&pc, &mut lost.clone()).unwrap();
    one.settle(&pc, &mut lost).unwrap();
    assert!(one.undo(&pc, &mut lost).unwrap().changed);
    assert_eq!(get(&pc, key, "W"), before);

    let mut lost = begun(&pc, &one);
    put(&pc, key, "W", "other");
    one.settle(&pc, &mut lost).unwrap();
    let undone = one.undo(&pc, &mut lost).unwrap();
    assert!(undone.changed_by_hand.is_some() || !undone.changed);
    assert_ne!(get(&pc, key, "W"), before);
}

#[test]
fn a_service_that_a_lost_apply_started_is_stopped_again() {
    let fake = FakePc::default();
    let pc = fake.pc();
    add_service(&fake, "a", StartType::Automatic, false);
    let wanted = json!({ "name": "a", "startupType": "automatic", "running": true });
    let wanted = setting("service", wanted);
    let mut lost = begun(&pc, &wanted);
    fake.world().services.get_mut("a").unwrap().running = true;
    wanted.settle(&pc, &mut lost).unwrap();
    let undone = wanted.undo(&pc, &mut lost).unwrap();
    assert_eq!(undone.changed_by_hand, None);
    assert!(!fake.world().services["a"].running);
}

#[test]
fn a_service_that_started_by_itself_between_switches_keeps_running() {
    let fake = FakePc::default();
    let pc = fake.pc();
    add_service(&fake, "a", StartType::Manual, false);
    let automatic = setting(
        "service",
        json!({ "name": "a", "startupType": "automatic" }),
    );
    let mut kept = None;
    switch(&pc, &automatic, &mut kept);
    fake.world().services.get_mut("a").unwrap().running = true;
    switch(&pc, &automatic, &mut kept);
    assert!(undo(&pc, &automatic, &mut kept).changed);
    let service = fake.world().services["a"].clone();
    assert_eq!(
        (service.startup_type, service.running),
        (StartType::Manual, true)
    );
}

#[test]
fn a_shortcut_that_was_given_a_hotkey_between_switches_stays() {
    let fake = FakePc::default();
    let pc = fake.pc();
    let shortcut = setting(
        "shortcut",
        json!({ "path": "C:\\menu\\a.lnk", "link": { "target": "C:\\x.exe" } }),
    );
    let mut kept = None;
    switch(&pc, &shortcut, &mut kept);
    let path = "C:\\menu\\a.lnk".as_ref();
    let mut edited = pc.files.read(path).unwrap().unwrap();
    edited.push(b' ');
    pc.files.write(path, &edited).unwrap();
    assert!(!switch(&pc, &shortcut, &mut kept).changed);
    let undone = undo(&pc, &shortcut, &mut kept);
    assert!(undone.changed_by_hand.is_some() && !undone.changed);
    assert_eq!(pc.files.read(path).unwrap().unwrap(), edited);
}

#[test]
fn an_own_startup_entry_that_the_user_turned_off_goes() {
    let pc = FakePc::default().pc();
    let own = setting("startup", json!({ "name": "Arke", "command": "arke.exe" }));
    let mut kept = None;
    switch(&pc, &own, &mut kept);
    let off = setting("startup", json!({ "name": "Arke", "enable": false }));
    off.apply_once(&pc).unwrap();
    let undone = undo(&pc, &own, &mut kept);
    assert!(undone.changed && undone.changed_by_hand.is_none());
    assert_eq!(get(&pc, &format!("HKCU\\{RUN}"), "Arke"), None);
}

#[test]
fn a_record_does_for_every_spelling_with_the_same_key() {
    let task = |path: &str| {
        let create = json!({ "program": "a.exe", "triggers": [{ "type": "logon" }] });
        setting("scheduledTask", json!({ "path": path, "create": create }))
    };
    let link = |path: &str| {
        let link = json!({ "target": "C:\\x.exe" });
        setting("shortcut", json!({ "path": path, "link": link }))
    };
    let registry = |key: &str, name: &str| {
        setting("registry", json!({ "key": key, "name": name, "value": 1 }))
    };
    let service = |name: &str| {
        setting(
            "service",
            json!({ "name": name, "startupType": "disabled" }),
        )
    };
    let feature = |name: &str| setting("optionalFeature", json!({ "name": name, "enable": true }));
    let variable = |name: &str| setting("machineVariable", json!({ "name": name, "value": "vim" }));
    let entry = |entry: &str| setting("machinePathEntry", json!({ "entry": entry }));
    let own = |name: &str| setting("startup", json!({ "name": name, "command": "a.exe" }));
    let manager = |program: &str| setting("fileManager", json!({ "program": program }));
    for (one, other) in [
        (task("\\nix-win\\New\\Test"), task("\\Nix-Win\\new\\test")),
        (link("C:\\New\\In\\t.lnk"), link("C:/new/x/../IN/T.lnk")),
        (
            link("C:\\m\\\u{c9}t\u{e9}\\a.lnk"),
            link("c:/M/\u{e9}t\u{c9}/A.lnk"),
        ),
        (
            registry("HKLM\\SOFTWARE\\X\\Y", "V"),
            registry("hkey_local_machine\\Software\\x\\y\\", "v"),
        ),
        (service("Svc"), service("SVC")),
        (feature("Wsl"), feature("WSL")),
        (variable("Editor"), variable("EDITOR")),
        (entry("C:\\New"), entry("c:/new/")),
        (own("App"), own("APP")),
        (manager("C:\\arke.exe"), manager("c:/ARKE.exe")),
    ] {
        assert_eq!(one.key(), other.key());
        for (first, later) in [(&one, &other), (&other, &one)] {
            let fake = FakePc::default();
            let pc = fake.pc();
            add_service(&fake, "svc", StartType::Automatic, true);
            fake.world().features.insert("wsl".into(), false);
            pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
            let path = "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
            put(&pc, path, "Path", "C:\\Windows");
            let before = fake.world().clone();
            for switched in [false, true] {
                let mut kept = None;
                assert!(switch(&pc, first, &mut kept).changed, "{first:?}");
                if switched {
                    switch(&pc, later, &mut kept);
                }
                assert!(undo(&pc, later, &mut kept).changed, "{first:?}, {later:?}");
                assert_eq!(*fake.world(), before, "{first:?}, {later:?}");
            }
        }
    }
}

type Prepare = fn(&FakePc);

// Settings that write several things, and what is there before them.
fn with_several_writes() -> Vec<(&'static str, Prepare, Setting)> {
    let task = |program: &str, enable: bool| {
        let create = json!({ "program": program, "triggers": [{ "type": "logon" }] });
        setting(
            "scheduledTask",
            json!({ "path": "\\x\\y\\T", "enable": enable, "create": create }),
        )
    };
    let service = |start: &str, running: bool| {
        let value = json!({ "name": "a", "startupType": start, "running": running });
        setting("service", value)
    };
    let own = |enable: bool| {
        let value = json!({ "name": "App", "command": "app.exe", "enable": enable });
        setting("startup", value)
    };
    let link = json!({ "path": "C:\\menu\\new\\a.lnk", "link": { "target": "C:\\x.exe" } });
    let manager = |program: &str| setting("fileManager", json!({ "program": program }));
    let programs = |fake: &FakePc| {
        for program in ["C:\\arke.exe", "C:\\other.exe"] {
            fake.pc().files.write(program.as_ref(), b"").unwrap();
        }
    };
    let nothing: Prepare = |_| {};
    vec![
        (
            "new key",
            nothing,
            setting(
                "registry",
                json!({ "key": "HKLM\\SOFTWARE\\A\\B\\C", "name": "V", "value": 1 }),
            ),
        ),
        (
            "new variable",
            nothing,
            setting("machineVariable", json!({ "name": "X", "value": "a" })),
        ),
        ("new shortcut", nothing, setting("shortcut", link)),
        ("own entry", nothing, own(true)),
        ("own entry, off", nothing, own(false)),
        (
            "their entry, off",
            |fake| put(&fake.pc(), &format!("HKCU\\{RUN}"), "App", "theirs"),
            own(false),
        ),
        ("file manager", programs, manager("C:\\other.exe")),
        (
            "other file manager",
            |fake| {
                for program in ["C:\\arke.exe", "C:\\other.exe"] {
                    fake.pc().files.write(program.as_ref(), b"").unwrap();
                }
                let other = json!({ "program": "C:\\other.exe" });
                setting("fileManager", other)
                    .apply_once(&fake.pc())
                    .unwrap();
            },
            manager("C:\\arke.exe"),
        ),
        (
            "stopped service",
            |fake| add_service(fake, "a", StartType::Automatic, true),
            service("disabled", false),
        ),
        (
            "started service",
            |fake| add_service(fake, "a", StartType::Disabled, false),
            service("automatic", true),
        ),
        (
            "paused service",
            |fake| add_service(fake, "a", StartType::AutomaticDelayed, true),
            service("manual", false),
        ),
        ("new task", nothing, task("a.exe", true)),
        ("new task, off", nothing, task("a.exe", false)),
        (
            "changed task",
            |fake| {
                let create = json!({ "program": "old.exe", "triggers": [{ "type": "logon" }] });
                let value = json!({ "path": "\\x\\y\\T", "enable": false, "create": create });
                setting("scheduledTask", value)
                    .apply_once(&fake.pc())
                    .unwrap();
            },
            task("a.exe", true),
        ),
    ]
}

#[test]
fn an_undo_that_was_interrupted_finishes_when_it_runs_again() {
    for (name, prepare, setting) in with_several_writes() {
        for (for_good, saved) in [(false, true), (true, true), (true, false)] {
            let mut most = 0;
            for writes in 0.. {
                let fake = FakePc::default();
                let pc = fake.pc();
                prepare(&fake);
                let before = fake.world().clone();
                let mut kept = None;
                switch(&pc, &setting, &mut kept);
                kept.as_mut().unwrap().begin_undo();
                let earlier = kept.clone();
                fake.refuse_after(writes, for_good);
                let first = try_undo(&pc, &setting, &mut kept);
                if !fake.refuse_none() {
                    first.unwrap();
                    break;
                }
                most = writes;
                if !saved {
                    kept = earlier;
                }
                setting.settle(&pc, kept.as_mut().unwrap()).unwrap();
                let again = undo(&pc, &setting, &mut kept);
                assert_eq!(again.changed_by_hand, None, "{name}, after {writes} writes");
                assert_eq!(*fake.world(), before, "{name}, after {writes} writes");
            }
            assert!(most > 0, "{name} has one write");
        }
    }
}

#[test]
fn an_apply_that_was_interrupted_goes_on_and_can_be_undone() {
    for (name, prepare, setting) in with_several_writes() {
        for (for_good, saved) in [(false, true), (true, true), (true, false)] {
            for writes in 0.. {
                let fake = FakePc::default();
                let pc = fake.pc();
                prepare(&fake);
                let before = fake.world().clone();
                let mut record = begun(&pc, &setting);
                let earlier = record.clone();
                fake.refuse_after(writes, for_good);
                let first = setting.apply(&pc, &mut record);
                if !fake.refuse_none() {
                    first.unwrap();
                    break;
                }
                let mut settled = if saved { record } else { earlier };
                setting.settle(&pc, &mut settled).unwrap();
                let mut kept = Some(settled.clone());
                let live = setting.read(&pc).unwrap();
                assert!(
                    !setting.is_foreign(&setting, None, &live, &settled).unwrap(),
                    "{name}, after {writes} writes"
                );
                let partly = (fake.world().clone(), kept.clone());
                let undone = undo(&pc, &setting, &mut kept);
                assert_eq!(
                    undone.changed_by_hand, None,
                    "{name}, after {writes} writes"
                );
                assert_eq!(*fake.world(), before, "{name}, after {writes} writes");
                *fake.world() = partly.0;
                kept = partly.1;
                switch(&pc, &setting, &mut kept);
                let left = undo(&pc, &setting, &mut kept).changed_by_hand;
                assert_eq!(left, None, "{name}, after {writes} writes");
                assert_eq!(*fake.world(), before, "{name}, after {writes} writes");
            }
        }
    }
}

const ENVIRONMENT: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
const LINK: &str = "C:\\menu\\new\\a.lnk";

// One of the wanted settings, by a number that stays with its target.
fn random_form(random: &mut Random, target: usize) -> Setting {
    let on = random.chance();
    let one_of = |random: &mut Random, items: &[&str]| random.pick(items).to_string();
    let own_or_theirs = |random: &mut Random, name: &str| {
        let mut value = json!({ "name": name, "enable": on });
        if random.chance() {
            value["command"] = json!(one_of(random, &["app.exe", "app.exe --x"]));
        }
        setting("startup", value)
    };
    match target {
        0 => own_or_theirs(random, "App"),
        1 => own_or_theirs(random, "Discord"),
        2 => startup("hklm", on),
        3 => {
            let program = one_of(random, &["C:\\arke.exe", "C:\\other.exe"]);
            setting("fileManager", json!({ "program": program }))
        }
        4 | 5 => {
            let start = one_of(random, &["automatic", "manual", "disabled"]);
            let name = if target == 4 { "a" } else { "b" };
            let mut value = json!({ "name": name, "startupType": start });
            if random.chance() {
                value["running"] = json!(on && start != "disabled");
            }
            setting("service", value)
        }
        6 => {
            let link = json!({ "target": one_of(random, &["C:\\x.exe", "C:\\y.exe"]) });
            setting("shortcut", json!({ "path": LINK, "link": link }))
        }
        7 => {
            let values = [json!({ "type": "absent" }), json!(1), json!("text")];
            let key = "HKLM\\SOFTWARE\\Policies\\C";
            setting(
                "registry",
                json!({ "key": key, "name": "V", "value": random.pick(&values) }),
            )
        }
        8 => {
            let value = one_of(random, &["", "a", "%b%"]);
            setting("machineVariable", json!({ "name": "X", "value": value }))
        }
        9 => {
            let mut value = json!({ "path": "\\x\\y\\T", "enable": on });
            if random.chance() {
                let program = one_of(random, &["a.exe", "b.exe"]);
                value["create"] = json!({ "program": program, "triggers": [{ "type": "logon" }] });
            }
            setting("scheduledTask", value)
        }
        10 => setting("scheduledTask", json!({ "path": "\\Theirs", "enable": on })),
        11 => setting("optionalFeature", json!({ "name": "wsl", "enable": on })),
        12 => setting("hibernate", json!({ "enable": on })),
        13 => setting("machinePathEntry", json!({ "entry": "C:\\New" })),
        _ => {
            let contents = one_of(random, &["", "YQ==", "YmI="]);
            let path = "C:\\data\\new\\f";
            setting("file", json!({ "path": path, "contents": contents }))
        }
    }
}

const TARGETS: usize = 15;

type Atoms = BTreeMap<String, String>;

// Everything on the PC that undoing may put back, one thing at a time. Windows keeps a time beside
// its "on" and "off" of a startup entry.
fn atoms(fake: &FakePc) -> Atoms {
    let world = fake.world();
    let mut atoms = Atoms::new();
    for (key, values) in &world.registry {
        for (name, (_, value)) in values {
            if key.contains("startupapproved") {
                if value.bytes.first().is_some_and(|byte| byte % 2 == 1) {
                    atoms.insert(format!("{key} {name}"), "off".into());
                }
            } else if name == "path" {
                let text = String::from_utf16_lossy(
                    &value
                        .bytes
                        .chunks(2)
                        .map(|b| u16::from_le_bytes([b[0], b[1]]))
                        .collect::<Vec<_>>(),
                );
                for entry in text.trim_end_matches('\0').split(';') {
                    atoms.insert(format!("path {}", entry.to_lowercase()), String::new());
                }
            } else {
                atoms.insert(format!("{key} {name}"), value.to_string());
            }
        }
    }
    for (path, (_, bytes)) in &world.files {
        atoms.insert(format!("file {path}"), format!("{bytes:?}"));
    }
    for (name, service) in &world.services {
        atoms.insert(
            format!("{name} starts"),
            format!("{:?}", service.startup_type),
        );
        atoms.insert(format!("{name} runs"), service.running.to_string());
    }
    for (name, on) in &world.features {
        atoms.insert(format!("feature {name}"), on.to_string());
    }
    for (path, task) in &world.tasks {
        // One that nix-win made goes with its on or off.
        if !task.xml.contains("nix-win") {
            atoms.insert(format!("task {path} is on"), task.enabled.to_string());
        }
        atoms.insert(format!("task {path}"), task.xml.clone());
    }
    atoms.insert("hibernate".into(), world.hibernate.to_string());
    atoms
}

fn changed(before: &Atoms, after: &Atoms) -> Vec<String> {
    let names = before.keys().chain(after.keys());
    let mut names: Vec<String> = names
        .filter(|name| before.get(*name) != after.get(*name))
        .cloned()
        .collect();
    names.sort();
    names.dedup();
    names
}

// What the user, a program or Windows itself does between two switches.
fn change_as_others_do(random: &mut Random, fake: &FakePc) {
    let pc = fake.pc();
    let on = random.chance();
    let text = random.pick(&["theirs", "app-2", "app-3"]).to_string();
    let places = [
        (format!("HKCU\\{RUN}"), "App"),
        (format!("HKCU\\{RUN}"), "Discord"),
        (format!("HKLM\\{RUN}"), "Discord"),
        ("HKLM\\SOFTWARE\\Policies\\C".into(), "V"),
        (ENVIRONMENT.into(), "X"),
    ];
    match random.below(12) {
        0..=2 => {
            let (key, name) = random.pick(&places);
            match on {
                true => put(&pc, key, name, &text),
                false => remove(&pc, key, name),
            }
        }
        3 | 4 => {
            let Setting::FileManager(manager) = random_form(random, 3) else {
                unreachable!()
            };
            let values = manager.values().unwrap();
            let value = random.pick(&values);
            match on {
                true => put(&pc, &value.key.to_string(), &value.name, &text),
                false => remove(&pc, &value.key.to_string(), &value.name),
            }
        }
        5 => {
            let entries = [("HKCU", "App"), ("HKCU", "Discord"), ("HKLM", "Discord")];
            let (hive, name) = random.pick(&entries);
            let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";
            let key = Key::parse(&format!("{hive}\\{key}\\Run")).unwrap();
            let time = random.below(200) as u8;
            let value = RawValue::binary(&[if on { 2 } else { 3 }, 0, 0, 0, time, 1]);
            pc.registry.set(&key, name, &value).unwrap();
        }
        6 | 7 => {
            let mut world = fake.world();
            let service = world.services.get_mut(*random.pick(&["a", "b"])).unwrap();
            match random.chance() {
                true => {
                    service.startup_type = *random.pick(&[StartType::Automatic, StartType::Manual])
                }
                false => service.running = on && service.startup_type != StartType::Disabled,
            }
        }
        8 => {
            let path = LINK.as_ref();
            match (pc.files.read(path).unwrap(), on) {
                (Some(mut bytes), true) => {
                    bytes.push(b' ');
                    pc.files.write(path, &bytes).unwrap();
                }
                (Some(_), false) => pc.files.remove(path).unwrap(),
                (None, _) => pc.files.write(path, b"theirs").unwrap(),
            }
        }
        9 => {
            let mut world = fake.world();
            let path = random.pick(&["\\x\\y\\t", "\\theirs"]).to_string();
            if let Some(task) = world.tasks.get_mut(&path) {
                match random.below(3) {
                    0 => task.enabled = !task.enabled,
                    1 => task.xml = task.xml.replace(".exe", "2.exe"),
                    _ => {
                        world.tasks.remove(&path);
                    }
                }
            }
        }
        10 => {
            let mut world = fake.world();
            match on {
                true => world.hibernate = !world.hibernate,
                false => {
                    let on = world.features.get_mut("wsl").unwrap();
                    *on = !*on;
                }
            }
        }
        _ => {
            let entry = random.pick(&["C:\\New", "C:\\Theirs"]).to_string();
            let entry = setting("machinePathEntry", json!({ "entry": entry }));
            entry.apply_once(&pc).unwrap();
        }
    }
}

// What each atom that nix-win wrote was before, which setting wrote it and what it left there.
struct Written {
    before: Option<String>,
    left: Option<String>,
    by: usize,
    // Turned off and on again, a startup entry may have one more value than before. What someone
    // else left there may also stay.
    returned: bool,
}

#[test]
fn undoing_never_touches_the_changes_of_others_and_brings_back_everything_else() {
    for seed in 0..3000 {
        let random = &mut Random::new(seed);
        let others = seed % 4 != 0;
        let fake = FakePc::default();
        let pc = fake.pc();
        for name in ["a", "b"] {
            let start = *random.pick(&[
                StartType::Automatic,
                StartType::AutomaticDelayed,
                StartType::Manual,
                StartType::Disabled,
            ]);
            let running = random.chance() && start != StartType::Disabled;
            add_service(&fake, name, start, running);
        }
        fake.world().features.insert("wsl".into(), random.chance());
        let theirs = crate::FoundTask {
            enabled: random.chance(),
            xml: "<Task />".into(),
        };
        fake.world().tasks.insert("\\theirs".into(), theirs);
        for program in ["C:\\arke.exe", "C:\\other.exe"] {
            pc.files.write(program.as_ref(), b"").unwrap();
        }
        put(&pc, ENVIRONMENT, "Path", "C:\\Windows");
        for _ in 0..random.below(8) {
            change_as_others_do(random, &fake);
        }
        let first = atoms(&fake);
        let mut steps = Vec::new();
        let mut written: BTreeMap<String, Written> = BTreeMap::new();
        let mut kept: BTreeMap<usize, (Setting, Kept)> = BTreeMap::new();
        let generations = 1 + random.below(5);
        for generation in 0..=generations {
            let mut wanted: BTreeMap<usize, Setting> = BTreeMap::new();
            if generation < generations {
                for _ in 0..random.below(5) {
                    let target = random.below(TARGETS);
                    wanted.insert(target, random_form(random, target));
                }
                // Most of them stay from one generation to the next.
                for (target, (setting, _)) in &kept {
                    if random.below(3) > 0 {
                        wanted.entry(*target).or_insert_with(|| setting.clone());
                    }
                }
            }
            for (target, (setting, mut record)) in std::mem::take(&mut kept).into_iter().rev() {
                if wanted.contains_key(&target) {
                    kept.insert(target, (setting, record));
                    continue;
                }
                let before = atoms(&fake);
                let undone = undo(&pc, &setting, &mut record);
                let after = atoms(&fake);
                steps.push(format!("undo {setting:?} {undone:?}"));
                for name in changed(&before, &after) {
                    let ours = written.get(&name);
                    assert!(
                        ours.is_some_and(|ours| ours.left == before.get(&name).cloned()),
                        "seed {seed}: {name} was {:?}, now {:?}\n{steps:#?}",
                        before.get(&name),
                        after.get(&name)
                    );
                }
                written.retain(|name, ours| {
                    // A task that someone changed stays with its on or off.
                    let is_whole = undone.changed_by_hand.is_none() || !name.starts_with("task");
                    let is_ours = is_whole && before.get(name) == ours.left.as_ref();
                    if ours.by == target && is_ours && !ours.returned {
                        assert_eq!(
                            after.get(name),
                            ours.before.as_ref(),
                            "seed {seed}: {name}\n{steps:#?}"
                        );
                    }
                    ours.by != target
                });
                assert!(
                    others || undone.changed_by_hand.is_none(),
                    "seed {seed}\n{steps:#?}"
                );
            }
            for (target, setting) in wanted {
                let last = kept.remove(&target);
                let is_new = last.as_ref().is_some_and(|(last, _)| *last != setting);
                let mut record = last.and_then(|(_, record)| record);
                let before = atoms(&fake);
                let done = try_switch(&pc, &setting, &mut record);
                let after = atoms(&fake);
                // An edit is nix-win's once another setting asks for just that. Whether it did is
                // for the test of each kind.
                for (name, ours) in written.iter_mut().filter(|(_, ours)| ours.by == target) {
                    if is_new && done.is_ok() && ours.left.as_ref() != after.get(name) {
                        ours.left = after.get(name).cloned();
                        ours.returned = true;
                    }
                }
                steps.push(format!("apply {setting:?} {done:?}"));
                for name in changed(&before, &after) {
                    let left = after.get(&name).cloned();
                    let was = before.get(&name).cloned();
                    let entry = written.entry(name.clone()).or_insert(Written {
                        before: was,
                        left: None,
                        by: target,
                        returned: false,
                    });
                    entry.left = left;
                    if entry.left != entry.before {
                        continue;
                    }
                    if name.contains("startupapproved") {
                        entry.returned = true;
                    } else {
                        written.remove(&name);
                    }
                }
                kept.insert(target, (setting, record));
            }
            for _ in 0..if others { random.below(4) } else { 0 } {
                let before = atoms(&fake);
                change_as_others_do(random, &fake);
                let after = atoms(&fake);
                for name in changed(&before, &after) {
                    steps.push(format!("others: {name} = {:?}", after.get(&name)));
                }
            }
        }
        assert!(others || atoms(&fake) == first, "seed {seed}\n{steps:#?}");
    }
}

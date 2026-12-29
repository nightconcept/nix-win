use std::collections::BTreeSet;

use serde_json::json;

use super::*;
use crate::service::StartType;
use crate::testing::{FakePc, FakeService, Random};

fn setting(kind: &str, value: Value) -> Setting {
    serde_json::from_value(json!({ "kind": kind, "value": value })).unwrap()
}

// The taskbar also needs Explorer, so it has its own tests.
fn random_setting(random: &mut Random) -> Setting {
    let on = random.chance();
    let one_of = |random: &mut Random, items: &[&str]| random.pick(items).to_string();
    match random.below(10) {
        8 => setting(
            "fileManager",
            json!({ "program": one_of(random, &["C:\\arke.exe", "C:\\other.exe"]) }),
        ),
        9 => setting(
            "shortcut",
            json!({
                "path": one_of(random, &["C:\\menu\\new\\a.lnk", "C:\\menu\\b.lnk"]),
                "link": { "target": one_of(random, &["C:\\x.exe", "C:\\y.exe"]) },
            }),
        ),
        0 => setting(
            "registry",
            json!({
                "key": one_of(random, &["HKCU\\Software\\A\\B", "HKLM\\SOFTWARE\\Policies\\C"]),
                "name": one_of(random, &["", "V"]),
                "value": random.pick(&[
                    json!({ "type": "absent" }),
                    json!(1),
                    json!("text"),
                    json!({ "type": "binary", "value": "0102" }),
                ]),
            }),
        ),
        1 => {
            let start = ["automatic", "automatic-delayed", "manual", "disabled"];
            let start = one_of(random, &start);
            let mut value =
                json!({ "name": one_of(random, &["a", "b", "None"]), "startupType": start });
            if random.chance() {
                value["running"] = json!(on && start != "disabled");
            }
            setting("service", value)
        }
        2 => setting(
            "optionalFeature",
            json!({ "name": one_of(random, &["wsl", "None"]), "enable": on }),
        ),
        3 => {
            let mut value =
                json!({ "path": one_of(random, &["\\Mine", "\\x\\y\\New"]), "enable": on });
            value["create"] = json!({
                "program": one_of(random, &["a.exe", "b.exe"]),
                "triggers": [{ "type": "logon" }],
            });
            setting("scheduledTask", value)
        }
        4 => setting(
            "scheduledTask",
            json!({ "path": one_of(random, &["\\Theirs", "\\None"]), "enable": on }),
        ),
        5 => setting("hibernate", json!({ "enable": on })),
        6 => setting(
            "machineVariable",
            json!({ "name": "X", "value": one_of(random, &["", "a", "%b%"]) }),
        ),
        _ => {
            let sources = ["hkcu", "hklm", "hklm32"];
            let from = one_of(random, &sources);
            let mut value = json!({ "name": "App", "enable": on, "from": from });
            if from == "hkcu" && random.chance() {
                value["command"] = json!("app.exe");
            }
            setting("startup", value)
        }
    }
}

fn random_pc(random: &mut Random) -> FakePc {
    let fake = FakePc::default();
    let pc = fake.pc();
    let starts = [
        StartType::Automatic,
        StartType::AutomaticDelayed,
        StartType::Manual,
        StartType::Disabled,
        StartType::Other(1),
    ];
    let mut world = fake.world();
    for name in ["a", "b"] {
        let service = FakeService {
            startup_type: *random.pick(&starts),
            running: random.chance(),
            driver: false,
        };
        world.services.insert(name.into(), service);
    }
    world.features.insert("wsl".into(), random.chance());
    world.hibernate = random.chance();
    let theirs = crate::FoundTask {
        enabled: random.chance(),
        xml: "<Task />".into(),
    };
    world.tasks.insert("\\theirs".into(), theirs);
    drop(world);
    for file in ["C:\\arke.exe", "C:\\other.exe", "C:\\menu\\b.lnk"] {
        pc.files.write(file.as_ref(), b"{}").unwrap();
    }
    if random.chance() {
        let task = json!({
            "path": "\\Mine",
            "enable": random.chance(),
            "create": { "program": "a.exe", "triggers": [{ "type": "every", "minutes": 5 }] },
        });
        setting("scheduledTask", task).apply_once(&pc).unwrap();
    }
    for _ in 0..random.below(4) {
        let earlier = random_setting(random);
        if matches!(
            earlier,
            Setting::Registry(_)
                | Setting::Startup(_)
                | Setting::MachineVariable(_)
                | Setting::FileManager(_)
                | Setting::Shortcut(_)
        ) {
            earlier.apply_once(&pc).unwrap();
        }
    }
    fake
}

fn another_form(random: &mut Random, of: &Setting) -> Setting {
    let mut tries = (0..20).map(|_| random_setting(random));
    let found = tries.find(|other| other.target() == of.target());
    found.unwrap_or_else(|| of.clone())
}

#[test]
fn applying_and_undoing_any_settings_leaves_the_pc_as_it_was() {
    for seed in 0..5000 {
        let random = &mut Random::new(seed);
        let fake = random_pc(random);
        let pc = fake.pc();
        let before = fake.world().clone();
        let mut settings: Vec<Setting> = Vec::new();
        for _ in 0..1 + random.below(5) {
            let next = random_setting(random);
            if !settings.iter().any(|s| s.target() == next.target()) {
                settings.push(next);
            }
        }
        let originals: Vec<Value> = settings.iter().map(|s| s.read(&pc).unwrap()).collect();
        let mut records: Vec<Record> = settings
            .iter()
            .map(|setting| setting.record(&pc, None).unwrap())
            .collect();
        for (setting, record) in settings.iter().zip(&mut records) {
            let done = setting.apply(&pc, record).unwrap();
            let after = setting.read(&pc).unwrap();
            match setting.compare(&after).unwrap() {
                Comparison::Same => {}
                Comparison::NotHere(_) => assert!(!done.changed),
                other => panic!("seed {seed}: {setting:?} -> {other:?}"),
            }
        }
        let applied = fake.world().clone();
        for (setting, record) in settings.iter().zip(&mut records) {
            assert!(
                !setting.apply(&pc, record).unwrap().changed,
                "seed {seed}: {setting:?}"
            );
        }
        assert_eq!(*fake.world(), applied, "seed {seed}");
        if random.chance() {
            for (setting, record) in settings.iter_mut().zip(&mut records) {
                *setting = another_form(random, setting);
                *record = setting.record(&pc, Some(record)).unwrap();
                setting.apply(&pc, record).unwrap();
            }
        }
        for (setting, record) in settings.iter().zip(&mut records).rev() {
            let undone = setting.undo(&pc, record).unwrap();
            assert_eq!(undone.changed_by_hand, None, "seed {seed}: {setting:?}");
        }
        for (setting, original) in settings.iter().zip(&originals) {
            assert_eq!(
                setting.read(&pc).unwrap(),
                *original,
                "seed {seed}: {setting:?}"
            );
        }
        assert_eq!(*fake.world(), before, "seed {seed}: {settings:?}");
    }
}

#[test]
fn the_first_original_does_for_any_later_form_of_a_setting() {
    let run = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    let startup = |command: Option<&str>| {
        let mut value = json!({ "name": "App", "enable": command.is_some() });
        if let Some(command) = command {
            value["command"] = json!(command);
        }
        setting("startup", value)
    };
    let service = |running: Option<bool>| {
        let mut value = json!({ "name": "a", "startupType": "manual" });
        if let Some(running) = running {
            value["running"] = json!(running);
        }
        setting("service", value)
    };
    let manager = |program: &str| setting("fileManager", json!({ "program": program }));
    let task = |create: bool| {
        let mut value = json!({ "path": "\\x\\T", "enable": true });
        if create {
            value["create"] = json!({ "program": "a", "triggers": [{ "type": "logon" }] });
        }
        setting("scheduledTask", value)
    };
    for (first, later) in [
        (startup(None), startup(Some("app.exe"))),
        (startup(Some("app.exe")), startup(None)),
        (service(Some(false)), service(None)),
        (service(None), service(Some(false))),
        (manager("C:\\other.exe"), manager("C:\\arke.exe")),
        (manager("C:\\arke.exe"), manager("C:\\other.exe")),
        (task(true), task(false)),
        (task(false), task(true)),
    ] {
        for theirs in [false, true] {
            let fake = FakePc::default();
            let pc = fake.pc();
            for program in ["C:\\arke.exe", "C:\\other.exe"] {
                pc.files.write(program.as_ref(), b"").unwrap();
            }
            let running = FakeService {
                startup_type: StartType::Automatic,
                running: true,
                driver: false,
            };
            fake.world().services.insert("a".into(), running);
            if theirs {
                let entry = json!({ "key": run, "name": "App", "value": "theirs.exe" });
                setting("registry", entry).apply_once(&pc).unwrap();
            }
            let before = fake.world().clone();
            assert_eq!(first.target(), later.target());
            let mut record = first.record(&pc, None).unwrap();
            first.apply(&pc, &mut record).unwrap();
            later.apply(&pc, &mut record).unwrap();
            later.undo(&pc, &mut record).unwrap();
            assert_eq!(*fake.world(), before, "{first:?}, then {later:?}");
        }
    }
}

// Of an edit since `found` was read.
fn assert_survives_an_apply(fake: &FakePc, next: &Setting, record: &Record, found: &Value) {
    let pc = fake.pc();
    let before = fake.world().clone();
    let live = next.read(&pc).unwrap();
    let refused = next.apply_since(&pc, &mut record.clone(), found);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("stays as it is"), "{refused}");
    assert_eq!(*fake.world(), before, "{next:?}");
    let forced = next.apply_since(&pc, &mut record.clone(), &live).unwrap();
    assert!(forced.changed, "{next:?}");
    *fake.world() = before;
}

#[test]
fn only_the_part_that_was_changed_by_hand_stays() {
    let run = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    let folder = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";
    let service = json!({ "name": "a", "startupType": "disabled", "running": false });
    let startup = json!({ "name": "App", "command": "app.exe", "enable": false });
    let manager = json!({ "program": "C:\\arke.exe" });
    let edits = [
        ("service", service, None),
        ("startup", startup, Some((run, "App"))),
    ];
    let edits = edits
        .into_iter()
        .chain([("fileManager", manager, Some((folder, "")))]);
    for (kind, value, edited) in edits {
        let fake = FakePc::default();
        let pc = fake.pc();
        pc.files.write("C:\\arke.exe".as_ref(), b"").unwrap();
        let running = FakeService {
            startup_type: StartType::Automatic,
            running: true,
            driver: false,
        };
        fake.world().services.insert("a".into(), running);
        let edit = || match edited {
            Some((key, name)) => {
                let mine = json!({ "key": key, "name": name, "value": "mine" });
                setting("registry", mine).apply_once(&pc).unwrap();
            }
            None => drop(pc.services.set_start_type("a", StartType::Manual)),
        };
        let clean = fake.world().clone();
        edit();
        let only_edited = fake.world().clone();
        *fake.world() = clean;
        let ours = setting(kind, value);
        let mut record = ours.record(&pc, None).unwrap();
        ours.apply(&pc, &mut record).unwrap();
        edit();
        let undone = ours.undo(&pc, &mut record).unwrap();
        assert!(undone.changed, "{kind}");
        let why = undone.changed_by_hand.unwrap();
        assert!(why.contains(&format!(" {}", ours.target())), "{why}");
        assert_eq!(*fake.world(), only_edited, "{kind}");
    }
}

#[test]
fn an_edit_by_hand_of_any_kind_survives_an_undo_and_an_apply() {
    let registry = |value: u32| json!({ "key": "HKLM\\SOFTWARE\\X", "name": "V", "value": value });
    let service = |start: &str| json!({ "name": "a", "startupType": start });
    let task = |program: &str| json!({ "path": "\\x\\T", "create": { "program": program, "triggers": [{ "type": "logon" }] } });
    let variable = |value: &str| json!({ "name": "EDITOR", "value": value });
    let startup = |command: &str| json!({ "name": "App", "command": command });
    let manager = |program: &str| json!({ "program": program });
    let link = |target: &str| json!({ "path": "C:\\menu\\a.lnk", "link": { "target": target } });
    for (kind, ours, by_hand) in [
        ("registry", registry(1), registry(5)),
        ("service", service("disabled"), service("manual")),
        ("scheduledTask", task("a.exe"), task("mine.exe")),
        ("machineVariable", variable("vim"), variable("mine")),
        ("startup", startup("app.exe"), startup("app.exe --mine")),
        (
            "fileManager",
            manager("C:\\arke.exe"),
            manager("C:\\mine.exe"),
        ),
        ("shortcut", link("C:\\a.exe"), link("C:\\mine.exe")),
    ] {
        let fake = FakePc::default();
        let pc = fake.pc();
        for program in ["C:\\arke.exe", "C:\\mine.exe"] {
            pc.files.write(program.as_ref(), b"").unwrap();
        }
        let running = FakeService {
            startup_type: StartType::Automatic,
            running: true,
            driver: false,
        };
        fake.world().services.insert("a".into(), running);
        let (ours, by_hand) = (setting(kind, ours), setting(kind, by_hand));
        let mut record = ours.record(&pc, None).unwrap();
        ours.apply(&pc, &mut record).unwrap();
        let found = ours.read(&pc).unwrap();
        by_hand.apply_once(&pc).unwrap();
        assert_survives_an_apply(&fake, &ours, &record, &found);
        if kind == "fileManager" {
            // The other program left some of its values, and those go.
            continue;
        }
        let before = fake.world().clone();
        let undone = ours.undo(&pc, &mut record).unwrap();
        assert!(!undone.changed, "{kind}");
        let why = undone.changed_by_hand.unwrap();
        assert!(why.contains(&ours.target()), "{why}");
        assert_eq!(*fake.world(), before, "{kind}");
    }
    // One of two states is always the original or ours, unless ours changed nothing.
    for (kind, on, off) in [
        (
            "optionalFeature",
            json!({ "name": "wsl", "enable": true }),
            json!({ "name": "wsl", "enable": false }),
        ),
        (
            "hibernate",
            json!({ "enable": true }),
            json!({ "enable": false }),
        ),
    ] {
        let fake = FakePc::default();
        let pc = fake.pc();
        fake.world().hibernate = true;
        fake.world().features.insert("wsl".into(), true);
        let on = setting(kind, on);
        let mut record = on.record(&pc, None).unwrap();
        on.apply(&pc, &mut record).unwrap();
        let found = on.read(&pc).unwrap();
        setting(kind, off).apply_once(&pc).unwrap();
        assert_survives_an_apply(&fake, &on, &record, &found);
        let before = fake.world().clone();
        // nix-win never wrote it, so there is nothing to say.
        let undone = on.undo(&pc, &mut record).unwrap();
        assert_eq!(undone, Outcome::default(), "{kind}");
        assert_eq!(*fake.world(), before, "{kind}");
    }
}

#[test]
fn a_store_app_that_came_back_is_not_removed_again_without_asking() {
    let fake = FakePc::default();
    let pc = fake.pc();
    let app = setting("removeApp", json!({ "name": "App" }));
    fake.world().installed.insert("App_1_x64__h".into());
    let mut record = app.record(&pc, None).unwrap();
    // It was updated before nix-win ever removed it.
    fake.world().installed = BTreeSet::from(["App_2_x64__h".into()]);
    let live = app.read(&pc).unwrap();
    assert!(!app.is_foreign(&app, None, &live, &record).unwrap());
    app.apply(&pc, &mut record).unwrap();
    fake.world().installed.insert("App_2_x64__h".into());
    assert!(app.is_foreign(&app, None, &live, &record).unwrap());
}

#[test]
fn a_plan_entry_becomes_a_setting_and_back() {
    let json = json!({
        "kind": "service",
        "value": { "name": "WerSvc", "startupType": "disabled" },
    });
    let read: Setting = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), json);
    for unknown in [
        json!({ "kind": "format", "value": { "drive": "C:" } }),
        json!({ "kind": "hibernate", "value": { "enable": true, "more": 1 } }),
        json!({ "kind": "hibernate", "value": {} }),
        json!({ "kind": "hibernate", "value": { "enable": true }, "more": 1 }),
    ] {
        assert!(
            serde_json::from_value::<Setting>(unknown.clone()).is_err(),
            "{unknown}"
        );
    }
}

#[test]
fn a_shortcut_goes_into_the_start_menu_that_windows_has() {
    let usual = "C:\\Users\\me\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs";
    let path_of = |real: &str, path: String| {
        let mut pc = FakePc::default().pc();
        pc.folders.usual_programs = usual.into();
        pc.folders.programs = real.into();
        let shortcut = json!({ "path": path, "link": { "target": "C:\\x.exe" } });
        let parts = setting("shortcut", shortcut).parts(&pc).unwrap();
        let [Setting::Shortcut(shortcut)] = &parts[..] else {
            panic!("{parts:?}");
        };
        shortcut.path.display().to_string()
    };
    let moved = "D:\\Menu\\Programs";
    let link = |folder: &str| format!("{folder}\\A.lnk");
    assert_eq!(path_of(moved, link(usual)), link(moved));
    let spelled = usual.to_lowercase().replace('\\', "/");
    assert_eq!(path_of(moved, format!("{spelled}/A.lnk")), link(moved));
    assert_eq!(path_of(usual, link(usual)), link(usual));
    for other in ["C:\\menu", &format!("{usual}\\Scoop Apps")] {
        assert_eq!(path_of(moved, link(other)), link(other));
    }
}

#[test]
fn the_administrators_part_is_split_off() {
    let parts = |kind, value| -> Vec<(String, bool)> {
        let parts = setting(kind, value).parts(&FakePc::default().pc()).unwrap();
        parts
            .iter()
            .map(|p| (p.target(), p.needs_admin()))
            .collect()
    };
    let app = parts("removeApp", json!({ "name": "A.B" }));
    assert_eq!(app.iter().map(|p| p.1).collect::<Vec<_>>(), [false, true]);
    let taskbar = parts("taskbar", json!({ "pins": [] }));
    assert_eq!(
        taskbar.iter().map(|p| p.1).collect::<Vec<_>>(),
        [false, true, true]
    );
    assert_eq!(parts("hibernate", json!({ "enable": true })).len(), 1);
}

#[test]
fn one_target_has_one_key_in_any_spelling() {
    let registry = |key: &str, name: &str| json!({ "key": key, "name": name, "value": 1 });
    let entry = |entry: &str| json!({ "entry": entry });
    let link = |path: &str| json!({ "path": path, "link": { "target": "C:\\x.exe" } });
    let service = |name: &str| json!({ "name": name, "startupType": "manual" });
    for (kind, one, other, same) in [
        (
            "registry",
            registry("HKLM\\SOFTWARE\\X", "V"),
            registry("hkey_local_machine\\Software\\x\\", "v"),
            true,
        ),
        (
            "registry",
            registry("HKLM\\SOFTWARE\\X", "a\\b"),
            registry("HKLM\\SOFTWARE\\X\\a", "b"),
            false,
        ),
        (
            "registry",
            registry("HKLM\\SOFTWARE\\X", ""),
            registry("HKLM\\SOFTWARE\\X", "(default)"),
            false,
        ),
        ("machinePathEntry", entry("C:\\New"), entry("c:/new/"), true),
        (
            "machinePathEntry",
            entry("C:\\New"),
            entry("C:\\Newer"),
            false,
        ),
        (
            "shortcut",
            link("C:\\m\\a.lnk"),
            link("c:/m/x/../A.lnk"),
            true,
        ),
        ("service", service("WerSvc"), service("wersvc"), true),
    ] {
        let (one, other) = (setting(kind, one), setting(kind, other));
        assert_eq!(one.key() == other.key(), same, "{one:?} {other:?}");
    }
}

#[test]
fn a_state_of_another_kind_is_refused() {
    let fake = FakePc::default();
    let wanted = setting("hibernate", json!({ "enable": true }));
    for (original, applied) in [(json!(null), json!(false)), (json!(true), json!({}))] {
        let record = json!({ "original": original, "applied": applied, "stage": "closed" });
        let mut record: Record = serde_json::from_value(record).unwrap();
        assert!(wanted.undo(&fake.pc(), &mut record).is_err());
    }
    assert!(!fake.world().hibernate);
}

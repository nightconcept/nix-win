use serde_json::json;

use super::*;
use crate::service::StartType;
use crate::testing::{FakePc, FakeService, Random};

fn setting(kind: &str, value: Value) -> Setting {
    serde_json::from_value(json!({ "kind": kind, "value": value })).unwrap()
}

/// A setting of any kind that can be undone, except those that need files, which have their own
/// tests.
fn random_setting(random: &mut Random) -> Setting {
    let on = random.chance();
    let one_of = |random: &mut Random, items: &[&str]| random.pick(items).to_string();
    match random.below(8) {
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
    if random.chance() {
        let task = json!({
            "path": "\\Mine",
            "enable": random.chance(),
            "create": { "program": "a.exe", "triggers": [{ "type": "every", "minutes": 5 }] },
        });
        setting("scheduledTask", task).apply(&pc).unwrap();
    }
    for _ in 0..random.below(4) {
        let earlier = random_setting(random);
        if matches!(
            earlier,
            Setting::Registry(_) | Setting::Startup(_) | Setting::MachineVariable(_)
        ) {
            earlier.apply(&pc).unwrap();
        }
    }
    fake
}

/// Property (a) and (b) for the whole PC: a switch that applies some settings, run twice and undone,
/// leaves everything as it was, and not only what the settings read.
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
        for setting in &settings {
            let done = setting.apply(&pc).unwrap();
            let after = setting.read(&pc).unwrap();
            match setting.compare(&after).unwrap() {
                Comparison::Same => {}
                Comparison::NotHere(_) => assert!(!done.changed),
                other => panic!("seed {seed}: {setting:?} -> {other:?}"),
            }
        }
        let applied = fake.world().clone();
        for setting in &settings {
            assert!(
                !setting.apply(&pc).unwrap().changed,
                "seed {seed}: {setting:?}"
            );
        }
        assert_eq!(*fake.world(), applied, "seed {seed}");
        for (setting, original) in settings.iter().zip(&originals).rev() {
            setting.undo(&pc, original).unwrap();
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
                setting("registry", entry).apply(&pc).unwrap();
            }
            let before = fake.world().clone();
            assert_eq!(first.target(), later.target());
            let original = first.read(&pc).unwrap();
            assert_eq!(later.read(&pc).unwrap(), original, "{later:?}");
            first.apply(&pc).unwrap();
            later.apply(&pc).unwrap();
            later.undo(&pc, &original).unwrap();
            assert_eq!(*fake.world(), before, "{first:?}, then {later:?}");
        }
    }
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
fn a_state_of_another_kind_is_refused() {
    let fake = FakePc::default();
    let wanted = setting("hibernate", json!({ "enable": true }));
    assert!(wanted.undo(&fake.pc(), &json!({ "value": null })).is_err());
    assert!(!fake.world().hibernate);
}

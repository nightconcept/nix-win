//! What someone else changed is told part by part: also where the last generation asked for nothing,
//! and also while a switch runs.

use super::*;

const LINK: &str = "D:\\data\\a.lnk";
const MACHINE: &str = "HKLM\\SOFTWARE\\M";

fn start(command: Option<&str>) -> Setting {
    let mut value = json!({ "name": "App" });
    if let Some(command) = command {
        value["command"] = json!(command);
    }
    setting("startup", value)
}

fn task(program: Option<&str>) -> Setting {
    let mut value = json!({ "path": "\\x\\T" });
    if let Some(program) = program {
        value["create"] = json!({ "program": program, "triggers": [{ "type": "logon" }] });
    }
    setting("scheduledTask", value)
}

fn manager(program: &str) -> Setting {
    let program = format!("C:\\{program}.exe");
    setting("fileManager", json!({ "program": program }))
}

fn absent(key: &str, name: &str) -> Setting {
    registry(key, name, json!({ "type": "absent" }))
}

fn arke_class() -> (String, String) {
    let class = all_values_of_a_file_manager().into_iter();
    let mut class = class.filter(|value| value.key.to_string().ends_with("LocalServer32"));
    let class = class.next().unwrap();
    (class.key.to_string(), class.name)
}

fn value_of(bench: &Bench, key: &str, name: &str) -> Option<String> {
    let pc = bench.fake.pc();
    let value = pc.registry.get(&Key::parse(key).unwrap(), name).unwrap();
    value.map(|value| value.to_string())
}

fn bench_with_programs() -> Bench {
    let bench = bench();
    for program in ["C:\\arke.exe", "C:\\other.exe"] {
        let pc = bench.fake.pc();
        pc.files.write(program.as_ref(), b"").unwrap();
    }
    bench
}

fn a_part_of(what: &str, bench: &Bench) -> Option<String> {
    let (class, name) = arke_class();
    match what {
        "startup" => value_of(bench, RUN, "App"),
        "fileManager" => value_of(bench, &class, &name),
        _ => {
            let world = bench.fake.world();
            world.tasks.values().next().map(|task| task.xml.clone())
        }
    }
}

// A part that the first setting has, that the second doesn't ask for, and that the third has again.
fn with_and_without() -> [(&'static str, [Setting; 3]); 3] {
    [
        (
            "startup",
            [start(Some("a.exe")), start(None), start(Some("b.exe"))],
        ),
        (
            "scheduledTask",
            [task(Some("a.exe")), task(None), task(Some("b.exe"))],
        ),
        (
            "fileManager",
            [manager("arke"), manager("other"), manager("arke")],
        ),
    ]
}

#[test]
fn a_part_that_the_config_no_longer_asks_for_goes_back_in_the_same_switch() {
    for (what, [with, without, _]) in with_and_without() {
        let bench = bench_with_programs();
        let (class, name) = arke_class();
        if what != "scheduledTask" {
            put(&bench.fake.pc(), RUN, "App", "theirs");
            put(&bench.fake.pc(), &class, &name, "theirs");
        }
        let before = a_part_of(what, &bench);
        bench.switch(&bench.plan("1", vec![with]));
        assert_ne!(a_part_of(what, &bench), before, "{what}");
        bench.said.take();
        let done = bench.switch(&bench.plan("2", vec![without]));
        assert_eq!((done.problems.len(), done.left.len()), (0, 0), "{what}");
        assert_eq!(a_part_of(what, &bench), before, "{what}");
        let said = bench.said.take();
        assert!(
            said.iter().any(|text| text.starts_with("put back ")),
            "{what}: {said:?}"
        );
    }
}

#[test]
fn an_edit_of_a_part_that_the_config_dropped_stays_and_is_told_and_is_never_replaced_later() {
    for (what, [with, without, again]) in with_and_without() {
        // Before the generation that drops it, and after.
        for is_dropped in [false, true] {
            let case = format!("{what}, dropped {is_dropped}");
            let bench = bench_with_programs();
            let pc = bench.fake.pc();
            bench.switch(&bench.plan("1", vec![with.clone()]));
            let without = bench.plan("2", vec![without.clone()]);
            if is_dropped {
                bench.switch(&without);
            }
            let (class, name) = arke_class();
            match what {
                "startup" => put(&pc, RUN, "App", "mine"),
                "fileManager" => put(&pc, &class, &name, "mine"),
                _ if is_dropped => continue,
                _ => {
                    for task in bench.fake.world().tasks.values_mut() {
                        task.xml = task.xml.replace("a.exe", "mine.exe");
                    }
                }
            }
            let mine = a_part_of(what, &bench);
            if !is_dropped {
                let done = bench.switch(&without);
                assert_eq!(done.left.len(), 1, "{case}");
                assert!(done.left[0].contains("stays as it is"), "{case}");
                assert_eq!(a_part_of(what, &bench), mine, "{case}");
            }
            // nix-win doesn't have it any more, so it is the original of what comes now.
            bench.switch(&bench.plan("3", vec![again.clone()]));
            assert_ne!(a_part_of(what, &bench), mine, "{case}");
            assert_eq!(bench.restore().left, [""; 0], "{case}");
            assert_eq!(a_part_of(what, &bench), mine, "{case}");
        }
    }
}

// A state.json from before parts went back can still have one that no setting asks for.
#[test]
fn an_edit_of_a_part_that_an_old_record_still_has_is_refused() {
    for (what, [with, without, again]) in with_and_without() {
        let bench = bench_with_programs();
        let pc = bench.fake.pc();
        bench.switch(&bench.plan("1", vec![with.clone()]));
        bench.switch(&bench.plan("2", vec![without.clone()]));
        let mut state = bench.state();
        let mut record = with.record(&pc, None).unwrap();
        with.apply(&pc, &mut record).unwrap();
        state.settings[0].record = record;
        *bench.saved.borrow_mut() = serde_json::to_string(&state).unwrap();
        let (class, name) = arke_class();
        match what {
            "startup" => put(&pc, RUN, "App", "mine"),
            "fileManager" => put(&pc, &class, &name, "mine"),
            _ => {
                for task in bench.fake.world().tasks.values_mut() {
                    task.xml = task.xml.replace("a.exe", "mine.exe");
                }
            }
        }
        let next = bench.plan("3", vec![again]);
        let refusal = bench.try_switch(&next, Target::Config, false).unwrap_err();
        assert!(refusal.to_string().contains("no longer as nix-win left"));
        let done = bench.try_switch(&next, Target::Config, true).unwrap();
        assert_eq!(done.problems, [""; 0], "{what}");
        let copies = bench.replaced.borrow();
        let copy = String::from_utf8_lossy(copies.last().unwrap()).into_owned();
        assert!(copy.contains("found"), "{what}: {copy}");
    }
}

#[test]
fn a_task_that_someone_turned_off_is_refused_until_it_is_forced() {
    for wanted in [task(Some("a.exe")), task(None)] {
        let bench = bench();
        let has_program = wanted == task(Some("a.exe"));
        if !has_program {
            let theirs = task(Some("theirs.exe"));
            theirs
                .apply(
                    &bench.fake.pc(),
                    &mut theirs.record(&bench.fake.pc(), None).unwrap(),
                )
                .unwrap();
        }
        let plan = bench.plan("1", vec![wanted]);
        bench.switch(&plan);
        let turn_off = || {
            for task in bench.fake.world().tasks.values_mut() {
                task.enabled = false;
            }
        };
        turn_off();
        assert!(bench.try_switch(&plan, Target::Config, false).is_err());
        let done = bench.try_switch(&plan, Target::Config, true).unwrap();
        assert_eq!(done.problems, [""; 0]);
        assert!(bench.fake.world().tasks.values().all(|task| task.enabled));
        // Turned off or not, one that nix-win made goes.
        turn_off();
        bench.restore();
        assert_eq!(bench.fake.world().tasks.is_empty(), has_program);
    }
}

#[test]
fn a_task_that_nix_win_made_goes_however_often_someone_turned_it() {
    for turns in [&[false][..], &[false, true]] {
        for takes_over in [false, true] {
            let bench = bench();
            bench.switch(&bench.plan("1", vec![task(Some("a.exe"))]));
            let pc = bench.fake.pc();
            for on in turns {
                pc.tasks.set_enabled("\\x\\T", *on).unwrap();
            }
            if takes_over {
                let mut value = json!(task(Some("a.exe")))["value"].clone();
                value["enable"] = json!(turns.last());
                bench.switch(&bench.plan("2", vec![setting("scheduledTask", value)]));
            }
            let done = bench.switch(&bench.plan("3", vec![]));
            assert_eq!(done.left, [""; 0], "{turns:?}, {takes_over}");
            assert!(bench.fake.world().tasks.is_empty());
        }
    }
}

#[test]
fn a_place_waits_for_every_setting_that_still_has_it() {
    let (class, name) = arke_class();
    let off = |command: Option<&str>| {
        let mut value = json!({ "name": "App", "enable": false });
        if let Some(command) = command {
            value["command"] = json!(command);
        }
        setting("startup", value)
    };
    for (key, name, first, next) in [
        (
            RUN,
            "App",
            vec![off(None), absent(RUN, "App")],
            off(Some("ours.exe")),
        ),
        (
            class.as_str(),
            name.as_str(),
            vec![manager("other"), absent(&class, &name)],
            manager("arke"),
        ),
    ] {
        for writes in 0.. {
            let bench = bench_with_programs();
            put(&bench.fake.pc(), key, name, "theirs");
            bench.switch(&bench.plan("1", first.clone()));
            let next = bench.plan("2", vec![next.clone()]);
            bench.fake.refuse_after(writes, false);
            let _ = bench.try_switch(&next, Target::Config, false);
            let refused = bench.fake.refuse_none();
            assert_eq!(bench.switch(&next).problems, [""; 0], "{writes}");
            assert_eq!(bench.restore().left, [""; 0], "{writes}");
            let now = value_of(&bench, key, name);
            assert_eq!(now.as_deref(), Some("\"theirs\""), "{key} after {writes}");
            if !refused {
                break;
            }
        }
    }
}

#[test]
fn force_is_not_stopped_by_what_nix_win_puts_back_itself() {
    let bench = bench_with_programs();
    let (class, name) = arke_class();
    let raw = registry(&class, &name, json!({ "type": "binary", "value": "0102" }));
    bench.switch(&bench.plan("1", vec![manager("other"), raw]));
    let folders = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";
    put(&bench.fake.pc(), folders, "", "mine");
    let next = bench.plan("2", vec![manager("arke")]);
    assert!(bench.try_switch(&next, Target::Config, false).is_err());
    let done = bench.try_switch(&next, Target::Config, true).unwrap();
    assert_eq!((done.problems, done.left), (vec![], vec![]));
}

#[test]
fn force_works_for_a_service_whose_state_windows_hides() {
    let bench = bench();
    add_service(&bench.fake, "a", StartType::Automatic, true);
    bench.fake.world().hidden_services.insert("a".into());
    let service = |start| setting("service", json!({ "name": "a", "startupType": start }));
    bench.switch(&bench.plan("1", vec![service("manual")]));
    let pc = bench.fake.pc();
    pc.services
        .set_start_type("a", StartType::Other(9))
        .unwrap();
    let next = bench.plan("2", vec![service("disabled")]);
    assert!(bench.try_switch(&next, Target::Config, false).is_err());
    let done = bench.try_switch(&next, Target::Config, true).unwrap();
    assert_eq!(done.problems, [""; 0]);
    bench.restore();
    let now = pc.services.start_type("a").unwrap();
    assert_eq!(now, Some(StartType::Automatic));
}

#[test]
fn what_someone_writes_while_a_switch_runs_stays_also_when_another_setting_gets_its_place() {
    let file = |contents: &str| setting("file", json!({ "path": LINK, "contents": contents }));
    let link = || {
        setting(
            "shortcut",
            json!({ "path": LINK, "link": { "target": "C:\\x.exe" } }),
        )
    };
    let machine = |text: &str| registry(MACHINE, "W", json!(text));
    let raw = || registry(RUN, "App", json!("b.exe"));
    for (what, first, next) in [
        ("a file", file("YQ=="), file("YmI=")),
        ("a file to a shortcut", file("YQ=="), link()),
        ("a shortcut to a file", link(), file("YQ==")),
        ("a machine value", machine("a"), machine("b")),
        ("startup", start(Some("a.exe")), start(Some("b.exe"))),
        ("startup to nova-nix", start(Some("a.exe")), raw()),
    ] {
        for moment in [Moment::Apps, Moment::NovaNix, Moment::Prompt] {
            let case = format!("{what}, during {moment:?}");
            let bench = bench();
            let user = |number: u32| registry("HKCU\\Software\\N", "Z", json!(number));
            let admin = |number: u32| registry(MACHINE, "Z", json!(number));
            let plan = |name: &str, setting: Setting, number| {
                bench.plan(name, vec![setting, user(number), admin(number)])
            };
            bench.switch(&plan("1", first.clone(), 1));
            let hands = bench.hands();
            let edited: Rc<RefCell<Option<Edit>>> = Rc::default();
            let (edit, of) = (edited.clone(), first.clone());
            bench.meanwhile.at(moment, move || {
                *edit.borrow_mut() = hands.edit(&of, 2);
            });
            let done = bench
                .try_switch(&plan("2", next.clone(), 2), Target::Config, false)
                .unwrap();
            // nova-nix has it by then, and answers for what it holds.
            let Some(edit) = edited.take() else {
                continue;
            };
            // The place was free by then, so it is what the new setting found there.
            if first.key() != next.key() && moment != Moment::Apps {
                assert!(bench.has(&edit), "{case}");
                continue;
            }
            let live = edit.setting.read(&bench.fake.pc()).unwrap();
            assert!(holds(&live, &edit.wrote), "{case}: {live}");
            // Written before the switch came to it, it is in its way.
            let is_late = moment == Moment::Prompt && what != "a machine value";
            assert_eq!(done.problems.is_empty(), is_late, "{case}: {done:?}");
        }
    }
}

#[test]
fn a_setting_that_cannot_be_read_ends_a_switch_and_is_left_out_of_a_restore() {
    let bench = bench();
    let file = setting("file", json!({ "path": LINK, "contents": "YQ==" }));
    let plan = bench.plan("1", vec![file, binary("A", "01")]);
    bench.fake.refuse_after(4, true);
    for writes in 1.. {
        bench.fake.refuse_after(writes, true);
        let _ = bench.try_switch(&plan, Target::Config, false);
        bench.fake.refuse_none();
        if bench.state().settings.len() == 2 {
            break;
        }
    }
    let state = bench.state();
    bench.seen.fail_read_after(Some(0));
    let error = bench.try_switch(&plan, Target::Config, false).unwrap_err();
    assert!(error.to_string().contains("this read failed"), "{error:#}");
    assert_eq!(bench.state(), state);

    bench.seen.fail_read_after(Some(0));
    let done = bench.restore();
    assert_eq!(done.problems.len(), 1, "{done:?}");
    assert_eq!(bench.state().settings.len(), 1);
    assert_eq!(bench.restore().problems, [""; 0]);
    assert_eq!(bench.state().settings, []);
}

#[test]
fn a_rollback_across_a_change_of_kind_says_what_to_run() {
    let bench = bench();
    let key = "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
    let raw = registry(key, "App", json!({ "type": "binary", "value": "0300" }));
    let entry = json!({ "name": "App", "enable": false, "from": "hklm" });
    let (raw, nothing, entry) = (
        bench.plan("1", vec![raw]),
        bench.plan("2", vec![]),
        bench.plan("3", vec![setting("startup", entry)]),
    );
    bench.switch(&raw);
    bench.switch(&nothing);
    bench.switch(&entry);
    let refused = bench.try_switch(&raw, Target::Generation(1), true);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("--switch-generation 1"), "{refused}");
    assert!(!refused.contains("take both out"), "{refused}");
    // As it says.
    bench.switch(&nothing);
    assert_eq!(bench.rollback(&raw, 1).problems, [""; 0]);
}

#[test]
fn a_task_of_a_step_without_results_is_still_told_when_the_config_no_longer_makes_it() {
    let bench = bench();
    bench.administrator.how.set(Pretend::LoseResults);
    bench.switch(&bench.plan("1", vec![task(Some("a.exe"))]));
    for task in bench.fake.world().tasks.values_mut() {
        task.xml = task.xml.replace("a.exe", "mine.exe");
    }
    let off = json!({ "path": "\\x\\T", "enable": false });
    let next = bench.plan("2", vec![setting("scheduledTask", off)]);
    bench.administrator.how.set(Pretend::EndAfter(0));
    bench.try_switch(&next, Target::Config, true).unwrap();
    bench.administrator.how.set(Pretend::Agree);
    let done = bench.try_switch(&next, Target::Config, true).unwrap();
    assert_eq!(done.left.len(), 1, "{done:?}");
    assert!(done.left[0].contains("stays as it is"), "{done:?}");
}

#[test]
fn a_pin_that_the_user_adds_after_a_killed_restore_is_never_lost() {
    for writes in 0.. {
        let bench = bench();
        let pc = bench.fake.pc();
        bench.fake.world().shell.taskbar_process = 1;
        set_pins(&pc, &["Firefox".into()]);
        let plan = bench.plan("1", vec![setting("taskbar", json!({ "pins": ["MSEdge"] }))]);
        bench.switch(&plan);
        bench.fake.refuse_after(writes, true);
        bench.run(|engine, open| drop(engine.restore(open, None)));
        if !bench.fake.refuse_none() {
            break;
        }
        set_pins(&pc, &[pins_of(&pc), vec!["Mine".into()]].concat());
        bench.switch(&plan);
        bench.restore();
        let pins = pins_of(&pc);
        assert!(pins.contains(&"Mine".into()), "after {writes}: {pins:?}");
    }
}

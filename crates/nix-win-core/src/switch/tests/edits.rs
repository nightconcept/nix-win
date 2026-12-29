//! What someone else changed is told part by part: also where the last generation asked for nothing,
//! and also while a switch runs.

use nix_win_system::FoundTask;

use super::*;

const LINK: &str = "D:\\data\\a.lnk";
const MACHINE: &str = "HKLM\\SOFTWARE\\M";
const FOLDERS: &str = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";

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

fn own_file(contents: &str) -> Setting {
    setting("file", json!({ "path": LINK, "contents": contents }))
}

fn shortcut(target: &str) -> Setting {
    let link = json!({ "target": format!("C:\\{target}.exe") });
    setting("shortcut", json!({ "path": LINK, "link": link }))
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
fn an_edit_of_a_part_that_an_old_record_still_has_is_replaced_and_kept() {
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
        let done = bench.switch(&bench.plan("3", vec![again]));
        assert_eq!(done.problems, [""; 0], "{what}");
        let copies = bench.replaced.borrow();
        let copy = String::from_utf8_lossy(copies.last().unwrap()).into_owned();
        let is_whole = copy.replace('\0', "").contains("<Task");
        assert!(copy.contains("found") || is_whole, "{what}: {copy}");
    }
}

// As an app does that registers it, in place of one of the same name.
fn make_task(fake: &FakePc, whose: &str) {
    let task = FoundTask {
        enabled: true,
        xml: format!("<Task><!-- {whose} --><Settings></Settings></Task>"),
    };
    fake.world().tasks.insert("\\x\\t".into(), task);
}

fn whole_task(bench: &Bench) -> String {
    bench.fake.world().tasks["\\x\\t"].xml.clone()
}

#[test]
fn a_task_of_nix_win_that_someone_made_again_is_set_again_with_its_whole_xml_kept() {
    let bench = bench();
    bench.switch(&bench.plan("1", vec![task(Some("a.exe"))]));
    make_task(&bench.fake, "mine");
    let theirs = whole_task(&bench);
    bench.said.take();
    let other = registry(MACHINE, "V", json!(1));
    let done = bench.switch(&bench.plan("2", vec![task(Some("b.exe")), other.clone()]));
    assert_eq!((done.problems, done.left), (vec![], vec![]));
    assert!(is_so(&other, &bench.fake.pc()));
    assert!(whole_task(&bench).contains("b.exe"));
    let changed = bench.changed();
    assert_eq!(changed.len(), 1, "{changed:?}");
    let copies = bench.replaced.borrow().clone();
    let units = copies[0]
        .chunks(2)
        .map(|two| u16::from_le_bytes([two[0], two[1]]));
    let copy = String::from_utf16(&units.collect::<Vec<u16>>()).unwrap();
    assert_eq!(copy, format!("\u{feff}{theirs}"));
    bench.restore();
    assert!(bench.fake.world().tasks.is_empty());
}

#[test]
fn a_task_that_nix_win_never_made_stops_the_switch_before_the_prompt() {
    let lost = |bench: &Bench, how: Pretend, work: &dyn Fn(&Bench)| {
        bench.administrator.how.set(how);
        work(bench);
        bench.administrator.how.set(Pretend::Agree);
        bench.fake.world().tasks.clear();
    };
    let make = |bench: &Bench| {
        bench.switch(&bench.plan("1", vec![task(Some("a.exe"))]));
    };
    type Before<'a> = &'a dyn Fn(&Bench);
    let befores: [(&str, Before); 5] = [
        ("nothing", &|_| ()),
        ("only turned off", &|bench| {
            make_task(&bench.fake, "mine");
            bench.switch(&bench.plan("1", vec![task(None)]));
        }),
        ("a restore", &|bench| {
            make(bench);
            bench.restore();
        }),
        // It may have deleted the one that nix-win made.
        ("a restore without results", &|bench| {
            make(bench);
            lost(bench, Pretend::LoseResults, &|bench| {
                bench.restore();
            });
        }),
        ("a switch without results that takes it away", &|bench| {
            make(bench);
            lost(bench, Pretend::LoseResults, &|bench| {
                bench.switch(&bench.plan("2", vec![task(None)]));
            });
        }),
    ];
    for (what, before) in befores {
        for force in [false, true] {
            let bench = bench();
            before(&bench);
            make_task(&bench.fake, "mine");
            let (saved, world) = (bench.state(), bench.fake.world().clone());
            let prompts = bench.administrator.prompts.get();
            let other = registry(MACHINE, "V", json!(1));
            let plan = bench.plan("3", vec![other, task(Some("a.exe"))]);
            let refused = bench.try_switch(&plan, Target::Config, force);
            let refused = refused.expect_err(what).to_string();
            let why = "a task that nix-win didn't make is at \\x\\T; rename yours or delete";
            assert!(refused.contains(why), "{what}: {refused}");
            assert_eq!(bench.administrator.prompts.get(), prompts, "{what}");
            assert_eq!(bench.state(), saved, "{what}");
            assert_eq!(*bench.fake.world(), world, "{what}");
            // As it says.
            bench.fake.world().tasks.clear();
            assert_eq!(bench.switch(&plan).problems, [""; 0], "{what}");
        }
    }
}

#[test]
fn a_task_that_someone_puts_back_and_turns_on_stays_on() {
    let off = |program: &str| {
        let create = json!({ "program": program, "triggers": [{ "type": "logon" }] });
        let value = json!({ "path": "\\x\\T", "enable": false, "create": create });
        setting("scheduledTask", value)
    };
    let mut refused = 0;
    for writes in 0..12 {
        let bench = bench();
        let administrator = bench.fake.as_administrator().pc();
        let mut record = off("a.exe").record(&administrator, None).unwrap();
        off("a.exe").apply(&administrator, &mut record).unwrap();
        let earlier = bench.fake.world().tasks.clone();
        bench.switch(&bench.plan("1", vec![off("b.exe")]));
        let ours = bench.fake.world().tasks.clone();

        // Nobody turned it on: an undo that ended before it had turned it off again goes on.
        bench.fake.refuse_after(writes, true);
        drop(bench.run(|engine, open| engine.restore(open, None)));
        refused += usize::from(bench.fake.refuse_none());
        bench.restore();
        assert_eq!(bench.fake.world().tasks, earlier, "after {writes} writes");

        bench.switch(&bench.plan("1", vec![off("b.exe")]));
        assert_eq!(bench.fake.world().tasks, ours);
        let mut theirs = earlier.clone();
        theirs.get_mut("\\x\\t").unwrap().enabled = true;
        bench.fake.world().tasks = theirs.clone();
        let done = bench.restore();
        assert_eq!(bench.fake.world().tasks, theirs);
        assert_eq!(done.left.len(), 1, "{done:?}");
    }
    assert!(refused > 4);
}

#[test]
fn a_task_that_someone_makes_again_during_the_prompt_stays() {
    for is_edited in [false, true] {
        let bench = bench();
        bench.switch(&bench.plan("1", vec![task(Some("a.exe"))]));
        if is_edited {
            make_task(&bench.fake, "mine");
        }
        let hands = bench.fake.of_windows();
        let work = move || make_task(&hands, "mine 2");
        bench.meanwhile.at(Moment::Prompt, work);
        let other = registry(MACHINE, "V", json!(1));
        let done = bench.switch(&bench.plan("2", vec![task(Some("b.exe")), other.clone()]));
        assert_eq!(done.problems.len(), 1, "{done:?}");
        assert!(done.problems[0].contains(CHANGED_MEANWHILE), "{done:?}");
        assert!(whole_task(&bench).contains("mine 2"));
        assert!(is_so(&other, &bench.fake.pc()));
    }
}

fn turn_off(pc: &Pc) {
    let off = setting("startup", json!({ "name": "App", "enable": false }));
    let mut record = off.record(pc, None).unwrap();
    off.apply(pc, &mut record).unwrap();
}

// What nix-win sets, what someone else makes of it, and how the change is told.
fn changed_by_someone() -> Vec<(Setting, Change, &'static str)> {
    let service = json!({ "name": "a", "startupType": "disabled", "running": false });
    let feature = json!({ "name": "f", "enable": false });
    let variable = json!({ "name": "X", "value": "ours" });
    vec![
        (
            setting("service", service),
            |fake| add_service(fake, "a", StartType::Automatic, true),
            "service a: automatic, running -> disabled, stopped",
        ),
        (
            setting("optionalFeature", feature),
            |fake| {
                fake.world().features.insert("f".into(), true);
            },
            "feature f: on -> off",
        ),
        (
            setting("hibernate", json!({ "enable": false })),
            |fake| fake.world().hibernate = true,
            "hibernation: on -> off",
        ),
        (
            task(Some("a.exe")),
            |fake| {
                let turned = fake.pc().tasks.set_enabled("\\x\\T", false);
                turned.unwrap();
            },
            "task \\x\\T: off -> on",
        ),
        (
            task(Some("a.exe")),
            |fake| {
                for task in fake.world().tasks.values_mut() {
                    task.xml = task.xml.replace("a.exe", "mine.exe");
                }
            },
            "change the task \\x\\T: mine.exe -> a.exe",
        ),
        (
            task(Some("a.exe")),
            |fake| make_task(fake, "mine"),
            "replace the task \\x\\T, which nix-win didn't make, by one that runs a.exe",
        ),
        (
            start(Some("a.exe")),
            |fake| turn_off(&fake.pc()),
            "startup entry App: off -> on",
        ),
        (
            manager("arke"),
            |fake| put(&fake.pc(), FOLDERS, "", "mine"),
            "open folders with C:\\arke.exe: HKCU\\Software\\Classes\\Folder\\shell\\open\\command\\(default): \"mine\" -> \"\\\"C:\\\\arke.exe\\\" \\\"%1\\\"\"",
        ),
        (
            registry(MACHINE, "V", json!("ours")),
            |fake| put(&fake.pc(), MACHINE, "V", "mine"),
            "HKLM\\SOFTWARE\\M\\V: \"mine\" -> \"ours\"",
        ),
        (
            binary("A", "01"),
            |fake| put(&fake.pc(), "HKCU\\Software\\N", "A", "mine"),
            "HKCU\\Software\\N\\A: \"mine\" -> REG_BINARY 01",
        ),
        (
            registry("HKCU\\Software\\N", "A", json!("by nova-nix")),
            |fake| put(&fake.pc(), "HKCU\\Software\\N", "A", "mine"),
            "HKCU\\Software\\N\\A: \"mine\" -> \"by nova-nix\"",
        ),
        (
            setting("machineVariable", variable),
            |fake| put(&fake.pc(), ENVIRONMENT, "X", "mine"),
            "machine variable X: \"mine\" -> \"ours\"",
        ),
        (
            setting("machinePathEntry", json!({ "entry": "C:\\New" })),
            |fake| put(&fake.pc(), ENVIRONMENT, "Path", "C:\\Windows"),
            "add C:\\New to the machine Path",
        ),
        (
            setting("removeApp", json!({ "name": "App" })),
            |fake| {
                fake.world().installed.insert("App_2_x64__h".into());
            },
            "remove the Store app App (App_2_x64__h)",
        ),
    ]
}

fn before_nix_win() -> Bench {
    let bench = bench_with_programs();
    let pc = bench.fake.pc();
    add_service(&bench.fake, "a", StartType::Manual, true);
    bench.fake.world().features.insert("f".into(), true);
    bench.fake.world().hibernate = true;
    bench.fake.world().installed.insert("App_1_x64__h".into());
    put(&pc, ENVIRONMENT, "Path", "C:\\Windows");
    for (key, name) in [
        (MACHINE, "V"),
        (ENVIRONMENT, "X"),
        (FOLDERS, ""),
        ("HKCU\\Software\\N", "A"),
        (RUN, "App"),
    ] {
        put(&pc, key, name, "theirs");
    }
    turn_off(&pc);
    bench
}

#[test]
fn a_setting_that_someone_changed_is_set_again_and_told() {
    for (wanted, change, told) in changed_by_someone() {
        for back in [false, true] {
            let bench = before_nix_win();
            let pc = bench.fake.pc();
            let first = seen_of(&pc, &wanted);
            let other = registry(MACHINE, "Z", json!(1));
            let plan = bench.plan("1", vec![wanted.clone()]);
            bench.switch(&plan);
            if back {
                bench.switch(&bench.plan("2", vec![wanted.clone(), other]));
            }
            assert_eq!(bench.changed(), [""; 0], "{told}");
            change(&bench.fake.of_windows());
            let done = match back {
                false => bench.switch(&plan),
                true => bench.rollback(&plan, 1),
            };
            assert_eq!((done.problems, done.left), (vec![], vec![]), "{told}");
            assert!(is_so(&wanted, &pc), "{told}");
            let line = format!("  {told}");
            let changed = bench.changed();
            assert!(changed[0].starts_with(&line), "{told}: {changed:?}");
            assert_eq!(changed.len(), 1, "{changed:?}");
            assert_eq!(bench.restore().left, [""; 0], "{told}");
            if wanted.reversible() {
                assert_eq!(seen_of(&pc, &wanted), first, "{told}");
            }
        }
    }
}

#[test]
fn a_setting_that_someone_changed_and_the_config_drops_is_left_and_named() {
    for (wanted, change, told) in changed_by_someone() {
        let bench = before_nix_win();
        let pc = bench.fake.pc();
        let first = seen_of(&pc, &wanted);
        bench.switch(&bench.plan("1", vec![wanted.clone()]));
        change(&bench.fake.of_windows());
        let theirs = seen_of(&pc, &wanted);
        let next = bench.plan("2", vec![registry(MACHINE, "Z", json!(1))]);
        let done = bench.switch(&next);
        assert_eq!(done.problems, [""; 0], "{told}");
        assert_eq!(bench.state().settings.len(), 1, "{told}");
        // It is what it was before, or goes with what nix-win made.
        let is_back = matches!(
            wanted,
            Setting::OptionalFeature(_) | Setting::Hibernate(_) | Setting::MachinePathEntry(_)
        );
        let goes = told.starts_with("task") || told.starts_with("startup");
        if wanted.reversible() && !is_back && !goes {
            assert_eq!(done.left.len(), 1, "{told}: {done:?}");
        }
        if !goes && !matches!(wanted, Setting::FileManager(_)) {
            assert_eq!(seen_of(&pc, &wanted), theirs, "{told}");
        } else if goes && told.starts_with("task") {
            assert_eq!(seen_of(&pc, &wanted), first, "{told}");
        }
    }
}

#[test]
fn a_place_that_another_setting_takes_keeps_its_first_original_whoever_changed_it() {
    for next in [json!("two"), json!({ "type": "binary", "value": "02" })] {
        // As the last config left it, and while the switch runs.
        for moment in [None, Some(Moment::Apps)] {
            let bench = before_nix_win();
            let theirs = value_of(&bench, RUN, "App");
            bench.switch(&bench.plan("1", vec![start(Some("a.exe"))]));
            let fake = bench.fake.of_windows();
            let change = move || put(&fake.pc(), RUN, "App", "mine");
            match moment {
                None => change(),
                Some(moment) => bench.meanwhile.at(moment, change),
            }
            let next = registry(RUN, "App", next.clone());
            let done = bench.switch(&bench.plan("2", vec![next.clone()]));
            assert_eq!((done.problems, done.left), (vec![], vec![]));
            assert!(is_so(&next, &bench.fake.pc()));
            assert_eq!(bench.changed().len(), usize::from(moment.is_none()));
            let kept = String::from_utf8_lossy(&bench.replaced.borrow()[0]).into_owned();
            assert!(kept.contains("startup entry App"), "{kept}");
            assert_eq!(bench.restore().left, [""; 0]);
            assert_eq!(value_of(&bench, RUN, "App"), theirs);
        }
    }
}

// Its record still has the key that nix-win made for an earlier value, but no value of nix-win's.
#[test]
fn a_value_that_nix_win_has_no_more_is_the_users_when_another_setting_takes_its_place() {
    let bench = bench();
    let pc = bench.fake.pc();
    let raw = registry(RUN, "App", json!({ "type": "binary", "value": "0102" }));
    bench.switch(&bench.plan("1", vec![raw]));
    bench.switch(&bench.plan("2", vec![absent(RUN, "App")]));
    put(&pc, RUN, "App", "mine");
    let done = bench.switch(&bench.plan("3", vec![start(Some("a.exe"))]));
    assert_eq!(done.problems, [""; 0]);
    bench.restore();
    let mine = value_of(&bench, RUN, "App");
    assert_eq!(mine.as_deref(), Some("\"mine\""));
}

#[test]
fn an_edited_value_of_nova_nix_that_win_rebuild_takes_keeps_its_first_original() {
    let bench = before_nix_win();
    let theirs = value_of(&bench, RUN, "App");
    let by_nova_nix = registry(RUN, "App", json!("one"));
    bench.switch(&bench.plan("1", vec![by_nova_nix]));
    put(&bench.fake.pc(), RUN, "App", "mine");
    bench.said.take();
    let next = start(Some("a.exe"));
    let done = bench.switch(&bench.plan("2", vec![next.clone()]));
    assert_eq!((done.problems, done.left), (vec![], vec![]));
    assert!(is_so(&next, &bench.fake.pc()));
    assert_eq!(bench.changed().len(), 1);
    assert_eq!(bench.restore().left, [""; 0]);
    assert_eq!(value_of(&bench, RUN, "App"), theirs);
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
fn a_switch_is_not_stopped_by_what_nix_win_puts_back_itself() {
    let bench = bench_with_programs();
    let (class, name) = arke_class();
    let raw = registry(&class, &name, json!({ "type": "binary", "value": "0102" }));
    bench.switch(&bench.plan("1", vec![manager("other"), raw]));
    put(&bench.fake.pc(), FOLDERS, "", "mine");
    let done = bench.switch(&bench.plan("2", vec![manager("arke")]));
    assert_eq!((done.problems, done.left), (vec![], vec![]));
}

#[test]
fn a_service_whose_state_windows_hides_is_set_again() {
    let bench = bench();
    add_service(&bench.fake, "a", StartType::Automatic, true);
    bench.fake.world().hidden_services.insert("a".into());
    let service = |start| setting("service", json!({ "name": "a", "startupType": start }));
    bench.switch(&bench.plan("1", vec![service("manual")]));
    let pc = bench.fake.pc();
    pc.services
        .set_start_type("a", StartType::Other(9))
        .unwrap();
    let done = bench.switch(&bench.plan("2", vec![service("disabled")]));
    assert_eq!(done.problems, [""; 0]);
    bench.restore();
    let now = pc.services.start_type("a").unwrap();
    assert_eq!(now, Some(StartType::Automatic));
}

#[test]
fn what_someone_writes_while_a_switch_runs_is_never_lost_and_a_file_stays() {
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
            assert!(bench.has(&edit), "{case}");
            // The place was free by then, so it is what the new setting found there.
            if first.key() != next.key() && moment != Moment::Apps {
                continue;
            }
            // Written before the switch came to it, a file is in its way. The administrator's step
            // leaves what came while its prompt was open.
            let is_machine = what == "a machine value";
            let is_late = moment == Moment::Prompt && !is_machine;
            let is_in_the_way = match file_of(&first) {
                Some(_) => !is_late,
                None => moment == Moment::Prompt && is_machine,
            };
            assert_eq!(!done.problems.is_empty(), is_in_the_way, "{case}: {done:?}");
            let live = edit.setting.read(&bench.fake.pc()).unwrap();
            let stays = is_in_the_way || is_late;
            assert_eq!(holds(&live, &edit.wrote), stays, "{case}: {live}");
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

// nix-win made the key around it, for this value or the one beside it, and took it away again.
#[test]
fn a_value_that_nobody_changed_is_not_listed_as_changed() {
    let value = |name: &str, value: Value| registry("HKLM\\SOFTWARE\\Q", name, value);
    let absent = || value("W", json!({ "type": "absent" }));
    let bench = bench();
    let (beside, one) = (value("Z", json!(1)), value("W", json!(1)));
    bench.switch(&bench.plan("1", vec![beside.clone(), one]));
    bench.switch(&bench.plan("2", vec![beside, absent()]));
    bench.switch(&bench.plan("3", vec![absent()]));
    bench.said.take();
    let done = bench.switch(&bench.plan("4", vec![value("W", json!("text"))]));
    assert_eq!(done.problems, [""; 0]);
    let said = bench.said.borrow().clone();
    assert!(said[0].contains("absent -> \"text\""), "{said:?}");
    assert_eq!(bench.changed(), [""; 0]);
    bench.restore();
    let key = Key::parse("HKLM\\SOFTWARE\\Q").unwrap();
    assert!(!bench.fake.pc().registry.key_exists(&key).unwrap());
}

type Change = fn(&FakePc);

// A setting with what brings or changes it without anybody asking: an app, an update or Windows.
fn by_themselves() -> Vec<(Setting, Change)> {
    let service = json!({ "name": "a", "startupType": "disabled" });
    let off = json!({ "path": "\\x\\T", "enable": false });
    let theirs = |fake: &FakePc| {
        let xml = "<Task><Settings></Settings></Task>".to_string();
        let task = FoundTask { enabled: true, xml };
        fake.world().tasks.insert("\\x\\t".into(), task);
    };
    let app = |fake: &FakePc| {
        fake.world().installed.insert("App_2_x64__h".into());
        fake.world().provisioned.insert("App_2_x64__h".into());
    };
    vec![
        (setting("service", service), |fake| {
            add_service(fake, "a", StartType::Automatic, false)
        }),
        (
            setting("optionalFeature", json!({ "name": "f", "enable": false })),
            |fake| {
                fake.world().features.insert("f".into(), true);
            },
        ),
        (setting("scheduledTask", off), theirs),
        (setting("removeApp", json!({ "name": "App" })), app),
        (registry(MACHINE, "V", json!("ours")), |fake| {
            put(&fake.pc(), MACHINE, "V", "theirs")
        }),
        (
            setting("machineVariable", json!({ "name": "X", "value": "ours" })),
            |fake| put(&fake.pc(), ENVIRONMENT, "X", "theirs"),
        ),
        (binary("A", "01"), |fake| {
            put(&fake.pc(), "HKCU\\Software\\N", "A", "theirs")
        }),
        (
            setting("file", json!({ "path": LINK, "contents": "YQ==" })),
            |fake| fake.pc().files.write(LINK.as_ref(), b"theirs").unwrap(),
        ),
    ]
}

#[test]
fn a_file_that_nix_win_only_found_or_put_back_is_replaced_only_with_force() {
    let file = |contents: &str| setting("file", json!({ "path": LINK, "contents": contents }));
    let link = |program: &str| {
        let link = json!({ "target": format!("C:\\{program}.exe") });
        setting("shortcut", json!({ "path": LINK, "link": link }))
    };
    let kinds = [
        ("file", file("YQ=="), file("YmI="), link("x")),
        ("shortcut", link("x"), link("y"), file("YQ==")),
    ];
    for (kind, wanted, other, another_kind) in &kinds {
        for next in [wanted, other, another_kind] {
            for how in ["found", "put back", "deleted"] {
                let case = format!("{kind}, {how}, then {next:?}");
                let bench = bench();
                let pc = bench.fake.pc();
                let original = b"original".as_slice();
                pc.files.write(LINK.as_ref(), original).unwrap();
                if how == "found" {
                    let mut record = wanted.record(&pc, None).unwrap();
                    wanted.apply(&pc, &mut record).unwrap();
                }
                bench.switch(&bench.plan("1", vec![wanted.clone()]));
                let theirs = match how {
                    "found" => Some(b"theirs".as_slice()),
                    "put back" => Some(original),
                    _ => None,
                };
                match theirs {
                    Some(theirs) => pc.files.write(LINK.as_ref(), theirs).unwrap(),
                    None => pc.files.remove(LINK.as_ref()).unwrap(),
                }
                let saved = bench.state();
                let plan = bench.plan("2", vec![next.clone(), binary("A", "01")]);
                let refused = bench.try_switch(&plan, Target::Config, false);
                let refused = refused.expect_err(&case).to_string();
                assert!(refused.contains(LINK), "{case}: {refused}");
                assert_eq!(bench.state(), saved, "{case}");
                assert_eq!(live(&bench, &binary("A", "01")), json!("absent"), "{case}");
                let now = pc.files.read(LINK.as_ref()).unwrap();
                assert_eq!(now.as_deref(), theirs, "{case}");

                let changes = bench
                    .run(|engine, open| engine.compare(&open.state, None, &plan, Target::Config));
                let changes = changes.unwrap();
                assert_eq!(changes.changed(false), [""; 0], "{case}");

                let done = bench.try_switch(&plan, Target::Config, true).unwrap();
                assert_eq!(done.problems, [""; 0], "{case}");
                assert!(is_so(next, &pc), "{case}");
                if let Some(theirs) = theirs {
                    let copies = bench.replaced.borrow();
                    assert_eq!(*copies, [theirs.to_vec()], "{case}");
                }
                bench.restore();
                let back = pc.files.read(LINK.as_ref()).unwrap();
                let first = match how {
                    "found" => theirs,
                    _ => Some(original),
                };
                assert_eq!(back.as_deref(), first, "{case}");
            }
        }
    }
}

#[test]
fn a_file_that_nix_win_only_found_stays_when_someone_changes_it_while_a_switch_runs() {
    let file = |contents: &str| setting("file", json!({ "path": LINK, "contents": contents }));
    let link = json!({ "path": LINK, "link": { "target": "C:\\x.exe" } });
    for next in [file("YmI="), setting("shortcut", link)] {
        let bench = bench();
        let pc = bench.fake.pc();
        pc.files.write(LINK.as_ref(), b"a").unwrap();
        bench.switch(&bench.plan("1", vec![file("YQ==")]));
        let hands = bench.fake.of_windows();
        bench.meanwhile.at(Moment::Apps, move || {
            hands.pc().files.write(LINK.as_ref(), b"theirs").unwrap()
        });
        let done = bench.switch(&bench.plan("2", vec![next.clone()]));
        assert!(done.problems[0].contains(CHANGED_MEANWHILE), "{done:?}");
        let now = pc.files.read(LINK.as_ref()).unwrap();
        assert_eq!(now.unwrap(), b"theirs", "{next:?}");
    }
}

#[test]
fn a_file_that_a_restore_put_back_but_could_not_read_again_is_no_edit() {
    for of in [own_file("YQ=="), shortcut("x")] {
        let mut failed = 0;
        for reads in 0..20 {
            let bench = bench();
            let pc = bench.fake.pc();
            pc.files.write(LINK.as_ref(), b"original").unwrap();
            let plan = bench.plan("1", vec![of.clone()]);
            bench.switch(&plan);
            bench.seen.fail_read_after(Some(reads));
            let done = bench.restore();
            bench.seen.fail_read_after(None);
            failed += usize::from(!done.problems.is_empty());
            let done = bench.try_switch(&plan, Target::Config, false);
            let done = done.unwrap_or_else(|error| panic!("after {reads} reads: {error:#}"));
            assert_eq!(done.problems, [""; 0]);
            bench.restore();
            let back = pc.files.read(LINK.as_ref()).unwrap();
            assert_eq!(back.unwrap(), b"original", "after {reads} reads");
        }
        assert!(failed > 1);
    }
}

#[test]
fn a_file_that_someone_changed_to_what_the_config_asks_for_is_in_nobodys_way() {
    for before in [b"a", b"b"] {
        let bench = bench();
        let pc = bench.fake.pc();
        pc.files.write(LINK.as_ref(), before).unwrap();
        bench.switch(&bench.plan("1", vec![own_file("YQ==")]));
        pc.files.write(LINK.as_ref(), b"bb").unwrap();
        let next = bench.plan("2", vec![own_file("YmI=")]);
        assert_eq!(bench.switch(&next).problems, [""; 0]);
        // What nix-win found it as now is what counts from here on.
        pc.files.write(LINK.as_ref(), b"a").unwrap();
        assert!(bench.try_switch(&next, Target::Config, false).is_err());
    }
}

// What the first config asks for, and what someone makes of it before the second asks for just that.
fn taken_over_by_the_config() -> Vec<[Setting; 2]> {
    let variable = |value: &str| setting("machineVariable", json!({ "name": "X", "value": value }));
    let service = |start: &str| setting("service", json!({ "name": "a", "startupType": start }));
    vec![
        [own_file("YQ=="), own_file("YmI=")],
        [shortcut("x"), shortcut("y")],
        [
            registry(MACHINE, "V", json!("ours")),
            registry(MACHINE, "V", json!("mine")),
        ],
        [variable("ours"), variable("mine")],
        [service("disabled"), service("automatic")],
        [start(Some("a.exe")), start(Some("b.exe"))],
        [task(Some("a.exe")), task(Some("b.exe"))],
        [manager("arke"), manager("other")],
        [binary("A", "01"), binary("A", "02")],
    ]
}

#[test]
fn an_edit_that_the_config_took_over_goes_back_to_what_was_there_before_nix_win() {
    for [ours, mine] in taken_over_by_the_config() {
        for is_dropped in [false, true] {
            let case = format!("{}, dropped {is_dropped}", ours.target());
            let bench = before_nix_win();
            let pc = bench.fake.pc();
            pc.files.write(LINK.as_ref(), b"original").unwrap();
            let first = seen_of(&pc, &ours);
            bench.switch(&bench.plan("1", vec![ours.clone()]));
            // The user writes it.
            let mut record = mine.record(&pc, None).unwrap();
            mine.apply(&pc, &mut record).unwrap();
            let second = bench.plan("2", vec![mine.clone()]);
            assert_eq!(bench.switch(&second).problems, [""; 0], "{case}");
            let done = if is_dropped {
                bench.switch(&bench.plan("3", vec![registry(MACHINE, "Z", json!(1))]))
            } else {
                bench.restore()
            };
            assert_eq!((done.problems.len(), done.left.len()), (0, 0), "{case}");
            assert_eq!(seen_of(&pc, &ours), first, "{case}");
        }
    }
}

#[test]
fn what_nix_win_never_wrote_is_no_edit_whenever_it_comes() {
    // `None` is between two switches.
    for moment in [None, Some(Moment::Apps), Some(Moment::Prompt)] {
        // Whether the PC was as wanted when nix-win first looked, or just hadn't got it.
        for was_so in [false, true] {
            for (wanted, change) in by_themselves() {
                let case = format!("{moment:?}, was so {was_so}: {}", wanted.target());
                let bench = bench();
                let (pc, windows) = (bench.fake.pc(), bench.fake.of_windows());
                if was_so {
                    change(&windows);
                    for part in wanted.clone().parts(&pc).unwrap() {
                        let mut record = part.record(&pc, None).unwrap();
                        part.apply(&pc, &mut record).unwrap();
                    }
                }
                let live = wanted.read(&pc).unwrap();
                let writes = matches!(wanted.compare(&live).unwrap(), Comparison::Differs(_));
                let is_written_first = match moment {
                    None => true,
                    Some(Moment::Prompt) => !wanted.needs_admin(),
                    _ => false,
                };
                // Then it is an edit of that. Of a file it is one also when nix-win only found it.
                let is_found_first = is_written_first && file_of(&wanted).is_some();
                if writes && is_written_first || is_found_first {
                    continue;
                }
                // The prompt is for something else too.
                let other = registry(MACHINE, "Z", json!(1));
                let plan = bench.plan("1", vec![wanted.clone(), other]);
                if let Some(moment) = moment {
                    let windows = windows.clone();
                    bench.meanwhile.at(moment, move || change(&windows));
                }
                let done = bench.switch(&plan);
                // The administrator's step has its records by then, and leaves what they don't know.
                let waits = moment == Some(Moment::Prompt) && !done.problems.is_empty();
                assert!(waits || done.problems.is_empty(), "{case}: {done:?}");
                if moment.is_none() {
                    change(&windows);
                }
                let done = bench.try_switch(&plan, Target::Config, false);
                let done = done.unwrap_or_else(|error| panic!("{case}: {error:#}"));
                assert_eq!(done.problems, [""; 0], "{case}");
                let live = wanted.read(&pc).unwrap();
                assert_eq!(wanted.compare(&live).unwrap(), Comparison::Same, "{case}");
                bench.restore();
                let came = FakePc::default();
                change(&came);
                let came = wanted.read(&came.pc()).unwrap();
                let is_back = wanted.read(&pc).unwrap() == came;
                assert_eq!(is_back, wanted.reversible(), "{case}");
            }
        }
    }
}

// docs/undo.md sends the user this way.
#[test]
fn a_restore_ends_once_nova_nix_was_made_to_give_back_what_it_had_left() {
    let bench = bench();
    let value = registry("HKCU\\Software\\N", "A", json!(1));
    let own = registry(MACHINE, "V", json!(1));
    bench.switch(&bench.plan("1", vec![value, own]));
    bench.user.fails.set(true);
    assert_eq!(bench.restore().problems.len(), 1);
    let state = bench.state();
    assert!(state.nova_nix && state.settings.is_empty(), "{state:?}");
    // After `nova-nix pc remove --force` a removal finds nothing and reports success.
    bench.user.fails.set(false);
    assert_eq!(bench.restore().problems, [""; 0]);
    assert!(!bench.state().nova_nix);
    assert_eq!(*bench.user.calls.borrow(), ["switch", "remove", "remove"]);
}

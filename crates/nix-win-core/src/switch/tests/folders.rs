//! Folders open in something, whatever comes, goes or ends.

use nix_win_system::testing::opens_folders;

use super::apps::Broken;
use super::*;

const YUKIS: &str = "C:\\yuki\\arke.exe";
const ARKE: &str = "C:\\arke\\arke.exe";
const OTHER: &str = "C:\\other.exe";

fn manager(program: &str) -> Setting {
    setting("fileManager", json!({ "program": program }))
}

// What opened folders before nix-win.
fn bench_with(before: Option<&str>) -> Bench {
    let bench = bench();
    let pc = bench.fake.pc();
    for program in [YUKIS, ARKE, OTHER] {
        pc.files.write(program.as_ref(), b"").unwrap();
    }
    if let Some(before) = before {
        let Setting::FileManager(before) = manager(before) else {
            unreachable!()
        };
        for value in before.values().unwrap() {
            let raw = value.value.to_raw().unwrap();
            pc.registry.set(&value.key, &value.name, &raw).unwrap();
        }
    }
    bench
}

fn opens(bench: &Bench) -> String {
    let ways = opens_folders(&bench.fake.pc()).map(|way| way.unwrap_or("nothing".into()));
    let mut all = BTreeSet::from(ways);
    let first = all.pop_first().unwrap();
    assert!(all.is_empty(), "{first} and {all:?}");
    first
}

fn plan(bench: &Bench, name: &str, program: Option<&str>) -> Wanted {
    bench.plan(name, program.map(manager).into_iter().collect())
}

// The step of the apps installs one, and meanwhile the program goes with its own app. Gives what
// opened folders right before that.
fn goes_with_its_app(bench: &Bench, plan: &Wanted, program: &'static str) -> Rc<RefCell<String>> {
    let number = bench.apps.installed().len();
    bench.with_apps(plan, "none", &[&format!("app{number} 1.0.0")]);
    let opened = Rc::<RefCell<String>>::default();
    let (fake, at) = (bench.fake.clone(), opened.clone());
    bench.meanwhile.at(Moment::Apps, move || {
        let pc = fake.pc();
        let first = opens_folders(&pc)[0].clone();
        *at.borrow_mut() = first.unwrap_or("nothing".into());
        pc.files.remove(program.as_ref()).unwrap();
    });
    opened
}

fn is_named(done: &Done, program: &str) -> bool {
    let is_it = |problem: &String| {
        problem.contains(&format!("{program} isn't there"))
            && problem.contains("install its app, or change shell.fileManager")
    };
    done.problems.iter().filter(|p| is_it(p)).count() == 1
}

// The tests of the setting itself have more of them.
#[test]
fn folders_open_in_something_after_a_kill_at_any_write() {
    let mut kills = 0;
    for (before, from, to) in [
        (None, Some(ARKE), Some(Some(OTHER))),
        (Some(OTHER), Some(ARKE), None),
    ] {
        for writes in 0.. {
            let case = format!("{before:?}, {from:?} to {to:?} after {writes}");
            let bench = bench_with(before);
            let registry = bench.fake.world().registry.clone();
            bench.switch(&plan(&bench, "1", from));
            let next = to.map(|to| plan(&bench, "2", to));
            if let Some(next) = &next {
                bench.with_apps(next, "none", &["git 1.0.0"]);
            }
            let run = || match &next {
                Some(next) => bench.try_switch(next, Target::Config, false),
                None => bench.run(|engine, open| engine.restore(open, None)),
            };
            bench.fake.refuse_after(writes, true);
            drop(run());
            let was_refused = bench.fake.refuse_none();
            let ways = opens_folders(&bench.fake.pc());
            assert!(ways.iter().all(Option::is_some), "{case}: {ways:?}");
            let done = run().unwrap();
            assert_eq!((done.problems, done.left), (vec![], vec![]), "{case}");
            let program = to.flatten().or(before).unwrap_or("explorer");
            assert_eq!(opens(&bench), program, "{case}");
            bench.restore();
            assert_eq!(bench.fake.world().registry, registry, "{case}");
            if !was_refused {
                break;
            }
            kills += 1;
        }
    }
    assert!(kills > 30, "{kills}");
}

#[test]
fn folders_open_in_what_they_did_before_once_their_program_is_gone() {
    for before in [None, Some(YUKIS)] {
        for with_an_app in [true, false] {
            let bench = bench_with(before);
            bench.switch(&plan(&bench, "1", Some(ARKE)));
            assert_eq!(opens(&bench), ARKE);
            let plan = plan(&bench, "2", Some(ARKE));
            match with_an_app {
                true => drop(goes_with_its_app(&bench, &plan, ARKE)),
                false => bench.fake.pc().files.remove(ARKE.as_ref()).unwrap(),
            }
            for _ in 0..2 {
                let done = bench.switch(&plan);
                assert!(is_named(&done, ARKE), "{done:?}");
                assert_eq!(done.problems.len(), 1, "{done:?}");
                assert_eq!(opens(&bench), before.unwrap_or("explorer"));
                let state = bench.state();
                // `status` names these problems.
                let ended = &state.generations.last().unwrap().ended;
                assert_eq!(*ended, Ended::Partial(done.problems));
            }
            // It comes back, and so do its folders. Nothing of that is an edit by someone else.
            bench.fake.pc().files.write(ARKE.as_ref(), b"").unwrap();
            assert_eq!(bench.switch(&plan).problems, [""; 0]);
            assert_eq!(bench.changed(), [""; 0]);
            assert_eq!(opens(&bench), ARKE);
            bench.restore();
            assert_eq!(opens(&bench), before.unwrap_or("explorer"));
        }
    }
}

#[test]
fn a_program_that_did_not_come_leaves_folders_to_the_one_that_works() {
    for is_removed in [false, true] {
        let bench = bench_with(None);
        bench.switch(&plan(&bench, "1", Some(ARKE)));
        let next = plan(&bench, "2", Some("C:\\new.exe"));
        if is_removed {
            goes_with_its_app(&bench, &next, ARKE);
        } else {
            bench.with_apps(&next, "none", &["bad 1.0.0"]);
            let mut npm = bench.apps.npm.borrow_mut();
            npm.broken.insert("bad".into(), Broken::LeavesNothing);
        }
        let done = bench.switch(&next);
        assert!(is_named(&done, "C:\\new.exe"), "{done:?}");
        let program = if is_removed { "explorer" } else { ARKE };
        assert_eq!(opens(&bench), program);
    }
}

#[test]
fn what_the_user_made_of_a_handler_has_no_copy_while_the_program_is_not_there() {
    let bench = bench_with(None);
    let plan = plan(&bench, "1", Some(ARKE));
    bench.switch(&plan);
    let pc = bench.fake.pc();
    for value in all_values_of_a_file_manager() {
        let theirs = RawValue::text(&format!("\"{OTHER}\" \"%1\""));
        let theirs = match value.name.as_str() {
            "DelegateExecute" => RawValue::text(""),
            _ => theirs,
        };
        pc.registry.set(&value.key, &value.name, &theirs).unwrap();
    }
    pc.files.remove(ARKE.as_ref()).unwrap();
    bench.said.take();
    for _ in 0..3 {
        let done = bench.switch(&plan);
        assert!(is_named(&done, ARKE), "{done:?}");
        assert_eq!(opens(&bench), OTHER);
    }
    let said = bench.said.take();
    assert!(!said.iter().any(|text| text.contains("is replaced")));
    assert_eq!(bench.replaced.borrow().len(), 0);
    // Once it is there, one copy tells what the switch replaced.
    pc.files.write(ARKE.as_ref(), b"").unwrap();
    assert_eq!(bench.switch(&plan).problems, [""; 0]);
    assert_eq!(
        (opens(&bench).as_str(), bench.replaced.borrow().len()),
        (ARKE, 1)
    );
}

#[test]
fn folders_leave_a_program_before_its_app_goes() {
    for (before, next, opened) in [
        (None, None, "explorer"),
        (Some(YUKIS), None, YUKIS),
        (None, Some(OTHER), "explorer"),
        // Without the program of the next one, the old one stays for as long as it is there.
        (None, Some("C:\\new.exe"), ARKE),
    ] {
        let bench = bench_with(before);
        bench.switch(&plan(&bench, "1", Some(ARKE)));
        let plan = plan(&bench, "2", next);
        let seen = goes_with_its_app(&bench, &plan, ARKE);
        let done = bench.switch(&plan);
        assert_eq!(*seen.borrow(), opened, "{before:?}, {next:?}");
        assert_ne!(opens(&bench), "nothing");
        assert_eq!(done.left, [""; 0]);
        assert_eq!(bench.state().settings.len(), usize::from(next.is_some()));
    }
}

#[test]
fn folders_go_back_to_file_explorer_when_what_opened_them_before_is_gone() {
    for with_an_app in [false, true] {
        for keeps in [false, true] {
            let bench = bench_with(Some(YUKIS));
            bench.switch(&plan(&bench, "1", Some(ARKE)));
            let pc = bench.fake.pc();
            let next = plan(&bench, "2", keeps.then_some(ARKE));
            if keeps {
                pc.files.remove(ARKE.as_ref()).unwrap();
            }
            match with_an_app {
                true => drop(goes_with_its_app(&bench, &next, YUKIS)),
                false => pc.files.remove(YUKIS.as_ref()).unwrap(),
            }
            let done = bench.switch(&next);
            assert_eq!(is_named(&done, ARKE), keeps);
            assert_eq!(done.left, [""; 0]);
            assert_eq!(opens(&bench), "explorer");
            let said = bench.said.take();
            let note = "so File Explorer opens them";
            assert!(said.iter().any(|text| text.contains(note)), "{said:?}");
            bench.restore();
            assert_eq!(opens(&bench), "explorer");
            assert_eq!(bench.state().settings, []);
        }
    }
}

#[test]
fn a_kill_while_folders_go_back_to_file_explorer_is_blamed_on_nobody() {
    for next in [None, Some(ARKE)] {
        for writes in 0.. {
            let bench = bench_with(Some(YUKIS));
            bench.switch(&plan(&bench, "1", Some(ARKE)));
            let next = plan(&bench, "2", next);
            for program in [YUKIS, ARKE] {
                bench.fake.pc().files.remove(program.as_ref()).unwrap();
            }
            bench.fake.refuse_after(writes, true);
            drop(bench.try_switch(&next, Target::Config, false));
            if !bench.fake.refuse_none() {
                break;
            }
            bench.said.take();
            let done = bench.switch(&next);
            assert_eq!(opens(&bench), "explorer");
            assert_eq!(done.left, [""; 0], "{writes}");
            assert_eq!(bench.changed(), [""; 0], "{writes}");
            assert_eq!(*bench.replaced.borrow(), [[0; 0]; 0], "{writes}");
        }
    }
}

#[test]
fn folders_open_also_when_nova_nix_ends_the_switch() {
    let bench = bench_with(None);
    bench.switch(&plan(&bench, "1", Some(ARKE)));
    bench.user.fails.set(true);
    let user = registry("HKCU\\Software\\N", "A", json!(1));
    let next = bench.plan("2", vec![manager(ARKE), user]);
    goes_with_its_app(&bench, &next, ARKE);
    let done = bench.switch(&next);
    assert!(is_named(&done, ARKE), "{done:?}");
    assert!(done.problems.iter().any(|why| why.contains("it failed")));
    assert_eq!(opens(&bench), "explorer");
}

#[test]
fn a_look_names_the_program_that_is_not_there() {
    let bench = bench_with(None);
    let plan = plan(&bench, "1", Some(ARKE));
    let missing = || {
        let look = |engine: &Engine, open: &mut Open| {
            engine.compare(&open.state, None, &plan, Target::Config)
        };
        let changes = bench.run(look).unwrap();
        for line in &changes.missing {
            assert!(changes.lines().contains(line) && changes.differences().contains(line));
        }
        changes.missing
    };
    bench.switch(&plan);
    assert_eq!(missing(), [""; 0]);
    bench.fake.pc().files.remove(ARKE.as_ref()).unwrap();
    let line = &missing()[0];
    assert!(line.starts_with(&format!("{ARKE} isn't there; ")), "{line}");
}

// The rest of the original would lead to nothing with what the user wrote there.
#[test]
fn what_the_user_made_of_a_handler_keeps_working() {
    let bench = bench_with(None);
    bench.switch(&plan(&bench, "1", Some(ARKE)));
    let pc = bench.fake.pc();
    let key = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";
    put(&pc, key, "DelegateExecute", "");
    let done = bench.restore();
    assert_eq!(done.left.len(), 1);
    let [open, explore, win_e] = opens_folders(&pc);
    assert_eq!(open.as_deref(), Some(ARKE));
    assert_eq!(
        [explore, win_e],
        [Some("explorer".into()), Some("explorer".into())]
    );
}

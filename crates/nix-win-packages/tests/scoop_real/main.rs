//! Runs a copy of the PC's own Scoop in a temp folder, against a local bucket and a local web server.
//! Without Scoop on the PC there is nothing to copy, and the test only says so.

mod sandbox;

use std::fs;
use std::path::Path;

use nix_win_packages::scoop::{App, Bucket, Cleanup, Desired, Plan, Scoop, compare};
use nix_win_packages::{Activation, Cmd, Output, Report, Runner, SystemRunner};
use sandbox::{Manifest, Sandbox, State};

fn desired(url: &str, rev: &str, apps: &[&str]) -> Desired {
    let app = |name: &&str| App {
        bucket: "main".into(),
        name: name.trim_end_matches('!').into(),
        hold: name.ends_with('!').then_some(true),
    };
    Desired {
        apps: apps.iter().map(app).collect(),
        buckets: vec![Bucket {
            name: "main".into(),
            url: url.into(),
            rev: rev.into(),
        }],
        cleanup: Cleanup::Zap,
        keep_data: vec!["ember".into()],
        ..Desired::default()
    }
}

fn plan(sandbox: &Sandbox, desired: &Desired, activation: Activation) -> Plan {
    let observed = sandbox.scoop().read(desired).unwrap();
    compare(desired, &observed, activation).unwrap()
}

fn apply(sandbox: &Sandbox, desired: &Desired, activation: Activation) -> Report {
    let scoop = sandbox.scoop();
    let config = fs::read(&scoop.setup.config).unwrap();
    let observed = scoop.read(desired).unwrap();
    let plan = compare(desired, &observed, activation).unwrap();
    let report = scoop.apply(&plan, &|_| {});
    assert_eq!(
        fs::read(&scoop.setup.config).unwrap(),
        config,
        "Scoop's config changed"
    );
    report
}

fn assert_done(sandbox: &Sandbox, desired: &Desired, activation: Activation) {
    let report = apply(sandbox, desired, activation);
    assert_eq!(report.problems, []);
    let again = plan(sandbox, desired, activation);
    assert!(
        !again.has_changes(),
        "a second run would change {:?}",
        again.changes
    );
    assert_eq!(again.problems, []);
}

fn contains(folder: &Path, text: &str) -> bool {
    fs::read_dir(folder).unwrap().any(|entry| {
        let path = entry.unwrap().path();
        if path.is_symlink() {
            return false;
        }
        if path.is_dir() {
            return contains(&path, text);
        }
        let bytes = fs::read(&path).unwrap_or_default();
        bytes
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    })
}

/// Run `test` in a sandbox and a low integrity process, then check that the real PC is as it was. `test`
/// must be a closure of the calling test, whose name is read from its type.
fn isolated<Test: FnOnce(&Sandbox)>(test: Test) {
    let Some(core) = sandbox::real_core() else {
        eprintln!("skipped: Scoop is not installed on this PC");
        return;
    };
    if let Some(folder) = sandbox::contained_folder() {
        return test(&Sandbox::new(&core, folder));
    }
    let name = std::any::type_name::<Test>().split("::").nth(1).unwrap();
    let result = sandbox::watched(sandbox::real_pc, || sandbox::run_contained(name));
    if let Err(error) = result {
        panic!("{error}");
    }
}

fn assert_versions(sandbox: &Sandbox, wanted: &[(&str, Option<&str>)]) {
    for (name, version) in wanted {
        assert_eq!(sandbox.version(name).as_deref(), *version, "{name}");
    }
}

fn write_save(sandbox: &Sandbox, app: &str) {
    let data = sandbox.root().join("persist").join(app).join("data");
    fs::write(data.join("save.txt"), app).unwrap();
}

fn read_save(sandbox: &Sandbox, folder: &str) -> Option<String> {
    fs::read_to_string(sandbox.root().join(folder).join("data/save.txt")).ok()
}

#[test]
fn the_users_folders_and_environment_cant_be_written() {
    isolated(|sandbox| {
        assert!(sandbox::can_write(&sandbox.root()));
        let home = std::env::var("USERPROFILE").unwrap();
        for folder in [home.into(), sandbox::start_menu(), sandbox::real_scoop()] {
            assert!(!sandbox::can_write(&folder), "{}", folder.display());
        }
        let open = "try { $null = (Get-Item HKCU:).OpenSubKey('Environment', $true); 'opened' } \
                    catch { $_.Exception.InnerException.GetType().Name }";
        let cmd = Cmd::new(Path::new("pwsh.exe")).args(["-NoProfile", "-Command", open]);
        let output = SystemRunner.run(&cmd).unwrap();
        assert_eq!(output.text().trim(), "SecurityException");
    });
}

#[test]
fn a_scoop_that_updates_itself_keeps_the_replaced_functions() {
    isolated(|sandbox| {
        sandbox.publish(&Manifest::new("tool", "1.0"));
        sandbox.commit("one");
        let buckets = sandbox.root().join("buckets");
        sandbox.git(&buckets, &["clone", "-q", &sandbox.bucket_url(), "main"]);
        sandbox.publish_core("newer");
        let output = SystemRunner.run(&sandbox.command(&["update"])).unwrap();
        assert!(output.success(), "{}", output.reason());
        assert!(sandbox.has_replaced_functions());
        let core = sandbox.root().join("apps/scoop/current");
        assert!(core.join("newer").exists(), "Scoop didn't update itself");
    });
}

#[test]
fn a_leak_is_reported_when_the_test_fails_too() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("menu");
    fs::create_dir(&folder).unwrap();
    let look = || {
        let mut state = State::new();
        sandbox::list(&folder, 1, &mut state)?;
        Ok(state)
    };
    let leak = || {
        fs::write(folder.join("tool.lnk"), "").unwrap();
        Err("the test failed".to_string())
    };
    let error = sandbox::watched(look, leak).unwrap_err();
    assert!(error.contains("tool.lnk") && error.contains("the test failed"));
    assert_eq!(sandbox::watched(look, || Ok(())), Ok(()));

    let hide = || {
        fs::remove_dir_all(&folder).unwrap();
        fs::write(&folder, "").unwrap();
        Err("the test failed".to_string())
    };
    let error = sandbox::watched(look, hide).unwrap_err();
    assert!(error.contains("couldn't list") && error.contains("the test failed"));
    let error = sandbox::watched(look, || panic!("it ran unwatched")).unwrap_err();
    assert!(error.contains("couldn't list"));
}

#[test]
fn an_app_stays_whole_when_what_it_needs_is_gone() {
    isolated(|sandbox| {
        for name in ["updated", "replaced"] {
            sandbox.publish(&Manifest::new(name, "1.0"));
        }
        let first = sandbox.commit("one");
        for (name, need) in [
            ("updated", "lib"),
            ("replaced", "sub"),
            ("absent", "no-such"),
        ] {
            sandbox.publish(&Manifest {
                depends: Some(need),
                ..Manifest::new(name, "2.0")
            });
        }
        sandbox.publish(&Manifest {
            depends: Some("sub"),
            ..Manifest::new("lib", "1.0")
        });
        sandbox.publish(&Manifest::new("sub", "1.0"));
        let second = sandbox.commit("two");
        let url = sandbox.bucket_url();
        assert_done(
            sandbox,
            &desired(&url, &first, &["updated"]),
            Activation::Switch,
        );
        sandbox.add_other_bucket("replaced");
        let by_hand = SystemRunner.run(&sandbox.command(&["install", "other/replaced", "-u"]));
        assert!(by_hand.unwrap().success());

        sandbox.withdraw("sub-1.0.exe");
        let wanted = desired(&url, &second, &["updated", "replaced", "absent"]);
        for _ in 0..2 {
            let report = apply(sandbox, &wanted, Activation::Switch);
            let names: Vec<_> = report.problems.iter().map(|p| p.name.as_str()).collect();
            for name in ["sub", "lib", "updated", "replaced", "absent"] {
                assert!(names.contains(&name), "{:?}", report.problems);
            }
            assert_versions(
                sandbox,
                &[("updated", Some("1.0")), ("replaced", Some("1.0"))],
            );
            assert_eq!(sandbox.source("replaced").as_deref(), Some("other"));
            for app in ["updated", "replaced"] {
                assert!(sandbox.root().join(format!("shims/{app}.exe")).exists());
                let menu = format!("startmenu/Scoop Apps/{app}.lnk");
                assert!(sandbox.path(&menu).exists());
            }
        }

        sandbox.offer("sub-1.0.exe");
        let wanted = desired(&url, &second, &["updated", "replaced"]);
        assert_done(sandbox, &wanted, Activation::Switch);
        assert_versions(
            sandbox,
            &[("updated", Some("2.0")), ("replaced", Some("2.0"))],
        );
    });
}

/// Runs everything, but says of each command that it succeeded, as a Scoop that ends a failed download
/// with 0 does.
struct AlwaysZero;

impl Runner for AlwaysZero {
    fn run(&self, cmd: &Cmd) -> std::io::Result<Output> {
        let output = SystemRunner.run(cmd)?;
        let is_scoop = cmd.args.iter().any(|arg| arg.contains("scoop.ps1"));
        let code = if is_scoop { 0 } else { output.code };
        Ok(Output { code, ..output })
    }
}

#[test]
fn another_file_in_the_cache_does_not_pass_for_the_download() {
    isolated(|sandbox| {
        sandbox.publish(&Manifest::new("updated", "1.0"));
        let first = sandbox.commit("one");
        for name in ["updated", "moved"] {
            sandbox.publish(&Manifest::new(name, "2.0"));
            sandbox.withdraw(&format!("{name}-2.0.exe"));
        }
        let second = sandbox.commit("two");
        let url = sandbox.bucket_url();
        assert_done(
            sandbox,
            &desired(&url, &first, &["updated"]),
            Activation::Switch,
        );
        sandbox.add_other_bucket("moved");
        let by_hand = SystemRunner.run(&sandbox.command(&["install", "other/moved", "-u"]));
        assert!(by_hand.unwrap().success());
        for name in ["updated", "moved"] {
            let stale = sandbox
                .path("cache")
                .join(format!("{name}#2.0#0000000.exe"));
            fs::write(stale, "").unwrap();
        }

        let wanted = desired(&url, &second, &["updated", "moved"]);
        let scoop = Scoop {
            runner: &AlwaysZero,
            ..sandbox.scoop()
        };
        let report = scoop.apply(&plan(sandbox, &wanted, Activation::Switch), &|_| {});
        let names: Vec<_> = report.problems.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["updated", "moved"], "{:?}", report.problems);
        assert_versions(sandbox, &[("updated", Some("1.0")), ("moved", Some("1.0"))]);
        assert_eq!(sandbox.source("moved").as_deref(), Some("other"));
    });
}

#[test]
fn an_app_held_by_hand_or_with_a_damaged_record_is_left_alone() {
    isolated(|sandbox| {
        for name in ["steady", "wanted", "fine"] {
            sandbox.publish(&Manifest::new(name, "1.0"));
        }
        let first = sandbox.commit("one");
        for name in ["steady", "wanted", "fine"] {
            sandbox.publish(&Manifest::new(name, "2.0"));
        }
        let second = sandbox.commit("two");
        let url = sandbox.bucket_url();
        let apps = ["steady", "wanted", "fine"];
        assert_done(sandbox, &desired(&url, &first, &apps), Activation::Switch);
        write_save(sandbox, "steady");
        for name in ["steady", "wanted"] {
            let hold = SystemRunner.run(&sandbox.command(&["hold", name]));
            assert!(hold.unwrap().success());
        }

        let wanted = desired(&url, &second, &["wanted", "fine"]);
        assert_done(sandbox, &wanted, Activation::Switch);
        let old = Some("1.0");
        let new = Some("2.0");
        assert_versions(sandbox, &[("steady", old), ("wanted", old), ("fine", new)]);

        for name in ["steady", "wanted"] {
            let record = format!("apps/{name}/current/scoop-install.json");
            fs::write(sandbox.root().join(record), "").unwrap();
        }
        let report = apply(sandbox, &wanted, Activation::Switch);
        assert_eq!(report.done, []);
        let names: Vec<_> = report.problems.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["wanted", "steady"], "{:?}", report.problems);
        assert_versions(sandbox, &[("steady", old), ("wanted", old)]);
        assert_eq!(
            read_save(sandbox, "persist/steady").as_deref(),
            Some("steady")
        );
    });
}

#[test]
fn a_config_without_last_update_or_no_config_stays_so() {
    isolated(|sandbox| {
        let config = sandbox.scoop().setup.config;
        let text = fs::read_to_string(&config).unwrap();
        let without = text.replace(r#""last_update":"2020-01-01T00:00:00","#, "");
        assert_ne!(without, text);
        fs::write(&config, without).unwrap();
        sandbox.publish(&Manifest::new("tool", "1.0"));
        let first = sandbox.commit("one");
        sandbox.publish(&Manifest::new("tool", "2.0"));
        let second = sandbox.commit("two");
        let url = sandbox.bucket_url();
        assert_done(
            sandbox,
            &desired(&url, &first, &["tool"]),
            Activation::Switch,
        );
        assert_done(
            sandbox,
            &desired(&url, &second, &["tool"]),
            Activation::Switch,
        );
        assert_versions(sandbox, &[("tool", Some("2.0"))]);
        let folder = config.parent().unwrap();
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);

        fs::remove_file(&config).unwrap();
        let back = desired(&url, &first, &["tool"]);
        let report = sandbox
            .scoop()
            .apply(&plan(sandbox, &back, Activation::Switch), &|_| {});
        assert_eq!(report.problems, []);
        assert_versions(sandbox, &[("tool", Some("1.0"))]);
        assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
    });
}

#[test]
fn apps_follow_the_locked_commit_both_ways_and_keep_their_data() {
    isolated(|sandbox| {
        let tool = |version| Manifest {
            depends: Some("lib"),
            ..Manifest::new("tool", version)
        };
        sandbox.publish(&tool("1.0"));
        sandbox.publish(&Manifest::new("lib", "1.0"));
        let first = sandbox.commit("one");
        sandbox.publish(&tool("2.0"));
        sandbox.publish(&Manifest::new("lib", "2.0"));
        sandbox.publish(&Manifest::new("later", "2.0"));
        let second = sandbox.commit("two");
        sandbox.publish(&tool("3.0"));
        let newest = sandbox.commit("three");
        let url = sandbox.bucket_url();
        let bucket = sandbox.root().join("buckets/main");
        let head = || sandbox.git(&bucket, &["rev-parse", "HEAD"]);

        let old = desired(&url, &first, &["tool"]);
        let first_plan = plan(sandbox, &old, Activation::Switch);
        let lines: Vec<_> = first_plan.changes.iter().map(ToString::to_string).collect();
        assert_eq!(
            lines,
            [
                &format!("scoop: add bucket main at {}", &first[..8]),
                "scoop: install lib 1.0 from main (needed by tool)",
                "scoop: install tool 1.0 from main",
            ]
        );
        assert!(!bucket.exists(), "reading added the bucket");
        assert_done(sandbox, &old, Activation::Switch);
        assert_versions(sandbox, &[("tool", Some("1.0")), ("lib", Some("1.0"))]);
        assert_eq!(head(), first);
        assert_eq!(sandbox.git(&bucket, &["branch", "--show-current"]), "main");
        assert!(sandbox.root().join("shims/tool.cmd").exists());
        assert!(sandbox.path("startmenu/Scoop Apps/tool.lnk").exists());

        write_save(sandbox, "tool");
        let new = desired(&url, &second, &["tool", "later"]);
        assert_done(sandbox, &new, Activation::Switch);
        assert_versions(sandbox, &[("tool", Some("2.0")), ("lib", Some("2.0"))]);
        assert_eq!(head(), second);
        assert_eq!(
            read_save(sandbox, "apps/tool/current").as_deref(),
            Some("tool")
        );

        sandbox.git(&bucket, &["pull", "-q"]);
        assert_eq!(head(), newest);

        write_save(sandbox, "later");
        assert_done(sandbox, &old, Activation::Rollback);
        assert_versions(
            sandbox,
            &[("tool", Some("1.0")), ("lib", Some("1.0")), ("later", None)],
        );
        assert_eq!(
            read_save(sandbox, "apps/tool/current").as_deref(),
            Some("tool")
        );
        assert!(!sandbox.root().join("apps/tool/1.0/data.original").exists());
        assert_eq!(
            read_save(sandbox, "persist/later").as_deref(),
            Some("later")
        );
    });
}

#[test]
fn a_blocked_app_keeps_its_version_and_the_rest_goes_on() {
    isolated(|sandbox| {
        let names = ["busy", "gone", "steady", "fine"];
        for name in names {
            sandbox.publish(&Manifest::new(name, "1.0"));
        }
        let first = sandbox.commit("one");
        for name in names {
            sandbox.publish(&Manifest::new(name, "2.0"));
        }
        let second = sandbox.commit("two");
        let url = sandbox.bucket_url();
        let apps = ["busy", "gone", "steady!", "fine"];
        assert_done(sandbox, &desired(&url, &first, &apps), Activation::Switch);

        sandbox.withdraw("gone-2.0.exe");
        let running = sandbox.start("busy");
        let wanted = desired(&url, &second, &apps);
        let report = apply(sandbox, &wanted, Activation::Switch);
        let problems: Vec<_> = report.problems.iter().map(ToString::to_string).collect();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(
            problems[0],
            "scoop: busy: can't change to 2.0 while it runs; close busy.exe and run this again"
        );
        assert!(
            problems[1].starts_with("scoop: gone: the download failed"),
            "{problems:?}"
        );
        assert!(!problems[1].contains('\u{1b}'));
        let old = Some("1.0");
        assert_versions(
            sandbox,
            &[
                ("busy", old),
                ("gone", old),
                ("steady", old),
                ("fine", Some("2.0")),
            ],
        );

        drop(running);
        sandbox.offer("gone-2.0.exe");
        assert_done(sandbox, &wanted, Activation::Switch);
        let new = Some("2.0");
        assert_versions(sandbox, &[("busy", new), ("gone", new), ("steady", old)]);
    });
}

#[test]
fn zap_deletes_data_except_kept_and_an_app_moves_to_its_declared_bucket() {
    isolated(|sandbox| {
        for name in ["extra", "ember", "moved"] {
            sandbox.publish(&Manifest::new(name, "1.0"));
        }
        let rev = sandbox.commit("one");
        let url = sandbox.bucket_url();
        assert_done(
            sandbox,
            &desired(&url, &rev, &["extra", "ember"]),
            Activation::Switch,
        );
        write_save(sandbox, "extra");
        write_save(sandbox, "ember");
        sandbox.add_other_bucket("moved");
        let by_hand = SystemRunner.run(&sandbox.command(&["install", "other/moved", "-u"]));
        assert!(by_hand.unwrap().success());
        assert_eq!(sandbox.source("moved").as_deref(), Some("other"));
        write_save(sandbox, "moved");

        assert_done(
            sandbox,
            &desired(&url, &rev, &["moved"]),
            Activation::Switch,
        );
        assert_versions(sandbox, &[("extra", None), ("ember", None)]);
        assert!(!sandbox.root().join("persist/extra").exists());
        assert_eq!(
            read_save(sandbox, "persist/ember").as_deref(),
            Some("ember")
        );
        assert_eq!(sandbox.source("moved").as_deref(), Some("main"));
        assert_eq!(
            read_save(sandbox, "apps/moved/current").as_deref(),
            Some("moved")
        );
    });
}

#[test]
fn a_private_download_leaves_no_token_and_local_work_is_refused() {
    isolated(|sandbox| {
        sandbox.publish(&Manifest::new("secret", "1.0"));
        let rev = sandbox.commit("one");
        sandbox.publish(&Manifest::new("secret", "2.0"));
        let next = sandbox.commit("two");
        let url = sandbox.bucket_url();
        assert_done(
            sandbox,
            &desired(&url, &rev, &["secret"]),
            Activation::Switch,
        );
        assert_versions(sandbox, &[("secret", Some("1.0"))]);
        for folder in ["scoop", "scratch", "config", "cache"] {
            assert!(
                !contains(&sandbox.path(folder), sandbox::TOKEN),
                "token in {folder}"
            );
        }

        let wanted = desired(&url, &next, &["secret"]);
        let bucket = sandbox.root().join("buckets/main");
        let refused = |wanted: &Desired, reason: &str| {
            let report = apply(sandbox, wanted, Activation::Switch);
            assert!(report.done.is_empty());
            let error = report.into_result().unwrap_err().to_string();
            assert!(
                error.contains("bucket main") && error.contains(reason),
                "{error}"
            );
        };
        fs::write(bucket.join("bucket/mine.json"), "{}").unwrap();
        refused(&wanted, "local changes");
        sandbox.git(&bucket, &["add", "."]);
        sandbox.git(&bucket, &["commit", "-q", "-m", "mine"]);
        let mine = sandbox.git(&bucket, &["rev-parse", "HEAD"]);
        refused(&wanted, "not on its remote");
        assert_eq!(sandbox.git(&bucket, &["rev-parse", "HEAD"]), mine);
        sandbox.git(&bucket, &["reset", "-q", "--hard", &rev]);
        let mut elsewhere = wanted.clone();
        elsewhere.buckets[0].url = sandbox.other_url();
        refused(&elsewhere, "already added from");
        assert_versions(sandbox, &[("secret", Some("1.0"))]);
    });
}

#[test]
fn an_update_that_stopped_half_way_is_reported_then_undone_or_finished() {
    isolated(|sandbox| {
        let scripts = [("early", "pre_install"), ("late", "post_install")];
        for (name, _) in scripts {
            sandbox.publish(&Manifest::new(name, "1.0"));
        }
        let first = sandbox.commit("one");
        for (name, script) in scripts {
            sandbox.publish(&Manifest {
                fails: Some(script),
                ..Manifest::new(name, "2.0")
            });
        }
        let broken = sandbox.commit("two");
        for (name, _) in scripts {
            sandbox.publish(&Manifest::new(name, "3.0"));
        }
        let fixed = sandbox.commit("three");
        let url = sandbox.bucket_url();
        let at = |rev: &str| desired(&url, rev, &["early", "late"]);
        assert_done(sandbox, &at(&first), Activation::Switch);
        write_save(sandbox, "late");

        let fail = || {
            let report = apply(sandbox, &at(&broken), Activation::Switch);
            let names: Vec<_> = report.problems.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, ["early", "late"], "{:?}", report.problems);
        };
        fail();
        // Scoop repairs the old version here and says all is well.
        let repair = SystemRunner.run(&sandbox.command(&["install", "main/early", "-u"]));
        assert!(repair.unwrap().success());
        assert_versions(sandbox, &[("early", Some("1.0"))]);

        fail();
        assert_done(sandbox, &at(&first), Activation::Switch);
        assert_versions(sandbox, &[("early", Some("1.0")), ("late", Some("1.0"))]);
        assert!(sandbox.root().join("shims/late.exe").exists());

        fail();
        assert_done(sandbox, &at(&fixed), Activation::Switch);
        assert_versions(sandbox, &[("early", Some("3.0")), ("late", Some("3.0"))]);
        assert_eq!(
            read_save(sandbox, "apps/late/current").as_deref(),
            Some("late")
        );
    });
}

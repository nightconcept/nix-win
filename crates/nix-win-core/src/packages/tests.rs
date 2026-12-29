use std::cell::RefCell;
use std::path::Path;
use std::process::Command;

use nix_win_packages::{Cmd, Output, SystemRunner};
use serde_json::{Value, json};

use super::*;
use crate::plan::{Entry, Level};
use crate::run_lock::RunLock;

fn entry(kind: &str, value: Value) -> Entry {
    Entry {
        kind: kind.into(),
        level: Level::System,
        option: format!("{kind}.list"),
        needs_admin: false,
        value,
    }
}

fn scoop_settings(cleanup: &str, buckets: Value) -> Entry {
    let settings = json!({
        "cleanup": cleanup, "buckets": buckets, "keepData": [], "tokenFiles": {},
    });
    entry("scoop", json!({ "settings": settings }))
}

fn scoop_app(name: &str, hold: Option<bool>) -> Entry {
    entry("scoop", json!({ "app": { "name": name, "hold": hold } }))
}

fn home_package(name: &str, app: &str) -> Entry {
    entry("package", json!({ "name": name, "app": app }))
}

fn winget_settings(absent: &[&str]) -> Entry {
    let settings = json!({ "cleanup": "none", "absent": absent, "versionsFile": null });
    entry("winget", json!({ "settings": settings }))
}

fn winget_app(id: &str, source: &str, version: Option<&str>, self_updating: bool) -> Entry {
    let app =
        json!({ "id": id, "source": source, "version": version, "selfUpdating": self_updating });
    entry("winget", json!({ "app": app }))
}

fn npm_settings(file: Option<&Path>) -> Entry {
    let settings = json!({ "cleanup": "none", "versionsFile": file });
    entry("npm", json!({ "settings": settings }))
}

fn npm_app(name: &str, version: Option<&str>) -> Entry {
    entry(
        "npm",
        json!({ "app": { "name": name, "version": version } }),
    )
}

fn some_bucket(name: &str) -> Value {
    json!({ "name": name, "url": format!("https://h/{name}"), "rev": "0".repeat(40) })
}

fn wanted(entries: &[Entry]) -> Wanted {
    let (wanted, errors) = Wanted::of_entries(entries);
    assert_eq!(errors, [""; 0]);
    wanted
}

fn errors(entries: &[Entry]) -> Vec<String> {
    Wanted::of_entries(entries).1
}

#[test]
fn an_app_named_twice_or_by_two_routes_is_one_app() {
    let settings = scoop_settings("none", json!([some_bucket("main"), some_bucket("extras")]));
    let found = wanted(&[
        scoop_app("main/git", None),
        scoop_app("Main/Git", Some(true)),
        scoop_app("extras/vlc", None),
        settings.clone(),
        home_package("git", "main/git"),
        home_package("7zz", "main/7zip"),
        home_package("p7zip", "main/7zip"),
    ]);
    let apps = found.scoop.unwrap().apps;
    let apps: Vec<_> = apps.iter().map(|a| (a.name.as_str(), a.hold)).collect();
    assert_eq!(apps, [("git", Some(true)), ("vlc", None), ("7zip", None)]);

    let text = errors(&[
        settings,
        scoop_app("main/git", Some(true)),
        scoop_app("main/git", Some(false)),
        scoop_app("main/vlc", None),
        home_package("vlc", "extras/vlc"),
        scoop_app("jq", None),
        scoop_app("games/x", None),
        scoop_app("games/y", None),
    ])
    .join("\n");
    for part in [
        "main/git both with `hold = true` and with `hold = false`",
        "scoop.list has main/vlc, and package.list (vlc) has extras/vlc",
        "write it like main/jq",
        "scoop.buckets has no games, for games/x, games/y",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

#[test]
fn a_bucket_the_modules_refused_has_no_second_error() {
    let refused = json!([{ "name": "main", "url": null, "rev": null }]);
    let entries = [
        scoop_settings("none", refused),
        scoop_app("main/git", None),
        npm_settings(None),
    ];
    assert_eq!(errors(&entries), [""; 0]);
}

#[test]
fn a_token_file_has_a_host_and_a_full_path() {
    let with = |host: &str, file: &str| {
        let mut entry = scoop_settings("none", json!([]));
        entry.value["settings"]["tokenFiles"][host] = file.into();
        [entry]
    };
    let hosts = wanted(&with("forge.example:8443", "C:/Users/me/token")).private_hosts;
    assert_eq!(hosts[0].url_prefix, "https://forge.example:8443/");
    for (host, file) in [
        ("https://forge.example", "C:/token"),
        ("me@forge.example", "C:/token"),
        ("forge.example", "/nix/store/x-token"),
        ("forge.example", "~/token"),
        ("forge.example", "token"),
    ] {
        assert_eq!(errors(&with(host, file)).len(), 1, "{host} {file}");
    }
}

#[test]
fn a_version_is_needed_where_there_is_one() {
    let found = wanted(&[
        winget_settings(&["Microsoft.OneDrive"]),
        winget_app("A.Exact", "winget", Some("1.0"), false),
        winget_app("A.Exact", "winget", Some("1.0"), false),
        winget_app("A.Updates", "winget", Some("1.0"), true),
        winget_app("XPDDT99J9GKB5C", "msstore", None, false),
    ]);
    let winget = found.winget.unwrap();
    let packages: Vec<_> = winget
        .packages
        .iter()
        .map(|p| (p.id.as_str(), p.version.as_deref(), p.allow_downgrade))
        .collect();
    assert_eq!(
        packages,
        [
            ("A.Exact", Some("1.0"), true),
            ("A.Updates", Some("1.0"), false),
            ("XPDDT99J9GKB5C", None, true),
        ]
    );
    assert_eq!(winget.absent, ["Microsoft.OneDrive"]);

    let text = errors(&[
        winget_settings(&[]),
        winget_app("A.One", "winget", None, false),
        winget_app("A.Two", "winget", None, false),
        winget_app("a.two", "winget", None, true),
        npm_settings(Some(Path::new("C:/f/versions.json"))),
        npm_app("t3", None),
    ])
    .join("\n");
    for part in [
        "winget.packages: A.One, A.Two needs a locked version; set nix-win.versionsFile",
        "winget.list has a.two twice",
        "npm.packages: no version of t3 in C:/f/versions.json; `win-rebuild update-versions`",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.hooksPath=none"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// A PC in a temp folder: Scoop's folders, a bucket with `one` and `nodejs`, and programs that only answer.
struct Pc {
    temp: tempfile::TempDir,
    installed: Vec<(&'static str, &'static str)>,
    npm: Vec<&'static str>,
    /// The one app that Scoop can download and install, with a file of it.
    scoop_brings: Option<(&'static str, &'static str)>,
    /// The ids winget lists, or none when it fails.
    winget: Vec<&'static str>,
    ran: RefCell<Vec<String>>,
}

impl Runner for Pc {
    fn run(&self, cmd: &Cmd) -> std::io::Result<Output> {
        let program = cmd.program.file_name().unwrap().to_string_lossy();
        if program == "git.exe" {
            return SystemRunner.run(cmd);
        }
        let line = cmd.args.join(" ");
        self.ran.borrow_mut().push(format!("{program} {line}"));
        let answer = |code, text: String| Output {
            code,
            stdout: text.into_bytes(),
            stderr: Vec::new(),
        };
        if let Some((app, file)) = self.scoop_brings {
            if line.contains("'download'") {
                // The end is Scoop's hash of the address in the bucket.
                self.write(&format!("scoop/cache/{app}#2.0#323b4c9.zip"), "");
            } else if line.contains("'install'") {
                self.write(&format!("scoop/apps/{app}/current/{file}"), "");
            }
        }
        Ok(match program.as_ref() {
            "pwsh.exe" if self.scoop_brings.is_some() && line.contains("'download'") => {
                answer(0, String::new())
            }
            "pwsh.exe" if line.contains("'export'") => {
                let apps = self.installed.iter();
                let app = |(name, version): &(&str, &str)| json!({ "Name": name, "Version": version, "Source": "main", "Info": "" });
                let apps: Vec<_> = apps.map(app).collect();
                answer(0, json!({ "apps": apps }).to_string())
            }
            "pwsh.exe" if line.contains("Get-Process") => {
                answer(0, r"C:\Windows\explorer.exe".into())
            }
            "winget.exe" if line.contains("Lost.") => answer(1, "error offline".into()),
            "winget.exe" if line.contains("--versions") => {
                answer(0, "Version\n-------\n2.0\n1.0\n".into())
            }
            "winget.exe" if line.starts_with("export") && !self.winget.is_empty() => {
                let ids = self.winget.iter();
                let package = |id| json!({ "PackageIdentifier": id, "Version": "1.0" });
                let packages: Vec<_> = ids.map(package).collect();
                let source = json!({ "Packages": packages, "SourceDetails": { "Name": "winget" } });
                std::fs::write(&cmd.args[2], json!({ "Sources": [source] }).to_string())?;
                answer(0, String::new())
            }
            "winget.exe" if line.starts_with("list --details") => {
                let ids = self.winget.iter();
                let packages = ids.map(|id| format!("(1/9) App [{id}]\nVersion: 1.0\n"));
                answer(0, packages.collect())
            }
            "powershell.exe" => answer(
                0,
                "ARP\\User\\X64\\App\tApp\tC:\\App\t\t\t\nMSIX\\App_1_x64__a\tApp\t\t\t\t\n".into(),
            ),
            "winget.exe" if line.starts_with("list") && !self.winget.is_empty() => {
                answer(0x8A15_0014_u32 as i32, String::new())
            }
            "npm.cmd" if line.starts_with("ls") => {
                let packages = self.npm.iter();
                let packages =
                    packages.map(|name| (name.to_string(), json!({ "version": "1.0.0" })));
                let packages: serde_json::Map<_, _> = packages.collect();
                answer(0, json!({ "dependencies": packages }).to_string())
            }
            "npm.cmd" if line.contains("tagged") => answer(0, "\"next\"".into()),
            "npm.cmd" if line.starts_with("view") => answer(0, "\"2.0.0\"".into()),
            _ => answer(1, "error: not on this PC".into()),
        })
    }
}

impl Pc {
    fn new(installed: &[(&'static str, &'static str)]) -> Self {
        let pc = Self {
            temp: tempfile::tempdir().unwrap(),
            installed: installed.to_vec(),
            npm: vec!["t3", "since"],
            scoop_brings: None,
            winget: Vec::new(),
            ran: RefCell::default(),
        };
        pc.write("scoop/apps/scoop/current/bin/scoop.ps1", "");
        for (name, version) in installed {
            let folder = format!("scoop/apps/{name}/current");
            pc.write(&format!("{folder}/scoop-install.json"), "{}");
            let manifest = json!({ "version": version }).to_string();
            pc.write(
                &format!("scoop/apps/{name}/{version}/manifest.json"),
                &manifest,
            );
        }
        for name in ["one", "nodejs", "nodejs24"] {
            let manifest = json!({ "version": "2.0", "url": "https://h/x.zip" }).to_string();
            pc.write(&format!("bucket/bucket/{name}.json"), &manifest);
        }
        let app = json!({ "version": "2.0", "url": "https://h/x.zip", "depends": "one" });
        pc.write("bucket/bucket/app.json", &app.to_string());
        let bucket = pc.path("bucket");
        git(&bucket, &["init", "-q"]);
        git(&bucket, &["add", "."]);
        git(&bucket, &["commit", "-q", "-m", "one"]);
        pc
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn with_npm(self) -> Self {
        self.write("node/npm.cmd", "");
        self
    }

    fn scoop(&self, cleanup: &str, apps: &[&str]) -> Vec<Entry> {
        let bucket = self.path("bucket");
        let url = format!("file:///{}", bucket.display()).replace('\\', "/");
        let rev = git(&bucket, &["rev-parse", "HEAD"]);
        let bucket = json!([{ "name": "main", "url": url, "rev": rev }]);
        let mut entries = vec![scoop_settings(cleanup, bucket)];
        entries.extend(apps.iter().map(|app| scoop_app(app, None)));
        entries
    }

    fn with<T>(&self, work: impl FnOnce(&Packages) -> T) -> T {
        let var = |name: &str| match name {
            "USERPROFILE" => Some(self.path("home").display().to_string()),
            "SCOOP" => Some(self.path("scoop").display().to_string()),
            "PATH" => Some(self.path("node").display().to_string()),
            _ => None,
        };
        let cache = self.path("cache");
        let held = RunLock::new(&cache).hold(&|_| {}).unwrap();
        work(&Packages::new(&cache, self, &var, &held))
    }

    fn compare(&self, entries: &[Entry], goal: Goal) -> Changes {
        self.with(|packages| packages.compare(&wanted(entries), goal))
    }
}

fn problems(changes: &Changes) -> Vec<String> {
    changes.problems().map(ToString::to_string).collect()
}

#[test]
fn a_manager_that_cannot_be_read_does_not_stop_the_others() {
    let pc = Pc::new(&[("one", "1.0"), ("old", "1.0")]).with_npm();
    let mut entries = pc.scoop("zap", &["main/one"]);
    entries.push(winget_settings(&[]));
    entries.push(winget_app("A.App", "winget", Some("1.0"), false));
    entries.push(npm_settings(None));
    entries.push(npm_app("t3", Some("2.0.0")));
    let changes = pc.compare(&entries, Goal::Switch);
    let lines = changes.lines();
    assert!(
        lines[0].starts_with("scoop: add bucket main at "),
        "{lines:?}"
    );
    assert_eq!(
        lines[1..],
        [
            "scoop: update one 1.0 -> 2.0",
            "scoop: uninstall old, and delete its saved data",
            "npm: update t3 1.0.0 -> 2.0.0",
        ]
    );
    let told = ["winget: nothing is changed: winget export failed: error: not on this PC"];
    assert_eq!(problems(&changes), told);
    assert!(changes.has_changes());

    // Everything fails on this PC, and each app is named.
    let said = RefCell::new(Vec::new());
    let (record, failed) = pc.with(|packages| {
        packages.apply(&changes, &|step| said.borrow_mut().push(step.to_string()))
    });
    assert_eq!(record, AppRecord::default());
    let said = said.into_inner();
    assert!(
        said.contains(&"scoop: download one 2.0".to_string()),
        "{said:?}"
    );
    assert_eq!(said.last().unwrap(), "npm: update t3 1.0.0 -> 2.0.0");
    let failed: Vec<_> = failed.iter().map(ToString::to_string).collect();
    let error = failed.join("\n");
    for part in [told[0], "scoop: one: ", "scoop: old: ", "npm: t3: "] {
        assert!(error.contains(part), "{part} in {error}");
    }
}

#[test]
fn a_dry_run_reports_what_a_stopped_run_left_and_apply_undoes_it() {
    let pc = Pc::new(&[("one", "2.0")]);
    let config = r#"{"last_update":"2999-01-01T00:00:00Z"}"#;
    let left = json!({ "until": "2999-01-01T00:00:00Z", "before": "{\"proxy\":\"p\"}" });
    pc.write("home/.config/scoop/config.json", config);
    let backup = "home/.config/scoop/config.json.nix-win-backup";
    pc.write(backup, &left.to_string());
    let rev = git(&pc.path("bucket"), &["rev-parse", "HEAD"]);
    let buckets = pc.path("scoop/buckets");
    std::fs::create_dir_all(&buckets).unwrap();
    let from = format!("file:///{}", pc.path("bucket").display()).replace('\\', "/");
    git(&buckets, &["clone", "-q", &from, "main"]);
    assert_eq!(git(&buckets.join("main"), &["rev-parse", "HEAD"]), rev);

    let changes = pc.compare(&pc.scoop("none", &["main/one"]), Goal::Switch);
    assert_eq!(problems(&changes), [""; 0]);
    let lines = changes.lines();
    assert!(lines[0].contains("an earlier run was stopped"), "{lines:?}");
    assert_eq!(lines.len(), 1);
    assert!(!changes.has_changes());
    let read = |name: &str| std::fs::read_to_string(pc.path(name)).unwrap();
    assert_eq!(read("home/.config/scoop/config.json"), config);
    assert!(pc.path(backup).exists());

    let (record, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert_eq!(failed, []);
    assert_eq!(record, AppRecord::default());
    assert_eq!(read("home/.config/scoop/config.json"), r#"{"proxy":"p"}"#);
    assert!(!pc.path(backup).exists());
}

/// Each with its manager and what became of it.
fn record(apps: &[(&str, &str, &str)]) -> AppRecord {
    let mut record = json!({});
    for (manager, name, fate) in apps {
        record[manager][name] = (*fate).into();
    }
    serde_json::from_value(record).unwrap()
}

fn added(apps: &[(&str, &str)]) -> AppRecord {
    let apps: Vec<_> = apps.iter().map(|(m, name)| (*m, *name, "added")).collect();
    record(&apps)
}

#[test]
fn a_rollback_removes_only_what_nix_win_installed_since() {
    let mut pc = Pc::new(&[
        ("one", "2.0"),
        ("adopted", "1.0"),
        ("since", "1.0"),
        ("need", "1.0"),
        ("by-hand", "1.0"),
    ])
    .with_npm();
    pc.winget = vec!["A.Adopted", "A.Later", "A.ByHand", "A.Unwanted", "A.Beside"];
    let since = [
        added(&[("scoop", "one"), ("scoop", "since"), ("scoop", "need")]),
        // Declared by the older generation too: the user had removed it, and nix-win put it back.
        record(&[("winget", "a.kept", "new")]),
        record(&[
            ("winget", "a.later", "new"),
            // Kept before Windows' own lists were read.
            ("winget", "a.adopted", "added"),
            ("npm", "since", "added"),
            ("npm", "gone", "added"),
        ]),
        record(&[("winget", "a.beside", "addedBeside")]),
    ];
    let goal = Goal::Rollback { since: &since };
    let gone = [
        "scoop: uninstall need",
        "scoop: uninstall since",
        "winget: uninstall A.Later",
        "npm: uninstall since",
    ];

    // The strictest cleanup there is, and an app that has to be absent.
    let mut older = pc.scoop("zap", &["main/one"]);
    let mut settings = winget_settings(&["A.Unwanted"]);
    settings.value["settings"]["cleanup"] = "uninstall".into();
    older.extend([settings, winget_app("A.Kept", "msstore", None, false)]);
    let mut settings = npm_settings(None);
    settings.value["settings"]["cleanup"] = "uninstall".into();
    older.extend([settings, npm_app("kept", Some("2.0.0"))]);
    let changes = pc.compare(&older, goal);
    let removals = |changes: &Changes| {
        let mut lines = changes.lines();
        lines.retain(|line| line.contains("uninstall") || line.contains("delete"));
        lines
    };
    assert_eq!(removals(&changes), gone);
    assert_eq!(problems(&changes), [""; 0]);

    // Older generations that enable no manager, or none of what is there.
    let mut all = gone.to_vec();
    all.insert(1, "scoop: uninstall one");
    let changes = pc.compare(&[], goal);
    assert_eq!(removals(&changes), all);
    let mut others = changes.lines();
    others.retain(|line| !all.contains(&line.as_str()));
    assert_eq!(others.len(), 2, "{others:?}");
    assert!(others[0].starts_with("winget: leave A.Adopted: a run that was to change it"));
    assert!(others[1].starts_with("winget: leave A.Beside: it was installed beside"));
    assert_eq!(problems(&changes), [""; 0]);
    let changes = pc.compare(&[], Goal::Rollback { since: &[] });
    assert_eq!(changes.lines(), [""; 0]);
    let changes = pc.compare(&older, Goal::Rollback { since: &[] });
    assert_eq!(removals(&changes), [""; 0]);
}

#[test]
fn an_app_that_a_killed_run_may_have_installed_stays_and_is_named() {
    let mut before = Pc::new(&[]).with_npm();
    before.winget = vec!["A.Other"];
    before.npm = vec!["other"];
    let mut entries = before.scoop("none", &["main/app"]);
    entries.extend([
        winget_settings(&[]),
        winget_app("A.New", "winget", Some("2.0"), false),
        npm_settings(None),
        npm_app("t3", Some("1.0.0")),
    ]);
    let killed = before.compare(&entries, Goal::Switch).expected();
    let killed = serde_json::from_value(serde_json::to_value(&killed).unwrap()).unwrap();

    let mut after = Pc::new(&[("app", "2.0"), ("one", "2.0")]).with_npm();
    after.winget = vec!["A.Other", "A.New"];
    after.npm = vec!["other", "t3"];
    let since = [killed];
    let lines = after.compare(&[], Goal::Rollback { since: &since }).lines();
    assert_eq!(lines.len(), 4, "{lines:?}");
    for (line, app) in lines.iter().zip([
        "scoop: leave app",
        "scoop: leave one",
        "winget: leave A.New",
        "npm: leave t3",
    ]) {
        assert!(
            line.starts_with(app) && line.contains("was stopped"),
            "{line}"
        );
    }
}

#[test]
fn npm_packages_go_before_the_node_that_brought_npm() {
    let pc = Pc::new(&[("nodejs", "2.0")]);
    pc.write("scoop/apps/nodejs/current/npm.cmd", "");
    let since = [added(&[("scoop", "nodejs"), ("npm", "since")])];
    let changes = pc.compare(&[], Goal::Rollback { since: &since });
    let said = RefCell::new(Vec::new());
    let say = |step: &str| said.borrow_mut().push(step.to_string());
    let _ = pc.with(|packages| packages.apply(&changes, &say));
    assert_eq!(
        said.into_inner(),
        ["npm: uninstall since", "scoop: uninstall nodejs"]
    );
}

#[test]
fn npm_can_come_with_the_same_switch() {
    for node in ["nodejs", "nodejs24"] {
        npm_comes_with(node);
    }
}

fn npm_comes_with(node: &'static str) {
    let mut pc = Pc::new(&[]);
    pc.scoop_brings = Some((node, "npm.cmd"));
    let npm = [npm_settings(None), npm_app("t3", Some("2.0.0"))];
    let with_node = [pc.scoop("none", &[&format!("main/{node}")]), npm.to_vec()].concat();
    let changes = pc.compare(&with_node, Goal::Switch);
    assert_eq!(problems(&changes), [""; 0]);
    let lines = changes.lines();
    let last = lines.last().unwrap();
    assert!(last.ends_with("until Scoop has installed Node; then it will have t3 2.0.0"));

    assert_eq!(
        changes.expected(),
        record(&[("scoop", node, "maybeAdded"), ("npm", "t3", "unread")])
    );
    let (record, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert!(!failed.is_empty());
    // It turns out that t3 was there already.
    assert_eq!(record, added(&[("scoop", node)]));
    let ran = pc.ran.borrow();
    let installs = ran
        .iter()
        .filter(|line| line.starts_with("npm.cmd install"));
    assert_eq!(
        installs.collect::<Vec<_>>(),
        ["npm.cmd install -g t3@2.0.0 --no-fund --no-audit"]
    );
    drop(ran);

    let changes = Pc::new(&[]).compare(&npm, Goal::Switch);
    assert_eq!(changes.lines(), [""; 0]);
    assert!(problems(&changes)[0].contains("npm isn't on this PC"));
}

#[test]
fn an_app_that_is_only_found_during_the_run_stays_until_the_next_one_lists_it() {
    let mut pc = Pc::new(&[]);
    pc.scoop_brings = Some(("nodejs", "npm.cmd"));
    let node = pc.scoop("none", &["main/nodejs"]);
    let mut settings = npm_settings(None);
    settings.value["settings"]["cleanup"] = "uninstall".into();
    let cleaned = [node.clone(), vec![settings, npm_app("t3", Some("1.0.0"))]].concat();
    let since = [added(&[("npm", "since")])];
    for (entries, goal) in [
        (&cleaned, Goal::Switch),
        (&node, Goal::Rollback { since: &since }),
    ] {
        let _ = std::fs::remove_dir_all(pc.path("scoop/apps/nodejs"));
        pc.ran.borrow_mut().clear();
        let changes = pc.compare(entries, goal);
        assert!(!changes.lines().concat().contains("since"));
        let (_, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
        assert!(!pc.ran.borrow().concat().contains("uninstall"));
        let failed: Vec<_> = failed.iter().map(ToString::to_string).collect();
        let left = |line: &String| line.starts_with("npm: since: it stays");
        assert!(failed.iter().any(left), "{failed:?}");

        let next = pc.compare(entries, goal).lines();
        assert!(next.contains(&"npm: uninstall since".into()), "{next:?}");
    }
}

#[test]
fn an_npm_that_is_not_here_yet_is_unknown_and_not_empty() {
    let pc = Pc::new(&[]);
    let mut settings = npm_settings(None);
    settings.value["settings"]["cleanup"] = "uninstall".into();
    let npm = [settings, npm_app("t3", Some("2.0.0"))];
    let lines = |apps: &[&str]| {
        let entries = [pc.scoop("none", apps), npm.to_vec()].concat();
        let changes = pc.compare(&entries, Goal::Switch);
        let mut lines = changes.lines();
        lines.retain(|line| line.starts_with("npm"));
        (lines, problems(&changes))
    };
    let (told, none) = lines(&["main/nodejs"]);
    assert_eq!(none, [""; 0]);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("unknown until Scoop has installed Node"));
    assert!(
        told[0].contains("t3") && told[0].contains("remove"),
        "{told:?}"
    );

    // Node is declared, but the bucket doesn't have it.
    let (told, problems) = lines(&["main/nodejs-lts"]);
    assert_eq!(told, [""; 0]);
    assert!(problems.concat().contains("npm isn't on this PC"));
}

#[test]
fn an_app_that_updates_itself_needs_a_version_too() {
    let text = errors(&[
        winget_settings(&[]),
        winget_app("A.New", "winget", None, true),
        winget_app("XPDDT99J9GKB5C", "msstore", None, true),
    ])
    .join("\n");
    assert!(
        text.contains("winget.packages: A.New needs a locked version"),
        "{text}"
    );
}

fn evaluated(entries: &[Entry]) -> Value {
    json!({ "entries": entries, "errors": ["home.packages has x"] })
}

#[test]
fn new_versions_are_written_in_order_and_unread_ones_stay() {
    let pc = Pc::new(&[]).with_npm();
    let file = pc.path("flake/host/versions.json");
    let before =
        r#"{"winget":{"Lost.App":"0.1","B.App":"1.0","Other.Host":"3"},"npm":{"t3":"2.0.0"}}"#;
    pc.write("flake/host/versions.json", before);
    let entries = [
        winget_settings(&["A.Bad"]),
        winget_app("Lost.App", "winget", Some("0.1"), false),
        winget_app("B.App", "winget", Some("1.0"), true),
        winget_app("A.New", "winget", None, false),
        winget_app("XPDDT99J9GKB5C", "msstore", None, false),
        npm_settings(Some(&file)),
        npm_app("t3", Some("2.0.0")),
        npm_app("tagged", None),
    ];
    let update = |entries: &[Entry]| {
        let flake = pc.path("flake");
        pc.with(|packages| packages.update_versions(&evaluated(entries), &flake))
    };
    let updated = update(&entries).unwrap();
    assert_eq!(
        updated.text,
        format!(
            "winget: A.New 2.0, new here\nwinget: B.App 1.0 -> 2.0\nWrote {}\n",
            file.display().to_string().replace('/', "\\")
        )
    );
    let failed: Vec<_> = updated.problems.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(failed, ["Lost.App", "tagged"]);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        "{\n  \"npm\": {\n    \"t3\": \"2.0.0\"\n  },\n  \"winget\": {\n    \"A.New\": \"2.0\",\n    \
         \"B.App\": \"2.0\",\n    \"Lost.App\": \"0.1\",\n    \"Other.Host\": \"3\"\n  }\n}\n"
    );
    assert_eq!(
        std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
        1
    );
    assert!(!pc.ran.borrow().iter().any(|line| line.contains("install")));

    // As an editor on Windows can save it, and as the build reads it.
    let edited = format!("\u{feff}{}", text.replace('\n', "\r\n"));
    std::fs::write(&file, &edited).unwrap();
    assert_eq!(update(&entries).unwrap().text, "No version moved\n");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), edited);
}

#[test]
fn a_versions_file_that_cannot_be_written_is_refused_before_anything_is_asked() {
    let pc = Pc::new(&[]).with_npm();
    pc.write("flake/versions.json", "{}");
    let update = |file: Option<PathBuf>| {
        let entries = [npm_settings(file.as_deref()), npm_app("t3", None)];
        let flake = pc.path("flake");
        let updated = pc.with(|packages| packages.update_versions(&evaluated(&entries), &flake));
        format!("{:#}", updated.unwrap_err())
    };
    let set_read_only = |on| {
        let path = pc.path("flake/versions.json");
        let mut permissions = path.metadata().unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(on);
        std::fs::set_permissions(path, permissions).unwrap();
    };
    assert!(update(None).contains("set nix-win.versionsFile"));
    assert!(update(Some(pc.path("versions.json"))).contains("outside the flake"));
    assert!(update(Some(pc.path("flake/../versions.json"))).contains("outside the flake"));
    assert!(update(Some(pc.path("flake/none/versions.json"))).contains("failed to find"));
    set_read_only(true);
    assert!(update(Some(pc.path("flake/versions.json"))).contains("read-only"));
    set_read_only(false);
    pc.write("flake/versions.json", "[]");
    assert!(update(Some(pc.path("flake/versions.json"))).contains("isn't a list of versions"));
    assert!(pc.ran.borrow().is_empty());

    let nothing = pc.with(|p| p.update_versions(&evaluated(&[]), &pc.path("flake")));
    assert!(
        nothing
            .unwrap_err()
            .to_string()
            .contains("neither winget nor npm")
    );
}

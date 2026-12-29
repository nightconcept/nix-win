use std::cell::{Cell, RefCell};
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
    /// The one app that Scoop can install.
    scoop_brings: Option<&'static str>,
    /// The ids winget lists, or none when it fails.
    winget: Vec<&'static str>,
    /// Scoop does what it is asked, and each of its Nodes has packages of its own.
    works: bool,
    /// Something happens when this many commands have run that change the PC.
    event: RefCell<Option<(usize, Event)>>,
    changing: Cell<usize>,
    ran: RefCell<Vec<String>>,
    last_npm: RefCell<Option<Cmd>>,
    /// The folder that only a trial changes, and variables that point elsewhere.
    trial: Option<PathBuf>,
    vars: Vec<(&'static str, PathBuf)>,
}

type Event = Box<dyn FnOnce(&Pc)>;

impl Runner for Pc {
    fn run(&self, cmd: &Cmd) -> std::io::Result<Output> {
        let program = cmd.program.file_name().unwrap().to_string_lossy();
        if program == "git.exe" {
            return SystemRunner.run(cmd);
        }
        let line = cmd.args.join(" ");
        self.ran.borrow_mut().push(format!("{program} {line}"));
        if program == "npm.cmd" {
            self.last_npm.replace(Some(cmd.clone()));
            self.assert_has_its_node(cmd);
        }
        let answer = |code, text: String| Output {
            code,
            stdout: text.into_bytes(),
            stderr: Vec::new(),
        };
        if self.works
            && let Some(done) = self.work(cmd, &line)
        {
            return done;
        }
        if let Some(app) = self.scoop_brings {
            if line.contains("'download'") {
                // The end is Scoop's hash of the address in the bucket.
                self.write(&format!("scoop/cache/{app}#2.0#323b4c9.zip"), "");
            } else if line.contains("'install'") {
                for (file, text) in [
                    ("npm.cmd", ""),
                    ("node.exe", ""),
                    ("scoop-manifest.json", r#"{"version":"2.0"}"#),
                    ("scoop-install.json", "{}"),
                ] {
                    self.write(&format!("scoop/apps/{app}/current/{file}"), text);
                }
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
            "npm.cmd" if line.starts_with("prefix") => {
                if self.path("no prefix").exists() {
                    return Ok(answer(1, String::new()));
                }
                let set = std::fs::read_to_string(self.path("prefix"));
                let folder = self.path(set.as_deref().unwrap_or("global"));
                answer(0, folder.display().to_string())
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
            works: false,
            event: RefCell::default(),
            changing: Cell::default(),
            ran: RefCell::default(),
            last_npm: RefCell::default(),
            trial: None,
            vars: Vec::new(),
        };
        pc.write("scoop/apps/scoop/current/bin/scoop.ps1", "");
        for (name, version) in installed {
            // As an older Scoop names them.
            let manifest = json!({ "version": version }).to_string();
            for version in [version, "current"] {
                let folder = format!("scoop/apps/{name}/{version}");
                pc.write(&format!("{folder}/install.json"), "{}");
                pc.write(&format!("{folder}/manifest.json"), &manifest);
            }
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

    /// A PC whose Scoop works, with these Nodes, each with its npm packages at 1.0.0.
    fn with_nodes(nodes: &[(&'static str, &[&str])]) -> Self {
        let mut pc = Self::new(&[]);
        pc.works = true;
        for (node, packages) in nodes {
            pc.put_node(node);
            for package in *packages {
                pc.put_package(node, package, "1.0.0");
            }
        }
        pc
    }

    fn put_node(&self, node: &str) {
        let folder = format!("scoop/apps/{node}/current");
        for file in ["2.0/manifest.json", "current/scoop-manifest.json"] {
            let manifest = r#"{"version":"2.0"}"#;
            self.write(&format!("scoop/apps/{node}/{file}"), manifest);
        }
        self.write(
            &format!("{folder}/scoop-install.json"),
            r#"{"bucket":"main"}"#,
        );
        for file in ["npm.cmd", "node.exe"] {
            self.write(&format!("{folder}/{file}"), "");
        }
        self.put_package(node, "npm", "12.0.0");
    }

    /// Its npm runs. The file `half` says what else there is: a record, for the version before, or none.
    fn put_half_a_node(&self, node: &str) {
        self.put_node(node);
        let folder = format!("scoop/apps/{node}/current");
        if std::fs::read_to_string(self.path("half")).unwrap() == "older" {
            let file = format!("{folder}/scoop-manifest.json");
            self.write(&file, r#"{"version":"1.0"}"#);
        } else {
            for file in ["scoop-install.json", "scoop-manifest.json"] {
                std::fs::remove_file(self.path(&format!("{folder}/{file}"))).unwrap();
            }
        }
    }

    /// The scripts of a package run the first `node` in the Path.
    fn assert_has_its_node(&self, cmd: &Cmd) {
        let path = cmd.env.iter().find(|(name, _)| name == "PATH");
        let path = path.and_then(|(_, path)| path.clone()).unwrap_or_default();
        let first = std::env::split_paths(&path).find(|folder| folder.join("node.exe").exists());
        let mut own = cmd.program.parent().unwrap().to_path_buf();
        // An npm that updated itself.
        if own.ends_with("bin") {
            own.pop();
        }
        assert_eq!(
            first,
            Some(own),
            "{:?} {:?} in {path}",
            cmd.program,
            cmd.args
        );
        let terminal = self.vars.iter().find(|(name, _)| *name == "PATH");
        let terminal = terminal.map_or_else(|| self.path("node"), |(_, path)| path.clone());
        assert!(
            path.ends_with(&format!(";{}", terminal.display())),
            "{path}"
        );
    }

    fn put_package(&self, node: &str, name: &str, version: &str) {
        let folder = format!("scoop/persist/{node}/bin/node_modules/{name}");
        self.write(&format!("{folder}/version"), version);
    }

    fn packages_of(&self, node: &str) -> Vec<String> {
        let folder = self.path(&format!("scoop/persist/{node}/bin"));
        let mut packages = Vec::new();
        for name in ["t3", "since", "vim", "@a/b", "npm"] {
            let version = folder.join("node_modules").join(name).join("version");
            if let Ok(version) = std::fs::read_to_string(version) {
                packages.push(format!("{name} {version}"));
            }
        }
        packages
    }

    /// The commands of Scoop and of the npm of its Nodes that a switch uses.
    fn work(&self, cmd: &Cmd, line: &str) -> Option<std::io::Result<Output>> {
        let ok = |text: String| {
            Some(Ok(Output {
                code: 0,
                stdout: text.into_bytes(),
                stderr: Vec::new(),
            }))
        };
        let words: Vec<&str> = match line.contains("scoop.ps1'") {
            true => line.split('\'').skip(3).step_by(2).collect(),
            false => cmd.args.iter().map(String::as_str).collect(),
        };
        let node = match cmd.program.strip_prefix(self.path("scoop/apps")) {
            Ok(program) => program.iter().next(),
            Err(_) => cmd.program.parent().and_then(Path::file_name),
        };
        let node = node.and_then(|node| node.to_str());
        if ["download", "install", "uninstall"].contains(words.first()?) {
            let count = self.changing.get() + 1;
            self.changing.set(count);
            let is_due = |event: &mut (usize, Event)| event.0 < count;
            let due = self.event.borrow_mut().take_if(is_due);
            if let Some((_, event)) = due {
                event(self);
            }
        }
        match (node, &words[..]) {
            (None, ["export"]) => {
                let apps = std::fs::read_dir(self.path("scoop/apps")).unwrap();
                let names = apps.map(|app| app.unwrap().file_name().into_string().unwrap());
                let apps = names.filter(|name| name != "scoop");
                let app = |name: String| {
                    let folder = self.path(&format!("scoop/apps/{name}/current"));
                    let manifest = std::fs::read(folder.join("scoop-manifest.json"));
                    let manifest: Option<Value> = manifest
                        .ok()
                        .map(|text| serde_json::from_slice(&text).unwrap());
                    let version = manifest.map(|manifest| manifest["version"].clone());
                    let is_whole = folder.join("scoop-install.json").exists();
                    let info = if is_whole { "" } else { "Install failed" };
                    json!({ "Name": name, "Version": version, "Source": "main", "Info": info })
                };
                let apps: Vec<_> = apps.map(app).collect();
                ok(json!({ "apps": apps }).to_string())
            }
            (None, ["download", app, ..]) => {
                let app = app.trim_start_matches("main/");
                self.write(&format!("scoop/cache/{app}#2.0#323b4c9.zip"), "");
                ok(String::new())
            }
            (None, ["install", ..]) if self.path("broken").exists() => None,
            (None, ["install", app, ..]) if self.path("half").exists() => {
                self.put_half_a_node(app.trim_start_matches("main/"));
                ok("ERROR broken script".into())
            }
            (None, ["install", app, ..]) => {
                self.put_node(app.trim_start_matches("main/"));
                ok(String::new())
            }
            (None, ["uninstall", app, purge @ ..]) => {
                std::fs::remove_dir_all(self.path(&format!("scoop/apps/{app}"))).unwrap();
                if !purge.is_empty() {
                    std::fs::remove_dir_all(self.path(&format!("scoop/persist/{app}"))).unwrap();
                }
                ok(String::new())
            }
            (Some(node), ["ls", ..]) => {
                let packages = self.packages_of(node);
                let packages = packages.iter().map(|package| {
                    let (name, version) = package.split_once(' ').unwrap();
                    (name.to_string(), json!({ "version": version }))
                });
                let packages: serde_json::Map<_, _> = packages.collect();
                ok(json!({ "dependencies": packages }).to_string())
            }
            (Some(_), ["prefix", ..]) if self.path("no prefix").exists() => Some(Ok(Output {
                code: 1,
                stdout: Vec::new(),
                stderr: b"npm error broken".to_vec(),
            })),
            (Some(node), ["prefix", ..]) => {
                let folder = self.path(&format!("scoop/persist/{node}/bin"));
                ok(folder.display().to_string())
            }
            (Some(node), ["install", _, package, ..]) => {
                let (name, version) = package.rsplit_once('@').unwrap();
                self.put_package(node, name, version);
                ok(String::new())
            }
            (Some(node), ["uninstall", _, name, ..]) => {
                let folder = format!("scoop/persist/{node}/bin/node_modules/{name}");
                std::fs::remove_dir_all(self.path(&folder)).unwrap();
                ok(String::new())
            }
            _ => None,
        }
    }

    /// The same record, of an npm with this global folder.
    fn npm_in(&self, folder: &str, record: AppRecord) -> AppRecord {
        let folder = self.with(|packages| packages.known_again(&self.path(folder)));
        let mut record = self.scoop_here(record);
        record.note_folder(Manager::Npm, &folder);
        record
    }

    /// The same record, of the Scoop in use.
    fn scoop_here(&self, mut record: AppRecord) -> AppRecord {
        let root = self.with(|packages| packages.known_root()).unwrap();
        record.note_folder(Manager::Scoop, &root);
        record
    }

    /// What a switch or a rollback says and then does: its lines, its record, and its problems.
    fn run_all(&self, entries: &[Entry], goal: Goal) -> (Vec<String>, AppRecord, Vec<String>) {
        let changes = self.compare(entries, goal);
        assert_eq!(problems(&changes), [""; 0]);
        let (record, failed) = self.with(|packages| packages.apply(&changes, &|_| {}));
        let failed = failed.iter().map(ToString::to_string).collect();
        (changes.lines(), record, failed)
    }

    fn with_npm(self) -> Self {
        for file in ["npm.cmd", "node.exe"] {
            self.write(&format!("node/{file}"), "");
        }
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
        let var = |name: &str| {
            let own = self.vars.iter().find(|(own, _)| *own == name);
            let path = match name {
                _ if own.is_some() => own?.1.clone(),
                "USERPROFILE" => self.path("home"),
                "SCOOP" => self.path("scoop"),
                "PATH" => self.path("node"),
                _ => return None,
            };
            Some(path.display().to_string())
        };
        let cache = self.path("cache");
        let held = RunLock::new(&cache).hold(&|_| {}).unwrap();
        work(&Packages::new(&cache, self, &var, &held).only_in(self.trial.clone()))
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

#[test]
fn an_older_version_does_not_tell_what_a_damaged_app_needs() {
    // With the record of a newer Scoop, `manifest.json` is a file of the app itself.
    for (file, text) in [("manifest.json", "{"), ("scoop-install.json", "{}")] {
        let pc = Pc::new(&[("one", "2.0"), ("old", "1.0"), ("theirs", "1.0")]);
        pc.write(&format!("scoop/apps/one/current/{file}"), text);
        let changes = pc.compare(&pc.scoop("zap", &["main/one"]), Goal::Switch);
        let lines = changes.lines().join("\n");
        assert!(!lines.contains("uninstall"), "{lines}");
        let told = problems(&changes).join("\n");
        assert!(told.contains("unknown what one needs"), "{told}");

        let copy = r"copy `buckets\main\bucket\one.json` to `apps\one\current\scoop-manifest.json`";
        assert!(told.contains(copy), "{told}");
        let manifest = std::fs::read_to_string(pc.path("bucket/bucket/one.json")).unwrap();
        pc.write("scoop/apps/one/current/scoop-manifest.json", &manifest);
        let changes = pc.compare(&pc.scoop("zap", &["main/one"]), Goal::Switch);
        assert_eq!(problems(&changes), [""; 0]);
        let lines = changes.lines().join("\n");
        assert!(lines.contains("uninstall old, and delete"), "{lines}");
    }
}

/// What a trial says it doesn't change, once it was told to do everything.
fn refused(pc: &Pc, entries: &[Entry]) -> String {
    pc.ran.borrow_mut().clear();
    let changes = pc.compare(entries, Goal::Switch);
    assert!(changes.has_changes());
    let (_, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
    let ran = pc.ran.borrow().join("\n");
    for change in [
        ".cmd install",
        ".exe install",
        "uninstall -",
        "'install'",
        "'download'",
    ] {
        assert!(!ran.contains(change), "{ran}");
    }
    let failed: Vec<_> = failed.iter().map(ToString::to_string).collect();
    failed.join("\n")
}

#[test]
fn a_trial_runs_npm_only_with_a_global_folder_inside_its_own() {
    let mut pc = Pc::new(&[]).with_npm();
    let npm = [npm_settings(None), npm_app("t3", Some("2.0.0"))];
    pc.trial = Some(pc.path("node"));
    let why = format!("isn't in that folder: {}", pc.path("global").display());
    let said = refused(&pc, &npm);
    assert!(said.contains(&why), "{said}");

    // npm itself is outside.
    pc.trial = Some(pc.path("global"));
    let why = format!("isn't in that folder: {}", pc.path("node").display());
    let said = refused(&pc, &npm);
    assert!(said.contains(&why), "{said}");

    pc.trial = Some(pc.temp.path().to_path_buf());
    let changes = pc.compare(&npm, Goal::Switch);
    pc.with(|packages| packages.apply(&changes, &|_| {}));
    let global = pc.path("global").display().to_string();
    let cache = pc
        .path("cache")
        .join("packages")
        .join("npm-cache")
        .display()
        .to_string();
    for (name, value) in [("npm_config_prefix", global), ("npm_config_cache", cache)] {
        let env = pc.last_npm.borrow().as_ref().unwrap().env.clone();
        assert!(env.contains(&(name.into(), Some(value))), "{env:?}");
    }
}

#[test]
fn a_trial_changes_a_scoop_only_when_all_of_it_is_inside() {
    let outside = tempfile::tempdir().unwrap();
    let leaks = "scoop: NIX_WIN_CACHE doesn't hold back";
    let trial = || {
        let mut pc = Pc::with_nodes(&[]);
        pc.trial = Some(pc.temp.path().to_path_buf());
        pc.vars = vec![("SCOOP_GLOBAL", pc.path("global"))];
        pc
    };
    let pc = trial();
    let (told, _, failed) = pc.run_all(&pc.scoop("none", &["main/one"]), Goal::Switch);
    assert_eq!(failed, [""; 0]);
    assert!(told.last().unwrap().starts_with(leaks), "{told:?}");

    let elsewhere = outside.path().join("of the PC");
    for name in ["SCOOP_GLOBAL", "SCOOP_CACHE", "XDG_CONFIG_HOME"] {
        let mut pc = trial();
        pc.vars.insert(0, (name, elsewhere.clone()));
        let entries = pc.scoop("none", &["main/one"]);
        let said = refused(&pc, &entries);
        let why = format!("isn't in that folder: {}", elsewhere.display());
        assert!(said.contains(&why), "{name}: {said}");
        let told = pc.compare(&entries, Goal::Switch).lines();
        assert!(!told.concat().contains(leaks), "{told:?}");
    }

    // The root alone, and then only a part of it that is a link.
    let mut pc = trial();
    let cache = pc.path("cache");
    pc.trial = Some(cache.clone());
    for name in ["SCOOP_GLOBAL", "SCOOP_CACHE", "XDG_CONFIG_HOME"] {
        pc.vars.insert(0, (name, cache.join(name)));
    }
    let said = refused(&pc, &pc.scoop("none", &["main/one"]));
    let why = format!("isn't in that folder: {}", pc.path("scoop").display());
    assert!(said.contains(&why), "{said}");

    let pc = trial();
    let persist = pc.path("scoop").join("persist");
    let mut mklink = Command::new("cmd");
    mklink.args(["/d", "/c", "mklink", "/J"]);
    mklink.args([persist.as_path(), outside.path()]);
    assert!(mklink.output().unwrap().status.success());
    let said = refused(&pc, &pc.scoop("none", &["main/one"]));
    let why = format!("isn't in that folder: {}", persist.display());
    assert!(said.contains(&why), "{said}");
}

#[test]
fn a_trial_leaves_winget_and_a_scoop_of_the_pc_as_they_are() {
    let mut pc = Pc::new(&[]);
    pc.winget = vec!["Some.App"];
    pc.trial = Some(pc.temp.path().to_path_buf());
    let entries = [
        winget_settings(&["Some.App"]),
        winget_app("Another.App", "winget", Some("1.0"), false),
    ];
    let said = refused(&pc, &entries);
    assert!(
        said.contains("winget: nothing is changed: NIX_WIN_CACHE is set"),
        "{said}"
    );

    // Not even what a stopped run left there, unless it is in the trial's folder.
    let config = "home/.config/scoop/config.json";
    let backup = "home/.config/scoop/config.json.nix-win-backup";
    let left = json!({ "until": "2999-01-01T00:00:00Z", "before": "{}" });
    pc.write(config, r#"{"last_update":"2999-01-01T00:00:00Z"}"#);
    pc.write(backup, &left.to_string());
    pc.with(|packages| packages.clean_up()).unwrap();
    assert!(pc.path(backup).exists());
    pc.vars = vec![("SCOOP_GLOBAL", pc.path("global"))];
    pc.with(|packages| packages.clean_up()).unwrap();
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
    let since = since.map(|record| pc.npm_in("global", record));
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
fn a_winget_app_that_a_cleanup_removed_is_named_unless_it_is_there_again() {
    let mut pc = Pc::new(&[]);
    pc.winget = vec!["A.Other"];
    // Whether the later install of it worked isn't known.
    let since = ["removed", "unread"].map(|fate| record(&[("winget", "A.Lost", fate)]));
    let lines = |pc: &Pc| pc.compare(&[], Goal::Rollback { since: &since }).lines();
    let told = lines(&pc);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("winget: A.Lost was there, and nix-win uninstalled it since"));
    pc.winget.push("A.Lost");
    assert_eq!(lines(&pc), [""; 0]);
}

#[test]
fn a_rollback_removes_only_from_the_scoop_of_the_record() {
    let mut pc = Pc::new(&[("one", "2.0"), ("Two", "1.0")]);
    let since = added(&[("scoop", "one"), ("scoop", "Two")]);
    let known = [pc.scoop_here(since.clone())];
    let changes = pc.compare(&[], Goal::Rollback { since: &known });
    assert_eq!(
        changes.lines(),
        ["scoop: uninstall one", "scoop: uninstall Two"]
    );
    let told = pc.compare(&[], Goal::Rollback { since: &[since] }).lines();
    let why = "it is unknown in which Scoop nix-win installed it";
    let leave = ["one", "Two"].map(|app| format!("scoop: leave {app}: {why}"));
    assert_eq!(told, leave);

    // The same apps by hand in another Scoop, which is used from now on.
    for (app, version) in pc.installed.clone() {
        for file in ["install.json", "manifest.json"] {
            let text =
                std::fs::read_to_string(pc.path(&format!("scoop/apps/{app}/current/{file}")));
            pc.write(&format!("other/apps/{app}/current/{file}"), &text.unwrap());
            assert!(!version.is_empty());
        }
    }
    pc.write("other/apps/scoop/current/bin/scoop.ps1", "");
    pc.vars = vec![("SCOOP", pc.path("other"))];
    let (_, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert!(
        failed[0].message.contains("Scoop isn't in the folder"),
        "{failed:?}"
    );
    assert!(!pc.ran.borrow().concat().contains("'uninstall'"));
    let lines = |pc: &Pc| pc.compare(&[], Goal::Rollback { since: &known }).lines();
    let told = lines(&pc);
    assert_eq!(told.len(), 2, "{told:?}");
    for (line, app) in told.iter().zip(["one", "Two"]) {
        let start = format!("scoop: leave {app}: nix-win installed it in ");
        assert!(line.starts_with(&start), "{line}");
        assert!(line.ends_with("scoop, and not here"), "{line}");
    }

    // They are named also when the other one doesn't have them, as long as they are there.
    pc.installed.clear();
    std::fs::remove_dir_all(pc.path("other/apps/one")).unwrap();
    std::fs::remove_dir_all(pc.path("other/apps/Two")).unwrap();
    std::fs::remove_dir_all(pc.path("scoop/apps/one")).unwrap();
    let told = lines(&pc);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("scoop: leave Two: nix-win installed it in "));
    assert!(told[0].ends_with("isn't the Scoop in use now"), "{told:?}");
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
    for file in ["npm.cmd", "node.exe"] {
        pc.write(&format!("scoop/apps/nodejs/current/{file}"), "");
    }
    let since = [pc.npm_in("global", added(&[("scoop", "nodejs"), ("npm", "since")]))];
    let changes = pc.compare(&[], Goal::Rollback { since: &since });
    let said = RefCell::new(Vec::new());
    let say = |step: &str| said.borrow_mut().push(step.to_string());
    let _ = pc.with(|packages| packages.apply(&changes, &say));
    assert_eq!(
        said.into_inner(),
        ["npm: uninstall since", "scoop: uninstall nodejs"]
    );
}

/// Killed before each command that changes the PC, then switched again or rolled back.
#[test]
fn a_run_killed_anywhere_in_a_change_of_node_can_be_done_again_or_undone() {
    for goes_back in [false, true] {
        for step in 0.. {
            let pc = Pc::with_nodes(&[("nodejs", &["t3", "since"])]);
            let new = with_node(&pc, "zap", &["nodejs24"]);
            pc.event
                .replace(Some((step, Box::new(|_| panic!("killed")))));
            let changes = pc.compare(&new, Goal::Switch);
            let run = || pc.with(|packages| packages.apply(&changes, &|_| {}));
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
            let is_killed = run.is_err();
            let (record, _) = run.unwrap_or_else(|_| (changes.expected(), Vec::new()));
            pc.event.take();

            let at = format!("{goes_back}, step {step}");
            let had_since = pc.packages_of("nodejs").contains(&"since 1.0.0".into());
            let (node, entries) = match goes_back {
                true => ("nodejs", with_node(&pc, "none", &["nodejs"])),
                false => ("nodejs24", new),
            };
            let since = [record];
            let goal = match goes_back {
                true => Goal::Rollback { since: &since },
                false => Goal::Switch,
            };
            let (told, record, failed) = pc.run_all(&entries, goal);
            assert_eq!(failed, [""; 0], "{at}: {told:?}");
            assert!(
                pc.packages_of(node).contains(&"t3 1.0.0".into()),
                "{at}: {told:?}"
            );
            if goes_back {
                // What the user had there comes to no harm by going back, and what is lost is named.
                assert_eq!(
                    pc.packages_of("nodejs").contains(&"since 1.0.0".into()),
                    had_since
                );
                let is_named = told.iter().any(|line| line.contains("since was there"));
                assert_eq!(is_named, !had_since && !is_killed, "{at}: {told:?}");
            } else {
                assert!(!pc.path("scoop/apps/nodejs").exists(), "{at}");
                assert_eq!(pc.compare(&entries, goal).lines(), [""; 0], "{at}");
            }
            // t3 was the user's before all this, so no rollback uninstalls it or wonders whose it is.
            let all = [&since[..], &[record]].concat();
            let bare = pc.scoop("none", &["main/nodejs", "main/nodejs24"]);
            let told = pc.compare(&bare, Goal::Rollback { since: &all }).lines();
            for doubt in ["npm: uninstall t3", "npm: leave t3"] {
                assert!(
                    !told.iter().any(|line| line.starts_with(doubt)),
                    "{at}: {told:?}"
                );
            }
            if !is_killed {
                assert!(step > 3, "{at}");
                break;
            }
        }
    }
}

const NODES: [&str; 2] = ["nodejs", "nodejs24"];

/// The config has this Node and `t3`, and only Scoop cleans up.
fn with_node(pc: &Pc, cleanup: &str, nodes: &[&str]) -> Vec<Entry> {
    let nodes: Vec<_> = nodes.iter().map(|node| format!("main/{node}")).collect();
    let nodes: Vec<_> = nodes.iter().map(String::as_str).collect();
    let npm = vec![npm_settings(None), npm_app("t3", Some("1.0.0"))];
    [pc.scoop(cleanup, &nodes), npm].concat()
}

#[test]
fn another_node_gets_the_declared_packages_and_each_that_goes_is_named() {
    for (cleanup, lines) in [
        (
            "zap",
            [
                "npm: @a/b is deleted with nodejs",
                "npm: since is deleted with nodejs",
                "npm: t3 is deleted with nodejs, and it is installed again for nodejs24",
            ],
        ),
        (
            "uninstall",
            [
                "npm: @a/b goes out of use with nodejs; its files stay",
                "npm: since goes out of use with nodejs; its files stay",
                "npm: t3 goes out of use with nodejs; its files stay, and it is installed again for \
                 nodejs24",
            ],
        ),
    ] {
        let pc = Pc::with_nodes(&[("nodejs", &["t3", "since", "@a/b"])]);
        let (told, record, failed) =
            pc.run_all(&with_node(&pc, cleanup, &["nodejs24"]), Goal::Switch);
        let named: Vec<_> = told.iter().filter(|l| l.contains("with nodejs")).collect();
        assert_eq!(named, lines, "{told:?}");
        assert!(
            told.last().unwrap().contains("will have t3 1.0.0"),
            "{told:?}"
        );
        assert_eq!(failed, [""; 0]);
        assert_eq!(pc.packages_of("nodejs24"), ["t3 1.0.0", "npm 12.0.0"]);
        assert_eq!(
            pc.path("scoop/persist/nodejs").exists(),
            cleanup == "uninstall"
        );

        // Going back takes neither what was there before, nor hides what is gone.
        let since = [record];
        let (told, _, failed) =
            pc.run_all(&pc.scoop("none", &[]), Goal::Rollback { since: &since });
        assert_eq!(failed, [""; 0]);
        assert!(!pc.path("scoop/apps/nodejs24").exists());
        let told = told.join("\n");
        assert!(
            told.contains("npm: t3 goes out of use with nodejs24"),
            "{told}"
        );
        assert_eq!(
            told.contains("npm: since was there"),
            cleanup == "zap",
            "{told}"
        );
        assert!(!told.contains("npm: t3 was there"), "{told}");
    }
}

/// Each npm command is looked at by [`Pc::assert_has_its_node`]. The terminal stays the same throughout.
#[test]
fn npm_runs_with_its_own_node_whatever_the_terminal_has_in_its_path() {
    for has_node in [false, true] {
        let mut pc = Pc::with_nodes(&[("nodejs", &["t3"])]);
        let node = pc.path("scoop/apps/nodejs/current");
        // With `npm install -g npm`.
        let updated = "scoop/apps/nodejs/current/bin/npm.cmd";
        pc.write(updated, "");
        if has_node {
            let path = std::env::join_paths([node.join("bin"), node]).unwrap();
            pc.vars = vec![("PATH", path.into())];
        }
        let last = |pc: &Pc| pc.last_npm.borrow().as_ref().unwrap().program.clone();
        let with_t3 = |node: &str, version| {
            let mut entries = with_node(&pc, "zap", &[node]);
            *entries.last_mut().unwrap() = npm_app("t3", Some(version));
            entries
        };
        let mut records = Vec::new();
        for (node, version) in [
            ("nodejs", "1.1.0"),
            ("nodejs24", "1.1.0"),
            ("nodejs24", "1.2.0"),
        ] {
            let (_, record, failed) = pc.run_all(&with_t3(node, version), Goal::Switch);
            assert_eq!(failed, [""; 0]);
            assert_eq!(pc.packages_of(node)[0], format!("t3 {version}"));
            let is_updated = last(&pc) == pc.path(updated);
            assert_eq!(is_updated, has_node && node == "nodejs");
            records.push(record);
        }
        let goal = Goal::Rollback { since: &records };
        let (_, _, failed) = pc.run_all(&with_t3("nodejs", "1.0.0"), goal);
        assert_eq!(failed, [""; 0]);
        assert_eq!(pc.packages_of("nodejs")[0], "t3 1.0.0");
    }
}

#[test]
fn a_node_beside_another_gets_the_declared_packages_too() {
    let pc = Pc::with_nodes(&[("nodejs", &["t3", "since"])]);
    let entries = with_node(&pc, "none", &NODES);
    let (told, record, failed) = pc.run_all(&entries, Goal::Switch);
    assert!(
        told.last()
            .unwrap()
            .contains("nodejs24 has packages of its own"),
        "{told:?}"
    );
    assert_eq!(failed, [""; 0]);
    assert_eq!(pc.packages_of("nodejs24"), ["t3 1.0.0", "npm 12.0.0"]);
    let old = ["t3 1.0.0", "since 1.0.0", "npm 12.0.0"];
    assert_eq!(pc.packages_of("nodejs"), old);

    // It was the user's before, and is so in the first Node still.
    let since = [record];
    let back = pc.scoop("none", &["main/nodejs"]);
    let (_, _, failed) = pc.run_all(&back, Goal::Rollback { since: &since });
    assert_eq!(failed, [""; 0]);
    assert!(!pc.path("scoop/apps/nodejs24").exists());
    assert_eq!(pc.packages_of("nodejs"), old);
}

#[test]
fn a_rollback_puts_the_packages_back_into_the_node_that_comes_back() {
    let pc = Pc::with_nodes(&[("nodejs24", &["t3", "vim", "since"])]);
    let since = added(&[("scoop", "nodejs24"), ("npm", "vim")]);
    let since = [pc.npm_in("scoop/persist/nodejs24/bin", since)];
    let goal = Goal::Rollback { since: &since };
    let (told, _, failed) = pc.run_all(&with_node(&pc, "zap", &["nodejs"]), goal);
    assert_eq!(failed, [""; 0]);
    let named: Vec<_> = told.iter().filter(|l| l.starts_with("npm")).collect();
    assert_eq!(
        named[..3],
        [
            "npm: uninstall vim",
            "npm: since goes out of use with nodejs24; its files stay",
            "npm: t3 goes out of use with nodejs24; its files stay, and it is installed again for nodejs"
        ]
    );
    assert_eq!(pc.packages_of("nodejs"), ["t3 1.0.0", "npm 12.0.0"]);
    let left = ["t3 1.0.0", "since 1.0.0", "npm 12.0.0"];
    assert_eq!(pc.packages_of("nodejs24"), left);
}

#[test]
fn what_nix_win_may_not_have_put_into_another_node_stays_there() {
    let mut pc = Pc::with_nodes(&[("nodejs", &["vim"]), ("nodejs24", &["vim"])]);
    pc.vars = vec![("PATH", pc.path("scoop/apps/nodejs24/current"))];
    let since = added(&[("scoop", "nodejs24"), ("npm", "vim")]);
    let since = [pc.npm_in("scoop/persist/nodejs24/bin", since)];
    let back = pc.scoop("none", &["main/nodejs"]);
    let changes = pc.compare(&back, Goal::Rollback { since: &since });
    let lines = changes.lines();
    assert!(lines.contains(&"npm: uninstall vim".into()), "{lines:?}");
    let left = "npm: leave vim: nix-win installed it in ";
    let left = lines.iter().find(|line| line.starts_with(left));
    assert!(
        left.unwrap().ends_with("nodejs24\\bin, and not here"),
        "{lines:?}"
    );
    pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert_eq!(pc.packages_of("nodejs"), ["vim 1.0.0", "npm 12.0.0"]);
    assert_eq!(pc.packages_of("nodejs24"), ["npm 12.0.0"]);
}

/// The Node that is first in the terminal's Path.
fn use_node(pc: &mut Pc, node: &str) {
    pc.vars = vec![("PATH", pc.path(&format!("scoop/apps/{node}/current")))];
}

#[test]
fn a_rollback_does_not_take_a_package_of_another_node_for_the_one_it_installed() {
    for is_there_before in [false, true] {
        for keeps in [&NODES[..], &NODES[..1]] {
            let mut pc = Pc::with_nodes(&[("nodejs", &["since"]), ("nodejs24", &[])]);
            if is_there_before {
                pc.put_package("nodejs", "t3", "0.9.0");
            }
            use_node(&mut pc, "nodejs24");
            let (_, record, failed) = pc.run_all(&with_node(&pc, "none", &NODES), Goal::Switch);
            assert_eq!(failed, [""; 0]);
            let mut since = vec![record];
            assert_eq!(pc.packages_of("nodejs24"), ["t3 1.0.0", "npm 12.0.0"]);
            use_node(&mut pc, "nodejs");
            if keeps.len() == 1 {
                since.push(pc.scoop_here(added(&[("scoop", "nodejs24")])));
                if !is_there_before {
                    // The Node goes with it, and nothing else is told of it.
                    let goal = Goal::Rollback { since: &since };
                    let mut lines = pc
                        .compare(&pc.scoop("none", &["main/nodejs"]), goal)
                        .lines();
                    lines.retain(|line| line.contains("t3"));
                    let told = "npm: t3 goes out of use with nodejs24; its files stay";
                    assert_eq!(lines, [told]);
                }
            }
            pc.put_package("nodejs", "t3", "0.9.0");

            let keeps: Vec<_> = keeps.iter().map(|node| format!("main/{node}")).collect();
            let keeps: Vec<_> = keeps.iter().map(String::as_str).collect();
            let goal = Goal::Rollback { since: &since };
            let (told, _, failed) = pc.run_all(&pc.scoop("none", &keeps), goal);
            assert_eq!(failed, [""; 0]);
            assert_eq!(
                pc.packages_of("nodejs"),
                ["t3 0.9.0", "since 1.0.0", "npm 12.0.0"]
            );
            let named = "npm: leave t3: nix-win installed it in ";
            let named = told.iter().find(|line| line.starts_with(named));
            assert!(
                named.is_some_and(|line| line.contains("nodejs24")),
                "{told:?}"
            );
        }
    }
}

#[test]
fn a_rollback_removes_only_from_the_global_folder_of_the_record() {
    let pc = Pc::new(&[]).with_npm();
    let since = added(&[("npm", "since")]);
    let known = [pc.npm_in("global", since.clone())];
    let lines = |since: &[AppRecord]| pc.compare(&[], Goal::Rollback { since }).lines();
    assert_eq!(lines(&known), ["npm: uninstall since"]);
    let told = lines(&[since]);
    let why = "npm: leave since: it is unknown in which global folder nix-win installed it";
    assert_eq!(told, [why]);

    // The same npm, once someone set another folder. It is also asked again right before the change.
    let changes = pc.compare(&[], Goal::Rollback { since: &known });
    pc.write("prefix", "other");
    let (_, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert!(
        failed[0]
            .message
            .contains("npm's global folder isn't the one"),
        "{failed:?}"
    );
    assert!(!pc.ran.borrow().concat().contains("uninstall"));
    let told = lines(&known);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with("npm: leave since: nix-win installed it in "),
        "{told:?}"
    );
    assert!(told[0].ends_with("global, and not here"), "{told:?}");

    pc.write("no prefix", "");
    let told = lines(&known);
    assert!(
        told[0].starts_with("npm: leave since: npm can't tell its global folder"),
        "{told:?}"
    );
}

#[test]
fn a_package_that_nix_win_installed_in_two_nodes_goes_from_both() {
    let mut pc = Pc::with_nodes(&[("nodejs", &[]), ("nodejs24", &["vim"])]);
    let mut since = Vec::new();
    for node in NODES {
        use_node(&mut pc, node);
        let (_, record, failed) = pc.run_all(&with_node(&pc, "none", &NODES), Goal::Switch);
        assert_eq!(failed, [""; 0]);
        since.push(record);
    }
    use_node(&mut pc, "nodejs");
    let goal = Goal::Rollback { since: &since };
    // Only the npm in use is asked while both stay, and the other copy is named.
    let both = pc.scoop("none", &["main/nodejs", "main/nodejs24"]);
    let lines = pc.compare(&both, goal).lines();
    assert_eq!(lines[0], "npm: uninstall t3");
    let other = "npm: leave t3: nix-win installed it in ";
    assert!(
        lines[1].starts_with(other) && lines[1].contains("nodejs24"),
        "{lines:?}"
    );
    assert_eq!(lines.len(), 2);

    since.push(pc.scoop_here(added(&[("scoop", "nodejs")])));
    let goal = Goal::Rollback { since: &since };
    let bare = pc.scoop("none", &["main/nodejs24"]);
    let (_, record, failed) = pc.run_all(&bare, goal);
    assert_eq!(failed, [""; 0]);
    assert_eq!(pc.packages_of("nodejs"), ["npm 12.0.0"]);
    assert_eq!(pc.packages_of("nodejs24"), ["vim 1.0.0", "npm 12.0.0"]);

    // From then on it is the user's in either.
    since.push(record);
    for node in NODES {
        pc.put_node(node);
        pc.put_package(node, "t3", "1.0.0");
        use_node(&mut pc, node);
        let lines = pc.compare(&both, Goal::Rollback { since: &since }).lines();
        assert_eq!(lines, [""; 0]);
    }
}

#[test]
fn a_package_that_moved_to_another_node_stays_nix_wins() {
    let pc = Pc::with_nodes(&[("nodejs", &["since"])]);
    let mut since = Vec::new();
    for node in NODES {
        let (_, record, failed) = pc.run_all(&with_node(&pc, "zap", &[node]), Goal::Switch);
        assert_eq!(failed, [""; 0]);
        since.push(record);
    }
    assert_eq!(pc.packages_of("nodejs24"), ["t3 1.0.0", "npm 12.0.0"]);
    since.push(pc.scoop_here(record(&[("scoop", "nodejs24", "removed")])));
    let goal = Goal::Rollback { since: &since };
    let (told, _, _) = pc.run_all(&pc.scoop("none", &["main/nodejs24"]), goal);
    assert!(told.contains(&"npm: uninstall t3".into()), "{told:?}");
    assert_eq!(pc.packages_of("nodejs24"), ["npm 12.0.0"]);
}

fn link(from: PathBuf, to: PathBuf) {
    let paths = [from, to].map(|path| path.display().to_string().replace('/', "\\"));
    let mut mklink = Command::new("cmd");
    mklink.args(["/d", "/c", "mklink", "/J"]).args(paths);
    assert!(mklink.output().unwrap().status.success());
}

#[test]
fn a_rollback_tells_the_versions_of_one_node_apart() {
    let pc = Pc::new(&[]).with_npm();
    let node = "scoop/apps/nodejs";
    for version in ["22.0.0", "24.0.0"] {
        pc.write(&format!("{node}/{version}/bin/x"), "");
    }
    let current = pc.path(&format!("{node}/current"));
    link(current, pc.path(&format!("{node}/24.0.0")));
    let newer = format!("{node}/24.0.0/bin");
    let since = [pc.npm_in(&newer, added(&[("npm", "since")]))];
    let lines = || pc.compare(&[], Goal::Rollback { since: &since }).lines();
    for folder in [newer, format!("{node}/current/bin")] {
        pc.write("prefix", &folder);
        assert_eq!(lines(), ["npm: uninstall since"], "{folder}");
    }
    // The user's own copy, in the older version that is still there.
    pc.write("prefix", &format!("{node}/22.0.0/bin"));
    let told = lines();
    assert!(
        told.len() == 1 && told[0].starts_with("npm: leave since: nix-win installed it in "),
        "{told:?}"
    );
}

#[test]
fn a_global_folder_is_known_again_after_an_update_of_its_node() {
    let pc = Pc::new(&[]);
    let folder = |path: &str| pc.with(|packages| packages.known_again(&pc.path(path)));
    let node = "scoop/apps/nodejs";
    pc.write("scoop/persist/nodejs/bin/x", "");
    let mut known = Vec::new();
    for version in ["1.0", "2.0"] {
        pc.write(&format!("{node}/{version}/own/x"), "");
        let _ = std::fs::remove_dir(pc.path(&format!("{node}/current")));
        link(
            pc.path(&format!("{node}/current")),
            pc.path(&format!("{node}/{version}")),
        );
        let bin = format!("{node}/{version}/bin");
        link(pc.path(&bin), pc.path("scoop/persist/nodejs/bin"));
        let persist = folder("scoop/persist/nodejs/bin");
        assert_eq!(folder(&format!("{node}/current/bin")), persist);
        assert_eq!(folder(&format!("{node}/current/bin/.")), persist);
        assert_eq!(folder(&bin), persist);
        let own = folder(&format!("{node}/current/own"));
        assert_eq!(folder(&format!("{node}/{version}/own")), own);
        known.push((persist, own, folder(&format!("{node}/current"))));
    }
    assert_eq!(known[0], known[1]);
    assert!(folder(&format!("{node}/1.0/own")).ends_with(r"nodejs\1.0\own"));
    let (persist, own, current) = &known[0];
    assert!(persist.ends_with(r"scoop\persist\nodejs\bin"), "{persist}");
    assert!(own.ends_with(r"scoop\apps\nodejs\current\own"), "{own}");
    assert!(current.ends_with(r"scoop\apps\nodejs\current"), "{current}");
    assert_ne!(persist, &folder("scoop/persist/nodejs24/bin"));
}

#[test]
fn what_goes_with_the_last_node_is_named() {
    let pc = Pc::with_nodes(&[("nodejs", &["t3", "since"])]);
    let changes = pc.compare(&with_node(&pc, "zap", &["one"]), Goal::Switch);
    let lines = changes.lines();
    let named = [
        "npm: since is deleted with nodejs",
        "npm: t3 is deleted with nodejs",
    ];
    assert_eq!(lines[lines.len() - 2..], named);
    let told = problems(&changes).concat();
    assert!(told.contains("npm goes with nodejs"), "{told}");
}

#[test]
fn a_node_stays_when_what_goes_with_it_is_not_what_was_listed() {
    // The next one couldn't be installed, and someone installed a package meanwhile.
    for is_new in [false, true] {
        let pc = Pc::with_nodes(&[("nodejs", &["t3"])]);
        let event: Event = match is_new {
            true => Box::new(|pc| pc.put_package("nodejs", "since", "1.0.0")),
            false => Box::new(|pc| pc.write("broken", "")),
        };
        // The download is the first.
        pc.event.replace(Some((1, event)));
        let entries = with_node(&pc, "zap", &["nodejs24"]);
        let (_, _, failed) = pc.run_all(&entries, Goal::Switch);
        assert!(pc.packages_of("nodejs").contains(&"t3 1.0.0".into()));
        let failed = failed.join("\n");
        let why = match is_new {
            true => "scoop: nodejs: it stays, because its npm package since came after",
            false => "scoop: nodejs: it stays with its npm packages, because nodejs24 couldn't",
        };
        assert!(failed.contains(why), "{failed}");
    }
}

#[test]
fn a_node_whose_packages_cannot_be_listed_stays_and_is_named() {
    let pc = Pc::with_nodes(&[("nodejs", &["t3"])]);
    pc.write("no prefix", "");
    let entries = with_node(&pc, "zap", &["nodejs24"]);
    // At each run the same, until the user removes it.
    for _ in 0..2 {
        let changes = pc.compare(&entries, Goal::Switch);
        let lines = changes.lines().join("\n");
        assert!(!lines.contains("uninstall nodejs"), "{lines}");
        let (_, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
        let failed: Vec<_> = failed.iter().map(ToString::to_string).collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        let why = "scoop: nodejs: it stays, because the npm packages that would go with it can't be listed";
        assert!(failed[0].starts_with(why), "{failed:?}");
        let way_out = "; `scoop uninstall nodejs` removes it";
        assert!(failed[0].ends_with(way_out), "{failed:?}");
        for node in NODES {
            assert!(pc.packages_of(node).contains(&"t3 1.0.0".into()), "{node}");
        }
    }
}

#[test]
fn the_npm_that_is_there_is_used_when_the_new_node_does_not_come() {
    for leaves in ["nothing", "older", "no record"] {
        for is_beside in [false, true] {
            stays_with_the_npm_that_is_there("nodejs", "nodejs24", leaves, is_beside, false);
            stays_with_the_npm_that_is_there("nodejs24", "nodejs", leaves, is_beside, true);
        }
    }
}

/// The install of `new` fails and `leaves` something.
fn stays_with_the_npm_that_is_there(
    old: &'static str,
    new: &'static str,
    leaves: &str,
    is_beside: bool,
    goes_back: bool,
) {
    let at = format!("{new} for {old}, {leaves}, {is_beside}");
    let mut pc = Pc::with_nodes(&[(old, &["since"])]);
    match leaves {
        "nothing" => pc.write("broken", ""),
        _ => pc.write("half", leaves),
    }
    // Scoop puts the folder of a new Node into the Path before its install ends.
    let path = [new, old].map(|node| pc.path(&format!("scoop/apps/{node}/current")));
    pc.vars = vec![("PATH", std::env::join_paths(path).unwrap().into())];
    let nodes = [old, new];
    let entries = with_node(&pc, "zap", &nodes[usize::from(!is_beside)..]);
    let earlier = [pc.scoop_here(added(&[("scoop", old)]))];
    let goal = match goes_back {
        true => Goal::Rollback { since: &earlier },
        false => Goal::Switch,
    };
    let all = ["t3 1.0.0", "since 1.0.0", "npm 12.0.0"];
    // The next run finds what the first left. One that has an older version left can use that.
    let runs = if leaves == "older" { 1 } else { 2 };
    let records: Vec<_> = (0..runs)
        .map(|run| {
            let (_, record, failed) = pc.run_all(&entries, goal);
            assert_eq!(pc.packages_of(old), all, "{at}, {run}: {failed:?}");
            let others = pc.packages_of(new);
            assert!(
                !others.iter().any(|name| name.starts_with("t3")),
                "{at}: {others:?}"
            );
            let told = |manager: &str| failed.iter().any(|why| why.starts_with(manager));
            assert!(told(&format!("scoop: {new}")), "{at}: {failed:?}");
            assert!(!told("npm"), "{at}: {failed:?}");
            record
        })
        .collect();

    // It was nix-win that brought t3 there.
    let bare = pc.scoop("none", &[&format!("main/{old}")]);
    let changes = pc.compare(&bare, Goal::Rollback { since: &records });
    pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert_eq!(pc.packages_of(old), all[1..], "{at}");
}

#[test]
fn a_node_that_scoop_did_not_finish_gets_no_packages_when_it_is_the_only_one() {
    let pc = Pc::with_nodes(&[]);
    pc.write("half", "no record");
    let (_, _, failed) = pc.run_all(&with_node(&pc, "none", &["nodejs"]), Goal::Switch);
    assert_eq!(pc.packages_of("nodejs"), ["npm 12.0.0"]);
    let told = "npm: nothing is changed: nodejs couldn't be installed, and there is no other npm";
    assert_eq!(failed.last().unwrap(), told);
}

#[test]
fn a_node_stays_when_the_one_that_stays_could_not_be_updated() {
    let pc = Pc::with_nodes(&[("nodejs", &["since"]), ("nodejs24", &["t3"])]);
    let older = r#"{"version":"1.0"}"#;
    pc.write("scoop/apps/nodejs24/current/scoop-manifest.json", older);
    let entries = with_node(&pc, "zap", &["nodejs24"]);
    let lines = pc.compare(&entries, Goal::Switch).lines().join("\n");
    assert!(
        lines.contains("scoop: update nodejs24 1.0 -> 2.0"),
        "{lines}"
    );
    assert!(
        lines.contains("npm: since is deleted with nodejs"),
        "{lines}"
    );
    // The stand-in for Scoop can't update.
    let (_, _, failed) = pc.run_all(&entries, Goal::Switch);
    assert_eq!(pc.packages_of("nodejs"), ["since 1.0.0", "npm 12.0.0"]);
    let why = "scoop: nodejs: it stays with its npm packages, because nodejs24 couldn't be";
    assert!(
        failed.iter().any(|told| told.starts_with(why)),
        "{failed:?}"
    );
}

#[test]
fn a_node_from_elsewhere_is_used_before_one_that_scoop_brings() {
    let pc = Pc::with_nodes(&[]).with_npm();
    let (_, _, failed) = pc.run_all(&with_node(&pc, "none", &["nodejs24"]), Goal::Switch);
    assert_eq!(failed, [""; 0]);
    assert_eq!(pc.packages_of("node"), ["t3 1.0.0"]);
    assert_eq!(pc.packages_of("nodejs24"), ["npm 12.0.0"]);
}

#[test]
fn npm_can_come_with_the_same_switch() {
    for node in ["nodejs", "nodejs24"] {
        npm_comes_with(node);
    }
}

fn npm_comes_with(node: &'static str) {
    let mut pc = Pc::new(&[]);
    pc.scoop_brings = Some(node);
    let npm = [npm_settings(None), npm_app("t3", Some("2.0.0"))];
    let with_node = [pc.scoop("none", &[&format!("main/{node}")]), npm.to_vec()].concat();
    let changes = pc.compare(&with_node, Goal::Switch);
    assert_eq!(problems(&changes), [""; 0]);
    let lines = changes.lines();
    let last = lines.last().unwrap();
    assert!(last.ends_with("until Scoop has installed Node; then it will have t3 2.0.0"));

    assert_eq!(
        changes.expected(),
        pc.scoop_here(record(&[
            ("scoop", node, "maybeAdded"),
            ("npm", "t3", "unread")
        ]))
    );
    let (record, failed) = pc.with(|packages| packages.apply(&changes, &|_| {}));
    assert!(!failed.is_empty());
    // It turns out that t3 was there already.
    assert_eq!(record, pc.scoop_here(added(&[("scoop", node)])));
    let ran = pc.ran.borrow();
    let installs = ran
        .iter()
        .filter(|line| line.starts_with("npm.cmd install"));
    assert_eq!(
        installs.collect::<Vec<_>>(),
        ["npm.cmd install -g t3@2.0.0 --no-fund --no-audit --loglevel=notice"]
    );
    drop(ran);

    let changes = Pc::new(&[]).compare(&npm, Goal::Switch);
    assert_eq!(changes.lines(), [""; 0]);
    assert!(problems(&changes)[0].contains("npm isn't on this PC"));
}

#[test]
fn an_app_that_is_only_found_during_the_run_stays_until_the_next_one_lists_it() {
    // The data of a Node that was uninstalled before.
    let pc = Pc::with_nodes(&[]);
    pc.put_package("nodejs", "since", "1.0.0");
    let node = pc.scoop("none", &["main/nodejs"]);
    let mut settings = npm_settings(None);
    settings.value["settings"]["cleanup"] = "uninstall".into();
    let cleaned = [node.clone(), vec![settings, npm_app("t3", Some("1.0.0"))]].concat();
    let since = [pc.npm_in("scoop/persist/nodejs/bin", added(&[("npm", "since")]))];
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

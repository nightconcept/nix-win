//! Switches, with the real `win-rebuild` and a stand-in for nova-nix. What they change is a folder
//! and a registry key of their own. With `NIX_WIN_CACHE` set, `win-rebuild` never asks for an
//! administrator and never restarts Explorer.

#[allow(dead_code)]
#[path = "../../nix-win-packages/tests/scoop_real/sandbox.rs"]
mod sandbox;

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nix_win_packages::{Runner, SystemRunner};
use nix_win_system::{Key, LiveRegistry, RawValue, Registry};
use sandbox::{Manifest, isolated};
use serde_json::{Value, json};

struct Bench {
    dir: tempfile::TempDir,
    key: String,
    /// The folder of a stand-in for npm.
    npm: Option<PathBuf>,
    /// Goes before the variables that every run has.
    env: Vec<(String, String)>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let registry = LiveRegistry::new();
        for name in ["A", "B"] {
            let _ = registry.delete_value(&self.key(), name);
        }
        let _ = registry.delete_key_if_empty(&self.key());
        assert!(!registry.key_exists(&self.key()).unwrap());
    }
}

const NOVA_NIX: &str = r#"@echo off
if "%1"=="pc" goto pc
if "%~n8"=="declared" type "%~dp0declared.json" & exit /b 0
type "%~dp0plan.json"
exit /b 0
:pc
if exist "%~dp0nova-nix-fails" echo it failed 1>&2 & exit /b 1
if "%2"=="remove" del "%~dp0applied.json" & echo removed & exit /b 0
if "%3"=="--dry-run" goto dry
echo %2 >> "%~dp0calls.txt"
if exist "%~dp0edited-key" for /f "usebackq delims=" %%k in ("%~dp0edited-key") do reg query "%%k" /v A > "%~dp0found.txt" & del "%~dp0edited"
if not exist "%~dp0nova-nix-waits" goto write
echo x > "%~dp0begun"
:wait
ping -n 1 127.0.0.1 >nul
if exist "%~dp0hold" goto wait
echo x > "%~dp0nova-nix-went-on"
:write
for %%f in (%*) do copy /y "%%~dpfpc.json" "%~dp0applied.json" >nul 2>&1
echo switched
exit /b 0
:dry
if exist "%~dp0edited" type "%~dp0edited" & exit /b 0
for %%f in (%*) do fc /b "%%~dpfpc.json" "%~dp0applied.json" >nul 2>&1 && echo 0 changes; nothing was changed&& exit /b 0
echo 1 change; nothing was changed
exit /b 0
"#;

/// Keeps each package in a file of its own. It fails for one that has a file `breaks-<name>`, and waits
/// while there is a file `hold`.
const NPM: &str = r#"@echo off
if "%~1"=="ls" goto ls
if "%~1"=="view" echo "1.0.0"& exit /b 0
if "%~1"=="prefix" echo %~dp0.& exit /b 0
for /f "tokens=1,2 delims=@" %%a in ("%~3") do set name=%%a& set version=%%b
if not exist "%~dp0hold" goto go_on
echo x > "%~dp0begun"
:wait
ping -n 1 127.0.0.1 >nul
if exist "%~dp0hold" goto wait
:go_on
if exist "%~dp0breaks-%name%" echo npm error %name% is broken 1>&2& exit /b 1
if "%~1"=="install" echo ,"%name%":{"version":"%version%"}>"%~dp0apps\%name%"
if "%~1"=="uninstall" del "%~dp0apps\%name%"
exit /b 0
:ls
echo {"dependencies":{"npm":{"version":"1.0.0"}
type "%~dp0apps\*" 2>nul
echo }}
exit /b 0
"#;

fn bench() -> Bench {
    let dir = tempfile::Builder::new()
        .prefix("nix-win-test-")
        .tempdir()
        .unwrap();
    let name = dir.path().file_name().unwrap().to_string_lossy();
    let key = format!("HKCU\\Software\\{name}");
    let bench = Bench {
        dir,
        key,
        npm: None,
        env: Vec::new(),
    };
    let lock = json!({ "version": 7, "root": "root", "nodes": { "root": {} } });
    let declared = json!({ "inputs": {}, "arguments": [] });
    for (file, text) in [
        ("flake.nix", String::new()),
        ("flake.lock", lock.to_string()),
        ("declared.json", declared.to_string()),
        ("nova-nix.cmd", NOVA_NIX.replace('\n', "\r\n")),
    ] {
        std::fs::write(bench.at(file), text).unwrap();
    }
    // Windows looks for the folders of a user below USERPROFILE.
    for folder in [
        "Local",
        "Roaming/Microsoft/Windows/Start Menu/Programs/Startup",
    ] {
        std::fs::create_dir_all(bench.at("home/AppData").join(folder)).unwrap();
    }
    bench
}

impl Bench {
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn key(&self) -> Key {
        assert!(self.key.starts_with("HKCU\\Software\\nix-win-test-"));
        Key::parse(&self.key).unwrap()
    }

    fn value(&self, name: &str) -> Option<RawValue> {
        LiveRegistry::new().get(&self.key(), name).unwrap()
    }

    fn put(&self, name: &str, text: &str) {
        let value = RawValue::text(text);
        LiveRegistry::new().set(&self.key(), name, &value).unwrap();
    }

    fn config(&self, entries: Value) {
        let home = self.at("home").display().to_string().replace('\\', "/");
        self.config_of(&home, entries);
    }

    fn config_of(&self, home: &str, entries: Value) {
        let plan = json!({
            "version": 1, "user": { "name": "u", "home": home },
            "entries": entries, "notes": [], "errors": [],
        });
        std::fs::write(self.at("plan.json"), json!({ "plan": plan }).to_string()).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_win-rebuild"));
        command.args(args);
        if ["switch", "dry-activate", "check"].contains(&args[0]) {
            let flake = format!("{}#pc", self.dir.path().display());
            command.args(["--flake", &flake]);
        }
        command
            .env("NIX_WIN_CACHE", self.at("cache"))
            .env("NIX_WIN_NOVA_NIX", self.at("nova-nix.cmd"))
            .env("USERPROFILE", self.at("home"));
        if let Some(npm) = &self.npm {
            // And not the one of this PC.
            let path = format!("{};C:\\Windows\\System32", npm.display());
            command.env("PATH", path);
        }
        command.envs(self.env.iter().cloned());
        command
    }

    fn with_npm(mut self, folder: &str, installed: &[(&str, &str)]) -> Self {
        let folder = self.at(folder);
        std::fs::create_dir_all(folder.join("apps")).unwrap();
        std::fs::write(folder.join("npm.cmd"), NPM.replace('\n', "\r\n")).unwrap();
        for (name, version) in installed {
            let line = format!(",\"{name}\":{{\"version\":\"{version}\"}}\r\n");
            std::fs::write(folder.join("apps").join(name), line).unwrap();
        }
        self.npm = Some(folder);
        self
    }

    /// The apps of npm, each as `name version`.
    fn apps(&self) -> Vec<String> {
        let folder = self.npm.as_ref().unwrap().join("apps");
        let files = std::fs::read_dir(folder).unwrap();
        let mut apps: Vec<String> = files
            .map(|file| read(&file.unwrap().path()))
            .map(|line| {
                let words: Vec<&str> = line.split('"').collect();
                format!("{} {}", words[1], words[5])
            })
            .collect();
        apps.sort();
        apps
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = self.command(args).output().unwrap();
        for named in named_commands(&shown(&output)) {
            let named = with_number_1(&named);
            let mut help = self.command(&[named.as_slice(), &["--help"]].concat());
            let help = help.output().unwrap();
            assert!(help.status.success(), "{args:?} names {named:?}");
        }
        output
    }

    // A script that a run stays at until `hold` is gone.
    fn waiting_script(&self) -> Value {
        let text = format!(
            "'x' > '{}'; while (Test-Path '{}') {{ Start-Sleep -Milliseconds 50 }}",
            self.at("begun").display(),
            self.at("hold").display()
        );
        let script = json!({ "name": "s", "text": text, "admin": false });
        entry("activationScript", "script", script)
    }

    fn kill_once_begun(&self, args: &[&str]) {
        let _ = std::fs::remove_file(self.at("begun"));
        std::fs::write(self.at("hold"), "").unwrap();
        let mut child = self.command(args).stderr(Stdio::null()).spawn().unwrap();
        while !self.at("begun").exists() {
            assert_eq!(child.try_wait().unwrap(), None);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(self.at("hold")).unwrap();
    }

    fn works(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}: {}", shown(&output));
        shown(&output)
    }

    fn fails(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?}: {}",
            shown(&output)
        );
        shown(&output)
    }

    // As an editor that lets others read the file, but not replace it.
    fn hold(&self, name: &str) -> std::fs::File {
        let mut open = std::fs::File::options();
        open.read(true).share_mode(1).open(self.at(name)).unwrap()
    }

    /// One for nova-nix that Explorer reads when it starts. The stand-in never writes it, and its key
    /// is one that Windows doesn't know, should win-rebuild take it for its own.
    fn explorer_value(&self) -> Value {
        let advanced = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
        let key = format!("{advanced}\\{}", self.key.rsplit('\\').next().unwrap());
        let value = json!({ "key": key, "name": "NixWinTest", "value": 1 });
        entry("registry", "explorer value", value)
    }

    fn binary(&self, name: &str, hex: &str) -> Value {
        let value = json!({ "type": "binary", "value": hex });
        self.registry(name, value)
    }

    fn registry(&self, name: &str, value: Value) -> Value {
        let value = json!({ "key": self.key, "name": name, "value": value });
        entry("registry", &format!("registry {name}"), value)
    }

    fn file(&self, name: &str, text: &str) -> Value {
        let path = self.at(name).display().to_string().replace('\\', "/");
        let value = json!({ "path": path, "contents": { "text": text } });
        entry("file", &format!("file {name}"), value)
    }
}

fn entry(kind: &str, option: &str, value: Value) -> Value {
    json!({ "kind": kind, "level": "system", "option": option, "needsAdmin": false, "value": value })
}

fn npm(cleanup: &str, apps: &[(&str, &str)]) -> Vec<Value> {
    let settings = json!({ "cleanup": cleanup, "versionsFile": null });
    let app = |(name, version): &(&str, &str)| {
        let app = json!({ "name": name, "version": version });
        entry("npm", "npm.packages", json!({ "app": app }))
    };
    let settings = entry("npm", "npm", json!({ "settings": settings }));
    [settings].into_iter().chain(apps.iter().map(app)).collect()
}

fn shown(output: &Output) -> String {
    let both = [output.stdout.as_slice(), &output.stderr].concat();
    String::from_utf8(both).unwrap()
}

/// The arguments of each `win-rebuild ...` in a text. `NUMBER` is one that the user picks.
fn named_commands(text: &str) -> Vec<Vec<String>> {
    let words = text.split("win-rebuild ").skip(1).map(|rest| {
        let mut command: Vec<String> = Vec::new();
        for word in rest.split_whitespace() {
            let plain = word.trim_end_matches([':', ';', ',', '.', ')']);
            let is_number = plain == "NUMBER" || plain.parse::<u64>().is_ok();
            let is_command = command.is_empty() && ["switch", "restore", "status"].contains(&plain);
            if !is_number && !is_command && !plain.starts_with("--") {
                break;
            }
            command.push(plain.to_string());
            if plain != word {
                break;
            }
        }
        command
    });
    words.filter(|command| !command.is_empty()).collect()
}

fn with_number_1(command: &[String]) -> Vec<&str> {
    let words = command.iter().map(String::as_str);
    words.map(|w| if w == "NUMBER" { "1" } else { w }).collect()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn a_pc_goes_from_generation_to_generation_and_back_to_what_it_was() {
    let bench = bench();
    bench.put("A", "theirs");
    let theirs = bench.value("A");
    std::fs::write(bench.at("f"), "theirs").unwrap();

    let first = json!([bench.binary("A", "01"), bench.binary("B", "02")]);
    bench.config(first);
    let listed = bench.works(&["dry-activate"]);
    assert_eq!(listed.matches("(registry").count(), 2, "{listed}");
    assert_eq!(bench.value("A"), theirs);
    assert!(!bench.at("cache/state").exists());

    bench.works(&["switch"]);
    let script = format!("'ran' | Set-Content '{}'", bench.at("ran").display());
    let script = json!({ "name": "s", "text": script, "admin": false });
    bench.config(json!([
        bench.binary("A", "03"),
        bench.file("f", "ours"),
        bench.registry("C", json!(1)),
        entry("activationScript", "script", script),
    ]));
    let listed = bench.works(&["dry-activate"]);
    let removed = format!("put back {}\\B", bench.key);
    assert!(listed.contains(&removed), "{listed}");
    bench.works(&["switch"]);
    assert_eq!(bench.value("B"), None);
    assert_eq!(read(&bench.at("f")), "ours");
    assert_eq!(read(&bench.at("ran")).trim(), "ran");
    assert!(read(&bench.at("applied.json")).contains("\"C\""));
    let clean = bench.works(&["status"]);
    assert!(clean.starts_with("Generation 2 of 20"), "{clean}");

    let list = bench.works(&["--list-generations"]);
    assert_eq!(list.lines().count(), 2, "{list}");
    assert!(list.lines().nth(1).unwrap().ends_with("(current)"));

    // The plan of a generation is kept, whatever becomes of the cache.
    std::fs::remove_dir_all(bench.at("cache/plans")).unwrap();
    bench.works(&["--rollback"]);
    assert_eq!(read(&bench.at("f")), "theirs");
    assert!(bench.value("B").is_some());
    bench.works(&["status"]);
    bench.works(&["switch", "--switch-generation", "2"]);
    assert_eq!(read(&bench.at("f")), "ours");
    bench.fails(&["switch", "--switch-generation", "9"]);

    bench.works(&["restore"]);
    assert_eq!((bench.value("A"), bench.value("B")), (theirs, None));
    assert_eq!(read(&bench.at("f")), "theirs");
    assert!(!bench.at("applied.json").exists());
    assert!(
        bench
            .works(&["status"])
            .contains("No generation is current")
    );
    LiveRegistry::new().delete_value(&bench.key(), "A").unwrap();
}

#[test]
fn a_hand_edit_is_shown_and_only_replaced_by_force() {
    let bench = bench();
    bench.config(json!([bench.file("f", "ours")]));
    bench.works(&["switch"]);
    std::fs::write(bench.at("f"), "mine").unwrap();
    assert!(bench.fails(&["status"]).contains("(file f)"));

    bench.config(json!([bench.file("f", "newer")]));
    let refusal = bench.fails(&["switch"]);
    assert!(refusal.contains("no longer as nix-win left"), "{refusal}");
    assert_eq!(read(&bench.at("f")), "mine");
    assert_eq!(bench.works(&["--list-generations"]).lines().count(), 1);

    bench.works(&["switch", "--force"]);
    assert_eq!(read(&bench.at("f")), "newer");
    let kept = std::fs::read_dir(bench.at("cache/state/replaced")).unwrap();
    let kept: Vec<String> = kept.map(|file| read(&file.unwrap().path())).collect();
    assert_eq!(kept, ["mine"]);

    // Dropped, but edited: it stays and is named.
    std::fs::write(bench.at("f"), "mine again").unwrap();
    bench.config(json!([]));
    let said = bench.works(&["switch"]);
    assert!(said.contains("so it stays as it is"), "{said}");
    assert_eq!(read(&bench.at("f")), "mine again");
}

#[test]
fn a_look_at_an_edited_file_says_that_a_switch_would_stop() {
    let bench = bench();
    bench.config(json!([bench.file("f", "one"), bench.binary("A", "01")]));
    bench.works(&["switch"]);
    std::fs::write(bench.at("f"), "mine").unwrap();
    bench.put("A", "mine");
    for (command, said) in [
        ("check", bench.fails(&["check"])),
        ("dry-activate", bench.works(&["dry-activate"])),
    ] {
        let (before, after) = said.split_once("witch wouldn't start: ").expect(&said);
        assert!(before.contains("\\A: \"mine\" -> "), "{command}: {said}");
        assert!(!before.contains("(file f)"), "{command}: {said}");
        assert!(after.contains("(file f)"), "{command}: {said}");
        assert!(after.contains("switch --force"), "{command}: {said}");
    }
    bench.works(&["switch", "--force"]);
    bench.works(&["check"]);
    bench.works(&["restore"]);
}

#[test]
fn a_changed_setting_is_listed_by_each_command_and_set_again() {
    let bench = bench();
    bench.config(json!([bench.binary("A", "01"), bench.binary("B", "02")]));
    bench.works(&["switch"]);
    let ours = bench.value("A");
    bench.put("A", "mine");
    let line = format!("{}\\A: \"mine\" -> REG_BINARY 01 (registry A)", bench.key);
    for command in ["check", "dry-activate", "switch"] {
        let said = bench.works(&[command]);
        let (_, after) = said.split_once("Changed since nix-win set it").unwrap();
        assert!(after.contains(&line), "{command}: {said}");
        assert_eq!(said.matches(&line).count(), 1, "{command}: {said}");
        assert!(!said.contains("wouldn't start"), "{command}: {said}");
    }
    assert_eq!(bench.value("A"), ours);
    let kept = std::fs::read_dir(bench.at("cache/state/replaced")).unwrap();
    assert_eq!(kept.count(), 1);
    assert!(!bench.works(&["switch"]).contains("Changed since"));
    bench.works(&["restore"]);
}

#[test]
fn nova_nix_finds_what_it_wrote_last_where_someone_changed_a_setting_but_not_a_file() {
    let bench = bench();
    bench.config(json!([bench.registry("A", json!("two"))]));
    bench.put("A", "mine");
    let written = RawValue::text("one");
    let hex = json!(written)["hex"].clone();
    let value = json!({
        "key": bench.key, "name": "A", "original": null, "written": { "type": 1, "hex": hex },
        "about": { "option": null, "area": null },
    });
    let record =
        json!({ "form": "pc-state-1", "held": { "files": [], "values": [value], "path": null } });
    let folder = bench.at("home/AppData/Local/nova-nix/pc");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("state.json"), record.to_string()).unwrap();
    std::fs::write(bench.at("edited-key"), &bench.key).unwrap();

    // As nova-nix 0.24 says it, with exit code 0.
    let by_hand = "somebody changed it after nova-nix set it";
    let value = format!("  the registry value {} [A]: {by_hand}", bench.key);
    let file = format!("  the file .gitconfig: {by_hand}");
    let refuses = |items: &[&str]| {
        let lines = [
            &["a switch is refused because of:"],
            items,
            &["0 changes; nothing was changed"],
        ];
        std::fs::write(bench.at("edited"), lines.concat().join("\r\n")).unwrap();
    };
    refuses(&[&file, &value]);
    let said = bench.works(&["dry-activate"]);
    assert!(said.contains("wouldn't start"), "{said}");
    let refusal = bench.fails(&["switch"]);
    assert!(refusal.contains("- the file .gitconfig (your"), "{refusal}");
    assert!(!bench.at("calls.txt").exists());
    assert_eq!(bench.value("A"), Some(RawValue::text("mine")));

    refuses(&[&value]);
    let line = format!(
        "{}\\A: \"mine\" -> \"two\" (your settings, by nova-nix)",
        bench.key
    );
    for command in ["check", "dry-activate", "switch"] {
        let said = bench.works(&[command]);
        assert_eq!(said.matches(&line).count(), 1, "{command}: {said}");
        assert!(!said.contains("refused because"), "{command}: {said}");
    }
    // The stand-in writes nothing itself.
    assert!(read(&bench.at("found.txt")).contains("one"));
    assert_eq!(bench.value("A"), Some(written));
    bench.works(&["restore"]);
}

#[test]
fn an_edited_file_that_the_config_dropped_is_named_with_how_to_keep_it() {
    let bench = bench();
    let file = bench.file("home/.config/App/a.txt", "ours");
    let line = "the file .config\\app\\A.txt";
    let by_hand = "somebody changed it after nova-nix set it";
    let refuses = format!("a switch is refused because of:\r\n  {line}: {by_hand}\r\n");
    let how = "To keep yours, copy it to another place, run win-rebuild switch --force, and put it \
               back; nova-nix keeps a copy too, and says where";
    for is_wanted in [true, false] {
        bench.config(match is_wanted {
            true => json!([file]),
            false => json!([bench.binary("A", "01")]),
        });
        // nova-nix has something of ours only after a switch.
        bench.works(&["switch"]);
        std::fs::write(bench.at("edited"), &refuses).unwrap();
        for said in [
            bench.fails(&["check"]),
            bench.works(&["dry-activate"]),
            bench.fails(&["switch"]),
        ] {
            assert!(said.contains(&format!("- {line} (your settings")), "{said}");
            assert_eq!(said.contains(how), !is_wanted, "{said}");
            assert_eq!(said.contains("Put them in the config"), is_wanted, "{said}");
        }
        std::fs::remove_file(bench.at("edited")).unwrap();
    }
    bench.works(&["restore"]);
}

#[test]
fn a_command_that_only_looks_says_when_another_run_is_at_work() {
    let bench = bench();
    let says = |bench: &Bench| bench.works(&["status"]).contains("Another win-rebuild");
    assert!(!says(&bench));
    assert!(!bench.at("cache/state").exists());
    bench.config(json!([bench.file("f", "ours")]));
    bench.works(&["switch"]);
    let lock = std::fs::File::open(bench.at("cache/state/lock")).unwrap();
    lock.lock().unwrap();
    assert!(says(&bench));
    drop(lock);
    assert!(!says(&bench));
    bench.works(&["restore"]);
}

#[test]
fn an_edit_after_a_switch_that_failed_is_not_lost() {
    for way in ["nova-nix fails", "the file is open"] {
        let bench = bench();
        bench.config(json!([bench.file("f", "ours")]));
        bench.works(&["switch"]);
        bench.config(json!([
            bench.file("f", "newer"),
            bench.registry("C", json!(1))
        ]));
        if way == "nova-nix fails" {
            std::fs::write(bench.at("nova-nix-fails"), "").unwrap();
            bench.fails(&["switch"]);
            std::fs::remove_file(bench.at("nova-nix-fails")).unwrap();
        } else {
            let open = bench.hold("f");
            bench.fails(&["switch"]);
            drop(open);
        }
        std::fs::write(bench.at("f"), "mine").unwrap();
        let refusal = bench.fails(&["switch"]);
        assert!(refusal.contains("(file f)"), "{way}: {refusal}");
        assert_eq!(read(&bench.at("f")), "mine");
        bench.works(&["switch", "--force"]);
        assert_eq!(read(&bench.at("f")), "newer");
        let mut kept = std::fs::read_dir(bench.at("cache/state/replaced")).unwrap();
        assert_eq!(read(&kept.next().unwrap().unwrap().path()), "mine");
        bench.works(&["restore"]);
    }
}

#[test]
fn a_rollback_that_did_not_finish_is_finished_by_the_next_one() {
    let bench = bench();
    for text in ["one", "two", "three"] {
        bench.config(json!([bench.file("f", text)]));
        bench.works(&["switch"]);
    }
    let open = bench.hold("f");
    for _ in 0..2 {
        bench.fails(&["--rollback"]);
    }
    drop(open);
    assert_eq!(read(&bench.at("f")), "three");
    let said = bench.works(&["--rollback"]);
    assert_eq!(read(&bench.at("f")), "two", "{said}");
    assert!(said.contains("--switch-generation"), "{said}");
    bench.works(&["--rollback"]);
    assert_eq!(read(&bench.at("f")), "one");
    bench.works(&["restore"]);
}

#[test]
fn a_dry_run_lists_our_part_also_when_nova_nix_refuses_its_own() {
    let bench = bench();
    bench.config(json!([bench.file("f", "ours"), bench.explorer_value()]));
    let said = bench.works(&["dry-activate"]);
    assert!(said.contains("Explorer restarts"), "{said}");
    std::fs::write(bench.at("nova-nix-fails"), "").unwrap();
    let said = bench.works(&["dry-activate"]);
    assert!(
        said.contains("(file f)") && said.contains("it failed"),
        "{said}"
    );
    assert!(said.contains("A switch wouldn't start"), "{said}");
    assert!(bench.fails(&["switch"]).contains("nothing was changed"));
    assert!(!bench.at("f").exists());

    std::fs::remove_file(bench.at("nova-nix-fails")).unwrap();
    bench.config(json!([bench.file("f", "ours")]));
    let said = bench.works(&["dry-activate"]);
    assert!(!said.contains("Explorer"), "{said}");
}

#[test]
fn the_desktop_is_listed_set_and_put_back() {
    let bench = bench();
    let menu = "home/AppData/Roaming/Microsoft/Windows/Start Menu/Programs";
    let program = bench.at("home/tool.exe");
    std::fs::write(&program, "").unwrap();
    let link = bench.at(menu).join("Tool.lnk");
    let desktop = |pins: &[&Path]| {
        let shortcut = json!({ "path": link, "link": { "target": program, "appId": "Tool.1" } });
        json!([
            entry("taskbar", "taskbar.pins", json!({ "pins": pins })),
            entry("shortcut", "startMenu.shortcuts.Tool", shortcut),
        ])
    };
    // Those that a switch would write in the registry of this PC are only looked at.
    let off = json!({ "name": "nix-win-test", "enable": false, "command": null, "from": "hklm32" });
    let looked_at = [
        entry("startup", "startup.nix-win-test", off),
        entry(
            "fileManager",
            "shell.fileManager",
            json!({ "program": program }),
        ),
    ];
    let mut all = desktop(&[&link]);
    all.as_array_mut().unwrap().extend(looked_at);
    bench.config(all);
    let said = bench.works(&["dry-activate"]);
    for line in [
        "startup entry nix-win-test: on -> off, as administrator (startup.nix-win-test)",
        "open folders with ",
        "Tool.lnk to the taskbar (taskbar.pins)",
        "Tool.lnk (startMenu.shortcuts.Tool)",
        "Explorer restarts at the end",
    ] {
        assert!(said.contains(line), "{line} in {said}");
    }

    bench.config(desktop(&[&link]));
    // No administrator, and no Explorer.
    let said = bench.fails(&["switch"]);
    assert!(said.contains("prompt was declined"), "{said}");
    assert!(said.contains("wait for the Start Layout policy"), "{said}");
    assert!(link.exists());
    let layout = bench.at("cache/taskbar/LayoutModification.xml");
    assert!(read(&layout).contains("Tool.lnk"));
    let said = bench.fails(&["status"]);
    assert!(said.contains("Explorer has to restart"), "{said}");
    bench.works(&["restore"]);
    assert!(!link.exists() && !layout.exists());
}

// The commands that only look. A switch would write in the registry of this PC, so the tests of the
// engine have that, and `status` looks at a state that no switch made.
#[test]
fn a_file_manager_that_is_not_there_is_named_by_each_command_that_looks() {
    let bench = bench();
    let program = json!({ "program": "C:\\nix-win-test\\none.exe" });
    let manager = entry("fileManager", "shell.fileManager", program);
    bench.config(json!([manager]));
    let names_it = |said: &str| {
        let line = "none.exe isn't there; unless an app of the config brings it";
        assert!(said.contains(line), "{said}");
        assert!(said.contains("(shell.fileManager)"), "{said}");
    };
    for command in ["dry-activate", "check"] {
        names_it(&bench.works(&[command]));
    }
    std::fs::create_dir_all(bench.at("cache/state")).unwrap();
    std::fs::rename(bench.at("cache/plans"), bench.at("cache/state/plans")).unwrap();
    let mut plans = std::fs::read_dir(bench.at("cache/state/plans")).unwrap();
    let plan = plans.next().unwrap().unwrap().file_name();
    let generation = json!({ "number": 1, "made": 1, "plan": plan.to_str().unwrap(),
        "ended": { "partial": ["why it failed"] } });
    let state = json!({ "version": 1, "generations": [generation], "current": 1, "settings": [],
        "runs": [], "novaNix": false, "explorer": false });
    std::fs::write(bench.at("cache/state/state.json"), state.to_string()).unwrap();
    let said = bench.fails(&["status"]);
    names_it(&said);
    assert!(said.contains("why it failed"), "{said}");
}

#[test]
fn restore_restarts_explorer_as_a_switch_does_and_tells_what_it_left() {
    let bench = bench();
    bench.config(json!([bench.file("f", "ours"), bench.explorer_value()]));
    assert!(bench.works(&["switch"]).contains("Restarting Explorer"));
    std::fs::write(bench.at("f"), "mine").unwrap();
    let said = bench.works(&["restore"]);
    assert!(said.contains("Restarting Explorer"), "{said}");
    assert!(said.contains("except what is named above"), "{said}");
    assert_eq!(read(&bench.at("f")), "mine");
}

#[test]
fn what_failed_is_told_and_the_rest_is_done() {
    let bench = bench();
    let machine = format!("HKLM\\SOFTWARE\\{}", bench.key.rsplit('\\').next().unwrap());
    let machine = json!({ "key": machine, "name": "V", "value": 1 });
    let machine = entry("registry", "machine value", machine);
    bench.config(json!([machine, bench.binary("A", "01")]));
    let said = bench.fails(&["switch"]);
    assert!(said.contains("declined"), "{said}");
    assert!(bench.value("A").is_some());
    let status = bench.fails(&["status"]);
    assert!(status.contains("(machine value)"), "{status}");
    assert!(!status.contains("(registry A)"), "{status}");

    // nova-nix can fail after its dry run, but this stand-in fails before anything is changed.
    std::fs::write(bench.at("nova-nix-fails"), "").unwrap();
    bench.config(json!([
        bench.registry("C", json!(1)),
        bench.binary("A", "02")
    ]));
    let before = bench.value("A");
    let said = bench.fails(&["switch"]);
    assert!(said.contains("it failed"), "{said}");
    assert_eq!(bench.value("A"), before);
    std::fs::remove_file(bench.at("nova-nix-fails")).unwrap();
    bench.works(&["restore"]);
    assert_eq!(bench.value("A"), None);
}

#[test]
fn the_config_of_another_user_changes_nothing() {
    let bench = bench();
    bench.config_of("C:/Users/other", json!([bench.binary("A", "01")]));
    let said = bench.fails(&["switch"]);
    assert!(said.contains("C:/Users/other"), "{said}");
    assert_eq!(bench.value("A"), None);
    assert!(bench.works(&["dry-activate"]).contains("(registry A)"));
}

#[test]
fn a_switch_that_is_killed_can_be_taken_back_or_completed() {
    for command in ["restore", "switch"] {
        let bench = bench();
        bench.config(json!([
            bench.binary("A", "01"),
            bench.file("f", "ours"),
            bench.waiting_script(),
        ]));
        bench.kill_once_begun(&["switch"]);
        let status = bench.fails(&["status"]);
        assert!(status.contains("unfinished"), "{status}");
        let scripts = bench.at("cache/scripts");
        let left = |folder: &Path| std::fs::read_dir(folder).map_or(0, Iterator::count);
        assert_eq!(left(&scripts), 1);

        bench.works(&[command]);
        assert_eq!(left(&scripts), 0);
        assert_eq!(bench.at("f").exists(), command == "switch");
        bench.works(&["status"]);
        bench.works(&["restore"]);
        assert_eq!((bench.value("A"), bench.at("f").exists()), (None, false));
    }
}

#[test]
fn nova_nix_ends_with_the_win_rebuild_that_waits_for_it() {
    let bench = bench();
    std::fs::write(bench.at("nova-nix-waits"), "").unwrap();
    bench.config(json!([bench.registry("C", json!(1))]));
    bench.kill_once_begun(&["switch"]);
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(!bench.at("nova-nix-went-on").exists());
    bench.works(&["switch"]);
    assert!(bench.at("nova-nix-went-on").exists());
    bench.works(&["restore"]);
}

#[test]
fn every_command_that_a_message_names_does_what_the_user_asked_for() {
    type Journey = fn(&Bench) -> Vec<String>;
    // Three generations, then what the user did. Each gives what was said, with nothing in the way
    // any more, and the file has to end as named.
    let journeys: [(&str, &str, Journey); 9] = [
        ("an edit before a switch", "four", |bench| {
            std::fs::write(bench.at("f"), "mine").unwrap();
            bench.config(json!([bench.file("f", "four")]));
            vec![bench.fails(&["switch"])]
        }),
        ("a switch that failed", "four", |bench| {
            bench.config(json!([bench.file("f", "four")]));
            let open = bench.hold("f");
            let said = bench.fails(&["switch"]);
            drop(open);
            vec![said, bench.fails(&["status"])]
        }),
        ("a switch that was ended", "four", |bench| {
            bench.config(json!([bench.file("f", "four"), bench.waiting_script()]));
            bench.kill_once_begun(&["switch"]);
            vec![bench.fails(&["status"])]
        }),
        ("an edit before a rollback", "two", |bench| {
            std::fs::write(bench.at("f"), "mine").unwrap();
            vec![bench.fails(&["--rollback"])]
        }),
        ("a rollback that failed", "two", |bench| {
            let open = bench.hold("f");
            let said = bench.fails(&["--rollback"]);
            drop(open);
            vec![said, bench.fails(&["status"])]
        }),
        ("a rollback that was ended", "two", |bench| {
            bench.config(json!([bench.file("f", "two"), bench.waiting_script()]));
            bench.works(&["switch"]);
            bench.config(json!([bench.file("f", "five")]));
            bench.works(&["switch"]);
            bench.kill_once_begun(&["--rollback"]);
            vec![bench.fails(&["status"])]
        }),
        ("an edit after a rollback that failed", "two", |bench| {
            let open = bench.hold("f");
            bench.fails(&["--rollback"]);
            drop(open);
            std::fs::write(bench.at("f"), "mine").unwrap();
            vec![bench.fails(&["--rollback"])]
        }),
        ("a restore that failed", "theirs", |bench| {
            let open = bench.hold("f");
            let said = bench.fails(&["restore"]);
            drop(open);
            vec![said, bench.fails(&["status"])]
        }),
        ("a rollback after a restore", "one", |bench| {
            bench.works(&["restore"]);
            vec![bench.fails(&["--rollback"])]
        }),
    ];
    let check = |(name, ends_as, journey): (&str, &str, Journey)| {
        let bench = bench();
        std::fs::write(bench.at("f"), "theirs").unwrap();
        for text in ["one", "two", "three"] {
            bench.config(json!([bench.file("f", text)]));
            bench.works(&["switch"]);
        }
        let said = journey(&bench);
        for text in &said {
            let commands = named_commands(text);
            assert!(!commands.is_empty(), "{name}: {text}");
            for command in commands {
                // Another generation is another wish.
                if command.contains(&"NUMBER".to_string()) && ends_as != "one" {
                    continue;
                }
                let command = with_number_1(&command);
                let done = bench.works(&command);
                if command != ["--list-generations"] {
                    assert_eq!(read(&bench.at("f")), ends_as, "{name}: {text}{done}");
                    bench.works(&["status"]);
                }
            }
        }
        bench.works(&["restore"]);
        assert_eq!(read(&bench.at("f")), "theirs", "{name}");
    };
    std::thread::scope(|scope| {
        for journey in journeys {
            scope.spawn(move || check(journey));
        }
    });
}

#[test]
fn what_waits_for_explorer_goes_on_with_what_the_user_asked_for() {
    let bench = bench();
    std::fs::write(bench.at("f"), "theirs").unwrap();
    for text in ["one", "two"] {
        bench.config(json!([bench.file("f", text), bench.explorer_value()]));
        bench.works(&["switch"]);
    }
    for (args, ends_as) in [
        (&["switch"][..], "two"),
        (&["--rollback"], "one"),
        (&["restore"], "theirs"),
    ] {
        let said = [bench.works(args), bench.fails(&["status"])];
        for text in said {
            let commands = named_commands(&text);
            assert_eq!(commands.len(), 1, "{text}");
            bench.works(&with_number_1(&commands[0]));
            assert_eq!(read(&bench.at("f")), ends_as, "{text}");
        }
    }
}

#[test]
fn a_read_only_file_is_named_as_what_is_in_the_way() {
    let bench = bench();
    std::fs::write(bench.at("f"), "theirs").unwrap();
    let set = |read_only| {
        let mut rights = std::fs::metadata(bench.at("f")).unwrap().permissions();
        rights.set_readonly(read_only);
        std::fs::set_permissions(bench.at("f"), rights).unwrap();
    };
    set(true);
    bench.config(json!([bench.file("f", "ours")]));
    let said = bench.fails(&["switch"]);
    assert!(said.contains("is read-only"), "{said}");
    set(false);
    bench.works(&["switch"]);
    assert_eq!(read(&bench.at("f")), "ours");
    bench.works(&["restore"]);
}

#[test]
fn apps_come_and_go_with_the_generations_and_a_restore_leaves_them() {
    let bench = bench().with_npm("cache/npm", &[("theirs", "1.0.0"), ("old", "3.0.0")]);
    bench.config(json!(npm("none", &[("one", "1.0.0")])));
    let listed = bench.works(&["dry-activate"]);
    assert!(listed.contains("npm: install one 1.0.0"), "{listed}");
    assert!(!listed.contains("theirs"), "{listed}");
    assert_eq!(bench.apps(), ["old 3.0.0", "theirs 1.0.0"]);
    let status = bench.works(&["switch"]);
    assert!(status.contains("Generation 1 is current"), "{status}");
    assert_eq!(bench.apps(), ["old 3.0.0", "one 1.0.0", "theirs 1.0.0"]);
    let status = bench.works(&["status"]);
    assert!(
        status.contains("This PC is as the config wants it"),
        "{status}"
    );

    // Now the config says that what it doesn't have goes.
    let second = npm(
        "uninstall",
        &[("one", "2.0.0"), ("two", "1.0.0"), ("old", "3.0.0")],
    );
    bench.config(json!(second));
    let changes = [
        "npm: update one 1.0.0 -> 2.0.0",
        "npm: install two 1.0.0",
        "npm: uninstall theirs",
    ];
    for command in ["check", "dry-activate", "switch"] {
        let listed = bench.works(&[command]);
        for change in changes {
            assert!(listed.contains(&format!("\n  {change}\n")), "{listed}");
        }
    }
    assert_eq!(bench.apps(), ["old 3.0.0", "one 2.0.0", "two 1.0.0"]);

    let said = bench.works(&["--rollback"]);
    let lost = "npm: theirs was there, and nix-win uninstalled it since.";
    assert!(said.contains(lost), "{said}");
    assert_eq!(bench.apps(), ["old 3.0.0", "one 1.0.0"]);
    let status = bench.works(&["status"]);
    assert!(!status.contains("npm"), "{status}");

    let by_hand = bench.npm.as_ref().unwrap().join("apps/one");
    std::fs::remove_file(by_hand).unwrap();
    let status = bench.fails(&["status"]);
    assert!(status.contains("npm: install one 1.0.0"), "{status}");
    bench.works(&["--switch-generation", "1"]);

    assert!(
        bench
            .works(&["restore"])
            .contains("The apps stay installed")
    );
    assert_eq!(bench.apps(), ["old 3.0.0", "one 1.0.0"]);

    bench.config(json!(npm("uninstall", &[])));
    bench.works(&["switch"]);
    let status = bench.works(&["status"]);
    let left =
        "Apps that stay as they are:\n  npm: leave undeclared packages: no packages are declared";
    assert!(status.contains(left), "{status}");
    assert_eq!(bench.apps(), ["old 3.0.0", "one 1.0.0"]);
}

#[test]
fn an_app_that_fails_stops_neither_the_others_nor_the_settings() {
    let bench = bench().with_npm("cache/npm", &[]);
    let breaks = bench.at("cache/npm/breaks-one");
    std::fs::write(&breaks, "").unwrap();
    let mut entries = npm("none", &[("one", "1.0.0"), ("two", "1.0.0")]);
    entries.push(bench.file("f", "ours"));
    bench.config(json!(entries));
    let said = bench.fails(&["switch"]);
    let failed = "Failed:\n  npm: one: npm install failed: npm error one is broken";
    assert!(said.contains(failed), "{said}");
    assert!(
        said.contains("run win-rebuild switch to do the rest"),
        "{said}"
    );
    assert_eq!(bench.apps(), ["two 1.0.0"]);
    assert_eq!(read(&bench.at("f")), "ours");
    let listed = bench.works(&["--list-generations"]);
    assert!(listed.contains("in part, 1 failed"), "{listed}");
    let status = bench.fails(&["status"]);
    assert!(status.contains("npm: install one 1.0.0"), "{status}");

    std::fs::remove_file(breaks).unwrap();
    bench.works(&["switch"]);
    assert_eq!(bench.apps(), ["one 1.0.0", "two 1.0.0"]);
    bench.works(&["status"]);
}

#[test]
fn a_run_that_is_killed_at_the_apps_forgets_none_of_them() {
    for then in ["switch", "--rollback", "restore"] {
        let bench = bench().with_npm("cache/npm", &[]);
        bench.config(json!(npm("none", &[])));
        bench.works(&["switch"]);
        let mut entries = npm("none", &[("one", "1.0.0"), ("two", "1.0.0")]);
        entries.push(bench.file("f", "ours"));
        bench.config(json!(entries));
        let at = |name: &str| bench.at("cache/npm").join(name);
        std::fs::write(at("hold"), "").unwrap();
        let mut child = bench.command(&["switch"]);
        let mut child = child.stderr(Stdio::null()).spawn().unwrap();
        while !at("begun").exists() {
            assert_eq!(child.try_wait().unwrap(), None);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(at("hold")).unwrap();
        if then == "switch" {
            // An npm that was still at work would install it now.
            std::thread::sleep(std::time::Duration::from_secs(1));
            assert_eq!(bench.apps(), [""; 0]);
        }
        // As if npm had got that far.
        std::fs::write(at("apps/one"), ",\"one\":{\"version\":\"1.0.0\"}\r\n").unwrap();
        let status = bench.fails(&["status"]);
        assert!(status.contains("ended before it was done"), "{status}");
        assert!(status.contains("npm: install two"), "{status}");

        let said = bench.works(&[then]);
        let both = ["one 1.0.0", "two 1.0.0"];
        assert_eq!(
            bench.apps(),
            both[..if then == "switch" { 2 } else { 1 }],
            "{then}"
        );
        assert_eq!(bench.at("f").exists(), then == "switch");
        let is_named = said.contains("npm: leave one: a run that was to change it was stopped");
        assert_eq!(is_named, then == "--rollback", "{said}");
    }
}

#[test]
fn after_a_rollback_the_status_asks_no_more_than_the_rollback_did() {
    let bench = bench().with_npm("cache/npm", &[]);
    for (cleanup, apps) in [
        ("uninstall", &[("one", "1.0.0")][..]),
        ("none", &[("one", "1.0.0"), ("two", "1.0.0")]),
    ] {
        bench.config(json!(npm(cleanup, apps)));
        bench.works(&["switch"]);
    }
    let by_hand = bench.at("cache/npm/apps/mine");
    std::fs::write(by_hand, ",\"mine\":{\"version\":\"1.0.0\"}\r\n").unwrap();
    bench.works(&["--rollback"]);
    assert_eq!(bench.apps(), ["mine 1.0.0", "one 1.0.0"]);
    let status = bench.works(&["status"]);
    assert!(!status.contains("npm"), "{status}");
}

#[test]
fn with_a_cache_of_its_own_a_switch_changes_no_app_of_the_pc() {
    let bench = bench().with_npm("npm of the PC", &[]);
    bench.config(json!(npm("none", &[("one", "1.0.0")])));
    let said = bench.fails(&["switch"]);
    assert!(
        said.contains("npm: nothing is changed: NIX_WIN_CACHE is set"),
        "{said}"
    );
    assert_eq!(bench.apps(), [""; 0]);
}

// With a copy of this PC's Scoop, as in `scoop_real`.
#[test]
#[ignore = "slow: starts Scoop a dozen times"]
fn a_real_scoop_goes_from_generation_to_generation() {
    isolated(|sandbox| {
        let mut bench = bench();
        bench.env = sandbox.env();
        let cache = sandbox.path("").display().to_string();
        bench.env.push(("NIX_WIN_CACHE".into(), cache));
        let config = |cleanup: &str, rev: &str, apps: &[&str]| {
            let bucket = json!({ "name": "main", "url": sandbox.bucket_url(), "rev": rev });
            let settings = json!({
                "cleanup": cleanup, "buckets": [bucket], "keepData": [], "tokenFiles": {},
            });
            let settings = entry("scoop", "scoop", json!({ "settings": settings }));
            let app = |app: &&str| {
                let name = format!("main/{}", app.trim_end_matches('!'));
                let hold = app.ends_with('!').then_some(true);
                let app = json!({ "name": name, "hold": hold });
                entry("scoop", "scoop.list", json!({ "app": app }))
            };
            let apps = apps.iter().map(app);
            let program = sandbox.root().join("apps/tool/current/tool.exe");
            let file = bench.file("f", &format!("{}", program.display()));
            bench.config([settings, file].into_iter().chain(apps).collect());
        };
        let versions = || ["tool", "held", "old", "new"].map(|app| sandbox.version(app));
        let some = |version: &str| Some(version.to_string());
        let scoop_config = || read(&sandbox.path("config/scoop/config.json"));
        let before = scoop_config();

        for name in ["tool", "held", "old"] {
            sandbox.publish(&Manifest::new(name, "1.0"));
        }
        let first = sandbox.commit("one");
        config("none", &first, &["tool", "held!"]);
        let listed = bench.works(&["dry-activate"]);
        for line in [
            "add bucket main at",
            "install tool 1.0 from main",
            "install held 1.0 from main",
            "hold held",
        ] {
            assert!(listed.contains(&format!("\n  scoop: {line}")), "{listed}");
        }
        assert_eq!(versions(), [None, None, None, None]);
        bench.works(&["switch"]);
        assert_eq!(versions(), [some("1.0"), some("1.0"), None, None]);
        bench.works(&["status"]);

        let install = sandbox.command(&["install", "--no-update-scoop", "main/old"]);
        let output = SystemRunner.run(&install).unwrap();
        assert!(output.success(), "{}", output.reason());
        let data = sandbox.root().join("persist/old/data");
        assert!(data.exists());
        bench.works(&["status"]);

        for name in ["tool", "held"] {
            sandbox.publish(&Manifest::new(name, "2.0"));
        }
        sandbox.publish(&Manifest::new("new", "1.0"));
        let second = sandbox.commit("two");
        config("zap", &second, &["tool", "held!", "new"]);
        for command in ["check", "dry-activate", "switch"] {
            let listed = bench.works(&[command]);
            for line in [
                "update tool 1.0 -> 2.0",
                "install new 1.0 from main",
                "uninstall old, and delete its saved data",
                "leave held: ",
            ] {
                assert!(listed.contains(&format!("\n  scoop: {line}")), "{listed}");
            }
            assert_eq!(data.exists(), command != "switch");
        }
        assert_eq!(versions(), [some("2.0"), some("1.0"), None, some("1.0")]);
        let status = bench.works(&["status"]);
        assert!(
            status.contains("Apps that stay as they are:\n  scoop: leave held: "),
            "{status}"
        );

        let said = bench.works(&["--rollback"]);
        assert!(said.contains("scoop: uninstall new\n"), "{said}");
        assert!(
            said.contains("scoop: old was there, and nix-win uninstalled it"),
            "{said}"
        );
        assert_eq!(versions(), [some("1.0"), some("1.0"), None, None]);
        bench.works(&["restore"]);
        assert_eq!(versions(), [some("1.0"), some("1.0"), None, None]);
        assert!(!bench.at("f").exists());
        assert_eq!(scoop_config(), before);
    });
}

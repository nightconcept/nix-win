//! The options for the whole PC, evaluated by the real nova-nix with the inputs that
//! `example/flake.lock` pins. `just e2e` runs it.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

struct Config(tempfile::TempDir);

impl Config {
    fn new(settings: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for folder in ["lib", "modules", "data"] {
            copy(&repo.join(folder), &dir.path().join("nix-win").join(folder));
        }
        let copied = dir.path().join("nix-win/flake.nix");
        std::fs::copy(repo.join("flake.nix"), copied).unwrap();
        for name in ["flake.nix", "flake.lock"] {
            let text = std::fs::read_to_string(repo.join("example").join(name)).unwrap();
            let text = text
                .replace("path:..", "path:./nix-win")
                .replace("\"path\": \"..\"", "\"path\": \"./nix-win\"")
                .replace("modules = [", "modules = [ ./settings.nix");
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let home = "{ home.stateVersion = \"26.11\"; }";
        std::fs::write(dir.path().join("home.nix"), home).unwrap();
        std::fs::write(dir.path().join("settings.nix"), settings).unwrap();
        Self(dir)
    }

    fn run(&self, command: &str) -> Output {
        let flake = format!("{}#example", self.0.path().display());
        Command::new(env!("CARGO_BIN_EXE_win-rebuild"))
            .args([command, "--flake", &flake])
            .output()
            .unwrap()
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        match path.is_dir() {
            true => copy(&path, &target),
            false => drop(std::fs::copy(&path, &target).unwrap()),
        }
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn the_options_of_the_pc_become_its_settings() {
    let config = Config::new(
        r#"
        {
          system.defaults = {
            explorer.showFileExtensions = true;
            explorer.classicContextMenu = true;
            search.suggestions = false;
            privacy.location = false;
            CustomUserPreferences."Software\\X" = {
              Gone.type = "absent";
              Bytes = { type = "binary"; value = "0a0b"; };
              "" = "default";
            };
            CustomSystemPreferences."SOFTWARE\\X".Many = [ "a" "b" ];
          };
          services.MapsBroker = { startupType = "manual"; running = false; };
          services.WerSvc.startupType = "automaticDelayedStart";
          scheduledTasks."\\StartDVR".enable = false;
          scheduledTasks."\\nix-win-test\\made" = {
            program = "C:\\x.exe";
            arguments = "serve --port 1";
            triggers = [ { type = "logon"; } { type = "weekly"; at = "09:30"; days = [ "monday" ]; } ];
          };
          environment.variables.NIX_WIN_TEST = "x";
          environment.systemPath = [ "C:\\nix-win-test" ];
          windows.optionalFeatures.VirtualMachinePlatform = true;
          windows.removeApps = [ "nix-win-test.None" ];
          power.hibernate = false;
          system.activationScripts.nothing.text = "exit 0";
        }
        "#,
    );
    let built = config.run("build");
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{errors}");
    let path = String::from_utf8(built.stdout).unwrap();
    let text = std::fs::read_to_string(path.trim()).unwrap();
    let plan: Value = serde_json::from_str(&text).unwrap();
    let values = |kind: &str| -> Vec<Value> {
        let entries = plan["entries"].as_array().unwrap().iter();
        let of_kind = entries.filter(|entry| entry["kind"] == kind);
        of_kind.map(|entry| entry["value"].clone()).collect()
    };
    let registry = values("registry");
    let data = |name: &str| {
        let found: Vec<&Value> = registry.iter().filter(|v| v["name"] == name).collect();
        assert!(!found.is_empty(), "{name} in {registry:#?}");
        found.iter().map(|v| v["value"].clone()).collect::<Vec<_>>()
    };
    let dword = |number: u32| json!({ "type": "dword", "value": number });
    let text = |text: &str| json!({ "type": "string", "value": text });
    assert_eq!(data("HideFileExt"), [dword(0)]);
    assert_eq!(data("DisableSearchBoxSuggestions"), [dword(1)]);
    assert_eq!(data("SensorPermissionState"), [dword(0)]);
    assert_eq!(data("Value"), [text("Deny")]);
    assert_eq!(data("Gone"), [json!({ "type": "absent" })]);
    assert_eq!(
        data("Bytes"),
        [json!({ "type": "binary", "value": "0a0b" })]
    );
    assert_eq!(data(""), [text(""), text("default")]);
    let many = json!({ "type": "multiString", "value": ["a", "b"] });
    assert_eq!(data("Many"), [many]);
    assert_eq!(registry.len(), 9);

    let services = values("service");
    assert_eq!(
        services[0],
        json!({ "name": "MapsBroker", "startupType": "manual", "running": false })
    );
    assert_eq!(services[1]["startupType"], "automatic-delayed");
    let tasks = values("scheduledTask");
    let disabled = json!({ "path": "\\StartDVR", "enable": false });
    assert!(tasks.contains(&disabled), "{tasks:#?}");
    let made = tasks.iter().find(|task| task["create"] != Value::Null);
    let triggers = &made.unwrap()["create"]["triggers"];
    let weekly = json!({ "type": "weekly", "at": "09:30", "days": ["monday"] });
    assert_eq!(*triggers, json!([{ "type": "logon" }, weekly]));

    // This only reads the PC.
    let listed = config.run("dry-activate");
    let errors = String::from_utf8_lossy(&listed.stderr);
    assert!(listed.status.success(), "{errors}");
    let listed = String::from_utf8(listed.stdout).unwrap();
    for part in [
        "HKLM\\SOFTWARE\\X\\Many",
        "NIX_WIN_TEST",
        "\\nix-win-test\\made",
        "activation script nothing, as administrator",
    ] {
        assert!(listed.contains(part), "{part} in {listed}");
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn the_options_of_the_desktop_become_its_settings() {
    let config = Config::new(
        r#"
        {
          home-manager.users.example = {
            startup.Mine.command = "\"C:\\x.exe\" --background";
            startup.nix-win-theirs = { enable = false; from = "hklm32"; };
            shell.fileManager = "C:/x.exe";
            startMenu.shortcuts.Mine = { target = "C:/x.exe"; appId = "Mine.1"; };
            taskbar.pins = [ "Mine.1" "C:\\x.exe" { target = "Other.1"; generation = 2; } ];
          };
        }
        "#,
    );
    let built = config.run("build");
    let errors = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{errors}");
    let path = String::from_utf8(built.stdout).unwrap();
    let text = std::fs::read_to_string(path.trim()).unwrap();
    let plan: Value = serde_json::from_str(&text).unwrap();
    let find = |option: &str| {
        let option = format!("home-manager.users.example.{option}");
        let mut entries = plan["entries"].as_array().unwrap().iter();
        let entry = entries.find(|entry| entry["option"] == option.as_str());
        let entry = entry.unwrap_or_else(|| panic!("{option} in {plan:#}"));
        (entry["value"].clone(), entry["needsAdmin"] == true)
    };
    let command = "\"C:\\x.exe\" --background";
    let mine = json!({ "name": "Mine", "enable": true, "command": command, "from": "hkcu" });
    assert_eq!(find("startup.Mine"), (mine, false));
    let theirs = json!({ "name": "nix-win-theirs", "enable": false, "from": "hklm32" });
    assert_eq!(find("startup.nix-win-theirs"), (theirs, true));
    let manager = json!({ "program": "C:/x.exe" });
    assert_eq!(find("shell.fileManager"), (manager, false));
    let menu = "C:\\Users\\example\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs";
    let link = json!({ "target": "C:/x.exe", "appId": "Mine.1" });
    let shortcut = json!({ "path": format!("{menu}\\Mine.lnk"), "link": link });
    assert_eq!(find("startMenu.shortcuts.Mine"), (shortcut, false));
    let pins = json!(["Mine.1", "C:\\x.exe", { "target": "Other.1", "generation": 2 }]);
    assert_eq!(find("taskbar.pins"), (json!({ "pins": pins }), true));

    // This only reads the PC.
    let listed = config.run("dry-activate");
    let errors = String::from_utf8_lossy(&listed.stderr);
    assert!(listed.status.success(), "{errors}");
    let listed = String::from_utf8(listed.stdout).unwrap();
    for part in [
        "nix-win-theirs: on -> off, as administrator",
        "pin Mine.1, ",
    ] {
        assert!(listed.contains(part), "{part} in {listed}");
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn a_setting_that_makes_no_sense_stops_the_build() {
    let config = Config::new(
        r#"
        {
          scheduledTasks."\\T".arguments = "x";
          services.a = { startupType = "disabled"; running = true; };
          system.defaults.explorer.showFileExtensions = true;
          system.defaults.CustomUserPreferences."Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced".HideFileExt = 1;
        }
        "#,
    );
    let output = config.run("build");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    for part in [
        "sets arguments and no program",
        "can't be disabled and running",
        "both set HKCU",
    ] {
        assert!(errors.contains(part), "{part} in {errors}");
    }
}

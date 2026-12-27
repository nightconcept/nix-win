//! Runs the real nova-nix with the inputs `example/flake.lock` pins. `just e2e` runs it; the first
//! run downloads nixpkgs. Everything it does to this PC is in nix-win's cache folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn win_rebuild(command: &str, flake: &str) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_win-rebuild"))
        .args([command, "--flake", flake])
        .output()
        .unwrap();
    assert!(!Path::new(r"C:\nix").exists(), "an evaluation made C:\\nix");
    output
}

fn succeeded(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn plan_of(flake: &str) -> Value {
    let path = succeeded(&win_rebuild("build", flake));
    serde_json::from_str(&std::fs::read_to_string(path.trim()).unwrap()).unwrap()
}

fn value_of<'a>(plan: &'a Value, field: &str, wanted: &str) -> &'a Value {
    let entries = plan["entries"].as_array().unwrap();
    entries
        .iter()
        .map(|entry| &entry["value"])
        .find(|value| value[field] == wanted)
        .unwrap_or_else(|| panic!("no {field} {wanted} in {plan:#}"))
}

fn flake_with(home: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let nix_win = dir.path().join("nix-win");
    copy(&repo().join("lib"), &nix_win.join("lib"));
    copy(&repo().join("modules"), &nix_win.join("modules"));
    std::fs::copy(repo().join("flake.nix"), nix_win.join("flake.nix")).unwrap();
    for name in ["flake.nix", "flake.lock"] {
        let text = std::fs::read_to_string(repo().join("example").join(name)).unwrap();
        let text = text
            .replace("path:..", "path:./nix-win")
            .replace("\"path\": \"..\"", "\"path\": \"./nix-win\"");
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    std::fs::write(dir.path().join("home.nix"), home).unwrap();
    let flake = format!("{}#example", dir.path().display());
    (dir, flake)
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn the_example_builds_and_its_changes_are_listed() {
    let flake = format!("{}#example", repo().join("example").display());
    let plan = plan_of(&flake);
    let text = |path| value_of(&plan, "path", path)["text"].as_str().unwrap();
    assert_eq!(text(".hello"), "Hello from Windows, example.\n");
    assert_eq!(
        text(".config/git/config"),
        "[init]\n\tdefaultBranch = \"main\"\n\n[user]\n\temail = \"example@example.com\"\n\tname = \"Example\"\n"
    );
    assert_eq!(
        text(".config/starship.toml"),
        "add_newline = false\n\n[character]\nsuccess_symbol = \"[❯](green)\"\n"
    );
    assert_eq!(value_of(&plan, "name", "EDITOR")["value"], "code --wait");
    value_of(&plan, "name", "git");
    value_of(&plan, "name", "starship");

    let changes = succeeded(&win_rebuild("dry-activate", &flake));
    for part in [
        "nothing was changed",
        "starship.toml",
        "EDITOR",
        "install git",
    ] {
        assert!(changes.contains(part), "{part} in {changes}");
    }
    succeeded(&win_rebuild("check", &flake));
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn every_source_of_a_file_is_read() {
    let (dir, flake) = flake_with(
        r#"
        { lib, pkgs, inputs, ... }:
        {
          home.stateVersion = "26.11";
          home.file = {
            "folder".source = ./folder;
            "D:/nix-win-example/outside".text = "out\n";
            "from-input".source = "${inputs.nixpkgs}/lib/minfeatures.nix";
            "off" = { enable = false; text = "x"; };
          };
          xdg.configFile = {
            "a.json".source = (pkgs.formats.json { }).generate "a.json" { b = [ 1 null ]; };
            "a.toml".source = (pkgs.formats.toml { }).generate "a.toml" { b.c = "é"; };
            "a.ini".source = (pkgs.formats.ini { }).generate "a.ini" { b.c = 1; };
          };
          home.sessionPath = [ "$HOME/bin" ];
          home.activation.off = lib.mkIf false (lib.hm.dag.entryAnywhere "x");
        }
        "#,
    );
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    std::fs::write(dir.path().join("folder/raw"), "a\r\nb").unwrap();
    let plan = plan_of(&flake);
    let text = |path| value_of(&plan, "path", path)["text"].as_str().unwrap();
    assert_eq!(
        text(".config/a.json"),
        "{\n  \"b\": [\n    1,\n    null\n  ]\n}\n"
    );
    assert_eq!(text(".config/a.toml"), "[b]\nc = \"é\"\n");
    assert_eq!(text(".config/a.ini"), "[b]\nc=1\n");
    assert_eq!(text("D:/nix-win-example/outside"), "out\n");
    assert!(value_of(&plan, "path", "folder/raw")["sha256"].is_string());
    assert!(value_of(&plan, "path", "from-input")["sha256"].is_string());
    assert_eq!(
        value_of(&plan, "entry", r"C:\Users\example\bin"),
        &json!({ "entry": r"C:\Users\example\bin" })
    );
    assert!(!plan.to_string().contains("\"off\""));
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn what_windows_cannot_have_stops_the_build() {
    let (_dir, flake) = flake_with(
        r#"
        { lib, pkgs, ... }:
        {
          home.stateVersion = "26.11";
          home.file.".built".source = pkgs.runCommand "built" { } "echo > $out";
          home.activation.mine = lib.hm.dag.entryAnywhere "x";
          systemd.user.services.mine.Unit.Description = "x";
          launchd.agents.mine.enable = true;
          startup.mine.command = "x";
        }
        "#,
    );
    let output = win_rebuild("build", &flake);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stderr).unwrap();
    for part in [
        "home.file.\".built\" is made by a build",
        "use windows.activation.mine",
        "systemd.user.services has no counterpart",
        "launchd.agents has no counterpart",
        "startup.mine: not implemented yet",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

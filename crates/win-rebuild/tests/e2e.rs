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
    plan_at(&succeeded(&win_rebuild("build", flake)))
}

fn plan_at(path: &str) -> Value {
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
          home.file.".run" = { text = "x"; executable = true; };
          home.file.".shell".source = pkgs.writeShellScript "shell" "echo hi";
          home.file.".checked".source =
            (lib.hm.generators.mkDAGOrderedTomlFormat { inherit pkgs; schema = "/s.json"; }).generate "c" { a = 1; };
          home.sessionPath = [ "$HOME/bin" ];
          home.activation.off = lib.mkIf false (lib.hm.dag.entryAnywhere "x");
          systemd.user.services.off = lib.mkIf false { Unit.Description = "x"; };
          systemd.user.timers = lib.mkMerge [ (lib.mkIf false { off.Unit.Description = "x"; }) ];
          launchd.agents.off = { enable = lib.mkIf false true; config = lib.mkIf false { }; };
          home.sessionVariablesExtra = lib.mkIf false "x";
          xresources.properties.a = 1;
        }
        "#,
    );
    std::fs::create_dir_all(dir.path().join("folder/empty")).unwrap();
    std::fs::write(dir.path().join("folder/raw"), "a\r\nb").unwrap();
    let system = std::fs::read_to_string(dir.path().join("flake.nix")).unwrap();
    let version = "system.stateVersion = 1;";
    let system = system.replace(version, &format!("{version} scoop.apps = [ \"main/x\" ];"));
    std::fs::write(dir.path().join("flake.nix"), system).unwrap();

    let output = win_rebuild("build", &flake);
    let notes = String::from_utf8_lossy(&output.stderr);
    for part in [
        "home.file.\".run\".executable does nothing",
        "the folder folder/empty is empty",
        "scoop.apps does nothing, since scoop.enable is false",
        "home.file.\"C:/Users/example/.Xresources\".onChange is Bash, so it doesn't run",
    ] {
        assert!(notes.contains(part), "{part} in {notes}");
    }
    let plan = plan_at(&succeeded(&output));
    let text = |path| value_of(&plan, "path", path)["text"].as_str().unwrap();
    assert!(text(".shell").ends_with("\necho hi\n"));
    assert_eq!(text(".checked"), "a = 1\n");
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
          home.file.".input".source = pkgs.runCommand "input" { text = "lower"; } "echo $text | tr a-z A-Z > $out";
          home.file.".check".source = pkgs.writeTextFile { name = "check"; text = "x"; checkPhase = "sed -i s/x/y/ $target"; };
          home.file.".more".source = (pkgs.writeText "more" "x").overrideAttrs (old: { buildCommand = old.buildCommand + "echo y >> $target"; });
          home.file.".hook".source = (pkgs.writeText "hook" "x").overrideAttrs { postHook = "text=y"; };
          home.file.".both" = { text = "x"; source = pkgs.runCommand "both" { } "echo y > $out"; };
          home.file.".toml".source =
            ((lib.hm.generators.mkDAGOrderedTomlFormat { inherit pkgs; }).generate "c" { a = 1; }).overrideAttrs
              (old: { buildCommand = old.buildCommand + "check-jsonschema x; echo b >> $out"; });
          home.file.".mine" = lib.mkIf true { text = "x"; onChange = lib.mkForce "echo x"; };
          xdg.configFile."mine" = { text = "x"; onChange = "echo x"; };
          home.sessionVariablesExtra = "export A=1";
          home.extraBuilderCommands = "echo x";
          home.homeDirectory = lib.mkForce "C:/Users/other";
          home.sessionVariables.PAGER = "${pkgs.less}/bin/less";
          home.activation.mine = lib.hm.dag.entryAnywhere "x";
          systemd.user.services.mine.Unit.Description = "x";
          systemd.user.services.off = lib.mkIf false { Unit.Description = "x"; };
          systemd.user.startServices = false;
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
        "home.file.\".input\" is made by a build",
        "home.file.\".check\" is made by a build",
        "home.file.\".more\" is made by a build",
        "home.file.\".hook\" is made by a build",
        "home.file.\".both\" is made by a build",
        "home.file.\".toml\" is made by a build",
        "home.file.\".mine\".onChange is Bash",
        "xdg.configFile.mine.onChange is Bash",
        "home.sessionVariablesExtra is Bash",
        "home.extraBuilderCommands is Bash",
        "home.homeDirectory is C:/Users/other, but the profile is C:/Users/example",
        "home.sessionVariables.PAGER: '/nix/store/",
        "use windows.activation.mine",
        "systemd.user.services.mine has no counterpart",
        "systemd.user.startServices has no counterpart",
        "launchd.agents.mine has no counterpart",
        "startup.mine: not implemented yet",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert!(!text.contains("services.off"), "{text}");
}

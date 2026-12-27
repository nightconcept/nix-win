//! Scoop, winget and npm options through the real nova-nix, with the inputs `example/flake.lock` pins.
//! `just e2e` runs it. Reads no package manager of this PC.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const REV: &str = "0123456789012345678901234567890123456789";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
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

/// A flake with these inputs besides nix-win's own. Their hashes are wrong, so fetching one fails.
fn flake_with(inputs: &[(&str, Value)], module: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let nix_win = dir.path().join("nix-win");
    for part in ["lib", "modules", "data"] {
        copy(&repo().join(part), &nix_win.join(part));
    }
    std::fs::copy(repo().join("flake.nix"), nix_win.join("flake.nix")).unwrap();

    let example = |name: &str| std::fs::read_to_string(repo().join("example").join(name)).unwrap();
    let mut lock: Value = serde_json::from_str(&example("flake.lock")).unwrap();
    let relative = json!({ "type": "path", "path": "./nix-win" });
    lock["nodes"]["nix-win"]["locked"] = relative.clone();
    lock["nodes"]["nix-win"]["original"] = relative;
    let mut declared = String::new();
    for (name, original) in inputs {
        let mut locked = original.clone();
        locked["narHash"] = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into();
        if original["type"] != "tarball" {
            locked["rev"] = REV.into();
        }
        lock["nodes"][name] = json!({ "flake": false, "locked": locked, "original": original });
        lock["nodes"]["root"]["inputs"][name] = (*name).into();
        for (key, value) in original.as_object().unwrap() {
            declared += &format!("{name}.{key} = {value};\n");
        }
        declared += &format!("{name}.flake = false;\n");
    }
    std::fs::write(dir.path().join("flake.lock"), lock.to_string()).unwrap();
    let flake = example("flake.nix")
        .replace("path:..", "path:./nix-win")
        .replace(
            "inputs = {\n    nixpkgs.url",
            &format!("inputs = {{\n{declared}    nixpkgs.url"),
        )
        .replace(
            "home-manager.users.example = import ./home.nix;",
            "imports = [ ./host ]; _module.args.inputs = inputs;",
        );
    std::fs::write(dir.path().join("flake.nix"), flake).unwrap();
    std::fs::create_dir(dir.path().join("host")).unwrap();
    std::fs::write(dir.path().join("host/default.nix"), module).unwrap();
    dir
}

fn win_rebuild(command: &str, dir: &Path) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_win-rebuild"))
        .args([command, "--flake"])
        .arg(format!("{}#example", dir.display()))
        .env("PATH", format!(r"{};C:\Windows\System32", dir.display()))
        .output()
        .unwrap();
    assert!(!Path::new(r"C:\nix").exists(), "an evaluation made C:\\nix");
    output
}

fn errors(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn plan_of(output: &Output) -> Value {
    assert!(output.status.success(), "{}", errors(output));
    let path = String::from_utf8(output.stdout.clone()).unwrap();
    serde_json::from_str(&std::fs::read_to_string(path.trim()).unwrap()).unwrap()
}

/// What the entries of a kind have under `field`.
fn values(plan: &Value, kind: &str, field: &str) -> Vec<Value> {
    let entries = plan["entries"].as_array().unwrap().iter();
    let ours = entries.filter(|entry| entry["kind"] == kind);
    ours.filter_map(|entry| entry["value"].get(field).cloned())
        .collect()
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn apps_come_from_locked_buckets_that_are_never_fetched() {
    let dir = flake_with(
        &[
            (
                "main",
                json!({ "type": "github", "owner": "ScoopInstaller", "repo": "Main" }),
            ),
            (
                "private",
                json!({ "type": "git", "url": "https://me:s3cret@forge.example/a/b.git" }),
            ),
        ],
        r#"
        { inputs, lib, ... }:
        {
          scoop = {
            enable = true;
            buckets = { inherit (inputs) main; mine = inputs.private; versions = inputs.main; };
            apps = [ "main/git" { name = "mine/tool"; hold = true; } { name = "main/jq"; hold = false; } ];
            names = { wezterm = "mine/wezterm"; ghostty = "mine/ghostty"; less = null; python312 = "mine/py"; };
            onActivation.cleanup = "zap";
            keepData = [ "tool" ];
            tokenFiles."forge.example" = "C:/Users/example/no-such-token";
          };
          home-manager.users.example = { pkgs, ... }: {
            home.stateVersion = "26.11";
            home.packages = [
              pkgs.ripgrep pkgs.gnupg pkgs.less
              pkgs.nodejs (pkgs.nodejs_24.override { }) pkgs.lua5_1 pkgs.python312
            ];
            programs.git = { enable = true; lfs.enable = true; };
            programs.ssh = { enable = true; enableDefaultConfig = false; };
            programs.starship.enable = true;
            programs.mise.enable = true;
            programs.wezterm.enable = true;
            programs.ghostty = { enable = true; systemd.enable = false; };
            programs.gh.enable = true;
            programs.gh.package = pkgs.gh;
            xdg.configFile."gh/config.yml".enable = pkgs.lib.mkForce false;
            programs.zoxide.enable = true;
          };
        }
        "#,
    );
    let output = win_rebuild("build", dir.path());
    let plan = plan_of(&output);
    let notes = errors(&output);
    assert!(!notes.contains("Fetching"), "{notes}");
    assert!(
        notes.contains("scoop.buckets.mine: the login in its URL isn't used"),
        "{notes}"
    );
    assert!(!notes.contains("s3cret") && !plan.to_string().contains("s3cret"));

    let settings = &values(&plan, "scoop", "settings")[0];
    assert_eq!(
        settings["buckets"],
        json!([
            { "name": "main", "url": "https://github.com/ScoopInstaller/Main.git", "rev": REV },
            { "name": "mine", "url": "https://forge.example/a/b.git", "rev": REV },
            { "name": "versions", "url": "https://github.com/ScoopInstaller/Main.git", "rev": REV },
        ])
    );
    assert_eq!(settings["cleanup"], "zap");
    assert_eq!(
        values(&plan, "scoop", "app"),
        [
            json!({ "name": "main/git", "hold": null }),
            json!({ "name": "mine/tool", "hold": true }),
            json!({ "name": "main/jq", "hold": false }),
        ]
    );
    let mut apps = values(&plan, "package", "app");
    apps.sort_by_key(Value::to_string);
    assert_eq!(
        apps,
        [
            "main/gh",
            "main/git",
            "main/git-lfs",
            "main/gpg",
            "main/mise",
            "main/nodejs-lts",
            "main/ripgrep",
            "main/starship",
            "main/zoxide",
            "mine/ghostty",
            "mine/py",
            "mine/wezterm",
            "versions/lua51",
            "versions/nodejs24",
        ]
    );
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn a_version_that_an_overlay_chooses_is_kept() {
    let github = json!({ "type": "github", "owner": "ScoopInstaller", "repo": "Main" });
    let build = |packages: &str| {
        let module = r#"
        { inputs, ... }:
        {
          scoop.enable = true;
          scoop.buckets = { inherit (inputs) main; versions = inputs.main; };
          nixpkgs.overlays = [
            (_final: prev: {
              nodejs = prev.nodejs_22;
              go = prev.go_1_26;
              ripgrep = prev.ripgrep.overrideAttrs { version = "0.0.1"; };
            })
          ];
          home-manager.users.example = { pkgs, ... }: {
            home.stateVersion = "26.11";
            home.packages = [ PACKAGES ];
          };
        }
        "#;
        let main = [("main", github.clone())];
        let dir = flake_with(&main, &module.replace("PACKAGES", packages));
        win_rebuild("build", dir.path())
    };
    let plan = plan_of(&build("pkgs.nodejs pkgs.ripgrep"));
    let mut apps = values(&plan, "package", "app");
    apps.sort_by_key(Value::to_string);
    assert_eq!(apps, ["main/ripgrep", "versions/nodejs22"]);

    let text = errors(&build("pkgs.go pkgs.lz4"));
    for part in [
        "home.packages has go_1_26, and nix-win knows no Scoop app of that version; set scoop.names.go_1_26 to one, such as \"main/go\"",
        "home.packages has lz4, and nix-win knows no Scoop app for it; set scoop.names.lz4 to one, such as \"main/lz4\"",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn what_cannot_be_installed_stops_the_build() {
    let dir = flake_with(
        &[(
            "tarball",
            json!({ "type": "tarball", "url": "https://h/a.tar.gz" }),
        )],
        r#"
        { inputs, ... }:
        {
          scoop = {
            enable = true;
            buckets = { folder = ./.; archive = inputs.tarball; text = "https://me:s3cret@h/x"; };
            apps = [ "archive/one" "extras/two" "three" ];
          };
          winget = { enable = true; packages = [ "A.App" ]; };
          npm = { enable = true; packages = [ "t3" ]; };
          nix-win.versionsFile = ./versions.json;
          home-manager.users.example = { pkgs, ... }: {
            home.stateVersion = "26.11";
            home.packages = [ pkgs.hello pkgs.git pkgs.go_1_27 pkgs.python312 ];
          };
        }
        "#,
    );
    std::fs::write(
        dir.path().join("host/versions.json"),
        r#"{ "npm": { "t3": "1.0.0" } }"#,
    )
    .unwrap();
    let output = win_rebuild("build", dir.path());
    assert!(!output.status.success());
    let text = errors(&output);
    for part in [
        "scoop.buckets.folder: it isn't an input of your flake",
        "scoop.buckets.text: it isn't an input of your flake",
        "scoop.buckets.archive: the input 'tarball' is a tarball",
        "scoop.buckets has no extras, for extras/two",
        "write it like main/three",
        "scoop.buckets has no main, for main/git",
        "home.packages has hello, and nix-win knows no Scoop app for it; set scoop.names.hello",
        "home.packages has go_1_27, and nix-win knows no Scoop app of that version; set scoop.names.go_1_27 to one, such as \"main/go\"",
        "home.packages has python312, and",
        "winget.packages: no version of A.App in ",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    for part in ["s3cret", "for archive/one", "t3"] {
        assert!(!text.contains(part), "{part} in {text}");
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn update_versions_makes_the_file_the_next_build_reads() {
    let dir = flake_with(
        &[],
        r#"
        {
          nix-win.versionsFile = ./versions.json;
          npm = { enable = true; packages = [ "@a/b" "t3" "t3" ]; };
          winget = { packages = [ "A.App" ]; absent = [ "A.Bad" ]; };
        }
        "#,
    );
    let npm = "@if \"%1\"==\"view\" echo \"1.2.3\"\r\n";
    std::fs::write(dir.path().join("npm.cmd"), npm).unwrap();
    assert!(errors(&win_rebuild("build", dir.path())).contains("no version of @a/b, t3 in "));

    let output = win_rebuild("update-versions", dir.path());
    assert!(output.status.success(), "{}", errors(&output));
    let file = std::fs::read_to_string(dir.path().join("host/versions.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&file).unwrap(),
        json!({ "npm": { "@a/b": "1.2.3", "t3": "1.2.3" } })
    );

    let output = win_rebuild("build", dir.path());
    let notes = errors(&output);
    for part in ["winget.packages does nothing", "winget.absent does nothing"] {
        assert!(notes.contains(part), "{part} in {notes}");
    }
    let apps = values(&plan_of(&output), "npm", "app");
    assert_eq!(
        apps,
        [
            json!({ "name": "@a/b", "version": "1.2.3" }),
            json!({ "name": "t3", "version": "1.2.3" }),
        ]
    );
}

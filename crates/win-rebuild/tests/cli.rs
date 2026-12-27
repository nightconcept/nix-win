use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

fn win_rebuild(args: &[&str]) -> Output {
    let cache = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_win-rebuild"))
        .args(args)
        .env("NIX_WIN_CACHE", cache.path())
        .env("NIX_WIN_NOVA_NIX", cache.path().join("none.exe"))
        .output()
        .unwrap()
}

/// Runs a command with a stand-in for nova-nix that answers with `plan` and `errors`.
fn with_stand_in(plan: Value, errors: &str, exit: u8, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    with_stand_in_at(dir.path(), plan, errors, exit, args)
}

/// Finds only the programs of Windows itself, and those in `dir`.
fn with_stand_in_at(dir: &Path, plan: Value, errors: &str, exit: u8, args: &[&str]) -> Output {
    let at = |name: &str| dir.join(name);
    let declared = json!({ "inputs": {}, "arguments": [] });
    std::fs::write(at("flake.nix"), "").unwrap();
    let lock = json!({ "version": 7, "root": "root", "nodes": { "root": {} } });
    std::fs::write(at("flake.lock"), lock.to_string()).unwrap();
    std::fs::write(at("declared.json"), declared.to_string()).unwrap();
    std::fs::write(at("plan.json"), json!({ "plan": plan }).to_string()).unwrap();
    std::fs::write(at("errors.txt"), errors).unwrap();
    std::fs::write(
        at("nova-nix.cmd"),
        format!(
            "@echo off\r\n\
             if \"%1\"==\"pc\" type \"%~dp0errors.txt\" & exit /b {exit}\r\n\
             if \"%~n8\"==\"declared\" type \"%~dp0declared.json\" & exit /b 0\r\n\
             type \"%~dp0errors.txt\" 1>&2\r\n\
             type \"%~dp0plan.json\"\r\n\
             exit /b {exit}\r\n"
        ),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_win-rebuild"))
        .args(args)
        .arg("--flake")
        .arg(format!("{}#pc", dir.display()))
        .env("PATH", format!(r"{};C:\Windows\System32", dir.display()))
        .env("NIX_WIN_CACHE", at("cache"))
        .env("NIX_WIN_NOVA_NIX", at("nova-nix.cmd"))
        .output()
        .unwrap()
}

fn shown(output: &Output) -> String {
    let both = [output.stdout.as_slice(), &output.stderr].concat();
    String::from_utf8(both).unwrap()
}

#[test]
fn no_output_shows_a_login() {
    const URL: &str = "see https://me:p@s/s3cret@forge.example/a?token=s3cret";
    let plan = |notes: Value, errors: Value| {
        json!({
            "version": 1, "user": { "name": "u", "home": "C:/Users/u" },
            "entries": [], "notes": notes, "errors": errors,
        })
    };
    let good = || plan(json!([URL]), json!([]));
    for (output, succeeds) in [
        (with_stand_in(good(), URL, 0, &["build"]), true),
        (with_stand_in(good(), URL, 0, &["check"]), true),
        (with_stand_in(good(), URL, 0, &["dry-activate"]), true),
        (with_stand_in(good(), URL, 1, &["build"]), false),
        (
            with_stand_in(good(), URL, 1, &["build", "--show-trace"]),
            false,
        ),
        (
            with_stand_in(plan(json!([]), json!([URL])), "", 0, &["build"]),
            false,
        ),
        (
            win_rebuild(&[
                "build",
                "--flake",
                "https://me:p@s/s3cret@forge.example/a#pc",
            ]),
            false,
        ),
    ] {
        let text = shown(&output);
        assert_eq!(output.status.success(), succeeds, "{text}");
        let is_shown = text.contains("https://forge.example/a?…");
        assert!(is_shown || text.contains("not a URL"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }
    let output = win_rebuild(&["build", "https://me:s3cret@forge.example/a"]);
    let text = shown(&output);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text.contains("https://forge.example/a") && !text.contains("s3cret"),
        "{text}"
    );
}

fn npm_plan(versions_file: &Path, apps: Value) -> Value {
    let entry = |value: Value| {
        json!({
            "kind": "npm", "level": "system", "option": "npm.packages",
            "needsAdmin": false, "value": value,
        })
    };
    let settings = json!({ "cleanup": "none", "versionsFile": versions_file });
    let mut entries = vec![entry(json!({ "settings": settings }))];
    for app in apps.as_array().unwrap() {
        entries.push(entry(json!({ "app": app })));
    }
    json!({ "version": 1, "user": null, "entries": entries, "notes": [], "errors": [] })
}

/// Lists `one` at 1.0.0, offers 2.0.0 of it and nothing else, and writes down what it was asked.
const NPM: &str = "@echo off\r\n\
     echo %*>>\"%~dp0asked.txt\"\r\n\
     if \"%1\"==\"ls\" echo {\"dependencies\":{\"one\":{\"version\":\"1.0.0\"}}}& exit /b 0\r\n\
     if \"%~2\"==\"one\" echo \"2.0.0\"& exit /b 0\r\n\
     if \"%~2\"==\"one@2.0.0\" echo \"2.0.0\"& exit /b 0\r\n\
     echo npm error 404 https://me:s3cret@h/x 1>&2\r\n\
     exit /b 1\r\n";

#[test]
fn a_dry_run_lists_the_apps_and_changes_none() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("npm.cmd"), NPM).unwrap();
    let apps = json!([
        { "name": "one", "version": "2.0.0" }, { "name": "two", "version": "1.0.0" },
    ]);
    let plan = npm_plan(&dir.path().join("versions.json"), apps);
    let run = |command: &str| {
        let output = with_stand_in_at(dir.path(), plan.clone(), "", 0, &[command]);
        let text = shown(&output);
        assert!(output.status.success(), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
        text
    };
    let problem = "npm: two: can't get version 1.0.0";
    let text = run("dry-activate");
    for part in [
        "declared: 2 from npm",
        "npm: update one 1.0.0 -> 2.0.0",
        problem,
    ] {
        assert_eq!(text.matches(part).count(), 1, "{part} in {text}");
    }
    assert!(!text.contains("install two"), "{text}");
    assert_eq!(run("check").matches(problem).count(), 1);
    let asked = std::fs::read_to_string(dir.path().join("asked.txt")).unwrap();
    assert!(!asked.contains("install"), "{asked}");

    std::fs::remove_file(dir.path().join("asked.txt")).unwrap();
    run("build");
    assert!(!dir.path().join("asked.txt").exists());
}

#[test]
fn update_versions_writes_what_it_could_read_and_names_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("npm.cmd"), NPM).unwrap();
    let file = dir.path().join("versions.json");
    let apps = json!([
        { "name": "one", "version": null }, { "name": "two", "version": "1.0.0" },
    ]);
    std::fs::write(&file, r#"{"npm":{"two":"1.0.0"}}"#).unwrap();
    let plan = npm_plan(&file, apps);
    let output = with_stand_in_at(dir.path(), plan.clone(), "", 0, &["build"]);
    assert!(!output.status.success());
    assert!(shown(&output).contains("`win-rebuild update-versions` adds it"));

    let output = with_stand_in_at(dir.path(), plan, "", 0, &["update-versions"]);
    let text = shown(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("npm: one 2.0.0, new here"), "{text}");
    assert!(text.contains("npm: two: "), "{text}");
    assert!(!text.contains("s3cret"), "{text}");
    let versions = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        versions,
        "{\n  \"npm\": {\n    \"one\": \"2.0.0\",\n    \"two\": \"1.0.0\"\n  }\n}\n"
    );
}

#[test]
fn a_folder_without_a_flake_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let flake = format!("{}#pc", dir.path().display());
    for command in ["build", "check", "dry-activate"] {
        let output = win_rebuild(&[command, "--flake", &flake]);
        assert!(!output.status.success());
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.contains("has no flake.nix"), "{text}");
        assert!(text.contains(dir.path().to_str().unwrap()), "{text}");
    }
}

#[test]
fn the_elevated_step_is_reached_and_takes_no_other_arguments() {
    let output = win_rebuild(&["elevated-step"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(shown(&output).contains("wrong arguments for the elevated step"));
}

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

#[test]
fn switch_refuses() {
    let output = win_rebuild(&["switch"]);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("switch is not implemented yet"), "{text}");
}

/// Runs a command with a stand-in for nova-nix that answers with `plan` and `errors`.
fn with_stand_in(plan: Value, errors: &str, exit: u8, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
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
        .arg(format!("{}#pc", dir.path().display()))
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

#[test]
fn build_and_check_name_what_is_not_implemented() {
    let plan = json!({
        "version": 1, "user": { "name": "u", "home": "C:/Users/u" },
        "entries": [{
            "kind": "package", "level": "home", "option": "home.packages",
            "needsAdmin": false, "value": { "name": "ripgrep" },
        }],
        "notes": [], "errors": [],
    });
    for command in ["build", "check", "dry-activate"] {
        let output = with_stand_in(plan.clone(), "", 0, &[command]);
        let text = shown(&output);
        assert!(output.status.success(), "{text}");
        assert_eq!(
            text.matches("install ripgrep (home.packages)").count(),
            1,
            "{text}"
        );
    }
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

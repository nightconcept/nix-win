use std::process::{Command, Output};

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

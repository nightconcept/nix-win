//! Reads this PC's own packages and prints the counts. Changes nothing. Run it with `just smoke`.

use std::process::Command;

use nix_win_packages::scoop::{App, Bucket, Cleanup, Desired, Scoop, Setup, compare};
use nix_win_packages::{Activation, SystemRunner, npm, winget};

fn git(folder: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// No test reads Windows' own lists of apps, so cleanup can't tell which ones Scoop installed.
struct NotRead;

impl winget::WindowsApps for NotRead {
    fn read(&self) -> anyhow::Result<Vec<winget::Entry>> {
        anyhow::bail!("not read in a test")
    }
}

#[test]
#[ignore = "reads the real PC"]
fn read_this_pc() {
    let temp = tempfile::tempdir().unwrap();
    let setup = Setup::locate(|name| std::env::var(name).ok(), temp.path().into()).unwrap();
    let buckets = setup.root.join("buckets");
    let scoop = Scoop {
        runner: &SystemRunner,
        setup,
    };
    let mut desired = Desired {
        cleanup: Cleanup::Zap,
        ..Desired::default()
    };
    for entry in std::fs::read_dir(buckets).unwrap() {
        let entry = entry.unwrap();
        desired.buckets.push(Bucket {
            name: entry.file_name().to_string_lossy().into(),
            url: git(&entry.path(), &["config", "--get", "remote.origin.url"]),
            rev: git(&entry.path(), &["rev-parse", "HEAD"]),
        });
    }
    let observed = scoop.read(&desired).unwrap();
    for app in observed
        .apps
        .iter()
        .filter(|app| !app.failed && !app.global)
    {
        if let Some(bucket) = &app.bucket {
            desired.apps.push(App {
                bucket: bucket.clone(),
                name: app.name.clone(),
                hold: app.held.then_some(true),
            });
        }
    }
    let observed = scoop.read(&desired).unwrap();
    println!(
        "scoop: {} apps, {} buckets",
        observed.apps.len(),
        observed.buckets.len()
    );
    let plan = compare(&desired, &observed, Activation::Switch).unwrap();
    for change in &plan.changes {
        println!("  would: {change}");
    }
    for problem in &plan.problems {
        println!("  problem: {problem}");
    }

    let scoop_apps = vec![
        scoop.setup.root.join("apps"),
        scoop.setup.global.join("apps"),
    ];
    let winget = winget::Winget {
        scoop_apps,
        windows: &NotRead,
        runner: &SystemRunner,
        program: "winget.exe".into(),
        scratch: temp.path().into(),
    };
    let wanted = winget::Desired {
        packages: vec![winget::Package {
            id: "Mozilla.Firefox".into(),
            version: Some("1.0".into()),
            source: "winget".into(),
            allow_downgrade: false,
        }],
        cleanup: winget::Cleanup::Uninstall,
        ..winget::Desired::default()
    };
    let observed = winget.read(&wanted).unwrap();
    println!("winget: {} packages", observed.packages.len());
    let plan = winget::compare(&wanted, &observed).unwrap();
    for change in &plan.changes {
        println!("  would: {change}");
    }
    for problem in &plan.problems {
        println!("  problem: {problem}");
    }
    println!("  latest: {:?}", winget.latest(&wanted));

    let npm = npm::Npm {
        runner: &SystemRunner,
        program: "npm.cmd".into(),
        env: Vec::new(),
    };
    let observed = npm.read().unwrap();
    println!(
        "npm: {} packages, npm itself included",
        observed.packages.len()
    );
    let wanted = npm::Desired {
        packages: vec![npm::Package {
            name: "npm-check-updates".into(),
            version: "1.0.0".into(),
        }],
        ..npm::Desired::default()
    };
    println!("  latest: {:?}", npm.latest(&wanted));
}

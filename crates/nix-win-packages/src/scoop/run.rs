use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, anyhow, bail};

use super::compare::list;
use super::config::{TokenConfig, UpdatesPaused};
use super::read::has_record;
use super::{Desired, Manifest, Observed, Scoop, closure, is_nightly};
use crate::run::{run, run_ok};
use crate::{Action, Change, Manager, Output, Plan, Report};

const SCOOP: Manager = Manager::Scoop;

fn lower(change: &Change) -> String {
    change.name.to_ascii_lowercase()
}

/// The version a change ends at, when it needs a download.
fn new_version(action: &Action) -> Option<&str> {
    match action {
        Action::Install { version, .. } => version.as_deref(),
        Action::Update { to, .. } | Action::Downgrade { to, .. } | Action::Reinstall { to, .. } => {
            Some(to)
        }
        _ => None,
    }
}

impl Scoop<'_> {
    /// Carry out a plan that `compare` made from the same `desired` and `observed`.
    ///
    /// Everything is downloaded before the first app changes. An app that can't be downloaded keeps its
    /// installed version, and so does everything that version needs.
    pub fn apply(&self, desired: &Desired, observed: &Observed, plan: &Plan) -> Report {
        let mut report = match Report::begin(plan) {
            Ok(report) => report,
            Err(blocked) => return blocked,
        };
        let failed_buckets = self.pin_all(desired, plan, &mut report);
        // Apps with a failed step: their other steps are skipped.
        let mut failed: BTreeSet<String> = plan
            .problems
            .iter()
            .map(|p| p.name.to_ascii_lowercase())
            .collect();
        for change in plan
            .changes
            .iter()
            .filter(|c| new_version(&c.action).is_some())
        {
            let bucket = change.source.clone().unwrap_or_default();
            let result = if failed_buckets.contains(&bucket.to_ascii_lowercase()) {
                Err(anyhow!("bucket {bucket} is not at its locked commit"))
            } else {
                self.download(change, observed)
            };
            if let Err(error) = result {
                report.problem(SCOOP, &change.name, &error);
                failed.insert(lower(change));
            }
        }

        let updates = |change: &Change| {
            matches!(
                change.action,
                Action::Update { .. } | Action::Downgrade { .. }
            ) && !failed.contains(&lower(change))
        };
        let paused = plan
            .changes
            .iter()
            .any(updates)
            .then(|| UpdatesPaused::begin(&self.setup.config));
        if let Some(Err(error)) = &paused {
            report.problem(SCOOP, "updates", error);
        }
        let can_update = !matches!(paused, Some(Err(_)));

        for change in &plan.changes {
            let key = lower(change);
            let is_update = matches!(
                change.action,
                Action::Update { .. } | Action::Downgrade { .. }
            );
            if failed.contains(&key) || is_update && !can_update {
                failed.insert(key);
                continue;
            }
            let result = match &change.action {
                Action::Pin { .. } | Action::Leave { .. } | Action::Uninstall | Action::Purge => {
                    continue;
                }
                Action::Hold => self.set_hold(&change.name, true),
                Action::Unhold => self.set_hold(&change.name, false),
                action => self.install(change, action),
            };
            if !report.record(change, result) {
                failed.insert(key);
            }
        }
        drop(paused);
        self.remove_all(observed, plan, &failed, &mut report);
        report
    }

    fn pin_all(&self, desired: &Desired, plan: &Plan, report: &mut Report) -> BTreeSet<String> {
        let mut failed = BTreeSet::new();
        for change in &plan.changes {
            if !matches!(change.action, Action::Pin { .. }) {
                continue;
            }
            let mut buckets = desired.buckets.iter();
            let bucket = buckets.find(|bucket| bucket.name == change.name);
            let result = bucket
                .context("this bucket is not declared")
                .and_then(|bucket| self.pin(bucket));
            if !report.record(change, result) {
                failed.insert(lower(change));
            }
        }
        failed
    }

    fn remove_all(
        &self,
        observed: &Observed,
        plan: &Plan,
        failed: &BTreeSet<String>,
        report: &mut Report,
    ) {
        let needs: BTreeMap<String, &[String]> = observed
            .apps
            .iter()
            .map(|app| {
                let depends = app.depends.as_deref().unwrap_or_default();
                (app.name.to_ascii_lowercase(), depends)
            })
            .collect();
        let still_needed = closure(failed.iter().cloned(), |app| {
            needs.get(app).copied().unwrap_or_default()
        });
        let purged: BTreeSet<String> = plan
            .changes
            .iter()
            .filter(|change| change.action == Action::Purge)
            .map(lower)
            .collect();
        for change in &plan.changes {
            if change.action != Action::Uninstall || still_needed.contains(&lower(change)) {
                continue;
            }
            let purge = purged.contains(&lower(change));
            if report.record(change, self.uninstall(&change.name, purge)) && purge {
                report.done.push(Change {
                    action: Action::Purge,
                    ..change.clone()
                });
            }
        }
    }

    fn scoop(&self, args: &[&str]) -> Result<Output> {
        let cmd = self.command(args.iter().copied());
        run(self.runner, &cmd, &format!("scoop {}", args[0]))
    }

    /// Fetch and check every file of the app into Scoop's cache.
    fn download(&self, change: &Change, observed: &Observed) -> Result<()> {
        let app = reference(change);
        let mut cmd = self.command(["download", app.as_str(), "-u"]);
        let manifest = manifest(change, observed);
        let private = self.setup.private_host.as_ref().filter(|host| {
            let prefix = host.url_prefix.trim_end_matches('/').to_ascii_lowercase() + "/";
            manifest.is_some_and(|manifest| {
                let mut urls = manifest.urls.iter();
                urls.any(|url| url.to_ascii_lowercase().starts_with(&prefix))
            })
        });
        let config = private
            .map(|host| TokenConfig::create(&self.setup, host))
            .transpose()?;
        if let Some(config) = &config {
            cmd = cmd.env("XDG_CONFIG_HOME", config.folder.to_string_lossy());
        }
        let result = run_ok(self.runner, &cmd, "the download").map(drop);
        let Some(config) = config else { return result };
        let result =
            result.map_err(|error| anyhow!(format!("{error:#}").replace(&config.token, "<token>")));
        config.delete()?;
        result
    }

    /// The version Scoop would start, read from the files.
    fn installed_version(&self, app: &str) -> Option<String> {
        let folder = self.setup.app_dir(app).join("current");
        if !has_record(&folder) {
            return None;
        }
        let read = |file| std::fs::read(folder.join(file)).ok();
        let manifest = read("scoop-manifest.json").or_else(|| read("manifest.json"));
        Some(Manifest::parse(&manifest?)?.version)
    }

    fn refuse_running(&self, app: &str) -> Result<()> {
        if let Some(programs) = self.running()?.get(&app.to_ascii_lowercase()) {
            bail!("it runs; close {} and run this again", list(programs));
        }
        Ok(())
    }

    /// Scoop exits with 0 after most failures, even when it went back to the old version, so the outcome
    /// is read from the disk.
    fn expect_installed(&self, app: &str, version: &str, output: &Output) -> Result<()> {
        let now = self.installed_version(app);
        // The folder of a nightly has the date in its name; its manifest doesn't.
        let version = if is_nightly(version) {
            "nightly"
        } else {
            version
        };
        if now.as_deref() != Some(version) {
            let now = now.map_or("not installed".into(), |now| format!("at {now}"));
            bail!("it is {now}, not at {version}: {}", output.reason());
        }
        Ok(())
    }

    fn install(&self, change: &Change, action: &Action) -> Result<()> {
        let app = &change.name;
        let version = match action {
            Action::Repair { version } => version,
            action => new_version(action).unwrap_or_default(),
        };
        let reference = reference(change);
        let output = match action {
            Action::Install { .. } => self.scoop(&["install", &reference, "-u"])?,
            Action::Repair { .. } => {
                self.refuse_running(app)?;
                self.scoop(&["reset", app])?
            }
            Action::Reinstall { .. } => {
                self.uninstall(app, false)?;
                self.scoop(&["install", &reference, "-u"])
                    .and_then(|output| {
                        self.expect_installed(app, version, &output)?;
                        Ok(output)
                    })
                    .context("it was uninstalled first, and its saved data is kept")?
            }
            _ => {
                self.refuse_running(app)?;
                self.set_aside(app, version)?;
                // --force, because Scoop doesn't go back to an older version without it.
                self.scoop(&["update", app, "--force"])?
            }
        };
        self.expect_installed(app, version, &output)
    }

    /// Rename a leftover folder of the wanted version, the way Scoop names replaced ones. Scoop would
    /// unpack over it, and its links into the saved data would end up doubled.
    fn set_aside(&self, app: &str, version: &str) -> Result<()> {
        let folder = self.setup.app_dir(app);
        let old = folder.join(version);
        if !old.exists() {
            return Ok(());
        }
        let free = (0..)
            .map(|n| match n {
                0 => folder.join(format!("_{version}.old")),
                n => folder.join(format!("_{version}.old({n})")),
            })
            .find(|path| !path.exists())
            .expect("some number is free");
        std::fs::rename(&old, free)
            .with_context(|| format!("couldn't move the old {} aside", old.display()))
    }

    fn uninstall(&self, app: &str, purge: bool) -> Result<()> {
        self.refuse_running(app)?;
        let output = if purge {
            self.scoop(&["uninstall", app, "--purge"])?
        } else {
            self.scoop(&["uninstall", app])?
        };
        if self.setup.app_dir(app).exists() {
            bail!("Scoop didn't uninstall it: {}", output.reason());
        }
        if purge && self.setup.root.join("persist").join(app).exists() {
            bail!(
                "it is uninstalled, but its saved data is still there: {}",
                output.reason()
            );
        }
        Ok(())
    }

    fn set_hold(&self, app: &str, hold: bool) -> Result<()> {
        let verb = if hold { "hold" } else { "unhold" };
        let output = self.scoop(&[verb, app])?;
        let folder = self.setup.app_dir(app).join("current");
        let is_held = || {
            let read = |file| std::fs::read_to_string(folder.join(file)).ok();
            let text = read("scoop-install.json").or_else(|| read("install.json"))?;
            let info: serde_json::Value =
                serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
            Some(info["hold"] == true)
        };
        if is_held() != Some(hold) {
            bail!("Scoop didn't {verb} it: {}", output.reason());
        }
        Ok(())
    }
}

fn reference(change: &Change) -> String {
    match &change.source {
        Some(bucket) => format!("{bucket}/{}", change.name),
        None => change.name.clone(),
    }
}

fn manifest<'a>(change: &Change, observed: &'a Observed) -> Option<&'a Manifest> {
    let source = change.source.as_deref()?;
    let mut buckets = observed.buckets.iter();
    let bucket = buckets.find(|bucket| bucket.name.eq_ignore_ascii_case(source))?;
    bucket.manifests.get(&lower(change))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::scoop::{Installed, ObservedBucket, PrivateHost, Setup};
    use crate::testing::{Fake, exit, ok};
    use crate::{Cmd, Problem};

    fn setup(root: &Path) -> Setup {
        std::fs::write(root.join("token"), "fake-token").unwrap();
        Setup {
            root: root.join("scoop"),
            config: root.join("config/scoop/config.json"),
            powershell: "pwsh".into(),
            git: "git".into(),
            scratch: root.join("scratch"),
            private_host: Some(PrivateHost {
                url_prefix: "https://forge.example/".into(),
                token_file: root.join("token"),
            }),
            env: Vec::new(),
        }
    }

    fn change(name: &str, action: Action) -> Change {
        Change {
            manager: SCOOP,
            name: name.into(),
            source: Some("main".into()),
            action,
        }
    }

    fn update(name: &str) -> Change {
        let (from, to) = ("1".into(), "2".into());
        change(name, Action::Update { from, to })
    }

    /// The Scoop command and its first argument.
    fn asked(cmd: &Cmd) -> (&str, &str) {
        let line = cmd.args.last().map_or("", String::as_str);
        let mut words = line.split('\'').skip(3).step_by(2);
        (words.next().unwrap_or(""), words.next().unwrap_or(""))
    }

    #[test]
    fn a_blocked_plan_runs_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let runner = Fake::new(|_| ok(""));
        let scoop = Scoop {
            runner: &runner,
            setup: setup(temp.path()),
        };
        let plan = Plan {
            changes: vec![update("app")],
            blockers: vec![Problem {
                manager: SCOOP,
                name: "bucket main".into(),
                message: "it has local changes".into(),
            }],
            ..Plan::default()
        };
        let report = scoop.apply(&Desired::default(), &Observed::default(), &plan);
        assert!(runner.lines().is_empty());
        assert!(report.done.is_empty());
        let error = report.into_result().unwrap_err().to_string();
        assert_eq!(error, "scoop: bucket main: it has local changes");
    }

    #[test]
    fn the_token_reaches_only_the_download_of_its_host() {
        let temp = tempfile::tempdir().unwrap();
        let private = temp.path().join("scratch/private-download");
        let config = private.join("scoop/config.json");
        let runner = Fake::new(move |cmd| {
            let named = cmd.env.iter().find(|(name, _)| name == "XDG_CONFIG_HOME");
            let app = asked(cmd).1;
            assert_eq!(named.is_some(), app == "main/private", "{app}");
            if named.is_some() {
                assert!(
                    std::fs::read_to_string(&config)
                        .unwrap()
                        .contains("fake-token")
                );
                return exit(1, "ERROR 401 for fake-token");
            }
            exit(1, "ERROR 404")
        });
        let scoop = Scoop {
            runner: &runner,
            setup: setup(temp.path()),
        };
        let manifest = |url: &str| Manifest {
            version: "2".into(),
            depends: Vec::new(),
            urls: vec![url.into()],
        };
        let observed = Observed {
            buckets: vec![ObservedBucket {
                name: "main".into(),
                checkout: super::super::Checkout::Missing,
                manifests: BTreeMap::from([
                    ("private".into(), manifest("https://forge.example/a.zip")),
                    ("public".into(), manifest("https://forge.example.org/a.zip")),
                ]),
            }],
            ..Observed::default()
        };
        let plan = Plan {
            changes: vec![update("private"), update("public")],
            ..Plan::default()
        };
        let report = scoop.apply(&Desired::default(), &observed, &plan);
        assert!(!private.exists());
        assert!(!format!("{:?}", runner.ran.borrow()).contains("fake-token"));
        assert_eq!(
            report.into_result().unwrap_err().to_string(),
            "scoop: private: the download failed: ERROR 401 for <token>\n\
             scoop: public: the download failed: ERROR 404"
        );
        assert!(
            runner
                .ran
                .borrow()
                .iter()
                .all(|cmd| asked(cmd).0 == "download")
        );
        assert!(!temp.path().join("config/scoop/config.json").exists());
    }

    #[test]
    fn an_install_that_exits_0_at_another_version_is_a_failure() {
        let temp = tempfile::tempdir().unwrap();
        let current = temp.path().join("scoop/apps/app/current");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("scoop-install.json"), "{}").unwrap();
        std::fs::write(current.join("scoop-manifest.json"), r#"{"version":"1"}"#).unwrap();
        let runner = Fake::new(|_| ok("INFO  Repair previous failed installation of app."));
        let scoop = Scoop {
            runner: &runner,
            setup: setup(temp.path()),
        };
        let install = Action::Install {
            version: Some("2".into()),
            needed_by: None,
        };
        let plan = Plan {
            changes: vec![change("app", install)],
            ..Plan::default()
        };
        let report = scoop.apply(&Desired::default(), &Observed::default(), &plan);
        assert!(report.done.is_empty());
        let error = report.into_result().unwrap_err().to_string();
        assert!(
            error.starts_with("scoop: app: it is at 1, not at 2"),
            "{error}"
        );
    }

    #[test]
    fn an_app_that_stays_keeps_what_it_needs() {
        let temp = tempfile::tempdir().unwrap();
        let runner = Fake::new(|cmd| match asked(cmd).0 {
            "download" => exit(1, "ERROR 404"),
            "uninstall" => ok(""),
            _ => ok("C:\\Windows\\explorer.exe"),
        });
        let scoop = Scoop {
            runner: &runner,
            setup: setup(temp.path()),
        };
        let app = |name: &str, depends: &[&str]| Installed {
            name: name.into(),
            version: Some("1".into()),
            depends: Some(depends.iter().map(ToString::to_string).collect()),
            ..Installed::default()
        };
        let observed = Observed {
            apps: vec![
                app("app", &["main/Lib"]),
                app("lib", &["sub"]),
                app("sub", &[]),
                app("x", &[]),
            ],
            ..Observed::default()
        };
        let uninstall = |name| change(name, Action::Uninstall);
        let purge = |name| change(name, Action::Purge);
        let plan = Plan {
            changes: vec![
                update("app"),
                uninstall("lib"),
                purge("lib"),
                uninstall("sub"),
                uninstall("x"),
                purge("x"),
            ],
            ..Plan::default()
        };
        let report = scoop.apply(&Desired::default(), &observed, &plan);
        assert_eq!(report.done, [uninstall("x"), purge("x")]);
        let lines = runner.lines();
        let uninstalls: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("uninstall"))
            .collect();
        assert_eq!(uninstalls.len(), 1);
        assert!(uninstalls[0].contains("'uninstall' 'x' '--purge'"));
    }
}

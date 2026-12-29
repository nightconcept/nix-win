use std::collections::BTreeSet;

use anyhow::{Context, Result, anyhow, bail};

use super::compare::{list, unknown_needs, way_out};
use super::config::{Paused, TokenConfig, recover};
use super::read::{NeedsNow, Record};
use super::{Download, Installed, Manifest, Plan, Scoop, app_key, cache, is_nightly};
use crate::run::{check, run};
use crate::{Action, Change, Manager, Output, Report};

const SCOOP: Manager = Manager::Scoop;

type Refuse<'a> = dyn Fn(&str, &BTreeSet<String>) -> Result<()> + 'a;

fn lower(change: &Change) -> String {
    change.name.to_ascii_lowercase()
}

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
    /// Undo what a killed run left behind besides its apps: a pause in Scoop's config, and a copy of a
    /// token. `apply` begins with this.
    pub fn clean_up(&self) -> Result<()> {
        recover(&self.setup)
    }

    /// Carry out a plan, and `say` each step before it starts.
    ///
    /// Everything is downloaded before the first app changes. An app keeps its installed version, and
    /// what that version needs stays installed, when the new version or anything it needs can't be
    /// downloaded or installed. The needs themselves may still move to their own locked versions.
    ///
    /// Scoop's config ends as it was; when it can't be put back, that is a problem that names the file,
    /// and the next `read` or `apply` tries again.
    pub fn apply(&self, plan: &Plan, say: &dyn Fn(&str)) -> Report {
        self.apply_unless(plan, say, &|_, _| Ok(()))
    }

    /// As [`apply`](Self::apply), but `refuse` can give a reason to leave an app right before it is
    /// removed. It gets the app, and those that couldn't be put as planned, by name in lower case.
    pub fn apply_unless(&self, plan: &Plan, say: &dyn Fn(&str), refuse: &Refuse) -> Report {
        let mut report = Report::begin(plan, |change| is_new(plan, change));
        if let Err(error) = self.clean_up() {
            report.problem(SCOOP, "nothing was changed", &error);
            return report;
        }
        if !plan.has_changes() {
            return report;
        }
        let paused = match Paused::begin(&self.setup.config) {
            Ok(paused) => paused,
            Err(error) => {
                report.problem(SCOOP, "nothing was changed", &error);
                return report;
            }
        };
        self.change_all(plan, say, refuse, &mut report);
        if let Err(error) = paused.end(&self.setup.config) {
            let error = error.context("Scoop's config is not as it was");
            report.problem(SCOOP, "config", &error);
        }
        report
    }

    /// Run a change, and note from the disk what became of its app. A change that failed can still have
    /// brought it or taken it away.
    fn watch<T>(
        &self,
        plan: &Plan,
        change: &Change,
        report: &mut Report,
        run: impl FnOnce() -> T,
    ) -> T {
        let is_there = || self.setup.app_dir(&change.name).try_exists().ok();
        // It can have come by hand after the plan was made.
        let was_there = is_there();
        let result = run();
        let (apps, name) = (&mut report.apps, change.name.as_str());
        if is_new(plan, change) {
            apps.note_installed(SCOOP, name, was_there, is_there());
        } else {
            apps.note_changed(SCOOP, name, is_there());
        }
        result
    }

    fn change_all(&self, plan: &Plan, say: &dyn Fn(&str), refuse: &Refuse, report: &mut Report) {
        let failed_buckets = self.pin_all(plan, say, report);
        let mut failed = BTreeSet::new();
        for change in &plan.changes {
            let Some(version) = new_version(&change.action) else {
                continue;
            };
            let bucket = change.source.clone().unwrap_or_default();
            let result = if failed_buckets.contains(&bucket.to_ascii_lowercase()) {
                Err(anyhow!("bucket {bucket} is not at its locked commit"))
            } else {
                say(&format!("{SCOOP}: download {} {version}", change.name));
                self.download(change, plan)
            };
            if let Err(error) = result {
                report.problem(SCOOP, &change.name, &error);
                failed.insert(lower(change));
            }
        }
        hold_back(plan, &mut failed, report);

        for change in &plan.changes {
            let is_later = matches!(
                change.action,
                Action::Pin { .. } | Action::Leave { .. } | Action::Uninstall | Action::Purge
            );
            if is_later || failed.contains(&lower(change)) {
                continue;
            }
            say(&change.to_string());
            let result = self.watch(plan, change, report, || match &change.action {
                Action::Hold => self.set_hold(&change.name, true),
                Action::Unhold => self.set_hold(&change.name, false),
                action => self.install(change, action, plan),
            });
            if !report.record(change, result) {
                failed.insert(lower(change));
                hold_back(plan, &mut failed, report);
            }
        }
        self.remove_all(plan, &failed_buckets, failed, say, refuse, report);
    }

    fn pin_all(&self, plan: &Plan, say: &dyn Fn(&str), report: &mut Report) -> BTreeSet<String> {
        let mut failed = BTreeSet::new();
        for change in &plan.changes {
            if !matches!(change.action, Action::Pin { .. }) {
                continue;
            }
            say(&change.to_string());
            let mut buckets = plan.buckets.iter();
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
        plan: &Plan,
        failed_buckets: &BTreeSet<String>,
        mut failed: BTreeSet<String>,
        say: &dyn Fn(&str),
        refuse: &Refuse,
        report: &mut Report,
    ) {
        let is_uninstall = |change: &&Change| change.action == Action::Uninstall;
        for change in plan.changes.iter().filter(is_uninstall) {
            let still_needed = if failed_buckets.is_empty() {
                plan.observed.needed_by(failed.iter().cloned(), |_| false)
            } else {
                Err("an app of a bucket that is not at its locked commit".into())
            };
            let still_needed = match still_needed {
                Ok(needed) => needed,
                Err(app) => {
                    let why = unknown_needs(&plan.observed, &[app]);
                    let error = anyhow!("no more are removed, because {why}");
                    report.problem(SCOOP, "undeclared apps", &error);
                    return;
                }
            };
            if still_needed.contains(&lower(change)) {
                continue;
            }
            let purge = Change {
                action: Action::Purge,
                ..change.clone()
            };
            let with_data = plan.changes.contains(&purge);
            say(&change.to_string());
            let result = self.watch(plan, change, report, || {
                self.uninstall(&change.name, with_data, || {
                    refuse(&change.name, &failed)?;
                    self.refuse_needed(&change.name, plan)
                })
            });
            if !report.record(change, result) {
                failed.insert(lower(change));
            } else if with_data {
                report.done.push(purge);
            }
        }
    }

    fn scoop(&self, args: &[&str]) -> Result<Output> {
        let cmd = self.command(args.iter().copied());
        run(self.runner, &cmd, &format!("scoop {}", args[0]))
    }

    fn download(&self, change: &Change, plan: &Plan) -> Result<()> {
        const WHAT: &str = "the download";
        let app = reference(change);
        let manifest = manifest(change, plan).context("its manifest is not known")?;
        let observed = &plan.observed;
        let (architecture, files) = observed.downloads(&change.name, &change.action, manifest)?;
        let mut cmd = self.command(["download", &app, "-u", "-a", architecture.name()]);
        let private = self.setup.private_hosts.iter();
        let private: Vec<_> = private.filter(|host| host.serves_any(files)).collect();
        let output = if private.is_empty() {
            run(self.runner, &cmd, WHAT)?
        } else {
            let config = TokenConfig::create(self.runner, &self.setup, &private)?;
            cmd = cmd.env("XDG_CONFIG_HOME", config.folder.to_string_lossy());
            let output = run(self.runner, &cmd, WHAT);
            config.delete()?;
            let tokens = config.tokens.iter();
            tokens.fold(output?, |output, token| output.without(token))
        };
        let output = check(output, WHAT)?;
        let text = output.text();
        let version = match manifest.version.as_str() {
            "nightly" => cache::nightly_version(&text)
                .with_context(|| format!("{WHAT} failed: {}", output.reason()))?,
            version => version,
        };
        let cache = &self.setup.cache;
        let is_cached = |file: &&Download| cache::holds(cache, &change.name, version, file);
        let found = files.iter().filter(is_cached).count();
        if found < files.len() {
            bail!(
                "{WHAT} failed: Scoop's cache has {found} of its {} files as the bucket wants them, \
                 and `scoop cache rm {}` deletes what is there: {}",
                files.len(),
                change.name,
                output.reason()
            );
        }
        Ok(())
    }

    fn installed_version(&self, app: &str) -> Option<String> {
        let folder = self.setup.app_dir(app).join("current");
        if !matches!(Record::of_version(&folder), Record::Present { .. }) {
            return None;
        }
        Some(Manifest::installed(&folder)?.version)
    }

    /// An app can be started or held after the plan was made.
    fn refuse_busy(&self, app: &str, released: bool) -> Result<()> {
        let folder = self.setup.app_dir(app);
        if !folder.exists() {
            return Ok(());
        }
        match Record::of_app(&folder) {
            Record::Present { held: true } if !released => bail!("it is held now"),
            Record::Unreadable => bail!("its install record can't be read"),
            _ => {}
        }
        if let Some(programs) = self.running()?.get(&app.to_ascii_lowercase()) {
            bail!("it runs; close {} and run this again", list(programs));
        }
        Ok(())
    }

    /// An app can have come to need it after the plan was made, with an update by hand. Those that the plan
    /// removes and that needed it by then are gone already.
    fn refuse_needed(&self, app: &str, plan: &Plan) -> Result<()> {
        let app = app.to_ascii_lowercase();
        let installs = |app: &str| {
            let mut changes = plan.changes.iter();
            changes.any(|change| change.is_install() && lower(change) == app)
        };
        for other in self.app_folders()? {
            let key = other.to_ascii_lowercase();
            if key == app {
                continue;
            }
            let seen = plan.observed.installed(&other);
            let depends = match self.needs_now(&other, seen) {
                NeedsNow::Known(depends) => depends,
                NeedsNow::NotInstalled
                    if seen.is_some_and(Installed::never_came) || installs(&key) =>
                {
                    continue;
                }
                _ => {
                    let why = match seen {
                        Some(seen) => way_out(seen),
                        None => {
                            "it changed after the changes were listed, and the next run looks at it \
                             again"
                                .into()
                        }
                    };
                    bail!(
                        "it stays with its data, because it is unknown what {other} needs now: {why}"
                    )
                }
            };
            for need in &depends {
                match app_key(need) {
                    Ok(need) if need != app => {}
                    Ok(_) => bail!("it stays with its data, because {other} needs it now"),
                    Err(_) => {
                        bail!(
                            "it stays with its data, because it is unknown what {other} needs now"
                        )
                    }
                }
            }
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

    fn install(&self, change: &Change, action: &Action, plan: &Plan) -> Result<()> {
        let app = &change.name;
        let version = match action {
            Action::Repair { version } => version,
            action => new_version(action).unwrap_or_default(),
        };
        let reference = reference(change);
        let is_release = |c: &Change| c.action == Action::Unhold && c.name == *app;
        self.refuse_busy(app, plan.changes.iter().any(is_release))?;
        let install = ["install", &reference, "-u", "--independent"];
        let output = match action {
            Action::Install { .. } => self.scoop(&install)?,
            Action::Repair { .. } => self.scoop(&["reset", app])?,
            Action::Reinstall { .. } => {
                self.uninstall(app, false, || Ok(()))?;
                self.scoop(&install)
                    .and_then(|output| {
                        self.expect_installed(app, version, &output)?;
                        Ok(output)
                    })
                    .context("it was uninstalled first, and its saved data is kept")?
            }
            _ => {
                self.set_aside(app, version)?;
                // --force, because Scoop doesn't go back to an older version without it.
                self.scoop(&["update", app, "--force", "--independent"])?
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

    /// `check` is asked last, right before Scoop starts.
    fn uninstall(&self, app: &str, purge: bool, check: impl FnOnce() -> Result<()>) -> Result<()> {
        self.refuse_busy(app, false)?;
        check()?;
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
        let linked = self.setup.app_dir(app).join("current");
        if Record::of_version(&linked) != (Record::Present { held: hold }) {
            bail!("Scoop didn't {verb} it: {}", output.reason());
        }
        Ok(())
    }
}

/// Whether a change installs an app that the plan didn't find, and doesn't finish an install that began
/// before.
fn is_new(plan: &Plan, change: &Change) -> bool {
    change.is_install() && plan.observed.installed(&change.name).is_none()
}

fn reference(change: &Change) -> String {
    match &change.source {
        Some(bucket) => format!("{bucket}/{}", change.name),
        None => change.name.clone(),
    }
}

fn manifest<'a>(change: &Change, plan: &'a Plan) -> Option<&'a Manifest> {
    let source = change.source.as_deref()?;
    let mut buckets = plan.observed.buckets.iter();
    let bucket = buckets.find(|bucket| bucket.name.eq_ignore_ascii_case(source))?;
    bucket.manifests.get(&lower(change))
}

fn hold_back(plan: &Plan, failed: &mut BTreeSet<String>, report: &mut Report) {
    let next = |failed: &BTreeSet<String>| {
        let mut waiting = plan.needs.iter().filter(|(app, _)| !failed.contains(*app));
        waiting.find_map(|(app, needs)| {
            let need = needs.iter().find(|need| failed.contains(*need))?;
            Some((app.clone(), need.clone()))
        })
    };
    while let Some((app, need)) = next(failed) {
        let mut changes = plan.changes.iter();
        let change =
            changes.find(|change| lower(change) == app && new_version(&change.action).is_some());
        let error = anyhow!("it is left as it is, because it needs {need}, which failed");
        report.problem(SCOOP, change.map_or(&app, |change| &change.name), &error);
        failed.insert(app);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::scoop::{
        App, Architecture, Bucket, Checkout, Cleanup, Desired, Observed, ObservedBucket,
        PrivateHost, Setup, compare,
    };
    use crate::testing::{Fake, exit, ok};
    use crate::{Activation, Cmd};

    const REV: &str = "0123456789012345678901234567890123456789";
    const TOKEN: &str = "fake-token-0123456789";

    fn asked(cmd: &Cmd) -> (&str, &str) {
        let line = cmd.args.last().map_or("", String::as_str);
        let mut words = line.split('\'').skip(3).step_by(2);
        (words.next().unwrap_or(""), words.next().unwrap_or(""))
    }

    struct World {
        temp: tempfile::TempDir,
        desired: Desired,
        observed: Observed,
        /// Downloads that fail, though Scoop exits with 0.
        gone: Vec<&'static str>,
    }

    impl World {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            std::fs::write(temp.path().join("token"), TOKEN).unwrap();
            Self {
                temp,
                desired: Desired {
                    cleanup: Cleanup::Zap,
                    ..Desired::default()
                },
                observed: Observed::default(),
                gone: Vec::new(),
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.temp.path().join(name)
        }

        fn setup(&self) -> Setup {
            Setup {
                root: self.path("scoop"),
                global: self.path("global"),
                config: self.path("config/scoop/config.json"),
                cache: self.path("cache"),
                powershell: "pwsh".into(),
                git: "git".into(),
                scratch: self.path("scratch"),
                private_hosts: vec![PrivateHost {
                    url_prefix: "https://forge.example/".into(),
                    token_file: self.path("token"),
                }],
                env: Vec::new(),
            }
        }

        fn bucket(&mut self, name: &str, head: &str) {
            let url = format!("https://h/{name}");
            self.desired.buckets.push(Bucket {
                name: name.into(),
                url: url.clone(),
                rev: REV.into(),
            });
            self.observed.buckets.push(ObservedBucket {
                name: name.into(),
                checkout: Checkout::Present {
                    url,
                    head: head.into(),
                    refusal: None,
                },
                readable: true,
                manifests: BTreeMap::new(),
            });
        }

        fn offer(&mut self, bucket: &str, name: &str, depends: &[&str]) {
            let manifest = Manifest {
                version: "2.0".into(),
                depends: depends.iter().map(ToString::to_string).collect(),
                helpers: Vec::new(),
                downloads: same_urls(&[&format!("https://h/{name}.exe")]),
            };
            let mut buckets = self.observed.buckets.iter_mut();
            let bucket = buckets.find(|b| b.name == bucket).unwrap();
            bucket.manifests.insert(name.into(), manifest);
        }

        fn declare(&mut self, bucket: &str, name: &str) {
            self.desired.apps.push(App {
                bucket: bucket.into(),
                name: name.into(),
                hold: None,
            });
        }

        fn install(&mut self, bucket: &str, name: &str, version: &str, depends: Option<&[&str]>) {
            install_files(&self.path("scoop"), name, version);
            let depends = depends.map(|d| d.iter().map(ToString::to_string).collect());
            self.observed.apps.push(Installed {
                name: name.into(),
                version: Some(version.into()),
                bucket: Some(bucket.into()),
                depends,
                ..Installed::default()
            });
        }

        fn version(&self, app: &str) -> Option<String> {
            let runner = Fake::new(|_| ok(""));
            let setup = self.setup();
            let runner = &runner;
            Scoop { runner, setup }.installed_version(app)
        }

        fn runner(&self) -> Fake {
            let root = self.path("scoop");
            let cache = self.path("cache");
            let gone = self.gone.clone();
            Fake::new(move |cmd| {
                let (verb, app) = asked(cmd);
                let app = app.rsplit('/').next().unwrap();
                match verb {
                    "download" if gone.contains(&app) => return ok("ERROR 404"),
                    "download" => {
                        std::fs::create_dir_all(&cache).unwrap();
                        let [_, name] =
                            cache::file_names(app, "2.0", &format!("https://h/{app}.exe"));
                        std::fs::write(cache.join(name), "").unwrap();
                    }
                    "install" | "update" => install_files(&root, app, "2.0"),
                    "uninstall" => std::fs::remove_dir_all(root.join("apps").join(app)).unwrap(),
                    _ if cmd.program == Path::new("git") => return exit(1, "fatal: offline"),
                    _ => return ok("C:\\Windows\\explorer.exe"),
                }
                ok("")
            })
        }

        fn plan(&self) -> Plan {
            compare(&self.desired, &self.observed, Activation::Switch).unwrap()
        }

        fn apply(&self, runner: &Fake) -> Report {
            let setup = self.setup();
            Scoop { runner, setup }.apply(&self.plan(), &|_| {})
        }
    }

    fn same_urls(urls: &[&str]) -> BTreeMap<Architecture, Vec<Download>> {
        let urls: Vec<Download> = urls.iter().map(|url| (*url).into()).collect();
        let all = Architecture::ALL.into_iter();
        all.map(|architecture| (architecture, urls.clone()))
            .collect()
    }

    fn install_files(root: &Path, app: &str, version: &str) {
        let current = root.join("apps").join(app).join("current");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("scoop-install.json"), "{}").unwrap();
        let manifest = format!(r#"{{"version":"{version}"}}"#);
        std::fs::write(current.join("scoop-manifest.json"), manifest).unwrap();
    }

    fn lines(report: &Report) -> Vec<String> {
        let done = report.done.iter().map(ToString::to_string);
        done.chain(report.problems.iter().map(ToString::to_string))
            .collect()
    }

    #[test]
    fn an_app_stays_when_it_or_a_need_of_a_need_cant_be_fetched() {
        for (version, from) in [("1.0", "main"), ("3.0", "main"), ("2.0", "other")] {
            for gone in ["app", "lib", "sub"] {
                let mut world = World::new();
                world.bucket("main", REV);
                world.offer("main", "app", &["lib"]);
                world.offer("main", "lib", &["main/sub"]);
                world.offer("main", "sub", &[]);
                world.offer("main", "fine", &[]);
                world.declare("main", "app");
                world.declare("main", "fine");
                world.install(from, "app", version, Some(&["old-lib"]));
                world.install("main", "old-lib", "1.0", Some(&[]));
                world.install("main", "extra", "1.0", Some(&[]));
                world.gone = vec![gone];
                let runner = world.runner();
                let report = world.apply(&runner);

                let touched = |cmd: &Cmd| {
                    let (verb, app) = asked(cmd);
                    verb != "download" && app.rsplit('/').next() == Some("app")
                };
                assert!(!runner.ran.borrow().iter().any(touched), "{version} {gone}");
                assert_eq!(world.version("app").as_deref(), Some(version));
                assert_eq!(world.version("old-lib").as_deref(), Some("1.0"));
                assert_eq!(world.version("fine").as_deref(), Some("2.0"));
                assert_eq!(world.version("extra"), None);
                let named = |app: &str| report.problems.iter().any(|p| p.name == app);
                assert!(named("app") && named(gone), "{:?}", report.problems);
            }
        }
    }

    #[test]
    fn every_file_for_the_architecture_must_be_in_the_cache() {
        let own = |url: &str, more: &[&str]| {
            let urls = [&[url], more].concat();
            urls.iter().map(|url| (*url).into()).collect::<Vec<_>>()
        };
        let fetched = "https://h/app.exe";
        for (installed_for, version, x86, x64, wanted, updates) in [
            (None, "1.0", own("x", &[]), own(fetched, &[]), "64bit", true),
            (
                None,
                "1.0",
                own(fetched, &[]),
                own("x", &[]),
                "64bit",
                false,
            ),
            (
                None,
                "1.0",
                own("x", &[]),
                own(fetched, &["y"]),
                "64bit",
                false,
            ),
            (None, "1.0", own(fetched, &[]), vec![], "64bit", false),
            (
                Some(Architecture::X86),
                "1.0",
                own(fetched, &[]),
                own("x", &[]),
                "32bit",
                true,
            ),
            (
                Some(Architecture::X86),
                "3.0",
                own("x", &[]),
                own(fetched, &[]),
                "32bit",
                false,
            ),
        ] {
            let mut world = World::new();
            world.bucket("main", REV);
            world.offer("main", "app", &[]);
            world.declare("main", "app");
            world.install("main", "app", version, Some(&[]));
            world.observed.apps[0].architecture = installed_for;
            let manifests = &mut world.observed.buckets[0].manifests;
            manifests.get_mut("app").unwrap().downloads =
                BTreeMap::from([(Architecture::X86, x86), (Architecture::X64, x64)]);
            let runner = world.runner();
            let report = world.apply(&runner);
            assert_eq!(report.problems.is_empty(), updates, "{:?}", report.problems);
            let now = if updates { "2.0" } else { version };
            assert_eq!(world.version("app").as_deref(), Some(now));
            let ran = runner.lines().concat();
            assert!(!ran.contains("'-a'") || ran.contains(&format!("'-a' '{wanted}'")));
        }
    }

    #[test]
    fn a_cached_file_of_another_address_or_content_does_not_pass_for_the_download() {
        let hash = "sha1:da39a3ee5e6b4b0d3255bfef95601890afd80709";
        let manifest = |urls: &[&str], hash: Option<&str>| {
            let hashes = hash.map(|hash| vec![hash; urls.len()]);
            let body = serde_json::json!({ "version": "2.0", "url": urls, "hash": hashes });
            Manifest::parse(body.to_string().as_bytes()).unwrap()
        };
        let (one, two) = ("https://h/a/tool/v2.exe", "https://h/two.exe");
        let [readable, hashed] = cache::file_names("app", "2.0", one);
        // The same name as `https://h/a/tool_v2.exe` has.
        assert_eq!(readable, "app#2.0#https_h_a_tool_v2.exe");
        let second = &cache::file_names("app", "2.0", two)[1];
        for (files, urls, hash, is_whole) in [
            (vec![(&hashed, "")], &[one][..], Some(hash), true),
            (vec![(&readable, "")], &[one], Some(hash), true),
            (vec![(&readable, "old")], &[one], Some(hash), false),
            (vec![(&hashed, "old")], &[one], Some(hash), false),
            // Scoop takes the first name when both are there.
            (
                vec![(&readable, "old"), (&hashed, "")],
                &[one],
                Some(hash),
                false,
            ),
            (
                vec![(&hashed, ""), (second, "old")],
                &[one, two],
                Some(hash),
                false,
            ),
            (
                vec![(&hashed, ""), (second, "")],
                &[one, two],
                Some(hash),
                true,
            ),
            (vec![(&hashed, "")], &[one], Some("sha3:00"), false),
            (vec![(&hashed, "any")], &[one], None, true),
            (vec![(&readable, "any")], &[one], None, false),
        ] {
            for (version, from) in [("1.0", "main"), ("3.0", "main"), ("2.0", "other")] {
                let mut world = World::new();
                world.bucket("main", REV);
                world.offer("main", "app", &[]);
                world.declare("main", "app");
                world.install(from, "app", version, Some(&[]));
                let manifests = &mut world.observed.buckets[0].manifests;
                manifests.insert("app".into(), manifest(urls, hash));
                std::fs::create_dir_all(world.path("cache")).unwrap();
                for (name, text) in &files {
                    std::fs::write(world.path("cache").join(name), text).unwrap();
                }
                world.gone = vec!["app"];
                let runner = world.runner();
                let report = world.apply(&runner);
                assert_eq!(report.problems.is_empty(), is_whole, "{files:?} {report:?}");
                let now = if is_whole { "2.0" } else { version };
                assert_eq!(world.version("app").as_deref(), Some(now));
                let removed = runner.lines().concat().contains("'uninstall'");
                assert_eq!(removed, is_whole && from == "other");
            }
        }
    }

    #[test]
    fn a_need_that_fails_while_installing_stops_the_app() {
        let mut world = World::new();
        world.bucket("main", REV);
        world.offer("main", "app", &["lib"]);
        world.offer("main", "lib", &[]);
        world.declare("main", "app");
        world.install("main", "app", "1.0", Some(&[]));
        let works = world.runner();
        let runner = Fake::new(move |cmd| match asked(cmd) {
            ("install", _) => ok("ERROR broken script"),
            _ => crate::Runner::run(&works, cmd).unwrap(),
        });
        let report = world.apply(&runner);
        assert_eq!(world.version("app").as_deref(), Some("1.0"));
        assert_eq!(
            lines(&report),
            [
                "scoop: lib: it is not installed, not at 2.0: ERROR broken script",
                "scoop: app: it is left as it is, because it needs lib, which failed",
            ]
        );
    }

    #[test]
    fn the_record_has_every_app_that_came_or_went() {
        let mut world = World::new();
        world.bucket("main", REV);
        world.offer("main", "app", &["lib"]);
        for name in ["lib", "half", "none", "late", "moved"] {
            world.offer("main", name, &[]);
        }
        for name in ["app", "half", "none", "late", "moved"] {
            world.declare("main", name);
        }
        world.install("main", "extra", "1.0", Some(&[]));
        world.install("other", "moved", "1.0", Some(&[]));
        // An install by hand that never finished.
        world.install("main", "late", "1.0", Some(&[]));
        world.observed.apps[2].failed = true;
        world.gone = vec!["none"];
        let (works, half) = (world.runner(), world.path("scoop/apps/half"));
        let runner = Fake::new(move |cmd| match asked(cmd) {
            ("install", "main/half") => {
                std::fs::create_dir_all(&half).unwrap();
                ok("ERROR broken script")
            }
            ("install", "main/moved") => ok("ERROR broken script"),
            _ => crate::Runner::run(&works, cmd).unwrap(),
        });
        let json = |record| serde_json::to_value::<crate::AppRecord>(record).unwrap();
        assert_eq!(
            json(world.plan().expected()),
            serde_json::json!({ "scoop": {
                "app": "maybeAdded", "half": "maybeAdded", "lib": "maybeAdded",
                "none": "maybeAdded", "extra": "maybeRemoved", "moved": "maybeRemoved",
            } })
        );
        let report = world.apply(&runner);
        assert!(report.outcome().is_err());
        assert_eq!(
            json(report.apps),
            serde_json::json!({ "scoop": {
                "app": "added", "half": "added", "lib": "added",
                "extra": "removed", "moved": "removed", "none": "absent",
            } })
        );
    }

    #[test]
    fn a_bucket_that_cant_be_pinned_holds_back_its_apps_and_all_cleanup() {
        let mut world = World::new();
        world.bucket("main", REV);
        world.bucket("extras", "old");
        world.offer("main", "app", &["extras/lib"]);
        world.offer("main", "fine", &[]);
        world.offer("extras", "lib", &[]);
        world.declare("main", "app");
        world.declare("main", "fine");
        world.install("main", "app", "1.0", Some(&[]));
        world.install("main", "extra", "1.0", Some(&[]));
        assert!(
            world
                .plan()
                .changes
                .iter()
                .any(|c| c.action == Action::Uninstall)
        );
        let report = world.apply(&world.runner());
        assert_eq!(world.version("app").as_deref(), Some("1.0"));
        assert_eq!(world.version("fine").as_deref(), Some("2.0"));
        assert_eq!(world.version("extra").as_deref(), Some("1.0"));
        let names: Vec<_> = report.problems.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["extras", "lib", "app", "undeclared apps"]);
    }

    #[test]
    fn nothing_is_removed_when_an_app_that_failed_has_unknown_needs() {
        let mut world = World::new();
        world.bucket("main", REV);
        world.offer("main", "app", &[]);
        world.declare("main", "app");
        world.install("main", "app", "1.0", None);
        world.install("main", "extra", "1.0", Some(&[]));
        world.gone = vec!["app"];
        let report = world.apply(&world.runner());
        assert_eq!(world.version("extra").as_deref(), Some("1.0"));
        let told = lines(&report);
        let way_out =
            r"copy `buckets\main\bucket\app.json` to `apps\app\current\scoop-manifest.json`";
        assert!(told.last().unwrap().contains("unknown what app"));
        assert!(told.last().unwrap().contains(way_out), "{told:?}");

        world.gone.clear();
        let report = world.apply(&world.runner());
        assert_eq!(report.problems, []);
        assert_eq!(world.version("extra"), None);
    }

    #[test]
    fn an_app_that_cant_be_uninstalled_keeps_what_it_needs() {
        let mut world = World::new();
        world.bucket("main", REV);
        world.offer("main", "app", &[]);
        world.declare("main", "app");
        world.install("main", "app", "2.0", Some(&[]));
        world.install("main", "a-lib", "1.0", Some(&[]));
        world.install("main", "stuck", "1.0", Some(&["a-lib"]));
        let works = world.runner();
        let runner = Fake::new(move |cmd| match asked(cmd) {
            ("uninstall", "stuck") => ok("ERROR in use"),
            _ => crate::Runner::run(&works, cmd).unwrap(),
        });
        let report = world.apply(&runner);
        assert_eq!(
            lines(&report),
            ["scoop: stuck: Scoop didn't uninstall it: ERROR in use"]
        );
        assert_eq!(world.version("a-lib").as_deref(), Some("1.0"));
    }

    #[test]
    fn an_app_that_another_needs_since_the_plan_stays_with_its_data() {
        const NOW: &str = r#"{"version":"3.0","depends":"main/Extra"}"#;
        for (app, now) in [
            ("app", Some(NOW)),
            ("app", Some("{")),
            ("app", None),
            ("by-hand", Some(NOW)),
            ("by-hand", None),
        ] {
            let mut world = World::new();
            world.bucket("main", REV);
            world.offer("main", "app", &[]);
            world.declare("main", "app");
            world.install("main", "app", "2.0", Some(&[]));
            world.install("main", "extra", "1.0", Some(&[]));
            world.install("main", "far", "1.0", Some(&[]));
            let plan = world.plan();
            let purges = plan.changes.iter().filter(|c| c.action == Action::Purge);
            assert_eq!(purges.count(), 2);
            let needs_far = r#"{"version":"1.0","depends":"far"}"#;
            let manifest =
                |app: &str| world.path(&format!("scoop/apps/{app}/current/scoop-manifest.json"));
            std::fs::write(manifest("extra"), needs_far).unwrap();
            if app == "by-hand" {
                install_files(&world.path("scoop"), app, "1.0");
            }
            match now {
                Some(now) => std::fs::write(manifest(app), now).unwrap(),
                None => std::fs::remove_file(manifest(app)).unwrap(),
            }

            let (setup, runner) = (world.setup(), &world.runner());
            let report = Scoop { runner, setup }.apply(&plan, &|_| {});
            assert!(!runner.lines().concat().contains("'uninstall'"));
            assert_eq!(report.done, []);
            let told = lines(&report);
            assert_eq!(told.len(), 2, "{told:?}");
            for (line, name) in told.iter().zip(["extra", "far"]) {
                assert!(line.starts_with(&format!("scoop: {name}: ")), "{line}");
            }
            assert!(told[0].contains(app), "{told:?}");
        }
    }

    /// `other` is as the plan saw it, and then its files change. An old version of it, which needs nothing, is
    /// there throughout.
    #[test]
    fn what_an_app_needs_is_read_from_the_installation_that_is_there_now() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Seen {
            Whole,
            /// An update stopped half way.
            Broken,
            /// An install stopped half way.
            Failed,
            /// The plan installs it, which fails.
            Missing,
            /// Someone installs it since the plan was made, and nothing is linked yet.
            Unseen,
        }
        use Seen::*;
        let damaged = ("current/scoop-manifest.json", "{");
        let own = ("current/manifest.json", r#"{"version":"1"}"#);
        let some = ("current/app.exe", "");
        let record = ("current/scoop-install.json", "{}");
        let old_record = ("current/install.json", "{}");
        for (seen, now, goes) in [
            (Whole, &[own, old_record][..], true),
            (Whole, &[own, record], false),
            (Whole, &[own, old_record, record], false),
            (Whole, &[own], false),
            (Missing, &[own, record], false),
            (Whole, &[damaged, record], false),
            // A file of the app itself that has the name from an older Scoop.
            (Whole, &[damaged, own, record], false),
            (Whole, &[record], false),
            (Whole, &[some], false),
            (Whole, &[], true),
            (Broken, &[some], true),
            (Broken, &[], true),
            (Broken, &[some, damaged], false),
            (Failed, &[some], true),
            (Failed, &[], true),
            (Failed, &[some, damaged, record], false),
            (Missing, &[damaged, record], false),
            (Missing, &[some], false),
            (Missing, &[], true),
            (Unseen, &[], false),
        ] {
            let mut world = World::new();
            world.bucket("main", REV);
            world.offer("main", "app", &[]);
            world.declare("main", "app");
            world.install("main", "app", "2.0", Some(&[]));
            world.install("main", "extra", "1.0", Some(&[]));
            if seen == Missing {
                world.offer("main", "other", &[]);
                world.declare("main", "other");
            } else if seen != Unseen {
                // From a bucket that isn't declared, so the plan leaves it.
                world.install("theirs", "other", "2.0", Some(&[]));
                let other = world.observed.apps.last_mut().unwrap();
                (other.broken, other.failed) = (seen == Broken, seen == Failed);
                other.held = true;
                if seen == Failed {
                    (other.version, other.depends) = (None, None);
                }
            }
            let plan = world.plan();
            assert!(plan.changes.iter().any(|c| c.action == Action::Purge));
            let folder = world.path("scoop/apps/other");
            let _ = std::fs::remove_dir_all(&folder);
            let put = {
                let now = now.to_vec();
                move || {
                    let older = [
                        ("2.0/manifest.json", r#"{"version":"2.0"}"#),
                        ("2.0/install.json", "{}"),
                    ];
                    for (file, text) in [&older, &now[..]].concat() {
                        let file = folder.join(file);
                        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                        std::fs::write(file, text).unwrap();
                    }
                }
            };
            if seen != Missing {
                put();
            }
            let works = world.runner();
            let runner = &Fake::new(move |cmd| match asked(cmd) {
                ("install", "main/other") => {
                    put();
                    ok("ERROR broken script")
                }
                _ => crate::Runner::run(&works, cmd).unwrap(),
            });
            let setup = world.setup();
            let report = Scoop { runner, setup }.apply(&plan, &|_| {});
            let told = lines(&report).join("\n");
            assert_eq!(
                world.version("extra").is_none(),
                goes,
                "{seen:?} {now:?}: {told}"
            );
            let why = "extra: it stays with its data, because it is unknown what other needs now";
            assert_eq!(told.contains(why), !goes, "{seen:?} {now:?}: {told}");
            let way_out = r"to `apps\other\current\scoop-manifest.json`";
            let is_damaged = !goes && ![Missing, Unseen].contains(&seen);
            assert_eq!(
                told.contains(way_out),
                is_damaged,
                "{seen:?} {now:?}: {told}"
            );
        }
    }

    #[test]
    fn an_app_held_or_damaged_after_the_plan_is_left_alone() {
        for record in [r#"{"hold":true}"#, "{"] {
            let mut world = World::new();
            world.bucket("main", REV);
            world.offer("main", "app", &[]);
            world.declare("main", "app");
            world.install("main", "app", "1.0", Some(&[]));
            world.install("main", "extra", "1.0", Some(&[]));
            for app in ["app", "extra"] {
                let file = format!("scoop/apps/{app}/current/scoop-install.json");
                std::fs::write(world.path(&file), record).unwrap();
            }
            let runner = world.runner();
            let report = world.apply(&runner);
            assert_eq!(report.done, []);
            assert_eq!(report.problems.len(), 2, "{:?}", report.problems);
            let ran = runner.ran.borrow();
            let changes = |cmd: &Cmd| ["update", "uninstall"].contains(&asked(cmd).0);
            assert!(!ran.iter().any(changes));
        }
    }

    fn with_private_app() -> World {
        let mut world = World::new();
        world.bucket("main", REV);
        world.offer("main", "private", &[]);
        world.offer("main", "public", &[]);
        for (app, url) in [
            ("private", "https://forge.example/a.zip"),
            ("public", "https://forge.example.org/a.zip"),
        ] {
            let manifests = &mut world.observed.buckets[0].manifests;
            manifests.get_mut(app).unwrap().downloads = same_urls(&[url]);
            world.declare("main", app);
            world.install("main", app, "1.0", Some(&[]));
        }
        world
    }

    #[test]
    fn the_token_reaches_only_the_download_of_its_host() {
        let world = with_private_app();
        let private = world.path("scratch/private-download");
        let config = private.join("scoop/config.json");
        // Long enough that the shortened error ends inside the token.
        let filler = "x".repeat(270);
        let runner = Fake::new(move |cmd| {
            if asked(cmd).0 != "download" {
                assert!(!config.exists());
                return ok("");
            }
            let named = cmd.env.iter().find(|(name, _)| name == "XDG_CONFIG_HOME");
            let app = asked(cmd).1;
            assert_eq!(named.is_some(), app == "main/private", "{app}");
            if named.is_some() {
                assert!(std::fs::read_to_string(&config).unwrap().contains(TOKEN));
                return exit(1, &format!("ERROR 401 {filler} {TOKEN}"));
            }
            exit(1, "ERROR 404")
        });
        let report = world.apply(&runner);
        assert!(!private.exists());
        assert!(!format!("{:?}", runner.ran.borrow()).contains(TOKEN));
        let lines = lines(&report);
        assert!(lines[0].starts_with("scoop: private: the download failed: ERROR 401"));
        assert!(!lines[0].contains("fake"), "{}", lines[0]);
        assert_eq!(lines[1], "scoop: public: the download failed: ERROR 404");
        assert!(!world.path("config/scoop/config.json").exists());
    }

    #[test]
    fn a_token_left_by_a_killed_run_is_deleted_by_any_next_one() {
        let mut world = World::new();
        let left = world.path("scratch/private-download/scoop/config.json");
        let leave = || {
            std::fs::create_dir_all(left.parent().unwrap()).unwrap();
            std::fs::write(&left, TOKEN).unwrap();
        };
        leave();
        world.bucket("main", REV);
        let runner = world.runner();
        assert_eq!(world.apply(&runner), Report::default());
        assert!(!world.path("scratch/private-download").exists());

        leave();
        let setup = world.setup();
        let runner = &runner;
        let scoop = Scoop { runner, setup };
        // There is no Scoop to read here, and the token goes first.
        assert!(scoop.read(&world.desired).is_err());
        assert!(!world.path("scratch/private-download").exists());

        leave();
        world.declare("no-such-bucket", "app");
        let error = scoop.read(&world.desired).unwrap_err().to_string();
        assert!(error.contains("no-such-bucket is not declared"), "{error}");
        assert!(!world.path("scratch/private-download").exists());
    }

    #[test]
    fn scoops_config_ends_as_it_was_or_is_named() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut world = World::new();
        world.bucket("main", REV);
        world.offer("main", "app", &[]);
        world.declare("main", "app");
        let config = world.setup().config;
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let original = "{ \"scoop_branch\":\"master\" }";
        std::fs::write(&config, original).unwrap();
        let (works, seen) = (world.runner(), config.clone());
        let runner = Fake::new(move |cmd| {
            if !asked(cmd).0.is_empty() {
                let text = std::fs::read_to_string(&seen).unwrap();
                assert!(text.contains("last_update"), "{:?}", asked(cmd));
            }
            crate::Runner::run(&works, cmd).unwrap()
        });
        assert_eq!(world.apply(&runner).problems, []);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);

        let mut world = world;
        world.gone = vec!["app"];
        let (works, busy) = (world.runner(), config.clone());
        let handle = std::cell::RefCell::new(None);
        let runner = Fake::new(move |cmd| {
            let open = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&busy);
            *handle.borrow_mut() = Some(open.unwrap());
            crate::Runner::run(&works, cmd).unwrap()
        });
        let report = world.apply(&runner);
        let last = lines(&report).pop().unwrap();
        assert!(last.contains("config.json"), "{last}");
        drop(runner);
        world.apply(&world.runner());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    }

    #[test]
    fn an_app_that_comes_by_hand_after_the_plan_is_not_ours() {
        for (by_hand_at, is_offered) in [("other", true), ("app", true), ("app", false)] {
            let mut world = World::new();
            world.bucket("main", REV);
            for name in ["app", "other"] {
                world.offer("main", name, &[]);
                world.declare("main", name);
            }
            if !is_offered {
                world.gone = vec!["app"];
            }
            let (works, root) = (world.runner(), world.path("scoop"));
            let runner = Fake::new(move |cmd| {
                if asked(cmd) == ("download", format!("main/{by_hand_at}").as_str()) {
                    install_files(&root, "app", "2.0");
                }
                crate::Runner::run(&works, cmd).unwrap()
            });
            let (setup, runner) = (world.setup(), &runner);
            let report = Scoop { runner, setup }.apply(&world.plan(), &|_| {});
            // An earlier run brought it, and it was gone when this run was planned.
            let earlier = r#"{"scoop":{"app":"added"}}"#;
            let records = [serde_json::from_str(earlier).unwrap(), report.apps];
            let since = crate::AppRecord::since(&records, SCOOP);
            assert_eq!(since.ours, ["other"], "{records:?}");
            assert_eq!(since.left.contains_key("app"), is_offered);
        }
    }
}

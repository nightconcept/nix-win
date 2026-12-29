//! The code that a real switch has for apps, with a stand-in for npm that a test can break.

use nix_win_packages::{Cmd, Output, Runner};

use super::*;
use crate::packages::{Managers, Wanted as WantedApps};
use crate::plan::{Entry, Level};
use crate::run_lock::RunLock;

/// Each app that is there, with its version.
pub type Installed = BTreeMap<String, String>;

/// What a command does that ends with an error.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Broken {
    LeavesNothing,
    DoesItAllTheSame,
}

#[derive(Debug, Default)]
pub struct Npm {
    pub apps: Installed,
    pub broken: BTreeMap<String, Broken>,
    /// What nix-win did to an app: its version before and after.
    pub changed: Vec<(String, Option<String>, Option<String>)>,
}

#[derive(Clone)]
struct FakeNpm {
    fake: FakePc,
    npm: Rc<RefCell<Npm>>,
}

impl Runner for FakeNpm {
    fn run(&self, cmd: &Cmd) -> std::io::Result<Output> {
        let npm = &mut *self.npm.borrow_mut();
        let answer = |code, text: String| {
            Ok(Output {
                code,
                stdout: text.into_bytes(),
                stderr: Vec::new(),
            })
        };
        let args: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
        match args[..] {
            ["ls", ..] => {
                let apps = npm.apps.iter();
                let apps = apps.map(|(name, version)| (name, json!({ "version": version })));
                let apps: BTreeMap<_, _> = apps.collect();
                answer(0, json!({ "dependencies": apps }).to_string())
            }
            ["prefix", ..] => {
                let folder = cmd.program.parent().unwrap();
                answer(0, folder.display().to_string())
            }
            ["view", ..] => answer(0, "\"1.0.0\"".into()),
            [what, "-g", package, ..] => {
                self.fake.wrote().map_err(std::io::Error::other)?;
                let (name, version) = package.split_once('@').unwrap_or((package, ""));
                let before = npm.apps.get(name).cloned();
                let broken = npm.broken.get(name);
                if broken != Some(&Broken::LeavesNothing) {
                    match what {
                        "install" => npm.apps.insert(name.into(), version.into()),
                        _ => npm.apps.remove(name),
                    };
                    let after = npm.apps.get(name).cloned();
                    npm.changed.push((name.into(), before, after));
                }
                match broken {
                    None => answer(0, String::new()),
                    Some(_) => answer(1, format!("npm error {name} is broken")),
                }
            }
            _ => panic!("{args:?}"),
        }
    }
}

pub struct FakeApps {
    pub npm: Rc<RefCell<Npm>>,
    pub plans: RefCell<BTreeMap<PathBuf, WantedApps>>,
    /// The plans that have nothing to do with apps, also in `compare`.
    pub none: RefCell<BTreeSet<PathBuf>>,
    /// How often it was asked to clean up.
    pub cleaned: Cell<usize>,
    pub cleanup_fails: Cell<bool>,
    /// What someone does with the apps right before they are applied.
    pub meanwhile: Meanwhile,
    managers: Rc<Managers>,
    moments: Meanwhile,
}

impl FakeApps {
    pub fn new(fake: &FakePc, folder: &Path, moments: &Meanwhile) -> Self {
        let npm: Rc<RefCell<Npm>> = Rc::default();
        let runner = FakeNpm {
            fake: fake.clone(),
            npm: npm.clone(),
        };
        std::fs::write(folder.join("npm.cmd"), "").unwrap();
        let path = folder.display().to_string();
        Self {
            npm,
            plans: RefCell::default(),
            none: RefCell::default(),
            cleaned: Cell::default(),
            cleanup_fails: Cell::default(),
            meanwhile: Meanwhile::default(),
            managers: Rc::new(Managers {
                cache: folder.into(),
                only_in: None,
                runner: Box::new(runner),
                var: Box::new(move |name| (name == "PATH").then(|| path.clone())),
                lock: RunLock::new(folder),
            }),
            moments: moments.clone(),
        }
    }

    pub fn by_hand(&self, name: &str, version: &str) {
        let apps = &mut self.npm.borrow_mut().apps;
        apps.insert(name.into(), version.into());
    }

    /// Each as `name version`.
    pub fn installed(&self) -> Vec<String> {
        let npm = self.npm.borrow();
        let apps = npm.apps.iter();
        apps.map(|(name, version)| format!("{name} {version}"))
            .collect()
    }
}

/// The entries of a plan, each app as `name version`.
pub fn npm_entries(cleanup: &str, apps: &[&str]) -> Vec<Entry> {
    let entry = |value: Value| Entry {
        kind: "npm".into(),
        level: Level::System,
        option: "npm".into(),
        needs_admin: false,
        value,
    };
    let settings = json!({ "settings": { "cleanup": cleanup, "versionsFile": null } });
    let apps = apps.iter().map(|app| {
        let (name, version) = app.split_once(' ').unwrap();
        entry(json!({ "app": { "name": name, "version": version } }))
    });
    [entry(settings)].into_iter().chain(apps).collect()
}

struct FakeChanges {
    inner: Option<Box<dyn AppChanges>>,
    meanwhile: Meanwhile,
    moments: Meanwhile,
}

impl Apps for FakeApps {
    fn compare(&self, plan: &Path, goal: AppsGoal) -> Result<Option<Box<dyn AppChanges>>> {
        if self.none.borrow().contains(plan) {
            return Ok(None);
        }
        let wanted = self.plans.borrow().get(plan).cloned().unwrap_or_default();
        Ok(Some(Box::new(FakeChanges {
            inner: self.managers.compare(&wanted, goal, &|_| {})?,
            meanwhile: self.meanwhile.clone(),
            moments: self.moments.clone(),
        })))
    }

    fn clean_up(&self) -> Result<()> {
        self.cleaned.set(self.cleaned.get() + 1);
        if self.cleanup_fails.get() {
            anyhow::bail!("temporary Scoop cleanup failure");
        }
        Ok(())
    }
}

// Also without an app it saves a record before and after, so that the writes of a seed keep their
// numbers.
impl AppChanges for FakeChanges {
    fn lines(&self) -> Vec<String> {
        self.inner.iter().flat_map(|apps| apps.lines()).collect()
    }

    fn has_changes(&self) -> bool {
        self.inner.iter().any(|apps| apps.has_changes())
    }

    fn problems(&self) -> Vec<String> {
        self.inner.iter().flat_map(|apps| apps.problems()).collect()
    }

    fn expected(&self) -> Value {
        let inner = self.inner.as_ref().map(|apps| apps.expected());
        inner.unwrap_or_else(|| json!({ "npm": {} }))
    }

    fn apply(&self, say: &dyn Fn(&str)) -> (Value, Vec<String>) {
        self.moments.reached(Moment::Apps);
        self.meanwhile.reached(Moment::Apps);
        let done = self.inner.as_ref().map(|apps| apps.apply(say));
        done.unwrap_or_else(|| (json!({}), Vec::new()))
    }
}

#[test]
fn a_rollback_takes_the_apps_that_came_since_and_makes_no_generation() {
    let bench = bench();
    let plans = [bench.plan("1", vec![]), bench.plan("2", vec![])];
    bench.with_apps(&plans[0], "none", &["git 1.0.0"]);
    bench.with_apps(&plans[1], "none", &["git 2.0.0", "vim 1.0.0"]);
    for plan in &plans {
        bench.switch(plan);
    }
    bench.apps.by_hand("theirs", "1.0.0");
    let done = bench.rollback(&plans[0], 1);
    assert_eq!(done.generation, Some(1));
    assert_eq!(bench.apps.installed(), ["git 1.0.0", "theirs 1.0.0"]);
    let state = bench.state();
    assert_eq!((state.current, state.generations.len()), (Some(1), 2));
}

#[test]
fn an_app_that_fails_is_named_and_the_settings_are_still_applied() {
    let bench = bench();
    let plan = bench.plan("1", vec![binary("A", "01")]);
    bench.with_apps(&plan, "none", &["bad 1.0.0", "git 1.0.0", "worse 1.0.0"]);
    for name in ["bad", "worse"] {
        let mut npm = bench.apps.npm.borrow_mut();
        npm.broken.insert(name.into(), Broken::LeavesNothing);
    }
    let done = bench.switch(&plan);
    let failed = |name| format!("npm: {name}: npm install failed: npm error {name} is broken");
    assert_eq!(done.problems, [failed("bad"), failed("worse")]);
    assert_eq!(bench.apps.installed(), ["git 1.0.0"]);
    assert_ne!(live(&bench, &binary("A", "01")), json!("absent"));
}

// The names of the apps are what a dry run shows, and the first thing that a switch says.
#[test]
fn every_app_that_goes_is_named_before_anything_changes() {
    let bench = bench();
    for name in ["old", "theirs"] {
        bench.apps.by_hand(name, "1.0.0");
    }
    let plan = bench.plan("1", vec![]);
    bench.with_apps(&plan, "uninstall", &["old 1.0.0"]);
    bench.fake.refuse_after(0, true);
    assert!(bench.try_switch(&plan, Target::Config, false).is_err());
    bench.fake.refuse_none();
    let said = bench.said.take();
    assert_eq!(said, ["Apps:", "  npm: uninstall theirs"]);
    assert_eq!(bench.apps.installed(), ["old 1.0.0", "theirs 1.0.0"]);
}

#[test]
fn what_a_kill_at_the_apps_left_beside_them_is_cleaned_up_also_without_any_app() {
    for restores in [false, true] {
        let bench = bench();
        let plan = bench.plan("1", vec![]);
        bench.with_apps(&plan, "none", &["git 1.0.0"]);
        // The run, and what is expected of its apps.
        bench.fake.refuse_after(2, true);
        assert!(bench.try_switch(&plan, Target::Config, false).is_err());
        bench.fake.refuse_none();
        assert!(bench.state().apps_were_stopped());
        match restores {
            true => drop(bench.restore()),
            false => {
                let next = bench.plan("2", vec![]);
                bench.apps.none.borrow_mut().insert(next.path.clone());
                bench.switch(&next);
                bench.switch(&next);
            }
        }
        assert_eq!(bench.apps.cleaned.get(), 1);
        assert_eq!(bench.apps.installed(), [""; 0]);
    }
}

#[test]
fn a_cleanup_that_is_due_is_done_by_any_next_run_until_it_works() {
    enum Next {
        /// Of a plan that has an app of another manager, or none at all.
        Switch {
            has_apps: bool,
        },
        Rollback,
        Restore,
    }
    for next in [
        Next::Switch { has_apps: false },
        Next::Switch { has_apps: true },
        Next::Rollback,
        Next::Restore,
    ] {
        let bench = bench();
        let plans = ["1", "2", "3"].map(|name| bench.plan(name, vec![]));
        bench.with_apps(&plans[0], "none", &["git 1.0.0"]);
        bench.switch(&plans[0]);
        bench.with_apps(&plans[1], "none", &["git 1.0.0", "vim 1.0.0"]);
        bench.fake.refuse_after(2, true);
        assert!(bench.try_switch(&plans[1], Target::Config, false).is_err());
        bench.fake.refuse_none();
        match next {
            Next::Switch { has_apps: true } => {
                bench.with_apps(&plans[2], "none", &["git 1.0.0"]);
            }
            _ => drop(bench.apps.none.borrow_mut().insert(plans[2].path.clone())),
        }
        let run = || match next {
            Next::Switch { .. } => bench.switch(&plans[2]).problems,
            Next::Rollback => bench.rollback(&plans[0], 1).problems,
            Next::Restore => bench.restore().problems,
        };
        bench.apps.cleanup_fails.set(true);
        for times in 1..3 {
            assert_eq!(run(), ["temporary Scoop cleanup failure"]);
            assert_eq!(bench.apps.cleaned.get(), times);
        }
        bench.apps.cleanup_fails.set(false);
        assert_eq!(run(), [""; 0]);
        assert_eq!(bench.apps.cleaned.get(), 3);
        if !matches!(next, Next::Restore) {
            assert_eq!(run(), [""; 0]);
            assert_eq!(bench.apps.cleaned.get(), 3);
        }
    }
}

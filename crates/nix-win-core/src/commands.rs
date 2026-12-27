//! What each win-rebuild command does.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use nix_win_packages::SystemRunner;
use nix_win_system::{Comparison, Pc};
use serde_json::Value;

use crate::flake::{self, FlakeRef};
use crate::kinds::Appliers;
use crate::nova::{NovaNix, OVERRIDE};
use crate::packages::{self, Goal, Packages, Updated};
use crate::plan::{Built, Plan, pc_file};
use crate::run_lock::{Held, RunLock};
use crate::wanted::Wanted;

/// Names another cache folder, for tests and development.
pub const CACHE_OVERRIDE: &str = "NIX_WIN_CACHE";

const NOT_APPLIED: &str = "In the config, but not implemented yet:";

/// Where win-rebuild runs, read once at its start.
pub struct Environment {
    pub cache: PathBuf,
    pub nova_nix: Option<PathBuf>,
    pub computer: String,
    pub profile: Option<PathBuf>,
    /// Show every step that led to an evaluation error.
    pub show_trace: bool,
    pub pc: Pc,
}

impl Environment {
    pub fn of_this_pc() -> Result<Self> {
        let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let cache = match var(CACHE_OVERRIDE) {
            Some(dir) => std::path::absolute(dir)?,
            None => {
                Path::new(&var("LOCALAPPDATA").context("LOCALAPPDATA isn't set")?).join("nix-win")
            }
        };
        Ok(Self {
            cache,
            nova_nix: var(OVERRIDE).map(PathBuf::from),
            computer: var("COMPUTERNAME")
                .context("COMPUTERNAME isn't set; name the host, as in --flake .#host")?
                .to_string_lossy()
                .into_owned(),
            profile: var("USERPROFILE").map(PathBuf::from),
            show_trace: false,
            pc: Pc::live()?,
        })
    }
}

pub struct Session<'a> {
    environment: Environment,
    appliers: Appliers,
    nova: NovaNix,
    lock: RunLock,
    say: &'a dyn Fn(&str),
}

impl<'a> Session<'a> {
    pub fn new(
        environment: Environment,
        appliers: Appliers,
        say: &'a dyn Fn(&str),
    ) -> Result<Self> {
        let mut nova = NovaNix::find(&environment.cache, environment.nova_nix.clone(), say)?;
        nova.show_trace = environment.show_trace;
        Ok(Self {
            lock: RunLock::new(&environment.cache),
            environment,
            appliers,
            nova,
            say,
        })
    }

    /// Evaluate the config and write its plan. Gives the plan's path.
    pub fn build(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let path = self.write_plan(flake)?;
        let not_applied = self.wanted(&path)?.not_applied;
        if !not_applied.is_empty() {
            let list = indented(&not_applied.join("\n"));
            (self.say)(&format!("{NOT_APPLIED}\n{}", list.trim_end()));
        }
        Ok(path)
    }

    fn evaluate(&self, flake: &FlakeRef) -> Result<Value> {
        let Environment {
            cache, computer, ..
        } = &self.environment;
        flake::evaluate(flake, computer, &self.nova, cache, self.say)
    }

    fn write_plan(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let built = Built::from_evaluation(self.evaluate(flake)?, &self.appliers)?;
        let plans = self.environment.cache.join("plans");
        let path = built.write(&plans, &self.appliers)?;
        for note in &built.plan.notes {
            (self.say)(&format!("note: {note}"));
        }
        Ok(path)
    }

    /// Build, and have nova-nix read its part against this PC.
    pub fn check(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let path = self.build(flake)?;
        self.pc_changes(&path)?;
        self.own_changes(&path)?;
        let wanted = packages::Wanted::of_plan(&Plan::read(&path)?)?;
        if !wanted.counts().is_empty() {
            let changes = self.with_packages(|packages| packages.compare(&wanted, Goal::Switch))?;
            for problem in changes.problems() {
                (self.say)(&problem.to_string());
            }
        }
        Ok(path)
    }

    /// Lock the newest versions of the config's winget and npm packages. Installs nothing.
    pub fn update_versions(&self, flake: &FlakeRef) -> Result<Updated> {
        let evaluated = self.evaluate(flake)?;
        self.with_packages(|packages| packages.update_versions(&evaluated, &flake.dir))?
    }

    /// The only way a command takes the lock. One that holds it can call the others.
    pub fn hold_lock(&self) -> Result<Held> {
        self.lock.hold(self.say)
    }

    fn with_packages<T>(&self, work: impl FnOnce(&Packages) -> T) -> Result<T> {
        let cache = &self.environment.cache;
        let held = self.hold_lock()?;
        let var = |name: &str| std::env::var(name).ok();
        Ok(work(&Packages::new(cache, &SystemRunner, &var, &held)))
    }

    /// Every change a switch would make, as text.
    pub fn dry_activate(&self, flake: &FlakeRef) -> Result<String> {
        let path = self.write_plan(flake)?;
        let plan = Plan::read(&path)?;
        let mut out = String::new();
        if let (Some(user), Some(profile)) = (&plan.user, &self.environment.profile) {
            let profile = profile.to_string_lossy().replace('\\', "/");
            if !profile.eq_ignore_ascii_case(user.home.trim_end_matches('/')) {
                out.push_str(&format!(
                    "This config is for {} ({}). The changes below are against your own profile, {profile}.\n\n",
                    user.name, user.home
                ));
            }
        }
        out.push_str("Your settings, by nova-nix:\n");
        out.push_str(&indented(&self.pc_changes(&path)?));

        let changes = self.own_changes(&path)?;
        let not_applied = self.wanted(&path)?.not_applied;
        out.push_str("\nEverything else, by win-rebuild:\n");
        out.push_str(&match changes.as_slice() {
            [] => "  no changes\n".to_string(),
            changes => indented(&changes.join("\n")),
        });
        if !not_applied.is_empty() {
            out.push_str(&format!("\n{NOT_APPLIED}\n"));
            out.push_str(&indented(&not_applied.join("\n")));
        }
        out.push_str(&self.package_changes(&packages::Wanted::of_plan(&plan)?)?);
        Ok(out)
    }

    fn package_changes(&self, wanted: &packages::Wanted) -> Result<String> {
        let counts = wanted.counts();
        if counts.is_empty() {
            return Ok(String::new());
        }
        (self.say)("Looking at the installed apps");
        let changes = self.with_packages(|packages| packages.compare(wanted, Goal::Switch))?;
        let counts: Vec<_> = counts
            .iter()
            .map(|(manager, count)| format!("{count} from {manager}"))
            .collect();
        let mut out = format!(
            "\nApps, by win-rebuild (declared: {}; the ones not listed stay as they are):\n",
            counts.join(", ")
        );
        out.push_str(&match changes.lines().as_slice() {
            [] => "  no changes\n".to_string(),
            lines => indented(&lines.join("\n")),
        });
        let problems: Vec<_> = changes.problems().map(ToString::to_string).collect();
        if !problems.is_empty() {
            out.push_str("\nWhat a switch couldn't do, so it would end with an error:\n");
            out.push_str(&indented(&problems.join("\n")));
        }
        Ok(out)
    }

    fn pc_changes(&self, plan: &Path) -> Result<String> {
        let output = self.nova.pc_dry_run(&pc_file(plan))?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let errors = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            bail!(
                "nova-nix refuses the user's part of the plan ({})\n\n{}",
                pc_file(plan).display(),
                format!("{text}{errors}").trim()
            );
        }
        Ok(format!("{text}{errors}"))
    }

    fn wanted(&self, plan: &Path) -> Result<Wanted> {
        Wanted::read(plan, &self.appliers, &self.environment.pc)
    }

    fn own_changes(&self, plan: &Path) -> Result<Vec<String>> {
        let pc = &self.environment.pc;
        let mut changes = Vec::new();
        for want in self.wanted(plan)?.settings {
            let setting = &want.setting;
            let comparison = setting
                .read(pc)
                .and_then(|live| setting.compare(&live))
                .with_context(|| want.option.clone())?;
            let text = match comparison {
                Comparison::Differs(text) | Comparison::Runs(text) => text,
                Comparison::Same | Comparison::NotHere(_) => continue,
            };
            let admin = if setting.needs_admin() {
                ", as administrator"
            } else {
                ""
            };
            changes.push(format!("{text}{admin} ({})", want.option));
        }
        Ok(changes)
    }
}

fn indented(text: &str) -> String {
    text.trim_end()
        .lines()
        .map(|line| format!("  {line}\n"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_holds_the_lock_can_call_one_that_needs_it() {
        let temp = tempfile::tempdir().unwrap();
        let nova = temp.path().join("nova-nix.exe");
        std::fs::write(&nova, "").unwrap();
        let environment = Environment {
            cache: temp.path().join("cache"),
            nova_nix: Some(nova),
            computer: "pc".into(),
            profile: None,
            show_trace: false,
            pc: nix_win_system::testing::FakePc::default().pc(),
        };
        let say = |text: &str| panic!("{text}");
        let session = Session::new(environment, Appliers::standard(), &say).unwrap();
        let _held = session.hold_lock().unwrap();
        session
            .with_packages(|_| session.with_packages(|_| ()).unwrap())
            .unwrap();
    }
}

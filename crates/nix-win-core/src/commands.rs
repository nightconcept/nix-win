//! What each win-rebuild command does.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::flake::{self, FlakeRef};
use crate::kinds::{Appliers, Comparison};
use crate::nova::{NovaNix, OVERRIDE};
use crate::plan::{Built, Plan, pc_file};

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
        })
    }
}

pub struct Session<'a> {
    environment: Environment,
    appliers: Appliers,
    nova: NovaNix,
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
            environment,
            appliers,
            nova,
            say,
        })
    }

    /// Evaluate the config and write its plan. Gives the plan's path.
    pub fn build(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let path = self.write_plan(flake)?;
        let not_applied = self.not_applied(&path)?;
        if !not_applied.is_empty() {
            let list = indented(&not_applied.join("\n"));
            (self.say)(&format!("{NOT_APPLIED}\n{}", list.trim_end()));
        }
        Ok(path)
    }

    fn write_plan(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let Environment {
            cache, computer, ..
        } = &self.environment;
        let value = flake::evaluate(flake, computer, &self.nova, cache, self.say)?;
        let built = Built::from_evaluation(value, &self.appliers)?;
        let path = built.write(&cache.join("plans"), &self.appliers)?;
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
        Ok(path)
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
        let not_applied = self.not_applied(&path)?;
        out.push_str("\nEverything else, by win-rebuild:\n");
        out.push_str(&match changes.as_slice() {
            [] => "  no changes\n".to_string(),
            changes => indented(&changes.join("\n")),
        });
        if !not_applied.is_empty() {
            out.push_str(&format!("\n{NOT_APPLIED}\n"));
            out.push_str(&indented(&not_applied.join("\n")));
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

    /// What the plan has that no applier can apply yet. Doesn't look at the PC.
    fn not_applied(&self, path: &Path) -> Result<Vec<String>> {
        let plan = Plan::read(path)?;
        let dir = path.parent().context("the plan has no folder")?;
        let mut found = Vec::new();
        for entry in plan.own_part(&self.appliers, dir)? {
            let applier = self.appliers.get(&entry.kind)?;
            if let Ok(Comparison::NotApplied(text)) = applier.compare(entry, &Value::Null, dir) {
                found.push(format!("{text} ({})", entry.option));
            }
        }
        Ok(found)
    }

    fn own_changes(&self, path: &Path) -> Result<Vec<String>> {
        let plan = Plan::read(path)?;
        let dir = path.parent().context("the plan has no folder")?;
        let mut changes = Vec::new();
        for entry in plan.own_part(&self.appliers, dir)? {
            let applier = self.appliers.get(&entry.kind)?;
            let comparison = applier
                .read(entry)
                .and_then(|live| applier.compare(entry, &live, dir))
                .with_context(|| entry.option.clone())?;
            let admin = if entry.needs_admin {
                ", as administrator"
            } else {
                ""
            };
            if let Comparison::Differs(text) = comparison {
                changes.push(format!("{text}{admin} ({})", entry.option));
            }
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

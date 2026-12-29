//! What each win-rebuild command does.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, bail};
use nix_win_system::elevate::{self, Elevated, Operation, Turn};
use nix_win_system::{NoExplorer, Pc};
use serde_json::Value;

use crate::flake::{self, FlakeRef, utc_stamp};
use crate::kinds::Appliers;
use crate::nova::{NovaNix, OVERRIDE};
use crate::packages::{self, Managers, Packages, Updated};
use crate::plan::{Built, Plan, User};
use crate::run_lock::Held;
use crate::state::{Ended, Generation, Open, State, Store};
use crate::switch::{
    Administrator, AppChanges, Apps, AppsGoal, CHANGED, Changes, Done, Engine, Target,
};
use crate::wanted::Wanted;

/// Names another cache folder, for tests and development. What nix-win did to the PC is then
/// remembered there too, every administrator step counts as declined, Explorer is left alone, no winget
/// app is changed, and a Scoop or npm only when all it writes to is really in that folder. What Scoop does
/// to the user's Path, variables and Start menu isn't held back.
pub const CACHE_OVERRIDE: &str = "NIX_WIN_CACHE";

/// The hidden command that carries out the administrator's step.
pub const ELEVATED_STEP: &str = "elevated-step";

const NOT_APPLIED: &str = "In the config, but not implemented yet:";

/// Where win-rebuild runs, read once at its start.
pub struct Environment {
    pub cache: PathBuf,
    /// Where it keeps what it did to this PC.
    pub state: Store,
    pub nova_nix: Option<PathBuf>,
    pub computer: String,
    pub profile: Option<PathBuf>,
    /// Show every step that led to an evaluation error.
    pub show_trace: bool,
    pub pc: Pc,
    pub administrator: Box<dyn Administrator>,
    /// Change no app outside of this folder.
    pub apps_only_in: Option<PathBuf>,
}

struct ByPrompt {
    user_sid: String,
}

impl Administrator for ByPrompt {
    fn run(&self, pc: &Pc, operations: Vec<Operation>, turn: &Turn) -> Result<Elevated> {
        elevate::run(pc, operations, turn, &[ELEVATED_STEP])
    }

    fn wait_for_earlier(&self, say: &dyn Fn(&str)) -> Result<()> {
        elevate::wait_for_earlier(&self.user_sid, say)
    }

    fn is_at_work(&self) -> Result<bool> {
        elevate::is_at_work(&self.user_sid)
    }
}

pub(crate) struct Nobody;

impl Administrator for Nobody {
    fn run(&self, pc: &Pc, operations: Vec<Operation>, turn: &Turn) -> Result<Elevated> {
        elevate::decline(pc, operations, turn)
    }

    fn wait_for_earlier(&self, _: &dyn Fn(&str)) -> Result<()> {
        Ok(())
    }

    fn is_at_work(&self) -> Result<bool> {
        Ok(false)
    }
}

impl Environment {
    pub fn of_this_pc() -> Result<Self> {
        let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let mut pc = Pc::live()?;
        let mut apps_only_in = None;
        let (cache, administrator): (PathBuf, Box<dyn Administrator>) = match var(CACHE_OVERRIDE) {
            Some(dir) => {
                let cache = std::path::absolute(dir)?;
                pc.keep_files_in(&cache);
                pc.explorer = Box::new(NoExplorer);
                apps_only_in = Some(cache.clone());
                (cache, Box::new(Nobody))
            }
            None => {
                let local = var("LOCALAPPDATA").context("LOCALAPPDATA isn't set")?;
                let user_sid = pc.user_sid.clone();
                let by_prompt = ByPrompt { user_sid };
                (Path::new(&local).join("nix-win"), Box::new(by_prompt))
            }
        };
        Ok(Self {
            state: Store::new(cache.join("state")),
            cache,
            nova_nix: var(OVERRIDE).map(PathBuf::from),
            computer: var("COMPUTERNAME")
                .context("COMPUTERNAME isn't set; name the host, as in --flake .#host")?
                .to_string_lossy()
                .into_owned(),
            profile: var("USERPROFILE").map(PathBuf::from),
            show_trace: false,
            pc,
            administrator,
            apps_only_in,
        })
    }

    // Whether the user of a plan is the one who runs this.
    fn is_of(&self, user: &User) -> bool {
        let home = user.home.trim_end_matches('/');
        self.profile.as_ref().is_none_or(|profile| {
            let profile = profile.to_string_lossy().replace('\\', "/");
            profile.eq_ignore_ascii_case(home)
        })
    }
}

/// The administrator's step, in the process that `ELEVATED_STEP` starts. Gives its exit code.
pub fn elevated_step(args: &[String]) -> i32 {
    elevate::serve(args)
}

impl Apps for Session<'_> {
    fn compare(&self, plan: &Path, goal: AppsGoal) -> Result<Option<Box<dyn AppChanges>>> {
        let wanted = packages::Wanted::of_plan(&Plan::read(plan)?)?;
        self.managers.compare(&wanted, goal, self.say)
    }

    fn clean_up(&self) -> Result<()> {
        self.with_packages(|packages| packages.clean_up())?
    }
}

pub struct Session<'a> {
    pub(crate) environment: Environment,
    appliers: Appliers,
    nova: NovaNix,
    managers: Rc<Managers>,
    pub(crate) say: &'a dyn Fn(&str),
}

impl<'a> Session<'a> {
    pub fn new(
        environment: Environment,
        appliers: Appliers,
        say: &'a dyn Fn(&str),
    ) -> Result<Self> {
        let Environment { cache, pc, .. } = &environment;
        let program = environment.nova_nix.clone();
        let mut nova = NovaNix::find(cache, &pc.folders.nova_nix, program, say)?;
        nova.show_trace = environment.show_trace;
        let only_in = environment.apps_only_in.clone();
        Ok(Self {
            managers: Rc::new(Managers::of_this_pc(cache.clone(), only_in)),
            environment,
            appliers,
            nova,
            say,
        })
    }

    /// Evaluate the config and write its plan. Gives the plan's path.
    pub fn build(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let path = self.write_plan(flake)?;
        self.say_not_applied(&self.wanted(&path)?);
        Ok(path)
    }

    fn say_not_applied(&self, wanted: &Wanted) {
        if !wanted.not_applied.is_empty() {
            let list = indented(&wanted.not_applied.join("\n"));
            (self.say)(&format!("{NOT_APPLIED}\n{}", list.trim_end()));
        }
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

    /// Lock the newest versions of the config's winget and npm packages. Installs nothing.
    pub fn update_versions(&self, flake: &FlakeRef) -> Result<Updated> {
        let evaluated = self.evaluate(flake)?;
        self.with_packages(|packages| packages.update_versions(&evaluated, &flake.dir))?
    }

    /// The only way a command takes the lock. One that holds it can call the others.
    pub fn hold_lock(&self) -> Result<Held> {
        self.managers.lock.hold(self.say)
    }

    fn with_packages<T>(&self, work: impl FnOnce(&Packages) -> T) -> Result<T> {
        Ok(self.managers.with(&self.hold_lock()?, work))
    }

    // The apps of a plan, as text for a dry run.
    fn apps(plan: &Path, changes: &Changes) -> Result<String> {
        let wanted = packages::Wanted::of_plan(&Plan::read(plan)?)?;
        let Some(changes) = changes.apps() else {
            return Ok(String::new());
        };
        let counts: Vec<_> = wanted
            .counts()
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
        let problems = changes.problems();
        if !problems.is_empty() {
            out.push_str("\nWhat a switch couldn't do, so it would end only in part:\n");
            out.push_str(&indented(&problems.join("\n")));
        }
        Ok(out)
    }

    fn wanted(&self, plan: &Path) -> Result<Wanted> {
        Wanted::read(plan, &self.appliers, &self.environment.pc)
    }

    /// Build, and compare the plan with this PC.
    pub fn check(&self, flake: &FlakeRef) -> Result<PathBuf> {
        let path = self.build(flake)?;
        let changes = self.changes(&self.look()?, &self.wanted(&path)?, Target::Config)?;
        changes.say_changed(self.say, false);
        changes.missing.iter().for_each(|line| (self.say)(line));
        if let Some(apps) = changes.apps() {
            let lines = [apps.lines(), apps.problems()].concat();
            if !lines.is_empty() {
                (self.say)(&format!(
                    "Apps:\n{}",
                    indented(&lines.join("\n")).trim_end()
                ));
            }
        }
        if let Some(refusal) = changes.refusal(Target::Config, false) {
            bail!("a switch wouldn't start: {refusal}");
        }
        Ok(path)
    }

    pub(crate) fn engine(&self) -> Engine<'_> {
        Engine {
            pc: &self.environment.pc,
            user: &self.nova,
            administrator: &*self.environment.administrator,
            apps: Some(self),
            say: self.say,
        }
    }

    /// The state, for a command that changes nothing. It waits for nobody, and says when what it
    /// shows may change.
    pub(crate) fn look(&self) -> Result<State> {
        let environment = &self.environment;
        if environment.state.is_busy()? || environment.administrator.is_at_work()? {
            (self.say)(
                "Another win-rebuild is changing this PC, so what follows may be out of date",
            );
        }
        environment.state.read()
    }

    /// The state to change, once nobody else can change the PC.
    pub(crate) fn open(&self) -> Result<Open> {
        let environment = &self.environment;
        let open = environment
            .state
            .open(self.say, &*environment.administrator)?;
        environment.pc.scripts.clear();
        Ok(open)
    }

    pub(crate) fn plan_of_current(&self, state: &State) -> Result<Option<PathBuf>> {
        let current = state.current.map(|number| state.generation(number));
        let plan = |generation| self.environment.state.plan_of(generation);
        Ok(current.transpose()?.map(plan))
    }

    fn changes(&self, state: &State, wanted: &Wanted, target: Target) -> Result<Changes> {
        let previous = self.plan_of_current(state)?;
        let engine = self.engine();
        engine.compare(state, previous.as_deref(), wanted, target)
    }

    /// The current generation, what it wants, and how the PC stands to that. It writes only to the
    /// cache.
    pub(crate) fn current(&self, state: &State) -> Result<Option<(Generation, Changes)>> {
        let (Some(number), Some(target)) = (state.current, state.target()) else {
            return Ok(None);
        };
        let generation = state.generation(number)?.clone();
        // It may have been split between nova-nix and win-rebuild in another way.
        let plan = Built::read(&self.environment.state.plan_of(&generation))?;
        let plan = plan.write(&self.environment.cache.join("plans"), &self.appliers)?;
        let changes = self.changes(state, &self.wanted(&plan)?, target)?;
        Ok(Some((generation, changes)))
    }

    /// Every change a switch would make, as text.
    pub fn dry_activate(&self, flake: &FlakeRef) -> Result<String> {
        let wanted = self.wanted(&self.write_plan(flake)?)?;
        let mut out = String::new();
        if let Some(user) = wanted
            .user
            .as_ref()
            .filter(|user| !self.environment.is_of(user))
        {
            out.push_str(&format!(
                "This config is for {} ({}). The changes below are against your own profile.\n\n",
                user.name, user.home
            ));
        }
        let changes = self.changes(&self.look()?, &wanted, Target::Config)?;
        let mut part = |title: &str, lines: &str| {
            out.push_str(&format!("{title}\n"));
            out.push_str(&match lines.trim() {
                "" => "  no changes\n".to_string(),
                _ => indented(lines),
            });
        };
        let user = match changes.refused_by_nova_nix {
            Some(_) => "not listed, since nova-nix refuses them; see below",
            None => &changes.user,
        };
        part("Your settings, by nova-nix:", user);
        out.push_str(&Self::apps(&wanted.path, &changes)?);
        let mut part = |title: &str, lines: &str| {
            out.push_str(&format!("{title}\n"));
            out.push_str(&match lines.trim() {
                "" => "  no changes\n".to_string(),
                _ => indented(lines),
            });
        };
        part(
            "\nEverything else, by win-rebuild:",
            &changes.lines().join("\n"),
        );
        let changed = changes.changed(false);
        if !changed.is_empty() {
            part(&format!("\n{CHANGED}"), &changed.join("\n"));
        }
        if !wanted.not_applied.is_empty() {
            part(&format!("\n{NOT_APPLIED}"), &wanted.not_applied.join("\n"));
        }
        if changes.restarts_explorer {
            out.push_str(
                "\nExplorer restarts at the end; while a folder window is open, that waits for a \
                 later switch\n",
            );
        }
        if let Some(refusal) = changes.refusal(Target::Config, false) {
            out.push_str(&format!("\nA switch wouldn't start: {refusal}\n"));
        }
        Ok(out)
    }

    /// Bring this PC to the config. Tells whether all of it worked.
    pub fn switch(&self, flake: &FlakeRef, force: bool) -> Result<bool> {
        let built = Built::read(&self.write_plan(flake)?)?;
        let mut open = self.open()?;
        self.switch_to(&mut open, &built, Target::Config, force)
    }

    /// Bring this PC back to an older generation, or without a number to the one before.
    pub fn switch_generation(&self, number: Option<u64>, force: bool) -> Result<bool> {
        let store = &self.environment.state;
        let mut open = self.open()?;
        let number = match number {
            Some(number) => number,
            None => {
                if let Some(number) = open.state.unfinished_rollback() {
                    (self.say)(&format!(
                        "The rollback to generation {number} didn't finish, so this finishes it. \
                         To go further back, use win-rebuild --switch-generation NUMBER"
                    ));
                }
                open.state.rollback_target()?
            }
        };
        let built = Built::read(&store.plan_of(open.state.generation(number)?))?;
        self.switch_to(&mut open, &built, Target::Generation(number), force)
    }

    fn switch_to(
        &self,
        open: &mut Open,
        built: &Built,
        target: Target,
        force: bool,
    ) -> Result<bool> {
        let environment = &self.environment;
        if let Some(user) = built
            .plan
            .user
            .as_ref()
            .filter(|user| !environment.is_of(user))
        {
            bail!(
                "nothing was changed: this config is for {} ({}), and you run this as another user",
                user.name,
                user.home
            );
        }
        let previous = self.plan_of_current(&open.state)?;
        let plan = built.write(&environment.state.plans(), &self.appliers)?;
        let wanted = self.wanted(&plan)?;
        self.say_not_applied(&wanted);
        let engine = self.engine();
        let done = engine.switch(open, previous.as_deref(), &wanted, target, force)?;
        if let Some(number) = done.generation {
            (self.say)(&match done.problems.is_empty() {
                true => format!("Generation {number} is current"),
                false => format!("Generation {number} is current, but only in part"),
            });
        }
        Ok(self.tell(&done, &open.state))
    }

    /// Say what is left to do. Tells whether nothing failed.
    pub(crate) fn tell(&self, done: &Done, state: &State) -> bool {
        for (title, lines) in [("Waits:", &done.waits), ("Failed:", &done.problems)] {
            if !lines.is_empty() {
                let list = indented(&lines.join("\n"));
                (self.say)(&format!("{title}\n{}", list.trim_end()));
            }
        }
        if !done.problems.is_empty() || !done.waits.is_empty() {
            (self.say)(&format!(
                "Once what is in the way is gone, run {} to do the rest",
                state.command_to_go_on()
            ));
        }
        if done.restart_windows {
            (self.say)("Restart Windows to finish some of the changes");
        }
        done.problems.is_empty()
    }
}

/// The generations of this PC, the oldest first.
pub fn list_generations(store: &Store) -> Result<String> {
    let state = store.read()?;
    let line = |generation: &Generation| {
        let mark = if state.current == Some(generation.number) {
            "  (current)"
        } else {
            ""
        };
        format!(
            "{:>4}  {}  {}{mark}\n",
            generation.number,
            made(generation),
            ended(generation)
        )
    };
    Ok(match state.generations.as_slice() {
        [] => "There is no generation yet\n".into(),
        generations => generations.iter().map(line).collect(),
    })
}

pub(crate) fn made(generation: &Generation) -> String {
    let stamp = utc_stamp(generation.made as i64);
    let part = |from: usize, to: usize| stamp.get(from..to).unwrap_or("??").to_string();
    format!(
        "{}-{}-{} {}:{} UTC",
        part(0, 4),
        part(4, 6),
        part(6, 8),
        part(8, 10),
        part(10, 12)
    )
}

pub(crate) fn ended(generation: &Generation) -> String {
    match &generation.ended {
        Ended::Finished => "finished".into(),
        Ended::Unfinished => "unfinished".into(),
        Ended::Partial(problems) => format!("in part, {} failed", problems.len()),
    }
}

pub(crate) fn indented(text: &str) -> String {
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
        let cache = temp.path().join("cache");
        let environment = Environment {
            state: Store::new(cache.join("state")),
            cache,
            nova_nix: Some(nova),
            computer: "pc".into(),
            profile: None,
            show_trace: false,
            pc: nix_win_system::testing::FakePc::default().pc(),
            administrator: Box::new(Nobody),
            apps_only_in: None,
        };
        let say = |text: &str| panic!("{text}");
        let session = Session::new(environment, Appliers::standard(), &say).unwrap();
        let _held = session.hold_lock().unwrap();
        session
            .with_packages(|_| session.with_packages(|_| ()).unwrap())
            .unwrap();
    }
}

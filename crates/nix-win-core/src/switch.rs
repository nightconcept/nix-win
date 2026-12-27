//! Brings this PC to a plan, and back. The order of the steps, and what is saved when, is in
//! `docs/architecture.md`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use nix_win_system::elevate::{self, Elevated, Operation, OperationResult, Turn};
use nix_win_system::{
    Comparison, Outcome, Pc, Record, RegistryValue, Restart, Setting, Undo,
    explorer_reads_at_start, restart_explorer,
};
use serde_json::{Value, json};

use crate::state::{Ended, Generation, Kept, Open, Run, State, now};
use crate::wanted::{Want, Wanted, user_registry};

/// The part of a plan that nova-nix applies. Each gives what nova-nix printed.
pub trait UserPart {
    /// What a switch would change. An error when nova-nix would refuse it.
    fn changes(&self, plan: &Path, force: bool) -> Result<String>;
    /// All of it or nothing.
    fn switch(&self, plan: &Path, force: bool) -> Result<String>;
    /// Give back everything that nova-nix set.
    fn remove(&self) -> Result<String>;
}

pub trait Administrator {
    /// Do the operations as administrator, with at most one prompt.
    fn run(&self, pc: &Pc, operations: Vec<Operation>, turn: &Turn) -> Result<Elevated>;
    /// Wait until no administrator's step that an earlier run left behind can write any more, and
    /// say so.
    fn wait_for_earlier(&self, say: &dyn Fn(&str)) -> Result<()>;
    /// Whether one may be writing now.
    fn is_at_work(&self) -> Result<bool>;
}

/// The package managers, all of them together.
pub trait Apps {
    fn compare(&self, plan: &Path, goal: AppsGoal) -> Result<Box<dyn AppChanges>>;
}

pub enum AppsGoal {
    Switch,
    /// The records of what `apply` did since the wanted generation was current, the oldest first.
    Rollback(Vec<Value>),
}

pub trait AppChanges {
    fn lines(&self) -> Vec<String>;
    /// What applying them couldn't do.
    fn problems(&self) -> Vec<String>;
    /// The record to save in case the run ends while it applies them.
    fn expected(&self) -> Value;
    /// Does what it can. Gives the record of that also with an error.
    fn apply(&self, say: &dyn Fn(&str)) -> (Value, Result<()>);
}

/// Everything a switch works with.
pub struct Engine<'a> {
    pub pc: &'a Pc,
    pub user: &'a dyn UserPart,
    pub administrator: &'a dyn Administrator,
    /// `None` leaves the apps alone.
    pub apps: Option<&'a dyn Apps>,
    pub say: &'a dyn Fn(&str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The plan of a config: a new generation, unless the current one has this plan already.
    Config,
    /// An older generation again.
    Generation(u64),
}

/// How the PC stands to a plan. Making it changes nothing.
pub struct Changes {
    /// What nova-nix would change, in its words.
    pub user: String,
    /// Why nova-nix wouldn't do its part.
    pub refused_by_nova_nix: Option<String>,
    apps: Option<Box<dyn AppChanges>>,
    lines: Vec<Line>,
    /// One for each wanted setting, in their order.
    wanted: Vec<Compared>,
    edited: Vec<Edited>,
    /// What nix-win never does, and what this PC doesn't let it do.
    refused: Vec<String>,
    /// The user's part has something that Explorer reads when it starts.
    explorer: bool,
    /// Explorer has to restart for this or for an earlier switch.
    pub restarts_explorer: bool,
}

struct Compared {
    record: Record,
    found: Value,
}

/// Something that the plan wants to change, and that has neither what nix-win last left there nor
/// the original.
struct Edited {
    option: String,
    setting: Setting,
    found: Value,
}

struct Line {
    text: String,
    option: String,
    admin: bool,
    /// It runs at every switch, whatever the PC has.
    runs: bool,
}

impl std::fmt::Display for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let admin = if self.admin { ", as administrator" } else { "" };
        write!(f, "{}{admin} ({})", self.text, self.option)
    }
}

/// How a switch or a restore ended.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Done {
    pub generation: Option<u64>,
    /// What failed. Running it again continues.
    pub problems: Vec<String>,
    /// What waits for something, such as a folder window that is open. The next switch tries again.
    pub waits: Vec<String>,
    /// What was dropped and stays, since it is no longer as nix-win left it. It was said already.
    pub left: Vec<String>,
    pub restart_windows: bool,
}

impl Changes {
    pub fn lines(&self) -> Vec<String> {
        self.lines.iter().map(Line::to_string).collect()
    }

    /// The lines of what isn't as the plan wants it.
    pub fn differences(&self) -> Vec<String> {
        let differences = self.lines.iter().filter(|line| !line.runs);
        differences.map(Line::to_string).collect()
    }

    pub fn apps(&self) -> Option<&dyn AppChanges> {
        self.apps.as_deref()
    }

    /// Why a switch wouldn't start.
    pub fn refusal(&self, force: bool) -> Option<String> {
        let refused = self
            .edited
            .iter()
            .filter(|edited| !edited.is_nix_wins_own());
        let edited: Vec<String> = refused
            .map(|edited| format!("{} ({})", edited.setting.target(), edited.option))
            .collect();
        let list = |items: &[String]| format!("\n  - {}", items.join("\n  - "));
        let mut why: Vec<String> = self.refused_by_nova_nix.clone().into_iter().collect();
        if !self.refused.is_empty() {
            why.push(format!("nix-win can't do this:{}", list(&self.refused)));
        }
        if !force && !edited.is_empty() {
            why.push(format!(
                "these are no longer as nix-win left them:{}\n\
                 Put them in the config, or give --force to replace them; a copy is kept",
                list(&edited)
            ));
        }
        (!why.is_empty()).then(|| why.join("\n"))
    }
}

impl Edited {
    // The layout of the taskbar says itself that nix-win writes it again. A copy is enough.
    fn is_nix_wins_own(&self) -> bool {
        matches!(self.setting, Setting::Taskbar(_))
    }

    /// The name and the contents of the copy to keep before it is replaced.
    fn copy(&self, pc: &Pc) -> Result<(String, Vec<u8>)> {
        let path = match &self.setting {
            Setting::File(file) => Some(&file.path),
            Setting::Shortcut(shortcut) => Some(&shortcut.path),
            _ => None,
        };
        if let Some(path) = path
            && let Some(name) = path.file_name()
            && let Some(contents) = pc.files.read(path)?
        {
            return Ok((name.to_string_lossy().into_owned(), contents));
        }
        let target = self.setting.target();
        let copy = json!({ "target": target, "found": self.found });
        let copy = serde_json::to_vec_pretty(&copy)?;
        Ok((format!("{target}.json"), copy))
    }
}

fn is_script(setting: &Setting) -> bool {
    matches!(setting, Setting::ActivationScript(_))
}

fn place(value: &RegistryValue) -> String {
    Setting::Registry(value.clone()).key()
}

fn is_so_registry(value: &RegistryValue, pc: &Pc) -> bool {
    is_so(&Setting::Registry(value.clone()), pc)
}

fn is_users_registry(setting: &Setting) -> bool {
    matches!(setting, Setting::Registry(_)) && !setting.needs_admin()
}

fn is_so(setting: &Setting, pc: &Pc) -> bool {
    let compared = setting.read(pc).and_then(|live| setting.compare(&live));
    matches!(compared, Ok(Comparison::Same))
}

fn is_wanted(wanted: &Wanted, key: &str) -> bool {
    wanted.settings.iter().any(|want| want.setting.key() == key)
}

impl Engine<'_> {
    // What a run that was killed had already done, the PC still tells. A setting that can't be read
    // fails where it is needed.
    fn settled(&self, state: &State) -> State {
        let mut state = state.clone();
        for Kept {
            setting, record, ..
        } in &mut state.settings
        {
            let _ = setting.settle(self.pc, record);
        }
        state
    }

    /// `previous` is the `plan.json` of the current generation.
    pub fn compare(
        &self,
        state: &State,
        previous: Option<&Path>,
        wanted: &Wanted,
        target: Target,
        force: bool,
    ) -> Result<Changes> {
        let state = &self.settled(state);
        let user = match wanted.by_nova_nix > 0 || state.nova_nix {
            true => self.user.changes(&wanted.path, force),
            false => Ok(String::new()),
        };
        let (user, refused_by_nova_nix) = match user {
            Ok(user) => (user, None),
            Err(error) => (String::new(), Some(format!("{error:#}"))),
        };
        let explorer = self.user_part_restarts_explorer(previous, &wanted.user_registry);
        let goal = match target {
            Target::Config => AppsGoal::Switch,
            Target::Generation(number) => AppsGoal::Rollback(state.apps_since(number)),
        };
        let apps = self.apps.map(|apps| apps.compare(&wanted.path, goal));
        let mut changes = Changes {
            user,
            refused_by_nova_nix,
            apps: apps.transpose()?,
            lines: Vec::new(),
            wanted: Vec::new(),
            edited: Vec::new(),
            refused: Vec::new(),
            explorer,
            restarts_explorer: explorer || state.explorer,
        };
        for kept in state.settings.iter().rev() {
            if !is_wanted(wanted, &kept.setting.key()) {
                self.compare_dropped(kept, wanted, &mut changes)
                    .with_context(|| kept.option.clone())?;
            }
        }
        for want in &wanted.settings {
            let kept = state.kept(&want.setting.key());
            self.compare_wanted(state, kept, &want.setting, &want.option, &mut changes)
                .with_context(|| want.option.clone())?;
        }
        Ok(changes)
    }

    fn user_part_restarts_explorer(
        &self,
        previous: Option<&Path>,
        wanted: &[RegistryValue],
    ) -> bool {
        let earlier = previous.and_then(|plan| {
            let part = std::fs::read(plan.with_file_name(crate::plan::PC_DATA)).ok()?;
            Some(user_registry(&serde_json::from_slice(&part).ok()?))
        });
        let still: Vec<String> = wanted.iter().map(place).collect();
        let dropped = earlier.iter().flatten();
        dropped
            .filter(|value| !still.contains(&place(value)))
            .any(|value| explorer_reads_at_start(&value.key))
            || wanted
                .iter()
                .any(|value| explorer_reads_at_start(&value.key) && !is_so_registry(value, self.pc))
    }

    fn compare_dropped(&self, kept: &Kept, wanted: &Wanted, changes: &mut Changes) -> Result<()> {
        let setting = &kept.setting;
        let target = setting.target();
        let live = setting.read(self.pc)?;
        let undo = setting.plan_undo(&live, &kept.record)?;
        // nova-nix sets it from now on, and would take the edit for the original.
        let mut moved = wanted.user_registry.iter();
        if moved.any(|value| place(value) == setting.key() && !is_so_registry(value, self.pc))
            && setting.is_foreign(&live, &kept.record)?
        {
            changes.edited.push(Edited {
                option: kept.option.clone(),
                setting: setting.clone(),
                found: live,
            });
        }
        let puts_back = undo == Undo::PutBack;
        let text = match undo {
            Undo::Nothing => return Ok(()),
            Undo::PutBack => format!("put back {target}"),
            Undo::ChangedByHand => {
                format!("leave {target}, which is no longer as nix-win left it")
            }
            Undo::Impossible(why) => why,
        };
        changes.restarts_explorer |= puts_back && restarts_explorer(setting);
        let admin = setting.needs_admin() && puts_back;
        if admin {
            self.check(
                Operation::Undo {
                    setting: setting.clone(),
                    record: kept.record.clone(),
                },
                changes,
            );
        }
        changes.lines.push(Line {
            text,
            option: kept.option.clone(),
            admin,
            runs: false,
        });
        Ok(())
    }

    fn compare_wanted(
        &self,
        state: &State,
        kept: Option<&Kept>,
        setting: &Setting,
        option: &str,
        changes: &mut Changes,
    ) -> Result<()> {
        let live = setting.read(self.pc)?;
        let comparison = setting.compare(&live)?;
        let record = self.record(state, setting)?;
        if setting.needs_admin() {
            self.check(
                Operation::Apply {
                    setting: setting.clone(),
                    record: record.clone(),
                    found: live.clone(),
                },
                changes,
            );
        } else if let Err(error) = setting.check_write(self.pc) {
            changes.refused.push(format!("{error:#} ({option})"));
        }
        if let Comparison::Differs(_) = comparison
            && let Some(kept) = kept
            && kept.setting.is_foreign(&live, &kept.record)?
        {
            changes.edited.push(Edited {
                option: option.to_string(),
                setting: setting.clone(),
                found: live.clone(),
            });
        }
        changes.restarts_explorer |=
            matches!(comparison, Comparison::Differs(_)) && restarts_explorer(setting);
        let runs = matches!(comparison, Comparison::Runs(_));
        if let Comparison::Differs(text) | Comparison::Runs(text) = comparison {
            changes.lines.push(Line {
                text,
                option: option.to_string(),
                admin: setting.needs_admin(),
                runs,
            });
        }
        changes.wanted.push(Compared {
            record,
            found: live,
        });
        Ok(())
    }

    fn record(&self, state: &State, setting: &Setting) -> Result<Record> {
        let kept = state.kept(&setting.key());
        let mut record = setting.record(self.pc, kept.map(|kept| &kept.record))?;
        if kept.is_none() {
            for earlier in &state.settings {
                setting.inherit_missing(&mut record, &earlier.setting, &earlier.record)?;
            }
        }
        Ok(record)
    }

    fn check(&self, operation: Operation, changes: &mut Changes) {
        if let Err(error) = elevate::check(&operation) {
            changes.refused.push(format!("{error:#}"));
        }
    }

    /// Bring the PC to a plan. An error before anything was changed, or when the state can't be
    /// written down. Everything else that fails is in [`Done`].
    pub fn switch(
        &self,
        open: &mut Open,
        previous: Option<&Path>,
        wanted: &Wanted,
        target: Target,
        force: bool,
    ) -> Result<Done> {
        open.state = self.settled(&open.state);
        let changes = self.compare(&open.state, previous, wanted, target, force)?;
        if let Some(refusal) = changes.refusal(force) {
            bail!("nothing was changed: {refusal}");
        }
        for line in changes.lines() {
            (self.say)(&line);
        }
        let generation = self.begin(open, wanted, target, &changes)?;
        let mut work = Work {
            engine: self,
            open,
            done: Done {
                generation: Some(generation),
                ..Done::default()
            },
            taskbar_due: false,
            found: BTreeMap::new(),
        };
        let wants = wanted.settings.iter().map(|want| want.setting.key());
        let found = changes.wanted.iter().map(|w| w.found.clone());
        work.found.extend(wants.zip(found));
        let edited = changes.edited.iter();
        work.found
            .extend(edited.map(|edited| (edited.setting.key(), edited.found.clone())));
        work.apps(changes.apps.as_deref())?;
        if work.settings(wanted, force)? {
            work.explorer()?;
            work.scripts(wanted)?;
        }
        work.finish(generation)
    }

    fn begin(
        &self,
        open: &mut Open,
        wanted: &Wanted,
        target: Target,
        changes: &Changes,
    ) -> Result<u64> {
        let folder = wanted.path.parent().and_then(Path::file_name);
        let plan = folder.context("the plan has no folder")?;
        let plan = plan.to_string_lossy().into_owned();
        for edited in &changes.edited {
            let (name, contents) = edited.copy(self.pc)?;
            let copy = open.keep_replaced(&name, &contents)?;
            (self.say)(&format!(
                "{} is replaced; what was there is in {}",
                edited.setting.target(),
                copy.display()
            ));
        }
        let state = &mut open.state;
        let back = matches!(target, Target::Generation(number)
            if state.current.is_some_and(|current| number < current)
                || state.unfinished_rollback() == Some(number));
        let number = match (target, state.current) {
            (Target::Generation(number), _) => number,
            (Target::Config, Some(current)) if state.generation(current)?.plan == plan => current,
            (Target::Config, _) => {
                let newest = state.generations.iter().map(|g| g.number).max();
                let number = newest.unwrap_or(0) + 1;
                state.generations.push(Generation {
                    number,
                    made: now(),
                    plan: plan.clone(),
                    ended: Ended::Unfinished,
                });
                number
            }
        };
        let generation = state.generations.iter_mut().find(|g| g.number == number);
        let generation = generation.context("the generation is gone")?;
        generation.ended = Ended::Unfinished;
        generation.plan = plan;
        state.current = Some(number);
        state.explorer |= changes.explorer;
        state.runs.push(Run {
            generation: number,
            back,
            apps_done: false,
            apps: None,
        });
        for (want, compared) in wanted.settings.iter().zip(&changes.wanted) {
            let kept = Kept {
                option: want.option.clone(),
                setting: want.setting.clone(),
                record: compared.record.clone(),
            };
            let key = want.setting.key();
            match state.settings.iter_mut().find(|k| k.setting.key() == key) {
                Some(place) => *place = kept,
                // What is there now may be the work of nova-nix, which takes it back first.
                None if state.nova_nix && is_users_registry(&want.setting) => {}
                None => state.settings.push(kept),
            }
        }
        open.save()?;
        Ok(number)
    }

    /// Put back every setting to what it was before nix-win first set it. Apps stay. `previous` is as
    /// in [`Engine::compare`].
    pub fn restore(&self, open: &mut Open, previous: Option<&Path>) -> Result<Done> {
        open.state = self.settled(&open.state);
        open.state.explorer |=
            open.state.nova_nix && self.user_part_restarts_explorer(previous, &[]);
        open.state.current = None;
        open.save()?;
        let mut work = Work {
            engine: self,
            open,
            done: Done::default(),
            taskbar_due: false,
            found: BTreeMap::new(),
        };
        let is_dropped = |_: &str| true;
        work.administrator(Vec::new(), &is_dropped)?;
        work.undo_users(&is_dropped, false)?;
        work.undo_users(&is_dropped, true)?;
        if work.open.state.nova_nix {
            match self.user.remove() {
                Ok(text) => {
                    (self.say)(text.trim_end());
                    work.open.state.nova_nix = false;
                    work.open.save()?;
                }
                Err(error) => work.done.problems.push(format!("nova-nix: {error:#}")),
            }
        }
        work.explorer()?;
        Ok(work.done)
    }
}

struct Work<'a, 'e> {
    engine: &'a Engine<'e>,
    open: &'a mut Open,
    done: Done,
    taskbar_due: bool,
    /// What the PC had when the changes were listed, by the key of the setting. Only that may be
    /// replaced.
    found: BTreeMap<String, Value>,
}

impl Work<'_, '_> {
    fn say(&self, text: &str) {
        (self.engine.say)(text);
    }

    fn at(&self, key: &str) -> Result<usize> {
        let mut settings = self.open.state.settings.iter();
        let found = settings.position(|kept| kept.setting.key() == key);
        found.with_context(|| format!("the state lost {key}"))
    }

    // The keys of the settings that aren't wanted any more, the last one first.
    fn dropped(
        &self,
        is_dropped: &dyn Fn(&str) -> bool,
        of: impl Fn(&Setting) -> bool,
    ) -> Vec<String> {
        let settings = self.open.state.settings.iter().rev();
        settings
            .filter(|kept| of(&kept.setting))
            .map(|kept| kept.setting.key())
            .filter(|key| is_dropped(key))
            .collect()
    }

    fn apps(&mut self, changes: Option<&dyn AppChanges>) -> Result<()> {
        if let Some(changes) = changes {
            self.last_run()?.apps = Some(changes.expected());
            self.open.save()?;
            let (record, result) = changes.apply(self.engine.say);
            self.last_run()?.apps = Some(record);
            if let Err(error) = result {
                self.done.problems.push(format!("{error:#}"));
            }
        }
        self.last_run()?.apps_done = true;
        self.open.save()
    }

    fn last_run(&mut self) -> Result<&mut Run> {
        let run = self.open.state.runs.last_mut();
        run.context("the state lost this run")
    }

    // Tells whether to go on.
    fn settings(&mut self, wanted: &Wanted, force: bool) -> Result<bool> {
        let is_dropped = |key: &str| !is_wanted(wanted, key);
        self.undo_users(&is_dropped, false)?;
        // nova-nix would take the value for the user's own, and put it back one day.
        let still_ours = |value: &RegistryValue| self.open.state.kept(&place(value)).is_some();
        if wanted.user_registry.iter().any(still_ours) {
            return Ok(false);
        }
        if wanted.by_nova_nix > 0 || self.open.state.nova_nix {
            self.open.state.nova_nix = true;
            self.open.save()?;
            match self.engine.user.switch(&wanted.path, force) {
                Ok(text) => self.say(text.trim_end()),
                Err(error) => {
                    self.done.problems.push(format!("nova-nix: {error:#}"));
                    return Ok(false);
                }
            }
        }
        for want in &wanted.settings {
            if !want.setting.needs_admin() && !is_script(&want.setting) {
                self.record_if_new(want)?;
                self.apply(&want.setting.key())?;
            }
        }
        let admin = wanted.settings.iter().map(|want| &want.setting);
        let admin = admin.filter(|setting| setting.needs_admin());
        let (scripts, others): (Vec<_>, Vec<_>) = admin.partition(|setting| is_script(setting));
        let keys = others.into_iter().chain(scripts).map(Setting::key);
        self.administrator(keys.collect(), &is_dropped)?;
        self.undo_users(&is_dropped, true)?;
        Ok(true)
    }

    fn record_if_new(&mut self, want: &Want) -> Result<()> {
        if self.open.state.kept(&want.setting.key()).is_none() {
            let record = self.engine.record(&self.open.state, &want.setting)?;
            self.open.state.settings.push(Kept {
                option: want.option.clone(),
                setting: want.setting.clone(),
                record,
            });
            let found = want.setting.read(self.engine.pc)?;
            self.found.insert(want.setting.key(), found);
        }
        Ok(())
    }

    fn undo_users(&mut self, is_dropped: &dyn Fn(&str) -> bool, taskbar: bool) -> Result<()> {
        let of = |setting: &Setting| {
            !setting.needs_admin() && matches!(setting, Setting::Taskbar(_)) == taskbar
        };
        for key in self.dropped(is_dropped, of) {
            self.undo(&key)?;
        }
        Ok(())
    }

    // The flag is saved before the write, so that a kill right after it doesn't forget Explorer.
    fn expect_explorer(&mut self, expected: bool) -> Result<bool> {
        let before = self.open.state.explorer;
        self.open.state.explorer |= expected;
        self.open.save()?;
        Ok(before)
    }

    fn undo(&mut self, key: &str) -> Result<()> {
        let at = self.at(key)?;
        let reads = reads_at_start(&self.open.state.settings[at].setting);
        let before = self.expect_explorer(reads)?;
        let kept = &mut self.open.state.settings[at];
        let target = kept.setting.target();
        // An edit that `--force` replaces, before nova-nix takes over the value.
        let ours_again = match self.found.remove(key) {
            Some(found) => {
                let pc = self.engine.pc;
                let done = kept.setting.apply_since(pc, &mut kept.record, &found);
                done.map(drop)
            }
            None => Ok(()),
        };
        let done = ours_again.and_then(|()| kept.setting.undo(self.engine.pc, &mut kept.record));
        if done.is_ok() {
            self.open.state.explorer = before;
        }
        self.undone(at, &target, done);
        self.open.save()
    }

    fn undone(&mut self, at: usize, target: &str, done: Result<Outcome>) {
        match done {
            Ok(outcome) => {
                if outcome.pending.is_none() {
                    self.open.state.settings.remove(at);
                }
                self.open.state.explorer |= outcome.restart_explorer;
                self.heed(target, outcome);
            }
            Err(error) => self.failed(target, &error),
        }
    }

    fn failed(&mut self, target: &str, error: &anyhow::Error) {
        self.done.problems.push(format!("{target}: {error:#}"));
    }

    fn heed(&mut self, target: &str, outcome: Outcome) {
        for note in outcome.notes {
            self.say(&format!("{target}: {note}"));
        }
        if let Some(output) = outcome.output.filter(|output| !output.is_empty()) {
            self.say(&format!("{target}:\n{output}"));
        }
        let why = |why| format!("{target}: {why}");
        self.done.waits.extend(outcome.pending.map(why));
        if let Some(left) = outcome.changed_by_hand {
            // At once: its record is about to go, and a run that is killed later tells nothing.
            self.say(&left);
            self.done.left.push(left);
        }
        self.done.restart_windows |= outcome.restart_windows;
    }

    fn apply(&mut self, key: &str) -> Result<()> {
        let at = self.at(key)?;
        let reads = reads_at_start(&self.open.state.settings[at].setting);
        let before = self.expect_explorer(reads)?;
        let kept = &mut self.open.state.settings[at];
        let found = self.found.get(key).context("not compared")?;
        let pc = self.engine.pc;
        let done = kept.setting.apply_since(pc, &mut kept.record, found);
        if done.is_ok() {
            self.open.state.explorer = before;
        }
        self.applied(at, done);
        self.open.save()
    }

    fn applied(&mut self, at: usize, done: Result<Outcome>) {
        let kept = &mut self.open.state.settings[at];
        let target = kept.setting.target();
        match done {
            Ok(outcome) => {
                match kept.setting {
                    Setting::Taskbar(_) => self.taskbar_due |= outcome.restart_explorer,
                    _ => self.open.state.explorer |= outcome.restart_explorer,
                }
                self.heed(&target, outcome);
            }
            Err(error) => self.failed(&target, &error),
        }
    }

    fn administrator(
        &mut self,
        wanted: Vec<String>,
        is_dropped: &dyn Fn(&str) -> bool,
    ) -> Result<()> {
        let dropped = self.dropped(is_dropped, Setting::needs_admin);
        let undos = dropped.into_iter().map(|key| (key, true));
        let steps: Vec<(String, bool)> = undos
            .chain(wanted.into_iter().map(|key| (key, false)))
            .collect();
        if steps.is_empty() {
            return Ok(());
        }
        let mut operations = Vec::new();
        for (key, undo) in &steps {
            let at = self.at(key)?;
            let Kept {
                setting, record, ..
            } = self.open.state.settings[at].clone();
            operations.push(match undo {
                true => Operation::Undo { setting, record },
                false => Operation::Apply {
                    found: self.found.get(key).context("not compared")?.clone(),
                    setting,
                    record,
                },
            });
        }
        let reads = operations.iter().any(|o| reads_at_start(o.setting()));
        let before = self.expect_explorer(reads)?;
        let count = operations.iter().filter(|o| self.writes(o)).count();
        if count > 0 {
            let changes = if count == 1 { "change" } else { "changes" };
            self.say(&format!(
                "{count} {changes} as administrator; Windows may ask for your permission"
            ));
        }
        let administrator = self.engine.administrator;
        let elevated = administrator.run(self.engine.pc, operations, &self.open.turn);
        let results = match elevated {
            Ok(Elevated::Ran(results)) => results.into_iter().map(Some).collect(),
            Ok(Elevated::Declined(records)) => {
                self.done.problems.push(
                    "the administrator prompt was declined, so what needs an administrator waits"
                        .into(),
                );
                self.keep_records(&steps, records)?
            }
            Ok(Elevated::Refused { reason, records }) => {
                let why = format!("the administrator's step did nothing: {reason}");
                self.done.problems.push(why);
                self.keep_records(&steps, records)?
            }
            Err(error) => {
                let why = format!("the administrator's step: {error:#}");
                self.done.problems.push(why);
                return self.open.save();
            }
        };
        self.open.state.explorer = before;
        for ((key, undo), result) in steps.iter().zip(results) {
            let at = self.at(key)?;
            let kept = &mut self.open.state.settings[at];
            let done = match result {
                Some(OperationResult::Done { outcome, record }) => {
                    kept.record = record;
                    Ok(outcome)
                }
                Some(OperationResult::Failed { error, record }) => {
                    kept.record = record;
                    Err(anyhow::Error::msg(error))
                }
                Some(OperationResult::Unknown) => {
                    self.open.state.explorer |= reads;
                    Err(anyhow::Error::msg(
                        "the administrator's step ended before it told what became of this",
                    ))
                }
                None => continue,
            };
            match undo {
                true => {
                    let target = kept_target(&self.open.state, at);
                    self.undone(at, &target, done);
                }
                false => self.applied(at, done),
            }
        }
        self.open.save()
    }

    fn keep_records(
        &mut self,
        steps: &[(String, bool)],
        records: Vec<Record>,
    ) -> Result<Vec<Option<OperationResult>>> {
        for ((key, _), record) in steps.iter().zip(records) {
            let at = self.at(key)?;
            self.open.state.settings[at].record = record;
        }
        Ok(steps.iter().map(|_| None).collect())
    }

    fn writes(&self, operation: &Operation) -> bool {
        let setting = operation.setting();
        let Ok(live) = setting.read(self.engine.pc) else {
            return true;
        };
        match operation {
            Operation::Apply { .. } => !matches!(
                setting.compare(&live),
                Ok(Comparison::Same | Comparison::NotHere(_))
            ),
            Operation::Undo { record, .. } => {
                matches!(setting.plan_undo(&live, record), Ok(Undo::PutBack) | Err(_))
            }
        }
    }

    fn explorer(&mut self) -> Result<()> {
        if !self.taskbar_due && !self.open.state.explorer {
            return Ok(());
        }
        self.say("Restarting Explorer, which can take half a minute");
        let taskbar = self
            .open
            .state
            .settings
            .iter()
            .position(|kept| self.taskbar_due && matches!(kept.setting, Setting::Taskbar(_)));
        let waits = match taskbar {
            Some(at) => {
                let kept = &mut self.open.state.settings[at];
                let Setting::Taskbar(taskbar) = &kept.setting else {
                    bail!("the state lost the taskbar");
                };
                taskbar.restart(self.engine.pc, &mut kept.record)
            }
            None => restart_explorer(self.engine.pc).map(Restart::pending),
        };
        match waits {
            Ok(None) => self.open.state.explorer = false,
            Ok(Some(why)) => self.done.waits.push(why),
            Err(error) => self.failed("Explorer", &error),
        }
        self.open.save()
    }

    fn scripts(&mut self, wanted: &Wanted) -> Result<()> {
        for want in &wanted.settings {
            if is_script(&want.setting) && !want.setting.needs_admin() {
                self.apply(&want.setting.key())?;
            }
        }
        Ok(())
    }

    fn finish(self, number: u64) -> Result<Done> {
        let mut generations = self.open.state.generations.iter_mut();
        let generation = generations.find(|g| g.number == number);
        generation.context("the generation is gone")?.ended = match self.done.problems.as_slice() {
            [] => Ended::Finished,
            problems => Ended::Partial(problems.to_vec()),
        };
        self.open.save()?;
        Ok(self.done)
    }
}

fn restarts_explorer(setting: &Setting) -> bool {
    reads_at_start(setting) || matches!(setting, Setting::Taskbar(_))
}

fn reads_at_start(setting: &Setting) -> bool {
    matches!(setting, Setting::Registry(value) if explorer_reads_at_start(&value.key))
}

fn kept_target(state: &State, at: usize) -> String {
    state.settings[at].setting.target()
}

#[cfg(test)]
mod tests;

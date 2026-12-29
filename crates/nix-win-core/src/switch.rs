//! Brings this PC to a plan, and back. The order of the steps, and what is saved when, is in
//! `docs/architecture.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use nix_win_system::elevate::{self, Elevated, Operation, OperationResult, Turn};
use nix_win_system::{
    Comparison, Data, FileManager, Key, Outcome, Pc, RawValue, Record, RegistryValue, Restart,
    Setting, Taskbar, Undo, explorer_reads_at_start, file_place, left_as_it_is, restart_explorer,
};
use serde_json::{Value, json};

use crate::nova::with_entry;
use crate::state::{Ended, Generation, Kept, Open, Run, State, now};
use crate::wanted::{Want, Wanted, is_environment, user_registry};

/// The part of a plan that nova-nix applies.
pub trait UserPart {
    /// What a switch would change. An error when nova-nix would refuse it for another reason than an
    /// edit.
    fn changes(&self, plan: &Path) -> Result<UserChanges>;
    /// All of it or nothing. Without `force` nova-nix refuses when someone else changed anything
    /// that it set. Gives what it printed.
    fn switch(&self, plan: &Path, force: bool) -> Result<String>;
    /// Give back everything that nova-nix set.
    fn remove(&self) -> Result<String>;
}

#[derive(Debug, Default)]
pub struct UserChanges {
    /// In nova-nix's words, without what someone else changed.
    pub text: String,
    /// The settings that someone else changed since nova-nix set them.
    pub edited: Vec<UserEdit>,
    /// The files, in nova-nix's words, and all that isn't known to be a setting. Only `--force`
    /// replaces them.
    pub edited_files: Vec<String>,
}

#[derive(Debug)]
pub struct UserEdit {
    pub key: Key,
    pub name: String,
    pub held: Held,
}

/// What nova-nix has at a registry value.
#[derive(Debug, PartialEq)]
pub enum Held {
    Value {
        original: Option<RawValue>,
        written: RawValue,
    },
    /// An entry of the user's Path, which is gone.
    PathEntry(String),
}

impl UserEdit {
    fn setting(&self) -> Setting {
        Setting::Registry(RegistryValue {
            key: self.key.clone(),
            name: self.name.clone(),
            value: Data::Absent,
        })
    }

    // Nothing asks for it any more, so it stays as it is.
    fn is_dropped(&self, wanted: &Wanted) -> bool {
        let at = self.setting().key();
        let mut own = wanted.settings.iter();
        !wanted.user_places.contains(&at) && !own.any(|w| w.setting.places().contains(&at))
    }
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
    /// `None` when neither the plan nor the goal has to do with apps.
    fn compare(&self, plan: &Path, goal: AppsGoal) -> Result<Option<Box<dyn AppChanges>>>;
    /// Undo what a run that was killed at the apps left behind besides them.
    fn clean_up(&self) -> Result<()>;
}

pub enum AppsGoal {
    Switch,
    /// The records of what `apply` did since the wanted generation was current, the oldest first.
    Rollback(Vec<Value>),
}

/// They keep every other run away from the apps for as long as they are there.
pub trait AppChanges {
    /// The changes, and each app that stays as it is for a reason worth knowing.
    fn lines(&self) -> Vec<String>;
    fn has_changes(&self) -> bool;
    /// What applying them couldn't do.
    fn problems(&self) -> Vec<String>;
    /// The record to save in case the run ends while it applies them.
    fn expected(&self) -> Value;
    /// Does what it can. Gives the record of that, and what isn't as wanted.
    fn apply(&self, say: &dyn Fn(&str)) -> (Value, Vec<String>);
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
    /// What isn't as nix-win set it any more, and is set again.
    changed: Vec<Line>,
    changed_places: BTreeSet<String>,
    /// What the PC has for each wanted setting, in their order.
    found: Vec<Value>,
    edited: Vec<Edited>,
    /// The same of nova-nix's part.
    edited_by_nova_nix: Vec<String>,
    /// Those of them that the plan no longer has.
    dropped_by_nova_nix: Vec<String>,
    /// The keys of the settings that are put back: those that nothing wants, and those that have
    /// what another setting writes from now on.
    leaving: BTreeSet<String>,
    /// The places of those that another setting or nova-nix takes.
    taken: BTreeMap<String, Vec<String>>,
    /// What nix-win never does, and what this PC doesn't let it do.
    refused: Vec<String>,
    /// The programs that a setting needs and that aren't there. `lines` has them too.
    pub missing: Vec<String>,
    /// The user's part has something that Explorer reads when it starts.
    explorer: bool,
    /// Explorer has to restart for this or for an earlier switch.
    pub restarts_explorer: bool,
}

/// A file that the plan wants to change, and that isn't as nix-win last left or found it. Only
/// `--force` replaces it.
struct Edited {
    option: String,
    setting: Setting,
    found: Value,
    /// The places of it that go to another setting.
    taken: Vec<String>,
}

struct Line {
    text: String,
    option: String,
    admin: bool,
    /// It runs at every switch, whatever the PC has.
    runs: bool,
    /// An edited file, which stops a switch without `--force`.
    needs_force: bool,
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

    /// What isn't as nix-win set it any more, and is set again. `lines` leaves it out. Without
    /// `force` so do the edited files, since they are in [`Changes::refusal`].
    pub fn changed(&self, force: bool) -> Vec<String> {
        let changed = self.changed.iter();
        let changed = changed.filter(|line| force || !line.needs_force);
        changed.map(Line::to_string).collect()
    }

    pub fn say_changed(&self, say: &dyn Fn(&str), force: bool) {
        let changed = self.changed(force);
        if !changed.is_empty() {
            say(CHANGED);
            changed.iter().for_each(|line| say(&format!("  {line}")));
        }
    }

    /// The lines of what isn't as the plan wants it.
    pub fn differences(&self) -> Vec<String> {
        let differences = self.lines.iter().filter(|line| !line.runs);
        let differences = differences.chain(&self.changed);
        differences.map(Line::to_string).collect()
    }

    pub fn apps(&self) -> Option<&dyn AppChanges> {
        self.apps.as_deref()
    }

    /// Why a switch wouldn't start.
    pub fn refusal(&self, target: Target, force: bool) -> Option<String> {
        let edited = self.edited.iter();
        let own = edited.map(|edited| format!("{} ({})", edited.setting.target(), edited.option));
        let of_user = |item: &String| format!("{item} ({BY_NOVA_NIX})");
        let users = self.edited_by_nova_nix.iter();
        let users = users.filter(|item| !self.dropped_by_nova_nix.contains(item));
        let edited: Vec<String> = own.chain(users.map(of_user)).collect();
        let dropped: Vec<String> = self.dropped_by_nova_nix.iter().map(of_user).collect();
        let list = |items: &[String]| format!("\n  - {}", items.join("\n  - "));
        let mut why: Vec<String> = self.refused_by_nova_nix.clone().into_iter().collect();
        if !self.refused.is_empty() {
            why.push(format!("nix-win can't do this:{}", list(&self.refused)));
        }
        if !force && !edited.is_empty() {
            let way = match target {
                Target::Config => "Put them in the config, or run win-rebuild switch".to_string(),
                Target::Generation(number) => {
                    format!("Put them back, or run win-rebuild --switch-generation {number}")
                }
            };
            why.push(format!(
                "these are no longer as nix-win left them:{}\n\
                 {way} --force to replace them; a copy is kept",
                list(&edited)
            ));
        }
        if !force && !dropped.is_empty() {
            let command = match target {
                Target::Config => "win-rebuild switch".to_string(),
                Target::Generation(number) => format!("win-rebuild --switch-generation {number}"),
            };
            why.push(format!(
                "these are no longer as nix-win left them, and the config no longer has them, so \
                 they would be deleted, or become what was there before nix-win:{}\n\
                 To keep yours, copy it to another place, run {command} --force, and put it back; \
                 nova-nix keeps a copy too, and says where",
                list(&dropped)
            ));
        }
        (!why.is_empty()).then(|| why.join("\n"))
    }
}

// nova-nix names a file by its path below the user's folder.
fn dropped_files(edited: &[String], wanted: &Wanted) -> Vec<String> {
    let home = wanted.user.as_ref().map_or("", |user| user.home.as_str());
    let is_dropped = |item: &&String| {
        let path = item.strip_prefix("the file ");
        let place = path.map(|path| file_place(&Path::new(home).join(path)));
        place.is_some_and(|place| !wanted.user_places.contains(&place))
    };
    edited.iter().filter(is_dropped).cloned().collect()
}

/// The title of [`Changes::changed`].
pub const CHANGED: &str = "Changed since nix-win set it, and set again:";

const BY_NOVA_NIX: &str = "your settings, by nova-nix";

fn file_of(setting: &Setting) -> Option<&Path> {
    match setting {
        Setting::File(file) => Some(&file.path),
        Setting::Shortcut(shortcut) => Some(&shortcut.path),
        _ => None,
    }
}

const CHANGED_MEANWHILE: &str = "someone else changed it while this ran, so it stays as it is";

fn is_script(setting: &Setting) -> bool {
    matches!(setting, Setting::ActivationScript(_))
}

fn place(value: &RegistryValue) -> String {
    Setting::Registry(value.clone()).key()
}

fn is_so_registry(value: &RegistryValue, pc: &Pc) -> bool {
    is_so(&Setting::Registry(value.clone()), pc)
}

fn is_so(setting: &Setting, pc: &Pc) -> bool {
    let compared = setting.read(pc).and_then(|live| setting.compare(&live));
    matches!(compared, Ok(Comparison::Same))
}

fn file_manager_of(state: &State) -> Option<(String, FileManager)> {
    state.settings.iter().find_map(|kept| match &kept.setting {
        Setting::FileManager(manager) => Some((kept.setting.key(), manager.clone())),
        _ => None,
    })
}

fn is_wanted(wanted: &Wanted, key: &str) -> bool {
    wanted.settings.iter().any(|want| want.setting.key() == key)
}

// The places that nix-win has through this setting, or may have. A file is in it also when nix-win
// found it as wanted: an edit of it is the user's.
fn held(kept: &Kept) -> Result<Vec<String>> {
    let is_file = file_of(&kept.setting).is_some();
    let parts = kept.setting.parts_of(kept.record.applied(), &kept.record)?;
    let ours = parts.into_iter().filter(|part| part.is_ours || is_file);
    Ok(ours.map(|part| part.place).collect())
}

impl Engine<'_> {
    // What a run that was killed had already done, the PC still tells. Gives the keys of what can't
    // be read, with the reasons: an undo of it now could take nix-win's own work for an edit.
    fn settle(&self, state: &mut State) -> Vec<(String, anyhow::Error)> {
        let settings = state.settings.iter_mut();
        let unread = settings.filter_map(|kept| {
            let settled = kept.setting.settle(self.pc, &mut kept.record);
            settled.err().map(|error| (kept.setting.key(), error))
        });
        unread.collect()
    }

    fn settled(&self, state: &State) -> Result<State> {
        let mut state = state.clone();
        match self.settle(&mut state).pop() {
            Some((_, error)) => Err(error),
            None => Ok(state),
        }
    }

    /// `previous` is the `plan.json` of the current generation.
    pub fn compare(
        &self,
        state: &State,
        previous: Option<&Path>,
        wanted: &Wanted,
        target: Target,
    ) -> Result<Changes> {
        let state = &self.settled(state)?;
        let user = match wanted.by_nova_nix > 0 || state.nova_nix {
            true => self.user.changes(&wanted.path),
            false => Ok(UserChanges::default()),
        };
        let (user, refused_by_nova_nix) = match user {
            Ok(user) => (user, None),
            Err(error) => (UserChanges::default(), Some(format!("{error:#}"))),
        };
        let explorer = self.user_part_restarts_explorer(previous, &wanted.user_registry);
        let goal = match target {
            Target::Config => AppsGoal::Switch,
            Target::Generation(number) => AppsGoal::Rollback(state.apps_since(number)),
        };
        let apps = self.apps.map(|apps| apps.compare(&wanted.path, goal));
        let mut changes = Changes {
            user: user.text,
            refused_by_nova_nix,
            apps: apps.transpose()?.flatten(),
            lines: Vec::new(),
            changed: Vec::new(),
            changed_places: BTreeSet::new(),
            found: Vec::new(),
            edited: Vec::new(),
            dropped_by_nova_nix: dropped_files(&user.edited_files, wanted),
            edited_by_nova_nix: user.edited_files,
            leaving: BTreeSet::new(),
            taken: BTreeMap::new(),
            refused: Vec::new(),
            missing: Vec::new(),
            explorer,
            restarts_explorer: explorer || state.explorer_waits(),
        };
        self.compare_user_edits(&user.edited, wanted, &mut changes)?;
        for kept in state.settings.iter().rev() {
            let key = kept.setting.key();
            let taken = self.taken(kept, wanted, target, &mut changes)?;
            if !taken.is_empty() || !is_wanted(wanted, &key) {
                changes.leaving.insert(key);
                self.compare_leaving(kept, taken, wanted, &mut changes)
                    .with_context(|| kept.option.clone())?;
            }
        }
        for want in &wanted.settings {
            let key = want.setting.key();
            let kept = state.kept(&key).filter(|_| !changes.leaving.contains(&key));
            self.compare_wanted(state, kept, want, &mut changes)
                .with_context(|| want.option.clone())?;
        }
        Ok(changes)
    }

    fn compare_user_edits(
        &self,
        edited: &[UserEdit],
        wanted: &Wanted,
        changes: &mut Changes,
    ) -> Result<()> {
        let line = |text: String| Line {
            text,
            option: BY_NOVA_NIX.into(),
            admin: false,
            runs: false,
            needs_force: false,
        };
        let files = changes.edited_by_nova_nix.iter();
        let files = files.map(|item| Line {
            needs_force: true,
            ..line(match changes.dropped_by_nova_nix.contains(item) {
                true => format!("put back {item}"),
                false => format!("replace {item}"),
            })
        });
        let mut lines: Vec<Line> = files.collect();
        for edit in edited {
            let at = edit.setting().key();
            let user = wanted.user_registry.iter().find(|value| place(value) == at);
            if let Held::PathEntry(entry) = &edit.held {
                lines.push(line(format!("add {entry} to your Path")));
            } else if let Some(user) = user {
                let user = Setting::Registry(user.clone());
                if let Comparison::Differs(text) = user.compare(&user.read(self.pc)?)? {
                    lines.push(line(text));
                }
            } else if edit.is_dropped(wanted) {
                let left = left_as_it_is(&edit.setting().target());
                changes.lines.push(line(left));
            }
            changes.changed_places.insert(at);
        }
        changes.changed.append(&mut lines);
        Ok(())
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

    // The places of an earlier setting that another one, or nova-nix, writes from now on.
    // Then the setting is put back as a whole, and applied anew if it is still wanted.
    fn taken(
        &self,
        kept: &Kept,
        wanted: &Wanted,
        target: Target,
        changes: &mut Changes,
    ) -> Result<Vec<String>> {
        let held = held(kept)?;
        let key = kept.setting.key();
        let (same, others): (Vec<_>, Vec<_>) =
            wanted.settings.iter().partition(|w| w.setting.key() == key);
        let mut taken: Vec<String> = Vec::new();
        for want in others {
            let places = want.setting.places().into_iter();
            let places: Vec<String> = places.filter(|place| held.contains(place)).collect();
            // The administrator's step gets the record of what it is to apply before it undoes
            // anything.
            if !places.is_empty() && want.setting.needs_admin() {
                let way = match target {
                    Target::Config => {
                        "take both out of the config, switch, and then set the new one".to_string()
                    }
                    Target::Generation(number) => format!(
                        "take what set it out of the config, run win-rebuild switch, and then \
                         win-rebuild --switch-generation {number}"
                    ),
                };
                changes.refused.push(format!(
                    "{} has what {} set; {way} ({})",
                    want.setting.target(),
                    kept.setting.target(),
                    want.option
                ));
            }
            taken.extend(places);
        }
        let by_nova_nix = wanted.user_places.iter();
        taken.extend(by_nova_nix.filter(|place| held.contains(place)).cloned());
        if !taken.is_empty() {
            let places = same.iter().flat_map(|want| want.setting.places());
            taken.extend(places.filter(|place| held.contains(place)));
        }
        Ok(taken)
    }

    fn is_so_at(&self, at: &str, wanted: &Wanted) -> bool {
        let mut own = wanted.settings.iter().map(|want| &want.setting);
        let mut user = wanted.user_registry.iter();
        user.any(|value| place(value) == at && is_so_registry(value, self.pc))
            || own.any(|s| s.places().iter().any(|place| place == at) && is_so(s, self.pc))
    }

    fn compare_leaving(
        &self,
        kept: &Kept,
        taken: Vec<String>,
        wanted: &Wanted,
        changes: &mut Changes,
    ) -> Result<()> {
        let setting = &kept.setting;
        let target = setting.target();
        let live = setting.read(self.pc)?;
        let mut record = kept.record.clone();
        let is_file = file_of(setting).is_some();
        let mut edited = edited_at(setting, &live, &record, &taken)?;
        edited.retain(|place| !is_file || !self.is_so_at(place, wanted));
        if !edited.is_empty() {
            setting.adopt(&live, &mut record, &edited)?;
            let by_nova_nix = wanted.user_registry.iter();
            for value in by_nova_nix.filter(|value| edited.contains(&place(value))) {
                let value = Setting::Registry(value.clone());
                if let Comparison::Differs(text) = value.compare(&value.read(self.pc)?)? {
                    changes.changed.push(Line {
                        text,
                        option: kept.option.clone(),
                        admin: false,
                        runs: false,
                        needs_force: false,
                    });
                }
            }
            changes.changed_places.extend(edited.iter().cloned());
        }
        if is_file && !edited.is_empty() {
            changes.edited.push(Edited {
                option: kept.option.clone(),
                setting: setting.clone(),
                found: live.clone(),
                taken: edited,
            });
        }
        if !taken.is_empty() {
            changes.taken.insert(setting.key(), taken);
        }
        let undo = setting.plan_undo(&live, &record)?;
        let puts_back = undo == Undo::PutBack;
        changes.restarts_explorer |= puts_back && restarts_explorer(setting);
        let admin = setting.needs_admin() && puts_back;
        let mut line = |text: String, admin: bool| {
            changes.lines.push(Line {
                text,
                option: kept.option.clone(),
                admin,
                runs: false,
                needs_force: false,
            });
        };
        match undo {
            Undo::PutBack => line(format!("put back {target}"), admin),
            Undo::Impossible(why) => line(why, false),
            Undo::Nothing | Undo::ChangedByHand => {}
        }
        if let Some(left) = setting.changed_by_hand(&live, &record)? {
            line(left, false);
        }
        if admin {
            let setting = setting.clone();
            self.check(Operation::Undo { setting, record }, changes);
        }
        Ok(())
    }

    fn compare_wanted(
        &self,
        state: &State,
        kept: Option<&Kept>,
        want: &Want,
        changes: &mut Changes,
    ) -> Result<()> {
        let Want { option, setting } = want;
        let live = setting.read(self.pc)?;
        let comparison = setting.compare(&live)?;
        if setting.needs_admin() {
            let record = self.record(state, setting)?;
            if let Err(error) = setting.check_replaces(&live, &record) {
                changes.refused.push(format!("{error:#} ({option})"));
            }
            self.check(
                Operation::Apply {
                    setting: setting.clone(),
                    record,
                    found: live.clone(),
                },
                changes,
            );
        } else if let Err(error) = setting.check_write(self.pc) {
            changes.refused.push(format!("{error:#} ({option})"));
        }
        let mut places = setting.places().into_iter();
        let mut is_changed = places.any(|place| changes.changed_places.contains(&place));
        if let Some(kept) = kept {
            let is_foreign = setting.is_foreign(&kept.setting, None, &live, &kept.record)?;
            is_changed |= is_foreign || setting.sets_again(&live, &kept.record)?;
            if is_foreign && file_of(setting).is_some() {
                changes.edited.push(Edited {
                    option: option.to_string(),
                    setting: setting.clone(),
                    found: live.clone(),
                    taken: Vec::new(),
                });
            }
            for part in setting.dropped(&live, &kept.record)? {
                let (text, admin) = match part.undo {
                    Undo::PutBack => (format!("put back {}", part.name), setting.needs_admin()),
                    Undo::ChangedByHand => (left_as_it_is(&part.name), false),
                    Undo::Nothing | Undo::Impossible(_) => continue,
                };
                changes.lines.push(Line {
                    text,
                    option: option.to_string(),
                    admin,
                    runs: false,
                    needs_force: false,
                });
            }
        }
        changes.restarts_explorer |=
            matches!(comparison, Comparison::Differs(_)) && restarts_explorer(setting);
        let runs = matches!(comparison, Comparison::Runs(_));
        if let Comparison::Differs(text) | Comparison::Runs(text) = comparison {
            // Also as what takes the place of an edited file.
            let mut edited = changes.edited.iter();
            let places = setting.places();
            let needs_force = edited.any(|edited| edited.setting.places() == places);
            let lines = match is_changed {
                true => &mut changes.changed,
                false => &mut changes.lines,
            };
            lines.push(Line {
                text,
                option: option.to_string(),
                admin: setting.needs_admin(),
                runs,
                needs_force,
            });
        }
        if let Setting::FileManager(manager) = setting
            && let Some(program) = manager.missing_program(self.pc)?
        {
            let line = Line {
                text: format!(
                    "{program} isn't there; unless an app of the config brings it, folders don't \
                     open in it"
                ),
                option: option.to_string(),
                admin: false,
                runs: false,
                needs_force: false,
            };
            changes.missing.push(line.to_string());
            changes.lines.push(line);
        }
        changes.found.push(live);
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
        open.state = self.settled(&open.state)?;
        let changes = self.compare(&open.state, previous, wanted, target)?;
        if let Some(refusal) = changes.refusal(target, force) {
            bail!("nothing was changed: {refusal}");
        }
        let apps = changes.apps().map(|apps| apps.lines()).unwrap_or_default();
        if !apps.is_empty() {
            (self.say)("Apps:");
            apps.iter()
                .for_each(|line| (self.say)(&format!("  {line}")));
        }
        for line in changes.lines() {
            (self.say)(&line);
        }
        changes.say_changed(self.say, force);
        let were_stopped = open.state.apps_were_stopped();
        let generation = self.begin(open, wanted, target, &changes)?;
        let mut work = Work {
            engine: self,
            open,
            done: Done {
                generation: Some(generation),
                ..Done::default()
            },
            taskbar_due: false,
            taskbar_failed: false,
            found: BTreeMap::new(),
            taken: changes.taken,
            adopted: BTreeMap::new(),
            left: BTreeSet::new(),
            replaces_by_nova_nix: match force {
                true => changes.edited_by_nova_nix,
                false => Vec::new(),
            },
        };
        let wants = wanted.settings.iter().map(|want| want.setting.key());
        work.found.extend(wants.zip(changes.found));
        for edited in changes.edited.into_iter().filter(|e| !e.taken.is_empty()) {
            let key = edited.setting.key();
            work.adopted.insert(key, (edited.found, edited.taken));
        }
        if changes.apps.as_ref().is_some_and(|apps| apps.has_changes()) {
            work.let_go_of_folders(wanted)?;
        }
        work.apps(changes.apps, were_stopped)?;
        work.mend_folders(wanted)?;
        if work.settings(wanted, &changes.leaving)? {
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
            self.keep_copy(open, &edited.setting, &edited.found, "is replaced")?;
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
        open.save()?;
        Ok(number)
    }

    // Of something that someone else wrote and that is about to be replaced.
    fn keep_copy(&self, open: &Open, setting: &Setting, found: &Value, how: &str) -> Result<()> {
        let target = setting.target();
        let path = file_of(setting);
        let contents = path.map(|path| self.pc.files.read(path)).transpose()?;
        let task = match setting {
            Setting::ScheduledTask(task) if task.create.is_some() => {
                self.pc.tasks.get(&task.path)?
            }
            _ => None,
        };
        let (name, contents) = if let Some(task) = task {
            // As the Task Scheduler writes it, so that it can be imported there.
            let text = format!("\u{feff}{}", task.xml);
            let bytes = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            (format!("{target}.xml"), bytes)
        } else if let (Some(name), Some(contents)) =
            (path.and_then(Path::file_name), contents.flatten())
        {
            (name.to_string_lossy().into_owned(), contents)
        } else {
            let copy = json!({ "target": target, "found": found });
            (format!("{target}.json"), serde_json::to_vec_pretty(&copy)?)
        };
        let copy = open.keep_replaced(&name, &contents)?;
        let copy = copy.display();
        (self.say)(&format!("{target} {how}; what was there is in {copy}"));
        Ok(())
    }

    /// Put back every setting to what it was before nix-win first set it. Apps stay. `previous` is as
    /// in [`Engine::compare`].
    pub fn restore(&self, open: &mut Open, previous: Option<&Path>) -> Result<Done> {
        let unread = self.settle(&mut open.state);
        open.state.explorer |=
            open.state.nova_nix && self.user_part_restarts_explorer(previous, &[]);
        open.state.current = None;
        open.save()?;
        let mut work = Work {
            engine: self,
            open,
            done: Done::default(),
            taskbar_due: false,
            taskbar_failed: false,
            found: BTreeMap::new(),
            taken: BTreeMap::new(),
            adopted: BTreeMap::new(),
            left: BTreeSet::new(),
            replaces_by_nova_nix: Vec::new(),
        };
        if work.open.state.apps_were_stopped() {
            work.clean_up_apps();
        }
        let kept = work.open.state.settings.iter();
        let mut all: BTreeSet<String> = kept.map(|kept| kept.setting.key()).collect();
        for (key, error) in unread {
            let target = kept_target(&work.open.state, work.at(&key)?);
            work.failed(&target, &error);
            all.remove(&key);
        }
        work.administrator(&[], &all)?;
        work.undo_users(&all, false)?;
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
        // It restarts Explorer, which then reads what nova-nix put back too.
        work.undo_users(&all, true)?;
        work.explorer()?;
        Ok(work.done)
    }
}

struct Work<'a, 'e> {
    engine: &'a Engine<'e>,
    open: &'a mut Open,
    done: Done,
    taskbar_due: bool,
    /// An undo of the pins failed, and may have restarted Explorer before that.
    taskbar_failed: bool,
    /// What the PC had for each wanted setting when the changes were listed, by its key. Of a file
    /// that nix-win has, only that may be replaced.
    found: BTreeMap<String, Value>,
    /// The places of a setting that another one or nova-nix takes, by its key.
    taken: BTreeMap<String, Vec<String>>,
    /// The edited files that `--force` replaces with the original, since another setting takes
    /// their places.
    adopted: BTreeMap<String, (Value, Vec<String>)>,
    /// The places of the files that an undo of this run left as someone else wrote them.
    left: BTreeSet<String>,
    /// The edited files that `--force` lets nova-nix replace.
    replaces_by_nova_nix: Vec<String>,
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

    // Those of the leaving settings that are still there, the last one first.
    fn still_there(
        &self,
        leaving: &BTreeSet<String>,
        of: impl Fn(&Setting) -> bool,
    ) -> Vec<String> {
        let settings = self.open.state.settings.iter().rev();
        settings
            .filter(|kept| of(&kept.setting))
            .map(|kept| kept.setting.key())
            .filter(|key| leaving.contains(key))
            .collect()
    }

    // What had one of these places and couldn't be put back, other than the setting of this key.
    fn holder(&self, places: &[String], key: &str) -> Result<Option<&Setting>> {
        let settings = self.open.state.settings.iter();
        for kept in settings.filter(|kept| kept.setting.key() != key) {
            if held(kept)?.iter().any(|place| places.contains(place)) {
                return Ok(Some(&kept.setting));
            }
        }
        Ok(None)
    }

    // Before the settings, which can need an app: a task its program, a taskbar pin its file.
    // An earlier run is cleaned up after whatever these changes are about, and the run isn't counted as
    // done without that, so that the next one tries it again.
    fn apps(&mut self, changes: Option<Box<dyn AppChanges>>, were_stopped: bool) -> Result<()> {
        let is_clean = !were_stopped || self.clean_up_apps();
        if let Some(changes) = changes {
            self.last_run()?.apps = Some(changes.expected());
            self.open.save()?;
            let (record, problems) = changes.apply(self.engine.say);
            let run = self.last_run()?;
            run.apps = Some(record);
            run.apps_done = is_clean && problems.is_empty();
            self.done.problems.extend(problems);
        } else {
            self.last_run()?.apps_done = is_clean;
        }
        self.open.save()
    }

    // Folders are to open in something at every moment, and the step of the apps may remove the
    // program that opens them now. So what the config no longer has is put back before it.
    fn let_go_of_folders(&mut self, wanted: &Wanted) -> Result<()> {
        let Some((key, manager)) = file_manager_of(&self.open.state) else {
            return Ok(());
        };
        let mut wanted = wanted.settings.iter();
        let next = wanted.find_map(|want| match &want.setting {
            Setting::FileManager(next) => Some(next),
            _ => None,
        });
        // One that isn't there yet doesn't touch the one that works.
        let is_going = match next {
            Some(next) => *next != manager && next.check_program(self.engine.pc).is_ok(),
            None => true,
        };
        match is_going {
            true => self.put_folders_back(&key),
            false => Ok(()),
        }
    }

    // The program that opens folders may be gone since the last switch or the step of the apps. This
    // comes before nova-nix, which can end the switch.
    fn mend_folders(&mut self, wanted: &Wanted) -> Result<()> {
        let pc = self.engine.pc;
        let Some((key, manager)) = file_manager_of(&self.open.state) else {
            return Ok(());
        };
        let target = Setting::FileManager(manager.clone()).target();
        match manager.opens_nothing(pc) {
            Ok(false) => return Ok(()),
            Ok(true) => self.put_folders_back(&key)?,
            Err(error) => self.failed(&target, &error),
        }
        for want in &wanted.settings {
            if let Setting::FileManager(manager) = &want.setting
                && let Err(error) = manager.check_program(pc)
            {
                self.failed(&target, &error);
            }
        }
        Ok(())
    }

    // The record stays for what comes after this in the switch: an undo that finds its work done, and
    // names what it leaves, or an apply. It also knows the original when its program is gone.
    fn put_folders_back(&mut self, key: &str) -> Result<()> {
        let at = self.at(key)?;
        let target = kept_target(&self.open.state, at);
        self.open.state.settings[at].record.begin_undo();
        self.open.save()?;
        let kept = &mut self.open.state.settings[at];
        match kept.setting.undo(self.engine.pc, &mut kept.record) {
            Ok(outcome) => {
                for note in outcome.notes {
                    self.say(&format!("{target}: {note}"));
                }
            }
            Err(error) => self.failed(&target, &error),
        }
        self.open.save()
    }

    /// Tells whether nothing is left to clean up.
    fn clean_up_apps(&mut self) -> bool {
        let done = self.engine.apps.map(|apps| apps.clean_up());
        let error = done.and_then(Result::err);
        let is_clean = error.is_none();
        let problem = error.map(|error| format!("{error:#}"));
        self.done.problems.extend(problem);
        is_clean
    }

    fn last_run(&mut self) -> Result<&mut Run> {
        let run = self.open.state.runs.last_mut();
        run.context("the state lost this run")
    }

    // Tells whether to go on.
    fn settings(&mut self, wanted: &Wanted, leaving: &BTreeSet<String>) -> Result<bool> {
        self.undo_users(leaving, false)?;
        // nova-nix would take the value for the user's own, and put it back one day.
        if self.holder(&wanted.user_places, "")?.is_some() {
            return Ok(false);
        }
        let left = self.left.iter().find(|place| {
            wanted.user_places.contains(place) && !self.engine.is_so_at(place, wanted)
        });
        if let Some(place) = left {
            let place = place.replace("\\\\", "\\");
            self.done
                .problems
                .push(format!("{place}: {CHANGED_MEANWHILE}"));
            return Ok(false);
        }
        if (wanted.by_nova_nix > 0 || self.open.state.nova_nix) && !self.user_part(wanted)? {
            return Ok(false);
        }
        // The taskbar last: a pin can need a shortcut.
        for taskbar in [false, true] {
            let user = wanted.settings.iter().filter(|want| {
                !want.setting.needs_admin()
                    && !is_script(&want.setting)
                    && is_taskbar(&want.setting) == taskbar
            });
            for want in user {
                self.apply(want, leaving)?;
            }
        }
        let is_ready = self.may_read_the_layout(wanted);
        let policy = Taskbar::policy(self.engine.pc)?.map(|value| place(&value));
        let admin = wanted.settings.iter().filter(|want| {
            want.setting.needs_admin() && (is_ready || !policy.contains(&want.setting.key()))
        });
        let (scripts, others): (Vec<_>, Vec<_>) = admin.partition(|w| is_script(&w.setting));
        let admin: Vec<&Want> = others.into_iter().chain(scripts).collect();
        self.administrator(&admin, leaving)?;
        self.undo_users(leaving, true)?;
        Ok(true)
    }

    // Whether Windows may read the taskbar's layout from now on. It does so from the moment that the
    // policies are set.
    fn may_read_the_layout(&mut self, wanted: &Wanted) -> bool {
        let pc = self.engine.pc;
        let mut settings = wanted.settings.iter().map(|want| &want.setting);
        let Some((setting, Setting::Taskbar(taskbar))) =
            settings.find(|s| is_taskbar(s)).map(|s| (s, s))
        else {
            return true;
        };
        // When it couldn't be written, that was told already.
        if !is_so(setting, pc) {
            return false;
        }
        let checked = match Taskbar::policy_is_on(pc) {
            Ok(true) => return true,
            Ok(false) => taskbar.check_targets(pc),
            Err(error) => Err(error),
        };
        if let Err(error) = &checked {
            self.failed(&setting.target(), error);
        }
        checked.is_ok()
    }

    fn user_part(&mut self, wanted: &Wanted) -> Result<bool> {
        self.open.state.nova_nix = true;
        self.open.save()?;
        let mut done = self.switch_user(wanted);
        // nova-nix first takes back a run that was stopped, and only then sees an edit. Someone may
        // also have made one just now.
        if done.is_err() {
            let user = self.engine.user.changes(&wanted.path);
            if user.is_ok_and(|user| !user.edited.is_empty()) {
                done = self.switch_user(wanted);
            }
        }
        match done {
            Ok(text) => self.say(text.trim_end()),
            Err(error) => {
                self.done.problems.push(format!("nova-nix: {error:#}"));
                return Ok(false);
            }
        }
        Ok(true)
    }

    // nova-nix refuses all of its part when someone else changed any of it, and its `--force` would
    // replace files too. So a setting first gets what nova-nix wrote there last: then nova-nix finds
    // its own, still knows the original, and still refuses files, those edited just now too.
    fn switch_user(&mut self, wanted: &Wanted) -> Result<String> {
        let (pc, user) = (self.engine.pc, self.engine.user);
        let changes = user.changes(&wanted.path)?;
        let mut files = changes.edited_files.iter();
        if let Some(file) = files.find(|file| !self.replaces_by_nova_nix.contains(file)) {
            bail!("{file}: {CHANGED_MEANWHILE}");
        }
        let mut dropped = Vec::new();
        let mut set = || -> Result<()> {
            for edit in &changes.edited {
                let found = pc.registry.get(&edit.key, &edit.name)?;
                let written = match &edit.held {
                    Held::PathEntry(entry) => with_entry(found.as_ref(), entry)
                        .context("your Path isn't a text in the registry")?,
                    Held::Value { original, written } => {
                        let setting = edit.setting();
                        let live = setting.read(pc)?;
                        let is_dropped = edit.is_dropped(wanted);
                        let how = match is_dropped {
                            true => "is replaced while nova-nix works",
                            false => "is replaced",
                        };
                        self.engine.keep_copy(self.open, &setting, &live, how)?;
                        if is_dropped {
                            dropped.push((edit, found, original, written));
                        }
                        written.clone()
                    }
                };
                pc.registry.set(&edit.key, &edit.name, &written)?;
            }
            Ok(())
        };
        let done = set().and_then(|()| user.switch(&wanted.path, !changes.edited_files.is_empty()));
        for (edit, theirs, original, written) in dropped {
            let target = edit.setting().target();
            let now = pc.registry.get(&edit.key, &edit.name);
            let is_ours = |now: &Option<RawValue>| now == original || now.as_ref() == Some(written);
            let back = now.and_then(|now| match theirs {
                _ if !is_ours(&now) => Ok(()),
                Some(theirs) => pc.registry.set(&edit.key, &edit.name, &theirs),
                None => pc.registry.delete_value(&edit.key, &edit.name),
            });
            match back {
                Err(error) => self.failed(&target, &error),
                Ok(()) if done.is_ok() => {
                    let left = left_as_it_is(&target);
                    self.say(&left);
                    self.done.left.push(left);
                }
                Ok(()) => {}
            }
        }
        if changes.edited.iter().any(|edit| is_environment(&edit.key)) {
            pc.announcer.environment_changed();
        }
        done
    }

    fn undo_users(&mut self, leaving: &BTreeSet<String>, taskbar: bool) -> Result<()> {
        let of = |setting: &Setting| !setting.needs_admin() && is_taskbar(setting) == taskbar;
        for key in self.still_there(leaving, of) {
            self.undo(&key)?;
        }
        Ok(())
    }

    // The flag is saved before the write, so that a kill right after it doesn't forget Explorer.
    fn expect_explorer(&mut self, expected: bool) -> bool {
        let before = self.open.state.explorer;
        self.open.state.explorer |= expected;
        before
    }

    // Whoever has the places from now on would take what someone else wrote there for the original.
    fn adopt(&mut self, key: &str) -> Result<()> {
        let at = self.at(key)?;
        let kept = &self.open.state.settings[at];
        let setting = kept.setting.clone();
        let (found, places) = match (self.adopted.remove(key), self.taken.get(key)) {
            (Some(adopted), _) => adopted,
            (None, Some(taken)) if file_of(&setting).is_none() => {
                let live = setting.read(self.engine.pc)?;
                let edited = edited_at(&setting, &live, &kept.record, taken)?;
                if !edited.is_empty() {
                    self.engine
                        .keep_copy(self.open, &setting, &live, "is replaced")?;
                }
                (live, edited)
            }
            _ => return Ok(()),
        };
        setting.adopt(&found, &mut self.open.state.settings[at].record, &places)
    }

    fn undo(&mut self, key: &str) -> Result<()> {
        let at = self.at(key)?;
        if let Err(error) = self.adopt(key) {
            let target = kept_target(&self.open.state, at);
            self.failed(&target, &error);
            return Ok(());
        }
        if let Err(error) = self.look_for_a_late_edit(at) {
            let target = kept_target(&self.open.state, at);
            self.failed(&target, &error);
            return Ok(());
        }
        let reads = reads_at_start(&self.open.state.settings[at].setting);
        let before = self.expect_explorer(reads);
        let kept = &mut self.open.state.settings[at];
        let target = kept.setting.target();
        kept.record.begin_undo();
        self.open.save()?;
        let kept = &mut self.open.state.settings[at];
        let done = kept.setting.undo(self.engine.pc, &mut kept.record);
        if done.is_ok() {
            self.open.state.explorer = before;
        } else if is_taskbar(&kept.setting) {
            self.taskbar_failed = true;
        }
        self.undone(at, &target, done);
        self.open.save()
    }

    // What is about to take the place of a file would replace what someone wrote there since the
    // changes were listed.
    fn look_for_a_late_edit(&mut self, at: usize) -> Result<()> {
        let Kept {
            setting, record, ..
        } = &self.open.state.settings[at];
        if file_of(setting).is_some() {
            let live = setting.read(self.engine.pc)?;
            let edited = edited_at(setting, &live, record, &setting.places())?;
            self.left.extend(edited);
        }
        Ok(())
    }

    fn undone(&mut self, at: usize, target: &str, done: Result<Outcome>) {
        match done {
            Ok(mut outcome) => {
                let setting = &self.open.state.settings[at].setting;
                if outcome.changed_by_hand.is_some() && file_of(setting).is_some() {
                    self.left.extend(setting.places());
                }
                if outcome.pending.is_none() {
                    self.forget(at, target, &mut outcome);
                }
                self.open.state.explorer |= outcome.restart_explorer;
                self.open.state.explorer &= !outcome.restarted_explorer;
                self.heed(target, outcome);
            }
            Err(error) => {
                self.failed(target, &error);
                // Another setting or nova-nix may take its places now.
                if !self.open.state.settings[at].record.is_ours() {
                    let mut left = Outcome::default();
                    self.forget(at, target, &mut left);
                    self.heed(target, left);
                }
            }
        }
    }

    // The only place where a record goes. It stays while the pins that only it knows have no copy.
    fn forget(&mut self, at: usize, target: &str, outcome: &mut Outcome) {
        match self.keep_the_first_pins(at, outcome) {
            Ok(()) => drop(self.open.state.settings.remove(at)),
            Err(error) => self.failed(target, &error),
        }
    }

    // Whatever became of the pins: the PC tells whether any of the first ones is missing or another.
    fn keep_the_first_pins(&self, at: usize, outcome: &mut Outcome) -> Result<()> {
        let Kept {
            setting, record, ..
        } = &self.open.state.settings[at];
        if let Setting::Taskbar(taskbar) = setting
            && let Some(files) = taskbar.pins_before(self.engine.pc, record)?
        {
            let target = setting.target();
            let folder = self.open.keep_folder(&target, &files)?;
            let left = outcome.changed_by_hand.get_or_insert_with(|| {
                format!(
                    "{target} aren't all as they were before nix-win, and what is there now stays"
                )
            });
            left.push_str(&format!(
                ". The pins from before nix-win are in {}, with how to get them back",
                folder.display()
            ));
        }
        Ok(())
    }

    fn failed(&mut self, target: &str, error: &anyhow::Error) {
        let why = format!("{target}: {error:#}");
        if !self.done.problems.contains(&why) {
            self.done.problems.push(why);
        }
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

    // The record is made right before the write, with what the PC has then: the apps, nova-nix and
    // the undos change that. An error when someone else edited a file since the changes were listed.
    fn prepare(&self, want: &Want) -> Result<(Record, Value)> {
        let (setting, pc) = (&want.setting, self.engine.pc);
        let key = setting.key();
        let kept = self.open.state.kept(&key);
        let live = setting.read(pc)?;
        let record = self.engine.record(&self.open.state, setting)?;
        let is_file = file_of(setting).is_some();
        let found = is_file.then(|| self.found.get(&key).context("not compared"));
        let found = found.transpose()?;
        let is_foreign = match kept {
            Some(kept) => setting.is_foreign(&kept.setting, found, &live, &kept.record)?,
            None => false,
        };
        let mut places = setting.places().into_iter();
        let is_left = places.any(|place| self.left.contains(&place)) && !is_so(setting, pc);
        if (is_foreign && is_file) || is_left {
            bail!(CHANGED_MEANWHILE);
        }
        if is_foreign {
            // Without what it needs it replaces nothing.
            setting.check_ready(pc)?;
            self.engine
                .keep_copy(self.open, setting, &live, "is replaced")?;
        }
        Ok((record, live))
    }

    // The record is saved as open only now, so a run that ends before this leaves no doubt.
    fn apply(&mut self, want: &Want, leaving: &BTreeSet<String>) -> Result<()> {
        let (setting, pc) = (&want.setting, self.engine.pc);
        let key = setting.key();
        let is_left = leaving.contains(&key) && self.open.state.kept(&key).is_some();
        let holder = self.holder(&setting.places(), &key)?;
        if is_left || holder.is_some() {
            let holder = holder.unwrap_or(setting).target();
            let why = format!("{}: {holder} isn't put back yet", setting.target());
            self.done.problems.push(why);
            return Ok(());
        }
        let (record, found) = match self.prepare(want) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.failed(&setting.target(), &error);
                return self.open.save();
            }
        };
        let writes = applies(setting, &found, &record)?;
        let at = self.keep(want, record);
        let before = self.expect_explorer(writes && reads_at_start(setting));
        let kept = &mut self.open.state.settings[at];
        if writes {
            setting.open(pc, &mut kept.record)?;
        }
        self.open.save()?;
        let kept = &mut self.open.state.settings[at];
        let done = setting.apply_since(pc, &mut kept.record, &found);
        if done.is_ok() {
            self.open.state.explorer = before;
        }
        self.applied(at, done);
        self.open.save()
    }

    fn keep(&mut self, want: &Want, record: Record) -> usize {
        let kept = Kept {
            option: want.option.clone(),
            setting: want.setting.clone(),
            record,
        };
        let key = want.setting.key();
        let settings = &mut self.open.state.settings;
        match settings.iter().position(|kept| kept.setting.key() == key) {
            Some(at) => {
                settings[at] = kept;
                at
            }
            None => {
                settings.push(kept);
                settings.len() - 1
            }
        }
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

    fn administrator(&mut self, wanted: &[&Want], leaving: &BTreeSet<String>) -> Result<()> {
        let mut steps = Vec::new();
        let mut operations = Vec::new();
        // Each is saved as begun, since only the PC can tell how far a step came that ended without
        // a word.
        let before = self.open.state.settings.clone();
        for key in self.still_there(leaving, Setting::needs_admin) {
            let at = self.at(&key)?;
            let kept = &mut self.open.state.settings[at];
            kept.record.begin_undo();
            let (setting, record) = (kept.setting.clone(), kept.record.clone());
            operations.push(Operation::Undo { setting, record });
            steps.push((key, true));
        }
        for want in wanted {
            let setting = want.setting.clone();
            let (mut record, found) = match self.prepare(want) {
                Ok(prepared) => prepared,
                Err(error) => {
                    self.failed(&setting.target(), &error);
                    continue;
                }
            };
            setting.open(self.engine.pc, &mut record)?;
            self.keep(want, record.clone());
            steps.push((setting.key(), false));
            operations.push(Operation::Apply {
                setting,
                record,
                found,
            });
        }
        if steps.is_empty() {
            return Ok(());
        }
        let reads = operations.iter().any(|o| reads_at_start(o.setting()));
        let explorer = self.expect_explorer(reads);
        self.open.save()?;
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
            Ok(Elevated::Ran(results)) => Some(results),
            Ok(Elevated::Declined) => {
                self.done.problems.push(
                    "the administrator prompt was declined, so what needs an administrator waits"
                        .into(),
                );
                None
            }
            Ok(Elevated::Refused(reason)) => {
                let why = format!("the administrator's step did nothing: {reason}");
                self.done.problems.push(why);
                None
            }
            Err(error) => {
                let why = format!("the administrator's step: {error:#}");
                self.done.problems.push(why);
                return self.open.save();
            }
        };
        self.open.state.explorer = explorer;
        let Some(results) = results else {
            self.open.state.settings = before;
            return self.open.save();
        };
        for ((key, undo), result) in steps.iter().zip(results) {
            let at = self.at(key)?;
            let kept = &mut self.open.state.settings[at];
            let done = match result {
                OperationResult::Done { outcome, record } => {
                    kept.record = record;
                    Ok(outcome)
                }
                OperationResult::Failed { error, record } => {
                    kept.record = record;
                    Err(anyhow::Error::msg(error))
                }
                OperationResult::Unknown => {
                    self.open.state.explorer |= reads;
                    Err(anyhow::Error::msg(
                        "the administrator's step ended before it told what became of this",
                    ))
                }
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

    fn writes(&self, operation: &Operation) -> bool {
        let setting = operation.setting();
        let Ok(live) = setting.read(self.engine.pc) else {
            return true;
        };
        match operation {
            Operation::Apply { record, .. } => applies(setting, &live, record).unwrap_or(true),
            Operation::Undo { record, .. } => {
                matches!(setting.plan_undo(&live, record), Ok(Undo::PutBack) | Err(_))
            }
        }
    }

    fn explorer(&mut self) -> Result<()> {
        if !self.taskbar_due && !self.open.state.explorer {
            return Ok(());
        }
        if self.taskbar_failed {
            let why = "the pins couldn't be put back, which restarts Explorer too";
            self.done
                .waits
                .push(format!("restart of Explorer pending: {why}"));
            return Ok(());
        }
        self.say("Restarting Explorer, which can take half a minute");
        let mut taskbar = None;
        for (at, kept) in self.open.state.settings.iter().enumerate() {
            if let Setting::Taskbar(wanted) = &kept.setting
                && (self.taskbar_due || wanted.is_unread(self.engine.pc, &kept.record)?)
            {
                taskbar = Some(at);
            }
        }
        let mut target = "Explorer".to_string();
        let waits = match taskbar {
            Some(at) => {
                let kept = &mut self.open.state.settings[at];
                let Setting::Taskbar(taskbar) = &kept.setting else {
                    bail!("the state lost the taskbar");
                };
                target = kept.setting.target();
                taskbar.restart(self.engine.pc, &mut kept.record)
            }
            None => restart_explorer(self.engine.pc).map(Restart::pending),
        };
        match waits {
            Ok(None) => self.open.state.explorer = false,
            Ok(Some(why)) => self.done.waits.push(why),
            Err(error) => self.failed(&target, &error),
        }
        self.open.save()
    }

    fn scripts(&mut self, wanted: &Wanted) -> Result<()> {
        for want in &wanted.settings {
            if is_script(&want.setting) && !want.setting.needs_admin() {
                self.apply(want, &BTreeSet::new())?;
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

// Those of these places where someone else changed what nix-win left.
fn edited_at(
    setting: &Setting,
    live: &Value,
    record: &Record,
    places: &[String],
) -> Result<Vec<String>> {
    let is_file = file_of(setting).is_some();
    let parts = setting.parts_of(live, record)?.into_iter();
    let edited = parts.filter(|part| match is_file {
        true => part.is_edited,
        false => part.undo == Undo::ChangedByHand,
    });
    let edited = edited.map(|part| part.place);
    Ok(edited.filter(|place| places.contains(place)).collect())
}

// Whether an apply writes anything.
fn applies(setting: &Setting, live: &Value, record: &Record) -> Result<bool> {
    let compared = setting.compare(live)?;
    let dropped = setting.dropped(live, record)?;
    Ok(
        !matches!(compared, Comparison::Same | Comparison::NotHere(_))
            || dropped.iter().any(|part| part.undo == Undo::PutBack),
    )
}

fn is_taskbar(setting: &Setting) -> bool {
    matches!(setting, Setting::Taskbar(_))
}

fn restarts_explorer(setting: &Setting) -> bool {
    reads_at_start(setting) || is_taskbar(setting)
}

fn reads_at_start(setting: &Setting) -> bool {
    matches!(setting, Setting::Registry(value) if explorer_reads_at_start(&value.key))
}

fn kept_target(state: &State, at: usize) -> String {
    state.settings[at].setting.target()
}

#[cfg(test)]
mod tests;

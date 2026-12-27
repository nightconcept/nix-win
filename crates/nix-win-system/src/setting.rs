use std::fmt::Debug;

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Pc;
use crate::app::{DeprovisionApp, RemoveApp};
use crate::environment::{MachinePathEntry, MachineVariable};
use crate::feature::OptionalFeature;
use crate::file_manager::FileManager;
use crate::files::inherit_missing_folders;
use crate::hibernate::Hibernate;
use crate::own_file::OwnFile;
use crate::record::Record;
use crate::registry::RegistryValue;
use crate::script::ActivationScript;
use crate::service::Service;
use crate::shortcut::Shortcut;
use crate::startup::Startup;
use crate::task::ScheduledTask;
use crate::taskbar::Taskbar;

/// How the PC stands to a wanted setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    Same,
    /// What applying it would do, in a few words.
    Differs(String),
    /// This PC doesn't have the service, feature or task. Applying does nothing, and isn't an error.
    NotHere(String),
    /// It has no state to compare and runs at every switch: an activation script.
    Runs(String),
}

/// What undoing a setting would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo {
    /// The PC has the original already, or nix-win never wrote what differs.
    Nothing,
    PutBack,
    /// The PC has neither the original nor what nix-win left there. It stays as it is.
    ChangedByHand,
    /// There is no way back, for the reason given.
    Impossible(String),
}

impl Undo {
    pub(crate) fn of<T: PartialEq>(live: &T, record: &Record<T>) -> Self {
        if *live == record.original {
            Self::Nothing
        } else if *live == record.applied {
            Self::PutBack
        } else {
            Self::ChangedByHand
        }
    }

    // For one of several parts: one that nix-win never wrote is no reason to keep the others.
    pub(crate) fn unless_untouched<T: PartialEq>(self, record: &Record<T>) -> Self {
        match self {
            Self::ChangedByHand if record.original == record.applied && !record.in_doubt() => {
                Self::Nothing
            }
            plan => plan,
        }
    }

    // A setting stays whole when one of its parts was changed by hand.
    pub(crate) fn of_parts(parts: impl IntoIterator<Item = Undo>) -> Self {
        parts
            .into_iter()
            .fold(Self::Nothing, |all, part| match (&all, &part) {
                (Self::ChangedByHand, _) | (_, Self::Nothing) => all,
                _ => part,
            })
    }
}

/// What an `apply` or `undo` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Outcome {
    pub changed: bool,
    /// Machine variables changed. The elevated step tells running programs once, at its end.
    pub environment_changed: bool,
    /// Windows has to restart before the change takes effect. Nothing here restarts it.
    pub restart_windows: bool,
    /// Explorer has to restart before the change shows.
    pub restart_explorer: bool,
    /// Why the work still waits, such as an open folder window. Keep the original state and try
    /// again at the next switch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// Why `undo` changed nothing: the target is no longer as nix-win left it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_by_hand: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// What an activation script printed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

impl Outcome {
    pub fn changed() -> Self {
        Self {
            changed: true,
            ..Self::default()
        }
    }

    pub fn note(note: impl Into<String>) -> Self {
        Self {
            notes: vec![note.into()],
            ..Self::default()
        }
    }
}

/// One kind of setting. `write` and `put_back` do the work; `apply` and `undo` call them only when
/// the PC isn't there already.
pub trait Kind: Serialize + DeserializeOwned {
    /// What `read` finds, "absent" included, as a generation records it.
    type State: Serialize + DeserializeOwned + Clone + PartialEq + Debug;

    /// What it sets, such as `service WerSvc`, in the config's spelling.
    fn target(&self) -> String;

    /// The target in one spelling, to find the setting of an earlier generation. Two settings with
    /// one key contradict each other.
    fn key(&self) -> String {
        self.target().to_lowercase()
    }

    fn validate(&self) -> Result<()>;

    fn needs_admin(&self) -> bool;

    /// Whether `undo` can put the original back.
    fn reversible(&self) -> bool {
        true
    }

    /// What the PC has. Which parts it records depends on the target alone: the first original also
    /// has to do for the same target with other fields in a later generation.
    fn read(&self, pc: &Pc) -> Result<Self::State>;

    /// Refuse a recorded state that names something other than the target.
    fn check_state(&self, _recorded: &Self::State) -> Result<()> {
        Ok(())
    }

    /// Refuse a write that is known to fail or isn't allowed on this PC. The elevated step asks
    /// this for its whole plan before it writes anything.
    fn check_write(&self, _pc: &Pc) -> Result<()> {
        Ok(())
    }

    /// The same for putting back the original.
    fn check_put_back(&self, pc: &Pc, _original: &Self::State) -> Result<()> {
        self.check_write(pc)
    }

    /// The original and the applied state after a write that found `before` and left `after`, part
    /// by part where the setting has parts.
    fn merge(
        &self,
        record: &Record<Self::State>,
        before: &Self::State,
        after: &Self::State,
    ) -> (Self::State, Self::State) {
        record.merged(before, after)
    }

    fn compare(&self, live: &Self::State) -> Comparison;

    /// Whether Explorer still has to restart for an earlier apply.
    fn restart_due(&self, _applied: &Self::State) -> bool {
        false
    }

    /// Something to report that doesn't keep the setting from being applied.
    fn remark(&self, _live: &Self::State) -> Option<String> {
        None
    }

    fn write(&self, pc: &Pc, live: &Self::State) -> Result<Outcome>;

    fn plan_undo(&self, live: &Self::State, record: &Record<Self::State>) -> Undo {
        Undo::of(live, record)
    }

    /// Put back the original where `live` still has what nix-win left there.
    fn put_back(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> Result<Outcome>;

    fn check_record(&self, record: &Record<Self::State>) -> Result<()> {
        self.check_state(&record.original)?;
        self.check_state(&record.applied)
    }

    fn record(&self, pc: &Pc, last: Option<&Record<Self::State>>) -> Result<Record<Self::State>> {
        let live = self.read(pc)?;
        let Some(last) = last else {
            return Ok(Record::begin(live));
        };
        self.check_record(last)?;
        let mut last = last.clone();
        self.catch_up(pc, &live, &mut last);
        Ok(last.reopened(|last| self.merge(last, &live, &live)))
    }

    /// Whether applying would replace what someone else left there: neither the original nor what
    /// nix-win last wrote.
    fn is_foreign(&self, live: &Self::State, record: &Record<Self::State>) -> bool {
        self.plan_undo(live, record) == Undo::ChangedByHand
    }

    fn apply(&self, pc: &Pc, record: &mut Record<Self::State>) -> Result<Outcome> {
        self.apply_since(pc, record, None)
    }

    /// With `found`, what someone else wrote since the PC read like that stays, as an error.
    fn apply_since(
        &self,
        pc: &Pc,
        record: &mut Record<Self::State>,
        found: Option<&Self::State>,
    ) -> Result<Outcome> {
        self.validate()?;
        self.check_record(record)?;
        let live = self.read(pc)?;
        if let Some(outcome) = self.keep(&live, record) {
            return Ok(outcome);
        }
        if found.is_some_and(|found| *found != live) && self.is_foreign(&live, record) {
            bail!("someone else changed it while this ran, so it stays as it is");
        }
        let mut outcome = self.write_recorded(pc, &live, record)?;
        outcome.notes.extend(self.remark(&live));
        Ok(outcome)
    }

    #[cfg(test)]
    fn apply_once(&self, pc: &Pc) -> Result<Outcome> {
        self.apply(pc, &mut self.record(pc, None)?)
    }

    /// Write, and update the record whether or not that failed.
    fn write_recorded(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &mut Record<Self::State>,
    ) -> Result<Outcome> {
        let done = self.write(pc, live);
        let written = self.write_down(pc, record, live);
        let outcome = done?;
        written?;
        Ok(outcome)
    }

    /// Bring a record up to date with what happened since, where the PC still tells.
    fn catch_up(&self, _pc: &Pc, _live: &Self::State, _record: &mut Record<Self::State>) {}

    /// Update the record after a write, whether or not it failed.
    fn write_down(
        &self,
        pc: &Pc,
        record: &mut Record<Self::State>,
        before: &Self::State,
    ) -> Result<()> {
        match self.read(pc) {
            Ok(after) => {
                record.set(self.merge(record, before, &after));
                record.close();
                Ok(())
            }
            Err(error) => {
                record.leave_open();
                Err(error).with_context(|| format!("read {} after a change", self.target()))
            }
        }
    }

    /// What an apply does to a PC that is as wanted: it only updates the record.
    fn keep(&self, live: &Self::State, record: &mut Record<Self::State>) -> Option<Outcome> {
        let mut outcome = self.nothing_to_apply(live)?;
        record.set(self.merge(record, live, live));
        record.close();
        outcome.restart_explorer |= self.restart_due(&record.applied);
        Some(outcome)
    }

    fn nothing_to_apply(&self, live: &Self::State) -> Option<Outcome> {
        let mut outcome = match self.compare(live) {
            Comparison::Same => Outcome::default(),
            Comparison::NotHere(why) => Outcome::note(why),
            Comparison::Differs(_) | Comparison::Runs(_) => return None,
        };
        outcome.notes.extend(self.remark(live));
        Some(outcome)
    }

    /// Whether a PC that is as wanted tells that a lost apply did its work.
    fn tells_a_lost_apply(&self) -> bool {
        true
    }

    /// What a lost apply left, as far as the PC tells: `applied`, with those parts of `live` that
    /// are as wanted. A setting with several writes can have been ended between two of them.
    fn after_lost_apply(&self, applied: &Self::State, live: &Self::State) -> Self::State {
        match self.compare(live) {
            Comparison::Same => live.clone(),
            _ => applied.clone(),
        }
    }

    // Someone else may have written the very same. Putting back the original is then still what
    // the user asks for, while leaving it would lose the original of everything that a killed
    // elevated step did.
    fn settle(&self, live: &Self::State, record: &mut Record<Self::State>) {
        if !record.in_doubt() || !self.tells_a_lost_apply() {
            return;
        }
        let left = self.after_lost_apply(&record.applied, live);
        if left != record.applied {
            record.set(self.merge(record, &record.applied, &left));
            if left == *live {
                record.close();
            }
        }
    }

    fn undo(&self, pc: &Pc, record: &mut Record<Self::State>) -> Result<Outcome> {
        self.validate()?;
        self.check_record(record)?;
        let live = self.read(pc)?;
        self.catch_up(pc, &live, record);
        if let Some(outcome) = self.nothing_to_undo(&self.plan_undo(&live, record)) {
            return Ok(outcome);
        }
        let done = self.put_back(pc, &live, record);
        let written = self.write_down(pc, record, &live);
        let outcome = done?;
        written?;
        Ok(outcome)
    }

    fn nothing_to_undo(&self, undo: &Undo) -> Option<Outcome> {
        match undo {
            Undo::PutBack => None,
            Undo::Nothing => Some(Outcome::default()),
            Undo::Impossible(why) => Some(Outcome::note(why)),
            Undo::ChangedByHand => Some(Outcome {
                changed_by_hand: Some(format!(
                    "{} is no longer as nix-win left it, so it stays as it is",
                    self.target()
                )),
                ..Outcome::default()
            }),
        }
    }
}

fn state<K: Kind>(value: &Value) -> Result<K::State> {
    serde_json::from_value(value.clone()).context("the recorded state isn't one of this kind")
}

macro_rules! settings {
    ($($variant:ident($kind:ty),)+) => {
        /// A wanted setting: `{ "kind": "service", "value": { "name": "WerSvc", ... } }`.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "kind", content = "value", rename_all = "camelCase", deny_unknown_fields)]
        pub enum Setting {
            $($variant($kind),)+
        }

        impl Setting {
            pub fn target(&self) -> String {
                match self { $(Self::$variant(k) => k.target(),)+ }
            }

            /// The target in one spelling. Two settings with one key are for the same thing, also
            /// when the config of each spells it in its own way.
            pub fn key(&self) -> String {
                match self { $(Self::$variant(k) => k.key(),)+ }
            }

            pub fn validate(&self) -> Result<()> {
                match self { $(Self::$variant(k) => k.validate(),)+ }
            }

            pub fn needs_admin(&self) -> bool {
                match self { $(Self::$variant(k) => k.needs_admin(),)+ }
            }

            /// Whether `undo` can put the original back. A removed app or a script can't be undone.
            pub fn reversible(&self) -> bool {
                match self { $(Self::$variant(k) => k.reversible(),)+ }
            }

            /// What the PC has now, for `compare`, `remark` and `plan_undo`.
            pub fn read(&self, pc: &Pc) -> Result<Value> {
                match self { $(Self::$variant(k) => Ok(serde_json::to_value(k.read(pc)?)?),)+ }
            }

            /// The record to apply with, from that of the last generation if it had this setting.
            /// Make those of all settings before the first `apply`, and save them then: they tell
            /// what was there if this process ends before it is done.
            pub fn record(&self, pc: &Pc, last: Option<&Record>) -> Result<Record> {
                match self { $(Self::$variant(k) => {
                    let last = last.map(Record::typed).transpose()?;
                    k.record(pc, last.as_ref())?.to_json()
                })+ }
            }

            /// Whether `undo` can use a record: it is complete, and of this target.
            pub fn check_record(&self, record: &Record) -> Result<()> {
                match self { $(Self::$variant(k) => k.check_record(&record.typed()?),)+ }
            }

            pub fn compare(&self, live: &Value) -> Result<Comparison> {
                match self { $(Self::$variant(k) => Ok(k.compare(&state::<$kind>(live)?)),)+ }
            }

            /// Something to report about what `read` gave, whatever `compare` says.
            pub fn remark(&self, live: &Value) -> Result<Option<String>> {
                match self { $(Self::$variant(k) => Ok(k.remark(&state::<$kind>(live)?)),)+ }
            }

            /// Makes the PC match, and the record tell what it did. Changes nothing when the PC
            /// matches already. Save the record afterwards, also after an error.
            pub fn apply(&self, pc: &Pc, record: &mut Record) -> Result<Outcome> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    let done = k.apply(pc, &mut typed);
                    *record = typed.to_json()?;
                    done
                })+ }
            }

            #[cfg(test)]
            pub(crate) fn apply_once(&self, pc: &Pc) -> Result<Outcome> {
                self.apply(pc, &mut self.record(pc, None)?)
            }

            /// The same for a PC of which `read` gave `found`. An error, and no change, when
            /// someone else changed the target since.
            pub fn apply_since(
                &self,
                pc: &Pc,
                record: &mut Record,
                found: &Value,
            ) -> Result<Outcome> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    let found = state::<$kind>(found)?;
                    let done = k.apply_since(pc, &mut typed, Some(&found));
                    *record = typed.to_json()?;
                    done
                })+ }
            }

            /// Whether applying this, or another setting of the same target, would replace what
            /// someone else left there. Ask it of a record that was settled.
            pub fn is_foreign(&self, live: &Value, record: &Record) -> Result<bool> {
                match self { $(Self::$variant(k) => {
                    let live = state::<$kind>(live)?;
                    let differs = matches!(k.compare(&live), Comparison::Differs(_));
                    Ok(differs && k.is_foreign(&live, &record.typed()?))
                })+ }
            }

            /// What `undo` would do to a PC of which `read` gives `live`.
            pub fn plan_undo(&self, live: &Value, record: &Record) -> Result<Undo> {
                match self { $(Self::$variant(k) => {
                    Ok(k.plan_undo(&state::<$kind>(live)?, &record.typed()?))
                })+ }
            }

            /// Puts back what nix-win changed, to what was there before its first change. Where
            /// the PC no longer has what nix-win left, nothing is put back. After an error or
            /// `pending`, save the record and undo again.
            pub fn undo(&self, pc: &Pc, record: &mut Record) -> Result<Outcome> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    let done = k.undo(pc, &mut typed);
                    *record = typed.to_json()?;
                    done
                })+ }
            }

            /// Closes the record of an apply that ended without a word, if the PC is now as this
            /// setting, which that apply was for, wants it. Do it before `record` or `undo`.
            pub fn settle(&self, pc: &Pc, record: &mut Record) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    k.settle(&k.read(pc)?, &mut typed);
                    *record = typed.to_json()?;
                    Ok(())
                })+ }
            }

            pub(crate) fn keep(&self, live: &Value, record: &mut Record) -> Result<Option<Outcome>> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    let kept = k.keep(&state::<$kind>(live)?, &mut typed);
                    *record = typed.to_json()?;
                    Ok(kept)
                })+ }
            }

            /// Fails when this PC is known not to let `apply` write.
            pub fn check_write(&self, pc: &Pc) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    match k.nothing_to_apply(&k.read(pc)?) {
                        Some(_) => Ok(()),
                        None => k.check_write(pc),
                    }
                })+ }
            }

            pub(crate) fn check_put_back(&self, pc: &Pc, record: &Record) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    let record = record.typed()?;
                    match k.plan_undo(&k.read(pc)?, &record) {
                        Undo::PutBack => k.check_put_back(pc, &record.original),
                        _ => Ok(()),
                    }
                })+ }
            }

            pub(crate) fn nothing_to_undo(&self, undo: &Undo) -> Option<Outcome> {
                match self { $(Self::$variant(k) => k.nothing_to_undo(undo),)+ }
            }
        }
    };
}

settings! {
    Registry(RegistryValue),
    Service(Service),
    OptionalFeature(OptionalFeature),
    ScheduledTask(ScheduledTask),
    RemoveApp(RemoveApp),
    DeprovisionApp(DeprovisionApp),
    Hibernate(Hibernate),
    MachineVariable(MachineVariable),
    MachinePathEntry(MachinePathEntry),
    File(OwnFile),
    Startup(Startup),
    FileManager(FileManager),
    Shortcut(Shortcut),
    Taskbar(Taskbar),
    ActivationScript(ActivationScript),
}

const MISSING_FOLDERS: &str = "missingFolders";

impl Setting {
    /// Lets a setting that is new in this generation take over the registry keys or folders that
    /// nix-win made for another in an earlier one, whose record is `earlier`. The last of them to be
    /// undone then removes them, whichever that is. Call it between `record` and `apply`.
    pub fn inherit_missing(
        &self,
        record: &mut Record,
        of: &Setting,
        earlier: &Record,
    ) -> Result<()> {
        match (self, of) {
            (Setting::Registry(value), Setting::Registry(_)) => {
                let (mut typed, earlier) = (record.typed()?, earlier.typed()?);
                value.inherit_missing_keys(&mut typed, &earlier);
                *record = typed.to_json()?;
            }
            (Setting::File(OwnFile { path, .. }), Setting::File(_) | Setting::Shortcut(_))
            | (Setting::Shortcut(Shortcut { path, .. }), Setting::File(_) | Setting::Shortcut(_)) =>
            {
                let made = &earlier.original[MISSING_FOLDERS];
                let made = serde_json::from_value(made.clone())?;
                let first = &mut record.original[MISSING_FOLDERS];
                let mut missing = serde_json::from_value(first.take())?;
                inherit_missing_folders(path, &mut missing, made);
                *first = serde_json::to_value(missing)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The setting with the parts that need an administrator split off, in the order to apply them.
    /// A removed Store app is also taken from new users, and the taskbar needs its policy.
    pub fn parts(self, pc: &Pc) -> Result<Vec<Setting>> {
        let split = match &self {
            Setting::RemoveApp(app) => vec![Setting::DeprovisionApp(DeprovisionApp {
                name: app.name.clone(),
            })],
            Setting::Taskbar(_) => Taskbar::policy(pc)?.map(Setting::Registry).into(),
            _ => Vec::new(),
        };
        Ok(std::iter::once(self).chain(split).collect())
    }
}

#[cfg(test)]
mod tests;

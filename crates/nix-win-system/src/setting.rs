use std::fmt::{Debug, Display};
use std::path::Path;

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
use crate::shortcut::{Shortcut, saved_form};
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
    /// Nothing of nix-win is left: the PC has neither the original nor what nix-win left there. It
    /// stays as it is.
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

    // For one of several parts: nobody asks about one that nix-win never wrote.
    pub(crate) fn unless_untouched<T: PartialEq>(self, record: &Record<T>) -> Self {
        match self {
            Self::ChangedByHand if !record.is_ours() => Self::Nothing,
            plan => plan,
        }
    }

    // Each part goes back or stays for itself.
    pub(crate) fn of_parts(parts: impl IntoIterator<Item = Undo>) -> Self {
        let parts: Vec<Undo> = parts.into_iter().collect();
        let mut plans = [Self::PutBack, Self::ChangedByHand].into_iter();
        plans
            .find(|plan| parts.contains(plan))
            .unwrap_or(Self::Nothing)
    }
}

/// One thing on the PC that a setting may write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// In one spelling, whichever kind of setting writes it.
    pub place: String,
    /// What to call it, with the target of the setting.
    pub name: String,
    pub undo: Undo,
    /// nix-win has it, or may have it.
    pub is_ours: bool,
}

/// The place of a registry value.
pub fn registry_place(key: impl Display, name: &str) -> String {
    // The name of a value can hold a `\`, and a key's can't be empty, so `\\` ends the key.
    format!("{key}\\\\{name}").to_lowercase()
}

/// The place of a file, by its full path.
pub fn file_place(path: &Path) -> String {
    let path = saved_form(&path.display().to_string());
    format!("the file {path}").to_lowercase()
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
    /// What `undo` left: it is no longer as nix-win left it.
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

    /// The places that this may write, in the order of `parts`.
    fn places(&self) -> Vec<String> {
        vec![self.key()]
    }

    /// The things that a record tells of, each with what `undo` does to it on a PC of which `read`
    /// gives `live`.
    fn parts(&self, live: &Self::State, record: &Record<Self::State>) -> Vec<Part> {
        let parts = self.places().into_iter().map(|place| Part {
            place,
            name: self.target(),
            undo: self.plan_undo(live, record),
            is_ours: record.is_ours(),
        });
        parts.collect()
    }

    /// Count what is at these places as written by nix-win.
    fn adopt(&self, found: &Self::State, record: &mut Record<Self::State>, _places: &[String]) {
        record.applied = found.clone();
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
        Ok(last.refreshed(|last| self.merge(last, &live, &live)))
    }

    /// The record to save right before an apply, so that one that ends without a word is known.
    fn open(&self, _pc: &Pc, record: &mut Record<Self::State>) {
        record.open();
    }

    /// Whether applying would replace what someone else left there: neither the original nor what
    /// nix-win last wrote.
    fn is_foreign(&self, live: &Self::State, record: &Record<Self::State>) -> bool {
        self.changed_by_hand(live, record).is_some()
    }

    /// What `undo` leaves, since it is no longer as nix-win left it.
    fn changed_by_hand(&self, live: &Self::State, record: &Record<Self::State>) -> Option<String> {
        let parts = self.parts(live, record).into_iter();
        let changed = parts.filter(|part| part.undo == Undo::ChangedByHand);
        let names: Vec<String> = changed.map(|part| part.name).collect();
        let is = if names.len() > 1 { "are" } else { "is" };
        let it = if names.len() > 1 {
            "they stay as they are"
        } else {
            "it stays as it is"
        };
        let names = names.join(" and ");
        (!names.is_empty()).then(|| format!("{names} {is} no longer as nix-win left it, so {it}"))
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

    /// Update the record after a write, whether or not it failed. Tells whether anything changed.
    fn write_down(
        &self,
        pc: &Pc,
        record: &mut Record<Self::State>,
        before: &Self::State,
    ) -> Result<bool> {
        match self.read(pc) {
            Ok(after) => {
                record.set(self.merge(record, before, &after));
                record.close();
                Ok(after != *before)
            }
            Err(error) => {
                record.open();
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

    /// Whether `after_lost_apply` tells for each part whether the lost apply wrote it.
    const TELLS_EACH_PART: bool = false;

    /// What a lost apply left, as far as the PC tells: `applied`, with those parts of `live` that
    /// are as wanted. A setting with several writes can have been ended between two of them.
    fn after_lost_apply(&self, applied: &Self::State, live: &Self::State) -> Self::State {
        match self.compare(live) {
            Comparison::Same => live.clone(),
            _ => applied.clone(),
        }
    }

    /// What nix-win has on a PC where an undo ended without a word. One of several writes can have
    /// ended between two of them, and left something that is in neither state.
    fn after_lost_undo(&self, _live: &Self::State, record: &Record<Self::State>) -> Self::State {
        record.applied.clone()
    }

    // Someone else may have written the very same. Putting back the original is then still what
    // the user asks for, while leaving it would lose the original of everything that a killed
    // elevated step did.
    fn settle(&self, live: &Self::State, record: &mut Record<Self::State>) {
        if record.is_undoing() {
            record.applied = self.after_lost_undo(live, record);
            record.settled();
        }
        if !record.in_doubt() {
            return;
        }
        let left = self.after_lost_apply(&record.applied, live);
        if left != record.applied {
            record.set(self.merge(record, &record.applied, &left));
        }
        if Self::TELLS_EACH_PART || left == *live {
            record.settled();
        }
    }

    fn undo(&self, pc: &Pc, record: &mut Record<Self::State>) -> Result<Outcome> {
        self.validate()?;
        self.check_record(record)?;
        let live = self.read(pc)?;
        self.catch_up(pc, &live, record);
        if let Some(outcome) = self.nothing_to_undo(&live, record) {
            return Ok(outcome);
        }
        let left = self.changed_by_hand(&live, record);
        let done = self.put_back(pc, &live, record);
        let written = self.write_down(pc, record, &live);
        let mut outcome = done?;
        outcome.changed &= written?;
        if outcome.pending.is_none() && outcome.changed_by_hand.is_none() {
            outcome.changed_by_hand = left;
        }
        Ok(outcome)
    }

    fn nothing_to_undo(&self, live: &Self::State, record: &Record<Self::State>) -> Option<Outcome> {
        match self.plan_undo(live, record) {
            Undo::PutBack => None,
            Undo::Nothing => Some(Outcome::default()),
            Undo::Impossible(why) => Some(Outcome::note(why)),
            Undo::ChangedByHand => Some(Outcome {
                changed_by_hand: self.changed_by_hand(live, record),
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

            /// The places that this may write.
            pub fn places(&self) -> Vec<String> {
                match self { $(Self::$variant(k) => k.places(),)+ }
            }

            /// The things that a record tells of, on a PC of which `read` gives `live`.
            pub fn parts_of(&self, live: &Value, record: &Record) -> Result<Vec<Part>> {
                match self { $(Self::$variant(k) => {
                    Ok(k.parts(&state::<$kind>(live)?, &record.typed()?))
                })+ }
            }

            /// Count what is at these places as written by nix-win, so that `undo` puts back the
            /// original in place of it.
            pub fn adopt(&self, found: &Value, record: &mut Record, at: &[String]) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    k.adopt(&state::<$kind>(found)?, &mut typed, at);
                    *record = typed.to_json()?;
                    Ok(())
                })+ }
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
            pub fn record(&self, pc: &Pc, last: Option<&Record>) -> Result<Record> {
                match self { $(Self::$variant(k) => {
                    let last = last.map(Record::typed).transpose()?;
                    k.record(pc, last.as_ref())?.to_json()
                })+ }
            }

            /// Marks the record for an apply that is about to begin. Save it with this setting before
            /// the apply, and only then: what the PC has after one that ended without a word tells
            /// whether it wrote.
            pub fn open(&self, pc: &Pc, record: &mut Record) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    k.open(pc, &mut typed);
                    *record = typed.to_json()?;
                    Ok(())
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

            /// What `undo` would leave on such a PC, since it is no longer as nix-win left it.
            pub fn changed_by_hand(&self, live: &Value, record: &Record) -> Result<Option<String>> {
                match self { $(Self::$variant(k) => {
                    Ok(k.changed_by_hand(&state::<$kind>(live)?, &record.typed()?))
                })+ }
            }

            /// Puts back what nix-win changed, to what was there before its first change. What
            /// the PC no longer has as nix-win left it stays, part by part. After an error or
            /// `pending`, save the record and undo again.
            pub fn undo(&self, pc: &Pc, record: &mut Record) -> Result<Outcome> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    let done = k.undo(pc, &mut typed);
                    *record = typed.to_json()?;
                    done
                })+ }
            }

            /// Brings the record of an apply or undo that ended without a word up to date with what
            /// the PC tells of it. The setting is the one that the apply was for. Do it before
            /// `record` or `undo`.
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

            pub(crate) fn nothing_to_undo(
                &self,
                live: &Value,
                record: &Record,
            ) -> Result<Option<Outcome>> {
                match self { $(Self::$variant(k) => {
                    Ok(k.nothing_to_undo(&state::<$kind>(live)?, &record.typed()?))
                })+ }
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

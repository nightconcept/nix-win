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
    /// The PC has the original already, or nix-win never wrote what differs: nobody asks about that.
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
        } else if record.is_ours() {
            Self::ChangedByHand
        } else {
            Self::Nothing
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
    /// nix-win has it, or made what it belongs to, and the PC has neither the original nor what
    /// nix-win left there. A file is edited whenever it isn't as nix-win last left or found it.
    pub is_edited: bool,
    /// Whether the PC has it as this setting asks. `None` when it asks for nothing there.
    pub is_wanted: Option<bool>,
}

/// What nix-win says of what it leaves to someone else.
pub fn left_as_it_is(name: &str) -> String {
    format!("{name} is no longer as nix-win left it, so it stays as it is")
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
    /// Explorer restarted for this, and so has read all that was written before.
    pub restarted_explorer: bool,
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
    /// gives `live`. They are the same for every setting of a target, and also have those that this
    /// one asks nothing of.
    fn parts(&self, live: &Self::State, record: &Record<Self::State>) -> Vec<Part> {
        let undo = self.plan_undo(live, record);
        let parts = self.places().into_iter().map(|place| Part {
            place,
            name: self.target(),
            is_edited: self.is_edited(live, record),
            undo: undo.clone(),
            is_ours: record.is_ours(),
            is_wanted: Some(!matches!(self.compare(live), Comparison::Differs(_))),
        });
        parts.collect()
    }

    /// Whether nix-win has more than the keys or folders that it made around it.
    fn has_more_than_folders(&self, record: &Record<Self::State>) -> bool {
        record.is_ours()
    }

    /// `Part::is_edited` of a setting with one part.
    fn is_edited(&self, live: &Self::State, record: &Record<Self::State>) -> bool {
        self.plan_undo(live, record) == Undo::ChangedByHand
    }

    /// Make `to` tell the same of these places as `from`.
    fn copy_parts(&self, from: &Self::State, to: &mut Self::State, _places: &[String]) {
        *to = from.clone();
    }

    /// The parts that nix-win has and that this setting no longer asks for.
    fn dropped(&self, live: &Self::State, record: &Record<Self::State>) -> Vec<Part> {
        // An apply that is only about to begin is no doubt.
        let record = record.before_the_apply();
        let parts = self.parts(live, &record).into_iter();
        parts
            .filter(|part| part.is_wanted.is_none() && part.is_ours)
            .collect()
    }

    /// A record of these parts alone. The others look as if nix-win never wrote them.
    fn record_of(
        &self,
        parts: &[Part],
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> Record<Self::State> {
        let mut only = record.before_the_apply();
        let all = self.parts(live, record).into_iter().map(|part| part.place);
        let others: Vec<String> = all
            .filter(|place| !parts.iter().any(|part| part.place == *place))
            .collect();
        self.copy_parts(live, &mut only.original, &others);
        self.copy_parts(live, &mut only.applied, &others);
        only
    }

    /// From now on these parts are as nix-win found them.
    fn forget(&self, parts: &[Part], live: &Self::State, record: &mut Record<Self::State>) {
        let places: Vec<String> = parts.iter().map(|part| part.place.clone()).collect();
        self.copy_parts(live, &mut record.original, &places);
        self.copy_parts(live, &mut record.applied, &places);
        if self.tells_each_part() && record.is_unclear() {
            record.settled();
        }
    }

    /// Put back what this setting no longer asks for, as an undo does.
    fn put_back_dropped(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &mut Record<Self::State>,
    ) -> Result<Outcome> {
        let dropped = self.dropped(live, record);
        if dropped.is_empty() {
            return Ok(Outcome::default());
        }
        let done = self.undo(pc, &mut self.record_of(&dropped, live, record))?;
        self.forget(&dropped, &self.read(pc)?, record);
        Ok(done)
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

    /// Refuse to begin while something that it needs isn't there. Asked before anything is written.
    fn check_ready(&self, _pc: &Pc) -> Result<()> {
        Ok(())
    }

    /// Whether an apply puts back what the setting no longer asks for after its writes, and not
    /// before them.
    fn drops_last(&self) -> bool {
        false
    }

    /// Refuse to write over what isn't nix-win's to replace, as far as the record tells.
    fn check_replaces(&self, _live: &Self::State, _record: &Record<Self::State>) -> Result<()> {
        Ok(())
    }

    /// Whether what someone else has there is still the very same, where a state leaves that out.
    fn is_same_version(&self, _one: &Self::State, _other: &Self::State) -> bool {
        true
    }

    /// The same as `check_write` for putting back the original.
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

    /// What an undo puts back, and a note on it. It differs from the original of the record where that
    /// would no longer work. The record keeps the original.
    fn goes_back_to(
        &self,
        _pc: &Pc,
        _live: &Self::State,
        record: &Record<Self::State>,
    ) -> Result<(Self::State, Option<String>)> {
        Ok((record.original.clone(), None))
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
            let mut first = Record::begin(live.clone());
            self.catch_up(pc, &live, &mut first);
            return Ok(first);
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

    /// Whether applying would replace an edit by someone else that `last` didn't ask for, the
    /// setting that nix-win applied before. With `found`, only what they wrote since the PC read
    /// like that.
    fn is_foreign(
        &self,
        last: Option<&Self>,
        found: Option<&Self::State>,
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> bool {
        let last = last.map(|last| last.parts(live, record));
        let is_new = |part: &Part| {
            found.is_none_or(|found| {
                let mut before = live.clone();
                self.copy_parts(found, &mut before, std::slice::from_ref(&part.place));
                before != *live || !self.is_same_version(found, live)
            })
        };
        let was_asked = |part: &Part| {
            let mut last = last.iter().flatten();
            last.any(|last| last.place == part.place && last.is_wanted == Some(true))
        };
        let mut parts = self.parts(live, record).into_iter();
        parts.any(|part| {
            part.is_edited && part.is_wanted == Some(false) && is_new(&part) && !was_asked(&part)
        })
    }

    /// Whether applying sets something again that nix-win had set: it is an edit, or what was there
    /// before nix-win is back.
    fn sets_again(&self, live: &Self::State, record: &Record<Self::State>) -> bool {
        let is_as = |state: &Self::State, part: &Part| {
            let mut with_it = live.clone();
            self.copy_parts(state, &mut with_it, std::slice::from_ref(&part.place));
            with_it == *live
        };
        if !self.has_more_than_folders(record) {
            return false;
        }
        let parts = self.parts(live, record).into_iter();
        let mut unwanted = parts.filter(|part| part.is_ours && part.is_wanted == Some(false));
        unwanted.any(|part| {
            part.is_edited || is_as(&record.original, &part) && !is_as(&record.applied, &part)
        })
    }

    /// What `undo` leaves, since it is no longer as nix-win left it.
    fn changed_by_hand(&self, live: &Self::State, record: &Record<Self::State>) -> Option<String> {
        let parts = self.parts(live, record).into_iter();
        let changed = parts.filter(|part| part.undo == Undo::ChangedByHand);
        let names: Vec<String> = changed.map(|part| part.name).collect();
        match names.as_slice() {
            [] => None,
            [name] => Some(left_as_it_is(name)),
            names => Some(format!(
                "{} are no longer as nix-win left them, so they stay as they are",
                names.join(" and ")
            )),
        }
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
        let prepared = (|| {
            self.validate()?;
            self.check_record(record)?;
            let live = self.read(pc)?;
            // Of what came since `found` the record knows nothing, and a run that is killed now
            // would forget it. So it stays, also where nix-win had nothing.
            let mut begun = record.clone();
            begun.open();
            if found.is_some() && self.is_foreign(None, found, &live, &begun) {
                bail!("someone else changed it while this ran, so it stays as it is");
            }
            self.check_replaces(&live, record)?;
            self.check_ready(pc)?;
            let dropped = match self.drops_last() {
                true => Outcome::default(),
                false => self.put_back_dropped(pc, &live, record)?,
            };
            let live = if dropped.changed {
                self.read(pc)?
            } else {
                live
            };
            Ok((live, dropped))
        })();
        // An error that says that nothing was written leaves no doubt about that.
        let (live, mut dropped) = prepared.inspect_err(|_| record.close())?;
        let mut outcome = match self.keep(&live, record) {
            Some(outcome) => outcome,
            None => {
                let mut outcome = self.write_recorded(pc, &live, record)?;
                outcome.notes.extend(self.remark(&live));
                if self.drops_last() {
                    dropped = self.put_back_dropped(pc, &self.read(pc)?, record)?;
                }
                outcome
            }
        };
        outcome.changed |= dropped.changed;
        outcome.changed_by_hand = dropped.changed_by_hand;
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

    /// From now on the edits that this setting newly asks for are nix-win's, so that an undo puts
    /// back what was there before nix-win.
    fn take_over(&self, live: &Self::State, record: &mut Record<Self::State>) {
        let mut parts = self.parts(live, record);
        parts.retain(|part| part.is_edited && part.is_wanted == Some(true));
        if parts.is_empty() || matches!(self.compare(live), Comparison::NotHere(_)) {
            return;
        }
        // What nix-win left can be as wanted too. The rest, such as a hotkey, is then the user's.
        let left = self.parts(&record.applied, record);
        parts.retain(|part| {
            let mut left = left.iter().filter(|left| left.place == part.place);
            left.all(|left| left.is_wanted == Some(false))
        });
        let taken: Vec<String> = parts.into_iter().map(|part| part.place).collect();
        if !taken.is_empty() {
            self.copy_parts(live, &mut record.applied, &taken);
        }
    }

    /// What an apply does to a PC that is as wanted: it only updates the record.
    fn keep(&self, live: &Self::State, record: &mut Record<Self::State>) -> Option<Outcome> {
        self.take_over(live, record);
        let dropped = self.dropped(live, record);
        if dropped.iter().any(|part| part.undo == Undo::PutBack) {
            return None;
        }
        let mut outcome = self.nothing_to_apply(live)?;
        if !dropped.is_empty() {
            let only = self.record_of(&dropped, live, record);
            outcome.changed_by_hand = self.changed_by_hand(live, &only);
            self.forget(&dropped, live, record);
        }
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
    fn tells_each_part(&self) -> bool {
        false
    }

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
        // An apply does nothing to what isn't here, also when it comes before the write.
        let was_here = !matches!(self.compare(&record.applied), Comparison::NotHere(_));
        if !record.in_doubt() || !(was_here || record.is_unclear()) {
            record.close();
            return;
        }
        let left = self.after_lost_apply(&record.applied, live);
        if left != record.applied {
            record.set(self.merge(record, &record.applied, &left));
        }
        // An earlier setting may have asked for a part that this one can't tell of.
        if left == *live || (self.tells_each_part() && !record.is_unclear()) {
            record.settled();
        }
    }

    fn undo(&self, pc: &Pc, record: &mut Record<Self::State>) -> Result<Outcome> {
        self.validate()?;
        self.check_record(record)?;
        let live = self.read(pc)?;
        self.catch_up(pc, &live, record);
        let (original, note) = self.goes_back_to(pc, &live, record)?;
        let mut goal = record.clone();
        goal.original = original;
        if let Some(outcome) = self.nothing_to_undo(&live, &goal) {
            return Ok(outcome);
        }
        let left = self.changed_by_hand(&live, &goal);
        let begun = record.clone();
        let done = self.put_back(pc, &live, &goal);
        let written = self.write_down(pc, record, &live);
        if written.is_err() && begun.is_undoing() {
            // As after a kill: `settle` then knows that it was an undo.
            *record = begun;
        }
        let mut outcome = done?;
        outcome.changed &= written?;
        outcome.notes.extend(note);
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
            /// original in place of it. Where nix-win has nothing, it is the original.
            pub fn adopt(&self, found: &Value, record: &mut Record, at: &[String]) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    let mut typed = record.typed()?;
                    let found = state::<$kind>(found)?;
                    if !k.has_more_than_folders(&typed) {
                        k.copy_parts(&found, &mut typed.original, at);
                    }
                    k.copy_parts(&found, &mut typed.applied, at);
                    *record = typed.to_json()?;
                    Ok(())
                })+ }
            }

            /// What an apply puts back or leaves, since nix-win has it and this setting no longer
            /// asks for it.
            pub fn dropped(&self, live: &Value, record: &Record) -> Result<Vec<Part>> {
                match self { $(Self::$variant(k) => {
                    Ok(k.dropped(&state::<$kind>(live)?, &record.typed()?))
                })+ }
            }

            pub fn validate(&self) -> Result<()> {
                match self { $(Self::$variant(k) => k.validate(),)+ }
            }

            pub fn check_replaces(&self, live: &Value, record: &Record) -> Result<()> {
                match self { $(Self::$variant(k) => {
                    k.check_replaces(&state::<$kind>(live)?, &record.typed()?)
                })+ }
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

            /// An error that names what this needs, when that isn't there. `apply` then changes
            /// nothing, so ask it before anything that tells of a change.
            pub fn check_ready(&self, pc: &Pc) -> Result<()> {
                match self { $(Self::$variant(k) => k.check_ready(pc),)+ }
            }

            /// Whether applying this would replace what someone else left there since `last`, the
            /// setting of the same target that nix-win applied before it. With `found`, only what
            /// they wrote since `read` gave that. Ask it of a record that was settled.
            pub fn is_foreign(
                &self,
                last: &Setting,
                found: Option<&Value>,
                live: &Value,
                record: &Record,
            ) -> Result<bool> {
                match (self, last) {
                    $((Self::$variant(k), Self::$variant(last)) => {
                        let found = found.map(state::<$kind>).transpose()?;
                        let live = state::<$kind>(live)?;
                        Ok(k.is_foreign(Some(last), found.as_ref(), &live, &record.typed()?))
                    })+
                    _ => bail!("{} isn't {}", self.target(), last.target()),
                }
            }

            /// Whether Explorer still has to restart for an earlier apply.
            pub fn restart_due(&self, record: &Record) -> Result<bool> {
                match self { $(Self::$variant(k) => Ok(k.restart_due(&record.typed()?.applied)),)+ }
            }

            /// Whether applying this would set again what nix-win had set and what isn't so any
            /// more, by whomever.
            pub fn sets_again(&self, live: &Value, record: &Record) -> Result<bool> {
                match self { $(Self::$variant(k) => {
                    Ok(k.sets_again(&state::<$kind>(live)?, &record.typed()?))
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
    /// A removed Store app is also taken from new users, and the taskbar needs its policy. A shortcut
    /// of the Start menu goes where Windows has that.
    pub fn parts(mut self, pc: &Pc) -> Result<Vec<Setting>> {
        if let Setting::Shortcut(shortcut) = &mut self
            && let Some(path) = pc.in_the_start_menu(&shortcut.path)
        {
            shortcut.path = path;
        }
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

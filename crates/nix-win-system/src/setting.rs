use std::fmt::Debug;

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Pc;
use crate::app::{DeprovisionApp, RemoveApp};
use crate::environment::{MachinePathEntry, MachineVariable};
use crate::feature::OptionalFeature;
use crate::file_manager::FileManager;
use crate::hibernate::Hibernate;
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
    /// The PC has the original already.
    Nothing,
    PutBack,
    /// The PC has neither the original nor what nix-win applied. It stays as it is.
    ChangedByHand,
    /// There is no way back, for the reason given.
    Impossible(String),
}

impl Undo {
    /// For a state that is one whole.
    pub(crate) fn of<T: PartialEq>(live: &T, original: &T, applied: &T) -> Self {
        if live == original {
            Self::Nothing
        } else if live == applied {
            Self::PutBack
        } else {
            Self::ChangedByHand
        }
    }

    /// For a setting of several parts, which stays whole when one of them was changed by hand.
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
    type State: Serialize + DeserializeOwned + PartialEq + Debug;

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

    fn compare(&self, live: &Self::State) -> Comparison;

    /// Something to report that doesn't keep the setting from being applied.
    fn remark(&self, _live: &Self::State) -> Option<String> {
        None
    }

    fn write(&self, pc: &Pc, live: &Self::State) -> Result<Outcome>;

    fn plan_undo(&self, live: &Self::State, original: &Self::State, applied: &Self::State) -> Undo {
        Undo::of(live, original, applied)
    }

    /// Put back the original where `live` still has what nix-win applied.
    fn put_back(
        &self,
        pc: &Pc,
        live: &Self::State,
        original: &Self::State,
        applied: &Self::State,
    ) -> Result<Outcome>;

    fn apply(&self, pc: &Pc) -> Result<Outcome> {
        self.validate()?;
        let live = self.read(pc)?;
        if let Some(outcome) = self.nothing_to_apply(&live) {
            return Ok(outcome);
        }
        let mut outcome = self.write(pc, &live)?;
        outcome.notes.extend(self.remark(&live));
        Ok(outcome)
    }

    /// The outcome of an apply that changes nothing.
    fn nothing_to_apply(&self, live: &Self::State) -> Option<Outcome> {
        let mut outcome = match self.compare(live) {
            Comparison::Same => Outcome::default(),
            Comparison::NotHere(why) => Outcome::note(why),
            Comparison::Differs(_) | Comparison::Runs(_) => return None,
        };
        outcome.notes.extend(self.remark(live));
        Some(outcome)
    }

    fn undo(&self, pc: &Pc, original: &Self::State, applied: &Self::State) -> Result<Outcome> {
        self.validate()?;
        self.check_state(original)?;
        self.check_state(applied)?;
        let live = self.read(pc)?;
        match self.nothing_to_undo(&self.plan_undo(&live, original, applied)) {
            Some(outcome) => Ok(outcome),
            None => self.put_back(pc, &live, original, applied),
        }
    }

    /// The outcome of an undo that changes nothing.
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

            /// What the PC has now, to record before the first `apply`.
            pub fn read(&self, pc: &Pc) -> Result<Value> {
                match self { $(Self::$variant(k) => Ok(serde_json::to_value(k.read(pc)?)?),)+ }
            }

            /// Whether `undo` can use a recorded state: it is complete, and of this target.
            pub fn check_state(&self, recorded: &Value) -> Result<()> {
                match self { $(Self::$variant(k) => k.check_state(&state::<$kind>(recorded)?),)+ }
            }

            pub fn compare(&self, live: &Value) -> Result<Comparison> {
                match self { $(Self::$variant(k) => Ok(k.compare(&state::<$kind>(live)?)),)+ }
            }

            /// Something to report about what `read` gave, whatever `compare` says.
            pub fn remark(&self, live: &Value) -> Result<Option<String>> {
                match self { $(Self::$variant(k) => Ok(k.remark(&state::<$kind>(live)?)),)+ }
            }

            /// Makes the PC match. Changes nothing when it does already.
            pub fn apply(&self, pc: &Pc) -> Result<Outcome> {
                match self { $(Self::$variant(k) => k.apply(pc),)+ }
            }

            /// What `undo` would do to a PC of which `read` gives `live`.
            pub fn plan_undo(
                &self, live: &Value, original: &Value, applied: &Value,
            ) -> Result<Undo> {
                match self { $(Self::$variant(k) => Ok(k.plan_undo(
                    &state::<$kind>(live)?,
                    &state::<$kind>(original)?,
                    &state::<$kind>(applied)?,
                )),)+ }
            }

            /// Puts back what `read` gave before the first `apply`, when the PC still has what
            /// `read` gave after the last one. Anything else was changed by hand and stays.
            pub fn undo(&self, pc: &Pc, original: &Value, applied: &Value) -> Result<Outcome> {
                match self { $(Self::$variant(k) => k.undo(
                    pc,
                    &state::<$kind>(original)?,
                    &state::<$kind>(applied)?,
                ),)+ }
            }

            pub(crate) fn nothing_to_apply(&self, live: &Value) -> Result<Option<Outcome>> {
                match self {
                    $(Self::$variant(k) => Ok(k.nothing_to_apply(&state::<$kind>(live)?)),)+
                }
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
    Startup(Startup),
    FileManager(FileManager),
    Shortcut(Shortcut),
    Taskbar(Taskbar),
    ActivationScript(ActivationScript),
}

impl Setting {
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

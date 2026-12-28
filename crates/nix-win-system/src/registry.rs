mod live;
mod value;

use std::fmt;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub use live::LiveRegistry;
pub(crate) use value::wide_bytes;
pub use value::{Data, RawValue};

use crate::Pc;
use crate::record::{Placed, Record};
use crate::setting::{Comparison, Kind, Outcome, Undo, registry_place};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Hive {
    CurrentUser,
    LocalMachine,
}

/// A registry key below HKCU or HKLM, in the 64-bit view: 32-bit programs' own copy is named by
/// its `WOW6432Node` path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Key {
    pub hive: Hive,
    pub path: String,
}

const PREFIXES: [(&str, Hive); 4] = [
    ("HKCU\\", Hive::CurrentUser),
    ("HKLM\\", Hive::LocalMachine),
    ("HKEY_CURRENT_USER\\", Hive::CurrentUser),
    ("HKEY_LOCAL_MACHINE\\", Hive::LocalMachine),
];

impl Key {
    pub fn parse(text: &str) -> Result<Self> {
        let Some((hive, path)) = PREFIXES.iter().find_map(|(prefix, hive)| {
            let head = text.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| (*hive, &text[prefix.len()..]))
        }) else {
            bail!("a registry key starts with HKCU\\ or HKLM\\: {text:?}");
        };
        let path = path.trim_end_matches('\\');
        if path
            .split('\\')
            .any(|part| part.is_empty() || part.chars().any(char::is_control))
        {
            bail!("not a registry key: {text:?}");
        }
        Ok(Self {
            hive,
            path: path.to_string(),
        })
    }

    /// The key and the keys above it, the topmost first.
    pub fn chain(&self) -> Vec<Key> {
        let ends = self.path.match_indices('\\').map(|(at, _)| at);
        ends.chain([self.path.len()])
            .map(|end| Key {
                hive: self.hive,
                path: self.path[..end].to_string(),
            })
            .collect()
    }

    pub fn below(&self, name: &str) -> Key {
        Key {
            hive: self.hive,
            path: format!("{}\\{name}", self.path),
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.hive == other.hive && self.path.to_lowercase() == other.path.to_lowercase()
    }
}

impl Eq for Key {}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hive = match self.hive {
            Hive::CurrentUser => "HKCU",
            Hive::LocalMachine => "HKLM",
        };
        write!(f, "{hive}\\{}", self.path)
    }
}

impl TryFrom<String> for Key {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        Self::parse(&text)
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.to_string()
    }
}

/// The values and the names of the subkeys of one key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub values: Vec<(String, RawValue)>,
    pub keys: Vec<String>,
}

pub trait Registry: Send + Sync {
    fn get(&self, key: &Key, name: &str) -> Result<Option<RawValue>>;
    /// Write a value, making the key and those above it where they are missing.
    fn set(&self, key: &Key, name: &str, value: &RawValue) -> Result<()>;
    /// Delete a value. One that isn't there is fine.
    fn delete_value(&self, key: &Key, name: &str) -> Result<()>;
    fn key_exists(&self, key: &Key) -> Result<bool>;
    /// Delete a key without values and subkeys. Any other stays.
    fn delete_key_if_empty(&self, key: &Key) -> Result<()>;
    /// `None` for a key that isn't there.
    fn list(&self, key: &Key) -> Result<Option<Listing>>;
    /// Whether `set` would refuse this key, such as one that a link leads elsewhere.
    fn check_write(&self, key: &Key) -> Result<()>;
}

/// A registry value as it was found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ValueState {
    #[serde(with = "crate::found")]
    pub value: Option<RawValue>,
    /// The keys that weren't there either, the topmost first. Undoing removes them again once
    /// they are empty.
    pub missing_keys: Vec<Key>,
}

impl ValueState {
    fn inherit_missing_keys(&mut self, key: &Key, earlier: &ValueState) {
        for candidate in key.chain() {
            if earlier.missing_keys.contains(&candidate) && !self.missing_keys.contains(&candidate)
            {
                self.missing_keys.push(candidate);
            }
        }
        self.missing_keys.sort_by_key(|key| key.path.len());
    }

    pub(crate) fn read(registry: &dyn Registry, key: &Key, name: &str) -> Result<Self> {
        let value = registry.get(key, name)?;
        let mut missing_keys = Vec::new();
        if value.is_none() {
            for candidate in key.chain() {
                if !missing_keys.is_empty() || !registry.key_exists(&candidate)? {
                    missing_keys.push(candidate);
                }
            }
        }
        Ok(Self {
            value,
            missing_keys,
        })
    }

    /// Whether a program that reads it finds this value.
    pub(crate) fn is(&self, value: Option<&RawValue>) -> bool {
        match (&self.value, value) {
            (Some(live), Some(value)) => live.reads_as(value),
            (live, value) => live.is_none() && value.is_none(),
        }
    }

    /// What a lost apply left, on a PC that has this now. A value that is neither what was there
    /// nor what it wrote is an edit of what it wrote.
    pub(crate) fn after_lost_write(&self, applied: &Self, wanted: Option<RawValue>) -> Self {
        let is_untouched = self.value == applied.value;
        Self {
            value: if is_untouched {
                self.value.clone()
            } else {
                wanted
            },
            missing_keys: self.missing_keys.clone(),
        }
    }

    /// Whether nix-win has the value, or may have it. The keys around it don't count.
    pub(crate) fn is_ours(record: &Record<Self>) -> bool {
        record.part(|state| state.value.clone()).is_ours()
    }

    pub(crate) fn plan_undo(&self, record: &Record<Self>) -> Undo {
        let (original, applied) = (&record.original, &record.applied);
        let ours = original != applied;
        let reads_as = |other: &Self| self.is(other.value.as_ref());
        if self == original || (self.value.is_some() && self.value == original.value) {
            Undo::Nothing
        } else if ours && (self.value == original.value || reads_as(applied)) {
            // With no value in either, there are still the empty keys that nix-win made.
            Undo::PutBack
        } else if reads_as(original) || !Self::is_ours(record) {
            Undo::Nothing
        } else {
            Undo::ChangedByHand
        }
    }

    pub(crate) fn check(&self, key: &Key) -> Result<()> {
        let chain = key.chain();
        match self.missing_keys.iter().find(|key| !chain.contains(key)) {
            Some(other) => bail!("{other} has nothing to do with {key}"),
            None => Ok(()),
        }
    }

    pub(crate) fn put_back(&self, registry: &dyn Registry, key: &Key, name: &str) -> Result<()> {
        match &self.value {
            Some(value) => registry.set(key, name, value)?,
            None => registry.delete_value(key, name)?,
        }
        for made in self.missing_keys.iter().rev() {
            registry.delete_key_if_empty(made)?;
        }
        Ok(())
    }
}

impl Placed for ValueState {
    type Place = Key;

    fn same(&self, other: &Self) -> bool {
        self.value == other.value
    }

    fn missing(&mut self) -> &mut Vec<Key> {
        &mut self.missing_keys
    }
}

/// A wanted registry value. An empty `name` is the key's default value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryValue {
    pub key: Key,
    pub name: String,
    pub value: Data,
}

impl RegistryValue {
    pub fn new(key: &str, name: &str, value: Data) -> Result<Self> {
        Ok(Self {
            key: Key::parse(key)?,
            name: name.to_string(),
            value,
        })
    }

    fn label(&self) -> String {
        let name = if self.name.is_empty() {
            "(default)"
        } else {
            &self.name
        };
        format!("{}\\{name}", self.key)
    }

    pub(crate) fn inherit_missing_keys(
        &self,
        record: &mut Record<ValueState>,
        earlier: &Record<ValueState>,
    ) {
        let first = &mut record.original;
        first.inherit_missing_keys(&self.key, &earlier.original);
    }
}

pub(crate) fn shown(value: Option<&RawValue>) -> String {
    value.map_or_else(|| "absent".to_string(), RawValue::to_string)
}

pub(crate) fn is_policy(key: &Key) -> bool {
    let path = format!("{}\\", key.path.to_lowercase());
    path.starts_with("software\\policies\\")
        || path.starts_with("software\\microsoft\\windows\\currentversion\\policies\\")
}

/// Whether `nova-nix pc` can apply the value. It takes HKCU only, and there neither policies, the
/// user's variables, `UserChoice` keys, binary data nor "absent". The rest is ours.
pub fn nova_nix_takes(wanted: &RegistryValue) -> bool {
    let path = wanted.key.path.to_lowercase();
    let mut parts = path.split('\\');
    wanted.key.hive == Hive::CurrentUser
        && !is_policy(&wanted.key)
        && parts.next() != Some("environment")
        && !parts.any(|part| part.starts_with("userchoice"))
        && !matches!(wanted.value, Data::Absent | Data::Binary(_))
}

/// Whether Explorer reads the values of a key only when it starts, so that a change shows after a
/// restart of Explorer.
pub fn explorer_reads_at_start(key: &Key) -> bool {
    const KEYS: [&str; 3] = [
        "software\\classes\\clsid\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}",
        "software\\microsoft\\windows\\currentversion\\explorer\\advanced",
        "software\\policies\\microsoft\\windows\\explorer",
    ];
    let path = format!("{}\\", key.path.to_lowercase());
    KEYS.iter().any(|k| path.starts_with(&format!("{k}\\")))
}

impl Kind for RegistryValue {
    type State = ValueState;

    fn target(&self) -> String {
        self.label()
    }

    fn key(&self) -> String {
        registry_place(&self.key, &self.name)
    }

    fn validate(&self) -> Result<()> {
        if self.name.contains('\0') {
            bail!("a registry value's name can't hold a NUL: {:?}", self.name);
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        self.key.hive == Hive::LocalMachine || is_policy(&self.key)
    }

    fn read(&self, pc: &Pc) -> Result<ValueState> {
        ValueState::read(&*pc.registry, &self.key, &self.name)
    }

    fn check_state(&self, recorded: &ValueState) -> Result<()> {
        recorded.check(&self.key)
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        pc.registry.check_write(&self.key)
    }

    fn merge(
        &self,
        record: &Record<ValueState>,
        before: &ValueState,
        after: &ValueState,
    ) -> (ValueState, ValueState) {
        record.merged_placed(before, after)
    }

    fn compare(&self, live: &ValueState) -> Comparison {
        let wanted = self.value.to_raw();
        if live.is(wanted.as_ref()) {
            return Comparison::Same;
        }
        Comparison::Differs(format!(
            "{}: {} -> {}",
            self.label(),
            shown(live.value.as_ref()),
            shown(wanted.as_ref())
        ))
    }

    fn write(&self, pc: &Pc, _: &ValueState) -> Result<Outcome> {
        match self.value.to_raw() {
            Some(value) => pc.registry.set(&self.key, &self.name, &value)?,
            None => pc.registry.delete_value(&self.key, &self.name)?,
        }
        Ok(self.done())
    }

    fn has_more_than_folders(&self, record: &Record<ValueState>) -> bool {
        ValueState::is_ours(record)
    }

    fn plan_undo(&self, live: &ValueState, record: &Record<ValueState>) -> Undo {
        live.plan_undo(record)
    }

    fn put_back(&self, pc: &Pc, _: &ValueState, record: &Record<ValueState>) -> Result<Outcome> {
        let original = &record.original;
        original.put_back(&*pc.registry, &self.key, &self.name)?;
        Ok(self.done())
    }
}

impl RegistryValue {
    fn done(&self) -> Outcome {
        Outcome {
            restart_explorer: explorer_reads_at_start(&self.key),
            ..Outcome::changed()
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

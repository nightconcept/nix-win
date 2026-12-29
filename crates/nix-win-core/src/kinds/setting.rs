use std::path::Path;

use anyhow::{Result, bail};
use nix_win_system::{Setting, nova_nix_takes};
use serde_json::{Value, json};

use super::{Applier, Own, Prepare};
use crate::plan::Entry;

/// The kinds whose `value` in a plan is that of a [`Setting`].
pub const KINDS: &[&str] = &[
    "activationScript",
    "fileManager",
    "hibernate",
    "machinePathEntry",
    "machineVariable",
    "optionalFeature",
    "registry",
    "removeApp",
    "scheduledTask",
    "service",
    "shortcut",
    "startup",
    "taskbar",
];

pub struct SettingApplier(pub &'static str);

impl SettingApplier {
    fn setting(&self, entry: &Entry) -> Result<Setting> {
        let setting = json!({ "kind": self.0, "value": entry.value });
        Ok(serde_json::from_value(setting)?)
    }
}

impl Applier for SettingApplier {
    fn kind(&self) -> &'static str {
        self.0
    }

    fn prepare(&self, mut entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
        let setting = self.setting(&entry)?;
        setting.validate()?;
        // The entry knows more of a setting with a part that needs one, such as the taskbar.
        entry.needs_admin |= setting.needs_admin();
        entry.value = serde_json::to_value(&setting)?["value"].take();
        Ok(vec![entry])
    }

    fn target(&self, entry: &Entry) -> Result<String> {
        Ok(self.setting(entry)?.target())
    }

    fn pc_change(&self, entry: &Entry, _: &Path) -> Result<Option<Value>> {
        let Setting::Registry(wanted) = self.setting(entry)? else {
            return Ok(None);
        };
        if !nova_nix_takes(&wanted) {
            return Ok(None);
        }
        let data = Value::from(wanted.value);
        Ok(Some(json!({
            "kind": "registry",
            "key": wanted.key.to_string(),
            "name": wanted.name,
            "type": data["type"],
            "value": data["value"],
        })))
    }

    fn own(&self, entry: &Entry, _: &Path) -> Result<Own> {
        match self.pc_change(entry, Path::new(""))? {
            Some(_) => bail!("nova-nix applies {}", self.target(entry)?),
            None => Ok(Own::Setting(self.setting(entry)?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Level;

    fn prepared(kind: &'static str, value: Value) -> Result<Entry> {
        let entry = Entry {
            kind: kind.into(),
            level: Level::System,
            option: "o".into(),
            needs_admin: false,
            value,
        };
        let mut entries = SettingApplier(kind).prepare(entry, &mut Prepare::default())?;
        Ok(entries.remove(0))
    }

    fn registry(key: &str, value: Value) -> (Option<Value>, bool) {
        let value = json!({ "key": key, "name": "V", "value": value });
        let entry = prepared("registry", value).unwrap();
        let change = SettingApplier("registry").pc_change(&entry, Path::new(""));
        (change.unwrap(), entry.needs_admin)
    }

    #[test]
    fn the_users_own_values_go_to_nova_nix_in_its_form() {
        for (value, kind, data) in [
            (json!(1), "dword", json!(1)),
            (json!(true), "dword", json!(1)),
            (json!(-1), "dword", json!(u32::MAX)),
            (json!("x"), "string", json!("x")),
            (json!(["a"]), "multiString", json!(["a"])),
            (json!({ "type": "qword", "value": 5 }), "qword", json!(5)),
        ] {
            let (change, admin) = registry("HKCU\\Software\\X", value);
            let expected = json!({
                "kind": "registry", "key": "HKCU\\Software\\X", "name": "V",
                "type": kind, "value": data,
            });
            assert_eq!((change, admin), (Some(expected), false));
        }
    }

    #[test]
    fn what_nova_nix_refuses_is_ours() {
        let absent = json!({ "type": "absent" });
        let binary = json!({ "type": "binary", "value": "00ff" });
        for (key, value, admin) in [
            ("HKLM\\SOFTWARE\\X", json!(1), true),
            ("HKCU\\Software\\Policies\\X", json!(1), true),
            ("HKCU\\Software\\X", absent, false),
            ("HKCU\\Software\\X", binary, false),
        ] {
            assert_eq!(registry(key, value), (None, admin), "{key}");
        }
    }

    // The taskbar itself needs none, but its policies do.
    #[test]
    fn an_entry_that_needs_an_administrator_keeps_that() {
        for needs_admin in [false, true] {
            let entry = Entry {
                kind: "taskbar".into(),
                level: Level::System,
                option: "taskbar.pins".into(),
                needs_admin,
                value: json!({ "pins": ["MSEdge"] }),
            };
            let entries = SettingApplier("taskbar").prepare(entry, &mut Prepare::default());
            assert_eq!(entries.unwrap()[0].needs_admin, needs_admin);
        }
    }

    #[test]
    fn a_value_that_cant_be_a_setting_stops_the_build() {
        for (kind, value, says) in [
            (
                "registry",
                json!({ "key": "HKLM\\X", "name": "V", "value": null }),
                "absent",
            ),
            (
                "registry",
                json!({ "key": "X", "name": "V", "value": 1 }),
                "HKCU",
            ),
            (
                "service",
                json!({ "name": "a", "startupType": "never" }),
                "never",
            ),
            (
                "machineVariable",
                json!({ "name": "a=b", "value": "" }),
                "a=b",
            ),
        ] {
            let error = format!("{:#}", prepared(kind, value).unwrap_err());
            assert!(error.contains(says), "{kind}: {error}");
        }
    }
}

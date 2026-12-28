use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use nix_win_system::{Data, Key, Pc, RegistryValue, Setting, file_place, registry_place};
use serde_json::{Value, json};

use crate::kinds::{Appliers, Own};
use crate::plan::{Plan, User};

/// A setting that win-rebuild applies itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Want {
    pub option: String,
    pub setting: Setting,
}

/// What a plan asks of this PC.
#[derive(Debug)]
pub struct Wanted {
    /// The `plan.json`.
    pub path: PathBuf,
    pub user: Option<User>,
    /// How many things nova-nix applies.
    pub by_nova_nix: usize,
    /// The registry values among them, the user's variables too.
    pub user_registry: Vec<RegistryValue>,
    /// The places of everything that nova-nix applies.
    pub user_places: Vec<String>,
    /// In the order to apply them.
    pub settings: Vec<Want>,
    pub not_applied: Vec<String>,
}

/// The key of the user's variables.
pub const USER_ENVIRONMENT: &str = "HKCU\\Environment";

pub fn is_environment(key: &Key) -> bool {
    key.to_string().eq_ignore_ascii_case(USER_ENVIRONMENT)
}

/// The registry values of the part of a plan that nova-nix applies, the user's variables too.
pub fn user_registry(pc_part: &Value) -> Vec<RegistryValue> {
    let changes = pc_part["changes"].as_array().into_iter().flatten();
    changes
        .filter_map(|change| {
            let (key, kind) = match change["kind"].as_str()? {
                "registry" => (change["key"].as_str()?, change["type"].clone()),
                "variable" if change["expand"] == true => (USER_ENVIRONMENT, json!("expandString")),
                "variable" => (USER_ENVIRONMENT, json!("string")),
                _ => return None,
            };
            let data = json!({ "type": kind, "value": change["value"] });
            let data = Data::try_from(data).ok()?;
            RegistryValue::new(key, change["name"].as_str()?, data).ok()
        })
        .collect()
}

// Paths of files are below the user's folder.
fn user_places(pc_part: &Value, home: &Path) -> Vec<String> {
    let environment = |name: &str| registry_place(USER_ENVIRONMENT, name);
    let changes = pc_part["changes"].as_array().into_iter().flatten();
    changes
        .filter_map(|change| {
            let text = |field: &str| change[field].as_str();
            match change["kind"].as_str()? {
                "registry" => Some(registry_place(text("key")?, text("name")?)),
                "variable" => Some(environment(text("name")?)),
                "pathEntry" => Some(environment("Path")),
                "file" => Some(file_place(&home.join(text("path")?))),
                _ => None,
            }
        })
        .collect()
}

// Two settings of different kinds can write one thing, and then neither knows what the other did.
fn check_places(settings: &[Want], user_places: &[String]) -> Result<()> {
    let own = settings.iter().map(|want| {
        let option = want.option.as_str();
        (option, want.setting.places())
    });
    let all = std::iter::once(("what nova-nix applies", user_places.to_vec())).chain(own);
    let mut seen: BTreeMap<String, &str> = BTreeMap::new();
    for (option, places) in all {
        for place in places {
            match seen.get(&place) {
                Some(first) if *first != option => bail!(
                    "{first} and {option} both set {}",
                    place.replace("\\\\", "\\")
                ),
                _ => drop(seen.insert(place, option)),
            }
        }
    }
    Ok(())
}

impl Wanted {
    pub fn read(path: &Path, appliers: &Appliers, pc: &Pc) -> Result<Self> {
        let plan = Plan::read(path)?;
        let dir = path.parent().context("the plan has no folder")?;
        let mut settings: Vec<Want> = Vec::new();
        let mut not_applied = Vec::new();
        for entry in plan.own_part(appliers, dir)? {
            let own = appliers.get(&entry.kind)?.own(entry, dir);
            let setting = match own.with_context(|| entry.option.clone())? {
                Own::Setting(setting) => setting,
                Own::NotApplied(text) => {
                    not_applied.push(format!("{text} ({})", entry.option));
                    continue;
                }
                Own::App => continue,
            };
            for setting in setting.parts(pc)? {
                let key = setting.key();
                match settings.iter().find(|want| want.setting.key() == key) {
                    Some(first) if first.setting == setting => {}
                    Some(first) => bail!(
                        "{} and {} both set {}",
                        first.option,
                        entry.option,
                        setting.target()
                    ),
                    None => settings.push(Want {
                        option: entry.option.clone(),
                        setting,
                    }),
                }
            }
        }
        let pc_part = plan.pc_part(appliers, dir)?;
        let home = plan.user.as_ref().map(|user| Path::new(&user.home));
        let user_places = user_places(&pc_part, home.unwrap_or(Path::new("")));
        check_places(&settings, &user_places)?;
        Ok(Self {
            path: path.to_path_buf(),
            by_nova_nix: pc_part["changes"].as_array().map_or(0, Vec::len),
            user_registry: user_registry(&pc_part),
            user_places,
            user: plan.user,
            settings,
            not_applied,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_thing_has_one_setting_whatever_its_kind() {
        let run = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
        let approved =
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
        let want = |kind: &str, value: Value| Want {
            option: format!("option {kind}"),
            setting: serde_json::from_value(json!({ "kind": kind, "value": value })).unwrap(),
        };
        let entry = |command: Option<&str>| match command {
            Some(command) => want("startup", json!({ "name": "App", "command": command })),
            None => want("startup", json!({ "name": "App", "enable": false })),
        };
        let raw = |key: &str, name: &str| {
            want(
                "registry",
                json!({ "key": key, "name": name, "value": { "type": "absent" } }),
            )
        };
        let link = json!({ "path": "C:\\m\\a.lnk", "link": { "target": "C:\\x.exe" } });
        let file = json!({ "path": "c:/m/A.LNK", "contents": "" });
        let folder = "HKCU\\Software\\Classes\\Folder\\shell\\open\\command";
        let manager = want("fileManager", json!({ "program": "C:\\arke.exe" }));
        for (settings, user, clash) in [
            (vec![raw(run, "App"), entry(Some("a.exe"))], None, true),
            (vec![raw(run, "App"), entry(None)], None, false),
            (vec![raw(approved, "app"), entry(None)], None, true),
            (vec![entry(Some("a.exe"))], Some((run, "app")), true),
            (vec![entry(None)], Some((run, "App")), false),
            (vec![want("shortcut", link), want("file", file)], None, true),
            (vec![manager, raw(folder, "")], None, true),
            (vec![raw("HKCU\\Environment", "Path")], Some(("", "")), true),
        ] {
            let change = match user {
                Some(("", "")) => json!({ "kind": "pathEntry", "entry": "C:\\x" }),
                Some((key, name)) => json!({ "kind": "registry", "key": key, "name": name }),
                None => json!({ "kind": "other" }),
            };
            let user = user_places(&json!({ "changes": [change] }), Path::new("C:\\u"));
            let checked = check_places(&settings, &user);
            assert_eq!(checked.is_err(), clash, "{settings:?} {user:?}");
        }
    }
}

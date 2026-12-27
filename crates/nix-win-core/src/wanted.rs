use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use nix_win_system::{Data, Pc, RegistryValue, Setting};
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
    /// The registry values among them.
    pub user_registry: Vec<RegistryValue>,
    /// In the order to apply them.
    pub settings: Vec<Want>,
    pub not_applied: Vec<String>,
}

/// The registry values of the part of a plan that nova-nix applies.
pub fn user_registry(pc_part: &Value) -> Vec<RegistryValue> {
    let changes = pc_part["changes"].as_array().into_iter().flatten();
    changes
        .filter(|change| change["kind"] == "registry")
        .filter_map(|change| {
            let data = json!({ "type": change["type"], "value": change["value"] });
            let data = Data::try_from(data).ok()?;
            RegistryValue::new(change["key"].as_str()?, change["name"].as_str()?, data).ok()
        })
        .collect()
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
        Ok(Self {
            path: path.to_path_buf(),
            by_nova_nix: pc_part["changes"].as_array().map_or(0, Vec::len),
            user_registry: user_registry(&pc_part),
            user: plan.user,
            settings,
            not_applied,
        })
    }
}

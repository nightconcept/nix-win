//! The plan: everything a config asks of this PC, as JSON on disk.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::fetch::move_into_place;
use crate::kinds::{Appliers, Prepare};

/// Raised by any change an older win-rebuild would read wrongly.
pub const PLAN_VERSION: u64 = 1;

const PLAN_FILE: &str = "plan.json";
const PC_DATA: &str = "pc.json";
const PC_FILE: &str = "pc.nix";
const PC_EXPRESSION: &str = "builtins.fromJSON (builtins.readFile ./pc.json)\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    System,
    Home,
}

/// One thing the PC is to have. What `value` holds is up to the kind's applier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Entry {
    pub kind: String,
    pub level: Level,
    pub option: String,
    pub needs_admin: bool,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub home: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: u64,
    pub user: Option<User>,
    pub entries: Vec<Entry>,
    /// What the config sets that isn't applied, for the user to read.
    pub notes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evaluated {
    #[serde(rename = "version")]
    _version: u64,
    user: Option<User>,
    entries: Vec<Entry>,
    notes: Vec<String>,
    errors: Vec<String>,
}

/// A plan and the contents of the files it copies, by their SHA-256.
#[derive(Debug)]
pub struct Built {
    pub plan: Plan,
    files: BTreeMap<String, Vec<u8>>,
}

fn check_version(value: &Value, made_by: &str) -> Result<()> {
    match value["version"].as_u64() {
        Some(PLAN_VERSION) => Ok(()),
        Some(other) => bail!(
            "{made_by} has the plan version {other}, and this win-rebuild reads version {PLAN_VERSION}. \
             Use the win-rebuild that belongs to your nix-win input"
        ),
        None => bail!("{made_by} has no plan version"),
    }
}

impl Built {
    /// Turn what the Nix modules gave into a plan. Everything wrong with it is reported at once.
    pub fn from_evaluation(value: Value, appliers: &Appliers) -> Result<Self> {
        check_version(&value, "the config's nix-win")?;
        let evaluated: Evaluated =
            serde_json::from_value(value).context("nix-win's modules gave a plan it can't read")?;

        let mut errors = evaluated.errors;
        let mut prepare = Prepare::new(evaluated.user.as_ref().map(|user| user.home.clone()));
        let mut entries: Vec<Entry> = Vec::new();
        let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
        for entry in evaluated.entries {
            let option = entry.option.clone();
            let prepared = appliers
                .get(&entry.kind)
                .and_then(|applier| Ok((applier, applier.prepare(entry, &mut prepare)?)));
            let (applier, prepared) = match prepared {
                Ok(prepared) => prepared,
                Err(e) => {
                    errors.push(format!("{option}: {e:#}"));
                    continue;
                }
            };
            for entry in prepared {
                let target = applier.target(&entry)?;
                match seen.get(&(entry.kind.clone(), target.to_lowercase())) {
                    Some(&first) if entries[first].value == entry.value => {}
                    Some(&first) => errors.push(format!(
                        "{} and {} both set {target}",
                        entries[first].option, entry.option
                    )),
                    None => {
                        seen.insert((entry.kind.clone(), target.to_lowercase()), entries.len());
                        entries.push(entry);
                    }
                }
            }
        }
        if !errors.is_empty() {
            bail!(
                "this config can't be applied:\n  - {}",
                errors.join("\n  - ")
            );
        }
        let mut notes = evaluated.notes;
        notes.extend(prepare.notes);
        Ok(Self {
            plan: Plan {
                version: PLAN_VERSION,
                user: evaluated.user,
                entries,
                notes,
            },
            files: prepare.files,
        })
    }

    /// Write the plan below `plans` in a folder named after what is in it.
    pub fn write(&self, plans: &Path, appliers: &Appliers) -> Result<PathBuf> {
        let text = format!("{}\n", serde_json::to_string_pretty(&self.plan)?);
        let hash = format!("{:x}", Sha256::digest(&text));
        let dir = plans.join(&hash[..32]);
        let path = dir.join(PLAN_FILE);
        if path.is_file() {
            return Ok(path);
        }
        std::fs::create_dir_all(plans)
            .with_context(|| format!("failed to make {}", plans.display()))?;
        let staging = tempfile::Builder::new()
            .prefix(".partial-")
            .tempdir_in(plans)
            .context("failed to make a folder in the cache")?;
        let at = staging.path();
        std::fs::create_dir(at.join("files"))?;
        for (hash, contents) in &self.files {
            std::fs::write(at.join("files").join(hash), contents)?;
        }
        let pc = self.plan.pc_part(appliers, &dir)?;
        std::fs::write(
            at.join(PC_DATA),
            format!("{}\n", serde_json::to_string_pretty(&pc)?),
        )?;
        std::fs::write(at.join(PC_FILE), PC_EXPRESSION)?;
        std::fs::write(at.join(PLAN_FILE), text)?;
        move_into_place(at, &dir)?;
        Ok(path)
    }
}

impl Plan {
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let value: Value = serde_json::from_str(&text)
            .with_context(|| format!("{} isn't JSON", path.display()))?;
        check_version(&value, &path.display().to_string())?;
        serde_json::from_value(value).with_context(|| format!("failed to read {}", path.display()))
    }

    /// The entries nova-nix applies, in its `pc-1` form. `dir` is where the plan's files are.
    pub fn pc_part(&self, appliers: &Appliers, dir: &Path) -> Result<Value> {
        let mut changes = Vec::new();
        for entry in &self.entries {
            changes.extend(appliers.get(&entry.kind)?.pc_change(entry, dir)?);
        }
        Ok(json!({ "form": "pc-1", "changes": changes }))
    }

    /// The entries win-rebuild applies itself.
    pub fn own_part(&self, appliers: &Appliers, dir: &Path) -> Result<Vec<&Entry>> {
        let mut own = Vec::new();
        for entry in &self.entries {
            if appliers.get(&entry.kind)?.pc_change(entry, dir)?.is_none() {
                own.push(entry);
            }
        }
        Ok(own)
    }
}

/// The file `nova-nix pc switch` takes, beside a plan.
pub fn pc_file(plan: &Path) -> PathBuf {
    plan.with_file_name(PC_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evaluated(entries: Value) -> Value {
        json!({
            "version": 1,
            "user": { "name": "u", "home": "C:/Users/u" },
            "entries": entries,
            "notes": ["left out"],
            "errors": [],
        })
    }

    fn entry(kind: &str, option: &str, value: Value) -> Value {
        json!({ "kind": kind, "level": "home", "option": option, "needsAdmin": false, "value": value })
    }

    fn text_file(option: &str, path: &str, text: &str) -> Value {
        entry(
            "file",
            option,
            json!({ "path": path, "contents": { "text": text } }),
        )
    }

    fn build(value: Value) -> Result<Built> {
        Built::from_evaluation(value, &Appliers::standard())
    }

    fn error(value: Value) -> String {
        build(value).unwrap_err().to_string()
    }

    #[test]
    fn a_plan_is_split_written_and_read_back() {
        let appliers = Appliers::standard();
        let built = build(evaluated(json!([
            text_file("a", ".config/a", "é\n"),
            text_file("b", "D:/b", "out"),
            entry("variable", "v", json!({ "name": "V", "value": "$HOME/x" })),
            entry("pathEntry", "p", json!({ "entry": "$HOME/bin" })),
            entry("package", "k", json!({ "name": "git" })),
        ])))
        .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let path = built.write(cache.path(), &appliers).unwrap();
        assert_eq!(built.write(cache.path(), &appliers).unwrap(), path);

        let plan = Plan::read(&path).unwrap();
        assert_eq!(plan, built.plan);
        assert_eq!(plan.notes, ["left out"]);
        let dir = path.parent().unwrap();
        let pc: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(PC_DATA)).unwrap()).unwrap();
        assert_eq!(
            pc,
            json!({ "form": "pc-1", "changes": [
                { "kind": "file", "path": ".config/a", "text": "é\n" },
                { "kind": "variable", "name": "V", "value": "C:/Users/u/x", "expand": false },
                { "kind": "pathEntry", "entry": "C:\\Users\\u\\bin" },
            ] })
        );
        let own = plan.own_part(&appliers, dir).unwrap();
        let kinds: Vec<_> = own.iter().map(|entry| entry.option.as_str()).collect();
        assert_eq!(kinds, ["b", "k"]);
        assert!(pc_file(&path).is_file());
    }

    #[test]
    fn an_unknown_version_is_refused() {
        let mut value = evaluated(json!([]));
        value["version"] = 2.into();
        assert!(error(value).contains("plan version 2"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.json");
        std::fs::write(&path, r#"{"version":9,"later":true}"#).unwrap();
        let err = Plan::read(&path).unwrap_err().to_string();
        assert!(
            err.contains("plan version 9") && err.contains("reads version 1"),
            "{err}"
        );
    }

    #[test]
    fn every_problem_is_reported_at_once() {
        let mut value = evaluated(json!([
            entry("service", "services.x", json!({})),
            entry("nonsense", "odd", json!({})),
            entry(
                "variable",
                "home.sessionVariables.PATH",
                json!({ "name": "PATH", "value": "x" })
            ),
        ]));
        value["errors"] = json!(["from nix"]);
        let text = error(value);
        for part in [
            "from nix",
            "services.x: not implemented yet",
            "odd: ",
            "sessionVariables.PATH: ",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
    }

    #[test]
    fn a_target_set_twice_names_both_options() {
        let text = error(evaluated(json!([
            text_file("one", ".a", "1"),
            text_file("two", "C:/Users/U/.A", "2"),
        ])));
        assert!(text.contains("one and two both set .A"), "{text}");
        let twice = json!([
            entry("pathEntry", "p", json!({ "entry": "C:/bin" })),
            entry("pathEntry", "q", json!({ "entry": "C:/bin" })),
        ]);
        assert_eq!(build(evaluated(twice)).unwrap().plan.entries.len(), 1);
    }
}

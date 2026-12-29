//! The plan: everything a config asks of this PC, as JSON on disk.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::fetch::move_into_place;
use crate::kinds::{Appliers, Prepare};
use crate::packages::Wanted;

/// Raised by any change an older win-rebuild would read wrongly.
pub const PLAN_VERSION: u64 = 1;

const PLAN_FILE: &str = "plan.json";
pub(crate) const PC_DATA: &str = "pc.json";
const PC_FILE: &str = "pc.nix";
const FILES: &str = "files";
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

/// Targets are compared in full, since a file outside the profile can be where a folder above it is.
fn files_inside_files(entries: &[Entry], home: Option<&str>) -> Vec<String> {
    let mut by_path = BTreeMap::new();
    for entry in entries.iter().filter(|entry| entry.kind == "file") {
        let path = entry.value["path"].as_str().unwrap_or("");
        let full = match home {
            Some(home) if !path.contains(':') => format!("{home}/{path}"),
            _ => path.to_string(),
        };
        by_path.insert(full.to_lowercase(), (path, &entry.option));
    }
    let mut found = Vec::new();
    for (full, (path, option)) in &by_path {
        for (at, _) in full.match_indices('/') {
            if let Some((outer, outer_option)) = by_path.get(&full[..at]) {
                found.push(format!(
                    "{outer_option} makes {outer} a file, and {option} puts {path} inside it"
                ));
            }
        }
    }
    found
}

/// Bring a plan's folder to exactly `parts`, file by file, since another run may be reading it.
fn make_whole(dir: &Path, parts: &BTreeMap<String, Vec<u8>>, plans: &Path) -> Result<()> {
    let copies = dir.join(FILES);
    std::fs::create_dir_all(&copies)?;
    for copy in std::fs::read_dir(&copies)? {
        let copy = copy?;
        let name = format!("{FILES}/{}", copy.file_name().to_string_lossy());
        if !parts.contains_key(&name) {
            std::fs::remove_file(copy.path())?;
        }
    }
    for (name, contents) in parts {
        let path = dir.join(name);
        if !std::fs::read(&path).is_ok_and(|found| found == *contents) {
            let mut file = tempfile::NamedTempFile::new_in(plans)?;
            std::io::Write::write_all(&mut file, contents)?;
            file.persist(&path)?;
        }
    }
    Ok(())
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
        errors.extend(files_inside_files(&entries, prepare.home().ok()));
        errors.extend(Wanted::of_entries(&entries).1);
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

    /// A plan that was written before, for writing it elsewhere or split as it is now.
    pub fn read(path: &Path) -> Result<Self> {
        let plan = Plan::read(path)?;
        let copies = path.with_file_name(FILES);
        let mut files = BTreeMap::new();
        for copy in std::fs::read_dir(&copies)
            .with_context(|| format!("failed to read {}", copies.display()))?
        {
            let hash = copy?.file_name().to_string_lossy().into_owned();
            let contents = kept_file(&path.with_file_name(""), &hash)?;
            files.insert(hash, contents);
        }
        Ok(Self { plan, files })
    }

    /// Write the plan below `plans` in a folder named after what is in it. A folder that is there
    /// already is used only if it holds what this would write.
    pub fn write(&self, plans: &Path, appliers: &Appliers) -> Result<PathBuf> {
        let text = format!("{}\n", serde_json::to_string_pretty(&self.plan)?);
        // The same plan is split otherwise once a kind moves to nova-nix or away from it.
        let split = self.plan.pc_part(appliers, Path::new(""))?;
        let hash = format!("{:x}", Sha256::digest(format!("{text}{split}")));
        let dir = plans.join(&hash[..32]);
        let pc = self.plan.pc_part(appliers, &dir)?;

        let mut parts = BTreeMap::from([
            (PLAN_FILE.to_string(), text.into_bytes()),
            (
                PC_DATA.to_string(),
                format!("{}\n", serde_json::to_string_pretty(&pc)?).into_bytes(),
            ),
            (PC_FILE.to_string(), PC_EXPRESSION.into()),
        ]);
        for (hash, contents) in &self.files {
            parts.insert(format!("{FILES}/{hash}"), contents.clone());
        }

        std::fs::create_dir_all(plans)
            .with_context(|| format!("failed to make {}", plans.display()))?;
        if !dir.exists() {
            let staging = tempfile::Builder::new()
                .prefix(".partial-")
                .tempdir_in(plans)
                .context("failed to make a folder in the cache")?;
            make_whole(staging.path(), &parts, plans)?;
            move_into_place(staging.path(), &dir)?;
        }
        // A file that another run is writing or reading can't be replaced for a moment.
        let mut wait = std::time::Duration::from_millis(50);
        while let Err(e) = make_whole(&dir, &parts, plans) {
            if wait.as_secs() >= 5 {
                return Err(e).with_context(|| format!("failed to write {}", dir.display()));
            }
            std::thread::sleep(wait);
            wait *= 2;
        }
        Ok(dir.join(PLAN_FILE))
    }
}

/// One of the files a plan keeps a copy of. Refused when it isn't the one that the plan names.
pub fn kept_file(plan_dir: &Path, sha256: &str) -> Result<Vec<u8>> {
    let path = plan_dir.join(FILES).join(sha256);
    let contents =
        std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    if format!("{:x}", Sha256::digest(&contents)) != sha256 {
        bail!(
            "{} isn't the file that the plan was made with",
            path.display()
        );
    }
    Ok(contents)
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

    /// The entries win-rebuild applies itself. Refused when `appliers` split the plan otherwise
    /// than the ones that wrote it, since an entry could then be in neither part or in both.
    pub fn own_part(&self, appliers: &Appliers, dir: &Path) -> Result<Vec<&Entry>> {
        let path = dir.join(PC_DATA);
        let written =
            std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
        if serde_json::from_slice::<Value>(&written).ok() != Some(self.pc_part(appliers, dir)?) {
            bail!(
                "{} isn't what this win-rebuild leaves to nova-nix; build the plan again",
                path.display()
            );
        }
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
            entry(
                "npm",
                "k",
                json!({ "settings": { "cleanup": "none", "versionsFile": null } })
            ),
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
    fn a_damaged_plan_is_written_again() {
        let source = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("raw"), [0, 1]).unwrap();
        let contents = json!({ "source": source.path().join("raw") });
        let built = build(evaluated(json!([
            text_file("a", ".a", "1"),
            entry("file", "b", json!({ "path": ".b", "contents": contents })),
        ])))
        .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let write = || {
            let path = built.write(cache.path(), &Appliers::standard()).unwrap();
            path.parent().unwrap().to_path_buf()
        };
        let dir = write();
        let copy = dir.join("files").join(built.files.keys().next().unwrap());
        for part in [dir.join("pc.json"), dir.join("pc.nix"), copy] {
            let good = std::fs::read(&part).unwrap();
            std::fs::write(&part, r#"{"form":"pc-1","changes":[]}"#).unwrap();
            assert_eq!(write(), dir);
            assert_eq!(std::fs::read(&part).unwrap(), good, "{}", part.display());
            std::fs::remove_file(&part).unwrap();
            assert_eq!(write(), dir);
            assert_eq!(std::fs::read(&part).unwrap(), good, "{}", part.display());
        }
        std::fs::write(dir.join("files/extra"), "x").unwrap();
        write();
        assert!(!dir.join("files/extra").exists());
        assert_eq!(std::fs::read_dir(cache.path()).unwrap().count(), 1);
    }

    #[test]
    fn runs_at_the_same_time_leave_one_whole_plan() {
        let built = build(evaluated(json!([text_file("a", ".a", "1")]))).unwrap();
        let cache = tempfile::tempdir().unwrap();
        let write = || built.write(cache.path(), &Appliers::standard()).unwrap();
        let path = write();
        for _ in 0..10 {
            std::fs::remove_file(pc_file(&path)).unwrap();
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(write);
                }
            });
            assert!(pc_file(&path).is_file());
        }
    }

    struct Service {
        by_nova_nix: bool,
    }

    impl crate::kinds::Applier for Service {
        fn kind(&self) -> &'static str {
            "service"
        }
        fn prepare(&self, entry: Entry, _: &mut Prepare) -> Result<Vec<Entry>> {
            Ok(vec![entry])
        }
        fn target(&self, _: &Entry) -> Result<String> {
            Ok("x".into())
        }
        fn pc_change(&self, _: &Entry, _: &Path) -> Result<Option<Value>> {
            Ok(self.by_nova_nix.then(|| json!({ "kind": "service" })))
        }
        fn own(&self, _: &Entry, _: &Path) -> Result<crate::kinds::Own> {
            Ok(crate::kinds::Own::NotApplied("x".into()))
        }
    }

    #[test]
    fn an_entry_is_in_one_part_whichever_applier_its_kind_has() {
        let cache = tempfile::tempdir().unwrap();
        let split = |by_nova_nix, path: Option<PathBuf>| -> Result<(usize, usize, PathBuf)> {
            let mut appliers = Appliers::standard();
            appliers.register(Box::new(Service { by_nova_nix }));
            let value = evaluated(json!([entry("service", "s", json!({}))]));
            let built = Built::from_evaluation(value, &appliers)?;
            let path = match path {
                Some(path) => path,
                None => built.write(cache.path(), &appliers)?,
            };
            let dir = path.parent().unwrap();
            let pc: Value = serde_json::from_slice(&std::fs::read(dir.join(PC_DATA))?)?;
            let own = Plan::read(&path)?.own_part(&appliers, dir)?.len();
            Ok((own, pc["changes"].as_array().unwrap().len(), path))
        };
        let (own, pc, first) = split(false, None).unwrap();
        assert_eq!((own, pc), (1, 0));
        let (own, pc, second) = split(true, None).unwrap();
        assert_eq!((own, pc), (0, 1));
        assert_eq!(split(false, None).unwrap().2, first);

        assert!(split(true, Some(first)).is_err());
        assert!(split(false, Some(second)).is_err());
    }

    #[test]
    fn a_file_inside_another_file_names_both_options() {
        for (outer, inner) in [
            (".clash", ".clash/a/b"),
            ("D:/x", "d:/X/y"),
            ("C:/Users", ".a"),
        ] {
            let text = error(evaluated(json!([
                text_file("one", inner, "1"),
                text_file("two", outer, "2"),
                text_file("three", &format!("{outer}-other"), "3"),
            ])));
            assert!(text.contains("two makes"), "{text}");
            assert!(text.contains("and one puts"), "{text}");
            assert!(!text.contains("three"), "{text}");
        }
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
            entry(
                "startup",
                "startup.x",
                json!({ "name": "x", "command": "" })
            ),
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
            "startup.x: startup entry x: not a command line",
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

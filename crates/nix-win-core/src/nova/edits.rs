//! What someone else changed since nova-nix set it. nova-nix refuses all of its part then, and its
//! `--force` would replace edited files too. So win-rebuild sets such a value to what nova-nix
//! wrote there last, and nova-nix finds its own again.

use std::path::Path;

use anyhow::{Context, Result, bail};
use nix_win_system::{Data, Key, RawValue};
use serde::Deserialize;
use serde_json::json;

use crate::switch::{Held, UserChanges, UserEdit};

const REFUSED: &str = "a switch is refused because of:";
const BY_HAND: &str = ": somebody changed it after nova-nix set it";
const PATH_ENTRY: &str = "the PATH entry ";
use crate::wanted::{USER_ENVIRONMENT, is_environment};

/// The form of the record that the pinned nova-nix keeps in its `state.json`.
const FORM: &str = "pc-state-1";

#[derive(Deserialize)]
struct Record {
    form: String,
    held: AllHeld,
}

#[derive(Deserialize)]
struct AllHeld {
    values: Vec<HeldValue>,
}

#[derive(Deserialize)]
struct HeldValue {
    key: Key,
    name: String,
    original: Option<Recorded>,
    written: Recorded,
}

#[derive(Deserialize)]
struct Recorded {
    #[serde(rename = "type")]
    kind: u32,
    hex: String,
}

impl Recorded {
    fn raw(&self) -> Result<RawValue> {
        let kind = format!("0x{:x}", self.kind);
        Ok(serde_json::from_value(
            json!({ "type": kind, "hex": self.hex }),
        )?)
    }
}

impl HeldValue {
    fn is_variable(&self) -> bool {
        is_environment(&self.key)
    }

    // As nova-nix names it.
    fn item(&self) -> String {
        let name = match self.name.as_str() {
            "" => "(Default)",
            name => name,
        };
        match self.is_variable() {
            true => format!("the variable {name}"),
            false => format!("the registry value {} [{name}]", self.key),
        }
    }

    fn edit(self) -> Result<UserEdit> {
        Ok(UserEdit {
            held: Held::Value {
                original: self.original.map(|value| value.raw()).transpose()?,
                written: self.written.raw()?,
            },
            key: self.key,
            name: self.name,
        })
    }
}

// Without a record that can be read, nothing is known to be a setting, and all of it stays refused.
fn held(record: &Path) -> Vec<HeldValue> {
    let read = std::fs::read(record).ok();
    let read = read.and_then(|text| serde_json::from_slice::<Record>(&text).ok());
    let read = read.filter(|record| record.form == FORM);
    read.map(|record| record.held.values).unwrap_or_default()
}

/// What a dry run of nova-nix says, and the settings among what it refuses. A dry run that refuses
/// something ends as one that doesn't. An error when it refuses for another reason than an edit.
pub fn read_dry_run(text: &str, record: &Path) -> Result<UserChanges> {
    let mut lines = text.lines();
    let mut changes = UserChanges {
        text: lines.by_ref().take_while(|line| *line != REFUSED).fold(
            String::new(),
            |mut text, line| {
                text.push_str(line);
                text.push('\n');
                text
            },
        ),
        ..UserChanges::default()
    };
    let mut held = held(record);
    let mut refused = Vec::new();
    for line in lines {
        let Some(line) = line.strip_prefix("  ") else {
            changes.text.push_str(line);
            changes.text.push('\n');
            continue;
        };
        let Some(item) = line.strip_suffix(BY_HAND) else {
            refused.push(line);
            continue;
        };
        let is_it = |held: &HeldValue| held.item().to_lowercase() == item.to_lowercase();
        if let Some(entry) = item.strip_prefix(PATH_ENTRY) {
            changes.edited.push(UserEdit {
                key: Key::parse(USER_ENVIRONMENT)?,
                name: "Path".into(),
                held: Held::PathEntry(entry.into()),
            });
        } else if let Some(at) = held.iter().position(is_it) {
            let edit = held.swap_remove(at).edit();
            changes.edited.push(edit.context("nova-nix's record")?);
        } else {
            changes.edited_files.push(item.into());
        }
    }
    if !refused.is_empty() {
        let files = changes.edited_files.iter().map(String::as_str);
        let all: Vec<&str> = refused.into_iter().chain(files).collect();
        bail!("{}", all.join("\n"));
    }
    Ok(changes)
}

/// The user's Path with an entry behind the others, where nova-nix adds one too.
pub fn with_entry(path: Option<&RawValue>, entry: &str) -> Option<RawValue> {
    let Some(path) = path else {
        return Data::ExpandString(entry.into()).to_raw();
    };
    let text = path.as_text()?;
    let expands = Data::ExpandString(String::new()).to_raw()?.kind;
    let entry = match path.kind == expands {
        true => entry.to_string(),
        false => filled_in(entry),
    };
    let named = text.trim_end_matches(';');
    let end = &text[named.len()..];
    let between = if named.is_empty() { "" } else { ";" };
    let bytes = RawValue::text(&format!("{named}{between}{entry}{end}")).bytes;
    Some(RawValue { bytes, ..*path })
}

// Windows fills in no variables in a Path of the type REG_SZ, so nova-nix writes their values.
fn filled_in(entry: &str) -> String {
    let mut out = String::new();
    let mut rest = entry;
    while let Some((before, marked)) = rest.split_once('%')
        && let Some((name, after)) = marked.split_once('%')
    {
        out.push_str(before);
        match std::env::var(name) {
            Ok(value) => {
                out.push_str(&value);
                rest = after;
            }
            Err(_) => {
                out.push('%');
                out.push_str(name);
                rest = &marked[name.len()..];
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    // As nova-nix 0.24's own source writes it (`Nix.Pc.Record`).
    fn record() -> String {
        let about = json!({ "option": null, "area": null });
        json!({
            "form": FORM, "run": 3, "current": 2, "generations": [{ "number": 2, "time": 1 }],
            "held": {
                "files": [{ "path": ".gitconfig", "original": null, "written": "ab" }],
                "values": [
                    { "key": "HKCU\\Software\\X", "name": "A", "about": about,
                      "original": { "type": 1, "hex": "61000000" },
                      "written": { "type": 4, "hex": "01000000" } },
                    { "key": "HKCU\\Software\\X", "name": "", "about": about,
                      "original": null, "written": { "type": 1, "hex": "0000" } },
                    { "key": "HKCU\\Environment", "name": "EDITOR", "about": about,
                      "original": null, "written": { "type": 1, "hex": "0000" } },
                ],
                "path": { "before": null, "entries": [{ "entry": "C:\\x", "added": true }] },
            },
            "made": [], "pending": null,
        })
        .to_string()
    }

    fn dry_run(refused: &[&str]) -> String {
        let mut lines = vec!["settings of u", "registry  HKCU\\B [C]  not there -> 1"];
        if !refused.is_empty() {
            lines.push(REFUSED);
        }
        lines.extend(refused);
        lines.push("1 change; nothing was changed");
        lines.join("\r\n") + "\r\n"
    }

    fn read(refused: &[&str], record: &str) -> Result<UserChanges> {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state.json");
        std::fs::write(&path, record).unwrap();
        read_dry_run(&dry_run(refused), &path)
    }

    const VALUE: &str =
        "  the registry value HKCU\\software\\x [a]: somebody changed it after nova-nix set it";
    const DEFAULT: &str = "  the registry value HKCU\\Software\\X [(Default)]: somebody changed it after nova-nix set it";
    const VARIABLE: &str = "  the variable EDITOR: somebody changed it after nova-nix set it";
    const ENTRY: &str = "  the PATH entry C:\\x: somebody changed it after nova-nix set it";
    const FILE: &str = "  the file .gitconfig: somebody changed it after nova-nix set it";

    #[test]
    fn the_settings_that_nova_nix_refuses_are_told_from_the_files() {
        let clean = read(&[], &record()).unwrap();
        assert!(clean.edited.is_empty() && clean.edited_files.is_empty());
        assert!(clean.text.ends_with("1 change; nothing was changed\n"));

        let changes = read(&[VALUE, DEFAULT, VARIABLE, ENTRY, FILE], &record()).unwrap();
        let edited = changes.edited.iter();
        let names: Vec<&str> = edited.map(|edit| edit.name.as_str()).collect();
        assert_eq!(names, ["A", "", "EDITOR", "Path"]);
        let entry = Held::PathEntry("C:\\x".into());
        assert_eq!(changes.edited[3].held, entry);
        let Held::Value { original, written } = &changes.edited[0].held else {
            panic!("not a value");
        };
        assert_eq!(*written, RawValue::dword(1));
        assert_eq!(*original, Some(RawValue::text("a")));
        assert_eq!(changes.edited_files, ["the file .gitconfig"]);
        assert_eq!(changes.text, clean.text);
    }

    #[test]
    fn what_is_not_known_to_be_a_setting_stays_refused() {
        let newer = record().replace(FORM, "pc-state-2");
        for record in [newer.as_str(), "", "{}"] {
            let changes = read(&[VALUE, VARIABLE], record).unwrap();
            assert!(changes.edited.is_empty());
            assert_eq!(changes.edited_files.len(), 2);
        }
        let other = "  the registry value HKCU\\Y [A]: somebody changed it after nova-nix set it";
        assert_eq!(read(&[other], &record()).unwrap().edited_files.len(), 1);
        let folder = "  the file AppData: a folder is there";
        let error = read(&[VALUE, folder, FILE], &record()).err().unwrap();
        assert_eq!(
            error.to_string(),
            "the file AppData: a folder is there\nthe file .gitconfig"
        );
    }

    #[test]
    fn a_path_entry_goes_behind_the_others() {
        let expands = |text: &str| Data::ExpandString(text.into()).to_raw();
        assert_eq!(with_entry(None, "%A%\\b"), expands("%A%\\b"));
        for (path, with) in [("", "C:\\x"), ("a;b", "a;b;C:\\x"), ("a;;", "a;C:\\x;;")] {
            assert_eq!(
                with_entry(expands(path).as_ref(), "C:\\x"),
                expands(with),
                "{path}"
            );
        }
        let root = std::env::var("SystemRoot").unwrap();
        let filled = with_entry(Some(&RawValue::text("a")), "%SystemRoot%\\b;%nix-win-none%");
        let wanted = format!("a;{root}\\b;%nix-win-none%");
        assert_eq!(filled, Some(RawValue::text(&wanted)));
        assert_eq!(with_entry(Some(&RawValue::dword(1)), "C:\\x"), None);
    }
}

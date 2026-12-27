use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use nix_win_system::{Contents as Bytes, OwnFile, Setting};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Applier, Own, Prepare};
use crate::plan::{self, Entry};
use crate::render::{Format, render};

pub struct FileApplier;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    path: String,
    contents: Contents,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Contents {
    Text { text: String },
    Data { format: Format, json: String },
    Source { source: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Planned {
    path: String,
    #[serde(flatten)]
    contents: PlannedContents,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PlannedContents {
    Text(String),
    Sha256(String),
}

fn planned(entry: &Entry) -> Result<Planned> {
    serde_json::from_value(entry.value.clone()).context("the plan has a file nix-win can't read")
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/'
}

fn place(target: &str, home: &str) -> Result<String> {
    let path = target.replace('\\', "/");
    if path.starts_with('/') {
        bail!("'{target}' isn't a path on Windows");
    }
    let names = if has_drive(&path) {
        &path[3..]
    } else {
        path.as_str()
    };
    if names
        .split('/')
        .any(|name| matches!(name, "" | "." | "..") || name.contains(':'))
    {
        bail!("'{target}' isn't a plain path");
    }
    if let Some(name) = names.split('/').find(|name| !is_windows_name(name)) {
        bail!("'{target}' can't be a file on Windows, because of the name '{name}'");
    }
    let below_home = path
        .get(..home.len())
        .filter(|start| start.eq_ignore_ascii_case(home))
        .and_then(|_| path[home.len()..].strip_prefix('/'));
    Ok(below_home.unwrap_or(&path).to_string())
}

fn is_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let stem = stem.to_ascii_uppercase();
    let is_port = |device: &str| {
        let number = stem.strip_prefix(device).unwrap_or("");
        number.len() == 1 && number.bytes().all(|b| b.is_ascii_digit())
    };
    let is_device =
        matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || is_port("COM") || is_port("LPT");
    !is_device
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c.is_control() || "<>\"|?*".contains(c))
}

fn needs_admin(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let below_drive = lower.get(3..).unwrap_or("");
    has_drive(path)
        && [
            "windows/",
            "program files/",
            "program files (x86)/",
            "programdata/",
        ]
        .iter()
        .any(|folder| below_drive.starts_with(folder))
}

impl FileApplier {
    fn add_source(
        &self,
        entry: &Entry,
        path: String,
        source: &Path,
        prepare: &mut Prepare,
        out: &mut Vec<Entry>,
    ) -> Result<()> {
        let failed = || format!("failed to read {}", source.display());
        if std::fs::metadata(source).with_context(failed)?.is_dir() {
            let mut inner: Vec<PathBuf> = std::fs::read_dir(source)
                .with_context(failed)?
                .map(|item| Ok(item?.path()))
                .collect::<Result<_>>()?;
            inner.sort();
            if inner.is_empty() {
                prepare.notes.push(format!(
                    "{}: the folder {path} is empty, so it isn't made",
                    entry.option
                ));
            }
            for item in inner {
                let name = item.file_name().and_then(|name| name.to_str());
                let name = name.with_context(|| format!("{} isn't text", item.display()))?;
                self.add_source(entry, format!("{path}/{name}"), &item, prepare, out)?;
            }
            return Ok(());
        }
        let contents = std::fs::read(source).with_context(failed)?;
        let hash = format!("{:x}", Sha256::digest(&contents));
        prepare.files.insert(hash.clone(), contents);
        out.push(planned_entry(entry, path, PlannedContents::Sha256(hash))?);
        Ok(())
    }
}

fn planned_entry(entry: &Entry, path: String, contents: PlannedContents) -> Result<Entry> {
    Ok(Entry {
        needs_admin: needs_admin(&path),
        value: serde_json::to_value(Planned { path, contents })?,
        ..entry.clone()
    })
}

impl Applier for FileApplier {
    fn kind(&self) -> &'static str {
        "file"
    }

    fn prepare(&self, entry: Entry, prepare: &mut Prepare) -> Result<Vec<Entry>> {
        let declared: Declared = serde_json::from_value(entry.value.clone())
            .context("nix-win's modules gave a file it can't read")?;
        let path = place(&declared.path, prepare.home()?)?;
        let text = match declared.contents {
            Contents::Text { text } => text,
            Contents::Data { format, json } => render(format, &json)?,
            Contents::Source { source } => {
                let mut out = Vec::new();
                self.add_source(&entry, path, Path::new(&source), prepare, &mut out)?;
                return Ok(out);
            }
        };
        if text.contains("/nix/store/") {
            prepare.notes.push(format!(
                "{} names a path in /nix/store, which this PC doesn't have",
                entry.option
            ));
        }
        Ok(vec![planned_entry(
            &entry,
            path,
            PlannedContents::Text(text),
        )?])
    }

    fn target(&self, entry: &Entry) -> Result<String> {
        Ok(planned(entry)?.path)
    }

    fn pc_change(&self, entry: &Entry, plan_dir: &Path) -> Result<Option<Value>> {
        let Planned { path, contents } = planned(entry)?;
        if has_drive(&path) {
            return Ok(None);
        }
        Ok(Some(match contents {
            PlannedContents::Text(text) => json!({ "kind": "file", "path": path, "text": text }),
            PlannedContents::Sha256(hash) => {
                let source = plan_dir.join("files").join(hash);
                json!({ "kind": "file", "path": path, "source": source })
            }
        }))
    }

    fn own(&self, entry: &Entry, plan_dir: &Path) -> Result<Own> {
        let Planned { path, contents } = planned(entry)?;
        if needs_admin(&path) {
            return Ok(Own::NotApplied(format!(
                "write {path}, which needs an administrator"
            )));
        }
        let contents = match contents {
            PlannedContents::Text(text) => text.into_bytes(),
            PlannedContents::Sha256(hash) => plan::kept_file(plan_dir, &hash)?,
        };
        Ok(Own::Setting(Setting::File(OwnFile {
            path: path.into(),
            contents: Bytes(contents),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Level;

    fn entry(value: Value) -> Entry {
        Entry {
            kind: "file".into(),
            level: Level::Home,
            option: "home.file.x".into(),
            needs_admin: false,
            value,
        }
    }

    fn prepared(value: Value) -> Result<(Vec<Entry>, Prepare)> {
        let mut prepare = Prepare::new(Some("C:/Users/u".into()));
        let entries = FileApplier.prepare(entry(value), &mut prepare)?;
        Ok((entries, prepare))
    }

    #[test]
    fn targets_are_below_the_profile_or_full_paths() {
        let at = |target| place(target, "C:/Users/u").unwrap();
        assert_eq!(at(".config/a"), ".config/a");
        assert_eq!(at("C:/Users/u/.config/a"), ".config/a");
        assert_eq!(at(r"c:\users\U\a"), "a");
        assert_eq!(at("C:/Users/umbra/a"), "C:/Users/umbra/a");
        assert_eq!(at("D:/x/y"), "D:/x/y");
        for bad in ["/etc/x", "../x", "a//b", "D:/a/../b", "a:b", "D:/", "D:x"] {
            assert!(place(bad, "C:/Users/u").is_err(), "{bad}");
        }
    }

    #[test]
    fn names_windows_has_no_file_for_are_refused() {
        for bad in [
            "NUL.txt", "D:/a/nul", "a./b", "a /b", "com1", "a?", "a|b", "CON .x",
        ] {
            let err = place(bad, "C:/Users/u").unwrap_err().to_string();
            assert!(err.contains("can't be a file on Windows"), "{bad}: {err}");
        }
        for good in [
            "null.txt",
            "com",
            "com10",
            "console/x",
            ".a",
            "a b.c",
            "lpt/x",
        ] {
            assert!(place(good, "C:/Users/u").is_ok(), "{good}");
        }
    }

    #[test]
    fn protected_folders_need_admin() {
        assert!(needs_admin("C:/Program Files/a/b"));
        assert!(needs_admin("C:/WINDOWS/x"));
        assert!(!needs_admin("D:/x"));
        assert!(!needs_admin("windows/x"));
    }

    #[test]
    fn text_is_kept_byte_for_byte() {
        let text = "one\r\ntwo\n\u{feff}é";
        let (entries, _) = prepared(json!({ "path": "a", "contents": { "text": text } })).unwrap();
        let change = FileApplier.pc_change(&entries[0], Path::new("p")).unwrap();
        assert_eq!(change.unwrap()["text"], text);
    }

    #[test]
    fn generated_files_are_rendered() {
        let contents = json!({ "format": "toml", "json": "{\"a\":1}" });
        let (entries, _) = prepared(json!({ "path": "a", "contents": contents })).unwrap();
        assert_eq!(entries[0].value["text"], "a = 1\n");
    }

    #[test]
    fn a_store_path_in_a_text_is_noted() {
        let contents = json!({ "text": "x /nix/store/abc-delta/bin/delta" });
        let (_, prepare) = prepared(json!({ "path": "a", "contents": contents })).unwrap();
        assert!(prepare.notes[0].contains("home.file.x"));
    }

    #[test]
    fn a_folder_becomes_its_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/b"), [0, 255]).unwrap();
        std::fs::write(dir.path().join("a"), "x").unwrap();
        let contents = json!({ "source": dir.path() });
        let (entries, prepare) = prepared(json!({ "path": "t", "contents": contents })).unwrap();
        let targets: Vec<_> = entries
            .iter()
            .map(|entry| FileApplier.target(entry).unwrap())
            .collect();
        assert_eq!(targets, ["t/a", "t/sub/b"]);
        assert!(prepare.files.values().any(|bytes| bytes == &[0, 255]));
        assert_eq!(prepare.notes, Vec::<String>::new());

        std::fs::create_dir(dir.path().join("empty")).unwrap();
        let contents = json!({ "source": dir.path() });
        let (_, prepare) = prepared(json!({ "path": "t", "contents": contents })).unwrap();
        assert!(prepare.notes[0].contains("home.file.x: the folder t/empty"));

        let missing = json!({ "path": "t", "contents": { "source": dir.path().join("no") } });
        assert!(prepared(missing).is_err());
    }

    #[test]
    fn a_file_outside_the_profile_is_ours() {
        let dir = tempfile::tempdir().unwrap();
        let own = |path: &str, contents: Value| {
            let (entries, prepare) =
                prepared(json!({ "path": path, "contents": contents })).unwrap();
            std::fs::create_dir_all(dir.path().join("files")).unwrap();
            for (hash, bytes) in &prepare.files {
                std::fs::write(dir.path().join("files").join(hash), bytes).unwrap();
            }
            assert_eq!(
                FileApplier.pc_change(&entries[0], dir.path()).unwrap(),
                None
            );
            FileApplier.own(&entries[0], dir.path())
        };
        let file = |bytes: &[u8]| {
            Own::Setting(Setting::File(OwnFile {
                path: "D:/x/f".into(),
                contents: Bytes(bytes.to_vec()),
            }))
        };
        assert_eq!(
            own("D:/x/f", json!({ "text": "new" })).unwrap(),
            file(b"new")
        );
        let source = dir.path().join("source");
        std::fs::write(&source, [0, 159]).unwrap();
        let source = json!({ "source": source });
        assert_eq!(own("D:/x/f", source.clone()).unwrap(), file(&[0, 159]));
        assert!(matches!(
            own("C:/Windows/f", source).unwrap(),
            Own::NotApplied(text) if text.contains("C:/Windows/f")
        ));
    }
}

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Applier, Comparison, Prepare};
use crate::plan::Entry;

pub struct VariableApplier;
pub struct PathEntryApplier;

fn text<'a>(entry: &'a Entry, field: &str) -> Result<&'a str> {
    entry.value[field]
        .as_str()
        .with_context(|| format!("the entry has no '{field}'"))
}

/// Home Manager puts these values in double quotes in a shell script, so they may name `$HOME`.
/// Windows has no shell in between, and a value that needs more of one is refused.
fn without_shell(value: &str, home: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(at) = rest.find(['$', '`']) {
        let (before, tail) = rest.split_at(at);
        if let Some(escaped) = before.strip_suffix('\\') {
            out.push_str(escaped);
            out.push_str(&tail[..1]);
            rest = &tail[1..];
            continue;
        }
        out.push_str(before);
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if let Some(after) = tail.strip_prefix("${HOME}") {
            out.push_str(home);
            rest = after;
        } else if let Some(after) = tail
            .strip_prefix("$HOME")
            .filter(|s| !s.starts_with(is_name))
        {
            out.push_str(home);
            rest = after;
        } else if tail.starts_with('`')
            || tail[1..].starts_with(|c: char| is_name(c) || matches!(c, '{' | '('))
        {
            bail!(
                "'{value}' needs a shell, and only $HOME is filled in on Windows; write the value out in Nix"
            );
        } else {
            out.push('$');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

fn check_not_in_store(value: &str) -> Result<()> {
    let path = value.replace('\\', "/").to_ascii_lowercase();
    let mut after = path.split("/nix/store").skip(1);
    if after.any(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_')) {
        bail!(
            "'{value}' is in /nix/store, which this PC doesn't have; use the program's name or its path on Windows"
        );
    }
    Ok(())
}

fn names_variable(text: &str) -> bool {
    let parts: Vec<&str> = text.split('%').collect();
    let is_name = |name: &&str| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
    };
    parts.len() > 2 && parts[1..parts.len() - 1].iter().any(is_name)
}

fn by_nova_nix<T>() -> Result<T> {
    bail!("nova-nix applies this kind")
}

impl Applier for VariableApplier {
    fn kind(&self) -> &'static str {
        "variable"
    }

    fn prepare(&self, mut entry: Entry, prepare: &mut Prepare) -> Result<Vec<Entry>> {
        let name = text(&entry, "name")?.to_string();
        if name.eq_ignore_ascii_case("PATH") {
            bail!("use home.sessionPath for the Path");
        }
        let value = without_shell(text(&entry, "value")?, prepare.home()?)?;
        check_not_in_store(&value)?;
        let expand = names_variable(&value);
        entry.value = json!({ "name": name, "value": value, "expand": expand });
        Ok(vec![entry])
    }

    fn target(&self, entry: &Entry) -> Result<String> {
        Ok(format!("the variable {}", text(entry, "name")?))
    }

    fn pc_change(&self, entry: &Entry, _: &Path) -> Result<Option<Value>> {
        let v = &entry.value;
        Ok(Some(json!({
            "kind": "variable", "name": v["name"], "value": v["value"], "expand": v["expand"],
        })))
    }

    fn read(&self, _: &Entry) -> Result<Value> {
        by_nova_nix()
    }

    fn compare(&self, _: &Entry, _: &Value, _: &Path) -> Result<Comparison> {
        by_nova_nix()
    }

    fn apply(&self, _: &Entry, _: &Path) -> Result<()> {
        by_nova_nix()
    }

    fn undo(&self, _: &Entry, _: &Value) -> Result<()> {
        by_nova_nix()
    }
}

impl Applier for PathEntryApplier {
    fn kind(&self) -> &'static str {
        "pathEntry"
    }

    fn prepare(&self, mut entry: Entry, prepare: &mut Prepare) -> Result<Vec<Entry>> {
        let given = text(&entry, "entry")?;
        let folder = without_shell(given, prepare.home()?)?.replace('/', "\\");
        check_not_in_store(&folder)?;
        let has_drive = folder.as_bytes().get(1..3) == Some(br":\");
        if !has_drive && !folder.starts_with(r"\\") && !folder.starts_with('%') {
            bail!("'{given}' isn't a full Windows path");
        }
        entry.value = json!({ "entry": folder });
        Ok(vec![entry])
    }

    fn target(&self, entry: &Entry) -> Result<String> {
        Ok(format!("the Path entry {}", text(entry, "entry")?))
    }

    fn pc_change(&self, entry: &Entry, _: &Path) -> Result<Option<Value>> {
        Ok(Some(
            json!({ "kind": "pathEntry", "entry": entry.value["entry"] }),
        ))
    }

    fn read(&self, _: &Entry) -> Result<Value> {
        by_nova_nix()
    }

    fn compare(&self, _: &Entry, _: &Value, _: &Path) -> Result<Comparison> {
        by_nova_nix()
    }

    fn apply(&self, _: &Entry, _: &Path) -> Result<()> {
        by_nova_nix()
    }

    fn undo(&self, _: &Entry, _: &Value) -> Result<()> {
        by_nova_nix()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_filled_in_and_nothing_else() {
        let fill = |text| without_shell(text, "C:/Users/u");
        assert_eq!(fill("$HOME/a:${HOME}").unwrap(), "C:/Users/u/a:C:/Users/u");
        assert_eq!(fill("cost 5$, \\$HOME").unwrap(), "cost 5$, $HOME");
        assert_eq!(fill(r"C:\Tools").unwrap(), r"C:\Tools");
        for text in [
            "$HOMEX",
            "$FOO/x",
            "${XDG_CACHE_HOME:-x}",
            "$(whoami)",
            "`id`",
        ] {
            let err = fill(text).unwrap_err().to_string();
            assert!(err.contains("needs a shell"), "{text}: {err}");
        }
    }

    #[test]
    fn a_path_in_the_store_is_refused() {
        let refusal = |applier: &dyn Applier, value: Value| {
            let entry = Entry {
                kind: applier.kind().into(),
                level: crate::plan::Level::Home,
                option: "o".into(),
                needs_admin: false,
                value,
            };
            let mut prepare = Prepare::new(Some("C:/Users/u".into()));
            applier
                .prepare(entry, &mut prepare)
                .unwrap_err()
                .to_string()
        };
        for value in [
            "/nix/store/abc-less/bin/less",
            "|/nix/store/abc-x/bin/x %s",
            r"C:\nix\store\abc-x\x",
            "/nix/store",
            "C:/NIX/Store/abc-x",
        ] {
            let value = json!({ "name": "PAGER", "value": value });
            assert!(refusal(&VariableApplier, value).contains("is in /nix/store"));
        }
        let entry = json!({ "entry": "C:/nix/store/abc-less/bin" });
        assert!(refusal(&PathEntryApplier, entry).contains("is in /nix/store"));
    }

    #[test]
    fn windows_variables_are_seen() {
        assert!(names_variable(r"%USERPROFILE%\bin"));
        assert!(names_variable(r"100% %ProgramFiles(x86)%"));
        for text in ["100%", "%F %T", "plain", "%%"] {
            assert!(!names_variable(text), "{text}");
        }
    }

    #[test]
    fn a_path_entry_is_a_full_windows_path() {
        let prepared = |folder: &str| {
            let entry = Entry {
                kind: "pathEntry".into(),
                level: crate::plan::Level::Home,
                option: "home.sessionPath".into(),
                needs_admin: false,
                value: json!({ "entry": folder }),
            };
            let mut prepare = Prepare::new(Some("C:/Users/u".into()));
            PathEntryApplier.prepare(entry, &mut prepare)
        };
        let one = prepared("$HOME/.local/bin").unwrap();
        assert_eq!(one[0].value["entry"], r"C:\Users\u\.local\bin");
        assert!(prepared(r"%USERPROFILE%\bin").is_ok());
        for bad in [".git/safe/../../bin", "/usr/bin", "é", ""] {
            assert!(prepared(bad).is_err(), "{bad}");
        }
    }
}

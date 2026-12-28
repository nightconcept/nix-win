use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::found::Found;
use crate::record::Record;
use crate::setting::{Comparison, Kind, Outcome};
use crate::tools::{Tools, succeeded};

pub trait Features: Send + Sync {
    /// Whether the feature is on, or `None` when this Windows doesn't have it.
    fn is_on(&self, name: &str) -> Result<Option<bool>>;
    /// Turn it on or off, and tell whether Windows has to restart for it.
    fn set(&self, name: &str, on: bool) -> Result<bool>;
}

/// A Windows optional feature, on or off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OptionalFeature {
    pub name: String,
    pub enable: bool,
}

pub(crate) fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

pub(crate) fn check_plain_name(name: &str, what: &str) -> Result<()> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-+~".contains(c);
    if name.is_empty() || name.len() > 256 || name.starts_with('-') || !name.chars().all(plain) {
        bail!("not the name of {what}: {name:?}");
    }
    Ok(())
}

impl OptionalFeature {
    fn set(&self, pc: &Pc, on: bool) -> Result<Outcome> {
        let restart_windows = pc.features.set(&self.name, on)?;
        Ok(Outcome {
            restart_windows,
            ..Outcome::changed()
        })
    }
}

impl Kind for OptionalFeature {
    /// Absent when this Windows doesn't have the feature.
    type State = Found<bool>;

    fn target(&self) -> String {
        format!("feature {}", self.name)
    }

    fn validate(&self) -> Result<()> {
        check_plain_name(&self.name, "a Windows feature")
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn read(&self, pc: &Pc) -> Result<Found<bool>> {
        pc.features.is_on(&self.name).map(Found)
    }

    fn compare(&self, live: &Found<bool>) -> Comparison {
        match &live.0 {
            None => Comparison::NotHere(format!("this Windows has no feature {}", self.name)),
            Some(on) if *on == self.enable => Comparison::Same,
            Some(on) => Comparison::Differs(format!(
                "feature {}: {} -> {}",
                self.name,
                on_off(*on),
                on_off(self.enable)
            )),
        }
    }

    fn write(&self, pc: &Pc, _: &Found<bool>) -> Result<Outcome> {
        self.set(pc, self.enable)
    }

    fn put_back(&self, pc: &Pc, _: &Found<bool>, record: &Record<Found<bool>>) -> Result<Outcome> {
        match record.original.0 {
            Some(on) => self.set(pc, on),
            None => Ok(Outcome::note(format!(
                "this Windows had no feature {} before; left as it is",
                self.name
            ))),
        }
    }
}

/// The features of this Windows, all read at once and kept until one is changed.
pub struct LiveFeatures {
    tools: Tools,
    read: Mutex<Option<BTreeMap<String, bool>>>,
}

impl LiveFeatures {
    pub(crate) fn new(tools: Tools) -> Self {
        Self {
            tools,
            read: Mutex::default(),
        }
    }

    fn read_all(&self) -> Result<BTreeMap<String, bool>> {
        // Without cmdlets, which PowerShell could load from a module in the user's folder.
        const SCRIPT: &str = "$ErrorActionPreference = 'Stop'; \
            foreach ($f in ([wmisearcher]'SELECT Name, InstallState FROM Win32_OptionalFeature').Get()) \
            { \"$($f.InstallState) $($f.Name)\" }";
        let found = parse_features(&self.tools.windows_powershell(SCRIPT)?);
        if found.is_empty() {
            bail!("Windows listed no optional features");
        }
        Ok(found)
    }
}

// Lines of an `InstallState`, 1 for on and 2 for off, and a name. Any other state is a feature
// that isn't on this PC.
fn parse_features(lines: &str) -> BTreeMap<String, bool> {
    lines
        .lines()
        .filter_map(|line| match line.trim().split_once(' ')? {
            ("1", name) => Some((name.to_lowercase(), true)),
            ("2", name) => Some((name.to_lowercase(), false)),
            _ => None,
        })
        .collect()
}

impl Features for LiveFeatures {
    fn is_on(&self, name: &str) -> Result<Option<bool>> {
        let mut read = self.read.lock().unwrap();
        if read.is_none() {
            *read = Some(self.read_all().context("read the Windows features")?);
        }
        Ok(read
            .as_ref()
            .and_then(|all| all.get(&name.to_lowercase()).copied()))
    }

    fn set(&self, name: &str, on: bool) -> Result<bool> {
        const RESTART_REQUIRED: i32 = 3010;
        let feature = format!("/featurename:{name}");
        let mut args = vec!["/online", "/norestart", "/quiet", feature.as_str()];
        if on {
            args.extend(["/enable-feature", "/all"]);
        } else {
            args.push("/disable-feature");
        }
        *self.read.lock().unwrap() = None;
        let output = self.tools.run("dism.exe", &args)?;
        if output.status.code() == Some(RESTART_REQUIRED) {
            // Until then Windows may list it as neither on nor off, and the record is made now.
            let mut all = self.read_all()?;
            all.insert(name.to_lowercase(), on);
            *self.read.lock().unwrap() = Some(all);
            return Ok(true);
        }
        succeeded(&output, "dism")?;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    #[test]
    fn a_restart_is_reported() {
        let fake = FakePc::default();
        fake.world().features.insert("wsl".into(), false);
        let wanted = OptionalFeature {
            name: "WSL".into(),
            enable: true,
        };
        let done = wanted.apply_once(&fake.pc()).unwrap();
        assert!(done.changed && done.restart_windows);
        assert!(!wanted.apply_once(&fake.pc()).unwrap().restart_windows);
    }

    #[test]
    fn a_feature_this_windows_lacks_is_no_error() {
        let wanted = OptionalFeature {
            name: "Nope".into(),
            enable: true,
        };
        let done = wanted.apply_once(&FakePc::default().pc()).unwrap();
        assert!(!done.changed && done.notes.len() == 1);
    }

    #[test]
    fn states_are_parsed() {
        let found = parse_features("1 WSL\r\n2 Telnet Client\r\n3 Gone\r\n\r\n");
        assert_eq!(found.get("wsl"), Some(&true));
        assert_eq!(found.get("telnet client"), Some(&false));
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn names_that_would_reach_a_command_line_are_checked() {
        for name in ["", "a b", "a'b", "a\"", "-x", "/x"] {
            assert!(check_plain_name(name, "a feature").is_err(), "{name:?}");
        }
        check_plain_name("Microsoft-Windows-Subsystem-Linux", "a feature").unwrap();
    }
}

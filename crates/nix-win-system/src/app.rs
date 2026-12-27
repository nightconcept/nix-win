use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::feature::check_plain_name;
use crate::record::Record;
use crate::registry::{Key, LiveRegistry, Registry};
use crate::setting::{Comparison, Kind, Outcome, Part, Undo};
use crate::tools::{Tools, succeeded};

pub trait Apps: Send + Sync {
    /// The full names of the packages the user has of a Store app.
    fn installed(&self, name: &str) -> Result<Vec<String>>;
    fn remove(&self, full_name: &str) -> Result<()>;
    /// The full names of the packages that Windows installs for each new user.
    fn provisioned(&self, name: &str) -> Result<Vec<String>>;
    fn deprovision(&self, full_name: &str) -> Result<()>;
}

/// A Store app kept away from the user who runs the program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveApp {
    pub name: String,
}

/// A Store app that Windows no longer installs for new users. The administrator's half of
/// [`RemoveApp`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprovisionApp {
    pub name: String,
}

fn compare(what: &str, live: &[String]) -> Comparison {
    if live.is_empty() {
        Comparison::Same
    } else {
        Comparison::Differs(format!("{what} ({})", live.join(", ")))
    }
}

fn plan_undo(live: &[String], record: &Record<Vec<String>>, why: impl FnOnce() -> String) -> Undo {
    match (live.is_empty(), record.original.is_empty()) {
        (true, false) => Undo::Impossible(why()),
        (false, true) => Undo::ChangedByHand,
        // An app that is back may have another version, and so another full name.
        (true, true) | (false, false) => Undo::Nothing,
    }
}

// One that came back after it was removed counts as an edit: the user wants it, and removing it
// can't be undone. One that is there still, in another version, doesn't.
fn part_of(
    app: &impl Kind<State = Vec<String>>,
    live: &Vec<String>,
    record: &Record<Vec<String>>,
) -> Part {
    Part {
        place: app.key(),
        name: app.target(),
        undo: app.plan_undo(live, record),
        is_ours: record.is_ours(),
        is_edited: !live.is_empty() && record.applied.is_empty(),
        is_wanted: Some(live.is_empty()),
    }
}

impl Kind for RemoveApp {
    /// The full names of the packages. Empty is an absent app.
    type State = Vec<String>;

    fn target(&self) -> String {
        format!("Store app {}", self.name)
    }

    fn validate(&self) -> Result<()> {
        check_plain_name(&self.name, "a Store app")
    }

    fn needs_admin(&self) -> bool {
        false
    }

    fn reversible(&self) -> bool {
        false
    }

    fn read(&self, pc: &Pc) -> Result<Vec<String>> {
        pc.apps.installed(&self.name)
    }

    fn compare(&self, live: &Vec<String>) -> Comparison {
        compare(&format!("remove the Store app {}", self.name), live)
    }

    fn write(&self, pc: &Pc, live: &Vec<String>) -> Result<Outcome> {
        for package in live {
            pc.apps.remove(package)?;
        }
        Ok(Outcome::changed())
    }

    fn plan_undo(&self, live: &Vec<String>, record: &Record<Vec<String>>) -> Undo {
        plan_undo(live, record, || {
            format!(
                "{} can't be installed again from here; get it from the Store if you want it",
                self.name
            )
        })
    }

    fn parts(&self, live: &Vec<String>, record: &Record<Vec<String>>) -> Vec<Part> {
        vec![part_of(self, live, record)]
    }

    fn put_back(&self, _: &Pc, _: &Vec<String>, _: &Record<Vec<String>>) -> Result<Outcome> {
        Ok(Outcome::default())
    }
}

impl Kind for DeprovisionApp {
    type State = Vec<String>;

    fn target(&self) -> String {
        format!("Store app {} for new users", self.name)
    }

    fn validate(&self) -> Result<()> {
        check_plain_name(&self.name, "a Store app")
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn reversible(&self) -> bool {
        false
    }

    fn read(&self, pc: &Pc) -> Result<Vec<String>> {
        pc.apps.provisioned(&self.name)
    }

    fn compare(&self, live: &Vec<String>) -> Comparison {
        compare(
            &format!("stop installing {} for new users", self.name),
            live,
        )
    }

    fn write(&self, pc: &Pc, live: &Vec<String>) -> Result<Outcome> {
        for package in live {
            pc.apps.deprovision(package)?;
        }
        Ok(Outcome::changed())
    }

    fn plan_undo(&self, live: &Vec<String>, record: &Record<Vec<String>>) -> Undo {
        plan_undo(live, record, || {
            format!("new users of this PC still won't get {}", self.name)
        })
    }

    fn parts(&self, live: &Vec<String>, record: &Record<Vec<String>>) -> Vec<Part> {
        vec![part_of(self, live, record)]
    }

    fn put_back(&self, _: &Pc, _: &Vec<String>, _: &Record<Vec<String>>) -> Result<Outcome> {
        Ok(Outcome::default())
    }
}

/// The Store apps of this PC. The user's are read all at once and kept until one is removed.
pub struct LiveApps {
    tools: Tools,
    registry: LiveRegistry,
    read: Mutex<Option<BTreeMap<String, Vec<String>>>>,
}

impl LiveApps {
    pub(crate) fn new(tools: Tools) -> Self {
        Self {
            tools,
            registry: LiveRegistry::new(),
            read: Mutex::default(),
        }
    }
}

// `Microsoft.Copilot_1.2.3.0_x64__8wekyb3d8bbwe` is a package of `Microsoft.Copilot`.
fn app_name(full_name: &str) -> &str {
    full_name.split('_').next().unwrap_or(full_name)
}

impl Apps for LiveApps {
    fn installed(&self, name: &str) -> Result<Vec<String>> {
        let mut read = self.read.lock().unwrap();
        if read.is_none() {
            let script = "$ErrorActionPreference = 'Stop'; \
                          Get-AppxPackage | ForEach-Object PackageFullName";
            let listed = self
                .tools
                .windows_powershell(script)
                .context("list the Store apps")?;
            let mut all = BTreeMap::<String, Vec<String>>::new();
            for package in listed.lines().map(str::trim).filter(|l| !l.is_empty()) {
                all.entry(app_name(package).to_lowercase())
                    .or_default()
                    .push(package.to_string());
            }
            *read = Some(all);
        }
        Ok(read
            .as_ref()
            .and_then(|all| all.get(&name.to_lowercase()).cloned())
            .unwrap_or_default())
    }

    fn remove(&self, full_name: &str) -> Result<()> {
        check_plain_name(full_name, "a Store package")?;
        *self.read.lock().unwrap() = None;
        self.tools
            .windows_powershell(&format!(
                "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
                 Remove-AppxPackage -Package '{full_name}'"
            ))
            .with_context(|| format!("remove {full_name}"))?;
        Ok(())
    }

    fn provisioned(&self, name: &str) -> Result<Vec<String>> {
        // `Get-AppxProvisionedPackage` gives the same list and needs an administrator.
        let key = Key::parse(
            "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Appx\\AppxAllUserStore\\Applications",
        )?;
        let listing = self.registry.list(&key)?.unwrap_or_default();
        Ok(listing
            .keys
            .into_iter()
            .filter(|package| app_name(package).eq_ignore_ascii_case(name))
            .collect())
    }

    fn deprovision(&self, full_name: &str) -> Result<()> {
        check_plain_name(full_name, "a Store package")?;
        let package = format!("/PackageName:{full_name}");
        let args = [
            "/Online",
            "/Remove-ProvisionedAppxPackage",
            package.as_str(),
            "/NoRestart",
            "/Quiet",
        ];
        succeeded(&self.tools.run("dism.exe", &args)?, "dism")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    #[test]
    fn a_removed_app_stays_away_and_undo_says_why() {
        let fake = FakePc::default();
        fake.world().installed.insert("App.A_1_x64__h".into());
        fake.world().installed.insert("App.AB_1_x64__h".into());
        fake.world()
            .provisioned
            .insert("App.A_1_neutral_~_h".into());
        let name = "app.a".to_string();
        let (user, new_users) = (RemoveApp { name: name.clone() }, DeprovisionApp { name });
        let pc = fake.pc();
        let mut record = user.record(&pc, None).unwrap();
        let mut record_new = new_users.record(&pc, None).unwrap();
        assert!(user.apply(&pc, &mut record).unwrap().changed);
        assert!(new_users.apply(&pc, &mut record_new).unwrap().changed);
        assert!(!user.apply(&pc, &mut record).unwrap().changed);
        assert_eq!(fake.world().installed.len(), 1);
        assert!(fake.world().provisioned.is_empty());

        let undone = user.undo(&pc, &mut record).unwrap();
        assert!(!undone.changed && undone.notes[0].contains("from the Store"));
        let undone = new_users.undo(&pc, &mut record_new).unwrap();
        assert!(!undone.changed && undone.notes.len() == 1);
        let mut never_there = user.record(&pc, None).unwrap();
        let undone = user.undo(&pc, &mut never_there).unwrap();
        assert_eq!(undone, Outcome::default());
        fake.world().installed.insert("App.A_2_x64__h".into());
        let undone = user.undo(&pc, &mut record).unwrap();
        assert_eq!(undone, Outcome::default());
    }
}

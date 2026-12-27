use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::feature::on_off;
use crate::record::Record;
use crate::registry::{Data, Key, RawValue, RegistryValue, ValueState, shown};
use crate::setting::{Comparison, Kind, Outcome, Part, Undo, registry_place};

// What Task Manager writes for an entry that is turned off: an odd first byte, then the time,
// which is left at zero so that the value is the same each time. An even first byte is on.
const TURNED_OFF: [u8; 12] = [3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const TURNED_ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

const USER_RUN: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// Where Windows finds a startup entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartupSource {
    /// The user's `Run` key.
    #[default]
    Hkcu,
    /// The `Run` key of every user.
    Hklm,
    /// The same for 32-bit programs.
    Hklm32,
    /// The user's Startup folder. The entry's name is that of the file, such as `App.lnk`.
    Folder,
    /// The Startup folder of every user.
    CommonFolder,
}

impl StartupSource {
    fn run_key(self) -> Option<&'static str> {
        match self {
            Self::Hkcu => Some(USER_RUN),
            Self::Hklm => Some("HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Self::Hklm32 => {
                Some("HKLM\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Run")
            }
            Self::Folder | Self::CommonFolder => None,
        }
    }

    fn approved_path(self) -> String {
        let (hive, name) = match self {
            Self::Hkcu => ("HKCU", "Run"),
            Self::Hklm => ("HKLM", "Run"),
            Self::Hklm32 => ("HKLM", "Run32"),
            Self::Folder => ("HKCU", "StartupFolder"),
            Self::CommonFolder => ("HKLM", "StartupFolder"),
        };
        format!(
            "{hive}\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\{name}"
        )
    }

    fn approved_key(self) -> Result<Key> {
        Key::parse(&self.approved_path())
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Folder => "your Startup folder",
            Self::CommonFolder => "the Startup folder of every user",
            _ => self.run_key().unwrap_or_default(),
        }
    }
}

/// Something that starts when the user signs in: an entry of our own, with a `command`, or one that
/// another program made, which is only turned on or off as Task Manager does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Startup {
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub from: StartupSource,
}

fn enabled_by_default() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartupState {
    pub entry: StartupEntry,
    /// Task Manager's value for it.
    pub approved: ValueState,
}

/// The startup entry itself, in the form its source has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartupEntry {
    /// The value in a `Run` key.
    Run(ValueState),
    /// Whether the file is in the Startup folder.
    File(bool),
}

impl StartupState {
    fn exists(&self) -> bool {
        match &self.entry {
            StartupEntry::Run(run) => run.value.is_some(),
            StartupEntry::File(exists) => *exists,
        }
    }

    // A file has nothing in a `Run` key.
    fn run(&self) -> ValueState {
        match &self.entry {
            StartupEntry::Run(run) => run.clone(),
            StartupEntry::File(_) => ValueState {
                value: None,
                missing_keys: Vec::new(),
            },
        }
    }

    fn is_on(&self) -> bool {
        let first = self.approved.value.as_ref().and_then(|v| v.bytes.first());
        first.is_none_or(|byte| byte % 2 == 0)
    }
}

impl Startup {
    /// The `Run` value of an entry with a `command`.
    pub fn run_value(&self) -> Result<Option<RegistryValue>> {
        let (Some(key), Some(command)) = (self.from.run_key(), &self.command) else {
            return Ok(None);
        };
        RegistryValue::new(key, &self.name, Data::text(command)).map(Some)
    }

    // Only an entry with a `command` is written, and that goes in the user's `Run` key.
    fn plan_entry(&self, live: &StartupState, record: &Record<StartupState>) -> Undo {
        let record = record.part(StartupState::run);
        match self.from {
            StartupSource::Hkcu => live
                .run()
                .plan_undo(&record)
                .unless_untouched(&record.part(|run| run.value.clone())),
            _ => Undo::Nothing,
        }
    }

    fn run_place(&self) -> String {
        registry_place(USER_RUN, &self.name)
    }

    fn read_entry(&self, pc: &Pc) -> Result<StartupEntry> {
        let folder = match self.from {
            StartupSource::CommonFolder => &pc.folders.common_startup,
            _ => &pc.folders.startup,
        };
        match self.from.run_key() {
            Some(key) => ValueState::read(&*pc.registry, &Key::parse(key)?, &self.name)
                .map(StartupEntry::Run),
            None => pc
                .files
                .is_file(&folder.join(&self.name))
                .map(StartupEntry::File),
        }
    }
}

impl Kind for Startup {
    type State = StartupState;

    fn target(&self) -> String {
        format!("startup entry {} from {}", self.name, self.from.describe())
    }

    fn places(&self) -> Vec<String> {
        let approved = registry_place(self.from.approved_path(), &self.name);
        let run = self.command.is_some().then(|| self.run_place());
        std::iter::once(approved).chain(run).collect()
    }

    fn parts(&self, live: &StartupState, record: &Record<StartupState>) -> Vec<Part> {
        let approved = Part {
            place: registry_place(self.from.approved_path(), &self.name),
            name: format!("the on or off of {}", self.target()),
            undo: plan_approved(live, record),
            is_ours: record.part(|state| state.approved.value.clone()).is_ours(),
            is_edited: Undo::of(&live.is_on(), &record.part(StartupState::is_on))
                == Undo::ChangedByHand,
            is_wanted: Some(live.is_on() == self.enable),
        };
        let runs = record.part(StartupState::run);
        let run = Part {
            place: self.run_place(),
            name: format!("the command of {}", self.target()),
            undo: self.plan_entry(live, record),
            is_ours: runs.part(|run| run.value.clone()).is_ours(),
            is_edited: live.run().plan_undo(&runs) == Undo::ChangedByHand,
            is_wanted: self
                .command
                .as_ref()
                .map(|command| live.run().is(Data::text(command).to_raw().as_ref())),
        };
        let has_run = self.from == StartupSource::Hkcu;
        std::iter::once(approved)
            .chain(has_run.then_some(run))
            .collect()
    }

    fn copy_parts(&self, from: &StartupState, to: &mut StartupState, at: &[String]) {
        if at.contains(&registry_place(self.from.approved_path(), &self.name)) {
            to.approved = from.approved.clone();
        }
        if at.contains(&self.run_place()) {
            to.entry = from.entry.clone();
        }
    }

    fn validate(&self) -> Result<()> {
        let name = &self.name;
        let file = self.from.run_key().is_none();
        if name.is_empty()
            || name.contains(char::is_control)
            || (file && Path::new(name).file_name() != Some(name.as_ref()))
        {
            bail!("not the name of a startup entry: {name:?}");
        }
        match &self.command {
            Some(_) if self.from != StartupSource::Hkcu => {
                bail!("startup entry {name}: a command goes in your own Run key, from = \"hkcu\"")
            }
            Some(command) if command.trim().is_empty() || command.contains(char::is_control) => {
                bail!("startup entry {name}: not a command line: {command:?}")
            }
            _ => Ok(()),
        }
    }

    fn needs_admin(&self) -> bool {
        !matches!(self.from, StartupSource::Hkcu | StartupSource::Folder)
    }

    fn read(&self, pc: &Pc) -> Result<StartupState> {
        Ok(StartupState {
            entry: self.read_entry(pc)?,
            approved: ValueState::read(&*pc.registry, &self.from.approved_key()?, &self.name)?,
        })
    }

    fn check_state(&self, recorded: &StartupState) -> Result<()> {
        recorded.approved.check(&self.from.approved_key()?)?;
        match (&recorded.entry, self.from.run_key()) {
            (StartupEntry::Run(run), Some(key)) => run.check(&Key::parse(key)?),
            (StartupEntry::File(_), None) => Ok(()),
            _ => bail!(
                "the recorded state isn't of an entry from {}",
                self.from.describe()
            ),
        }
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        pc.registry.check_write(&self.from.approved_key()?)
    }

    fn merge(
        &self,
        record: &Record<StartupState>,
        before: &StartupState,
        after: &StartupState,
    ) -> (StartupState, StartupState) {
        let run = record.part(StartupState::run);
        let (run_first, run_last) = run.merged_placed(&before.run(), &after.run());
        let entry = |now: &StartupState, run| match now.entry {
            StartupEntry::Run(_) => StartupEntry::Run(run),
            StartupEntry::File(exists) => StartupEntry::File(exists),
        };
        let approved = record.part(|state| state.approved.clone());
        let (approved_first, approved_last) =
            approved.merged_placed(&before.approved, &after.approved);
        (
            StartupState {
                entry: entry(before, run_first),
                approved: approved_first,
            },
            StartupState {
                entry: entry(after, run_last),
                approved: approved_last,
            },
        )
    }

    fn compare(&self, live: &StartupState) -> Comparison {
        if let (Some(command), StartupEntry::Run(run)) = (&self.command, &live.entry) {
            let wanted = Data::text(command).to_raw();
            if !run.is(wanted.as_ref()) {
                return Comparison::Differs(format!(
                    "startup entry {}: {} -> {}",
                    self.name,
                    shown(run.value.as_ref()),
                    shown(wanted.as_ref())
                ));
            }
        }
        if live.is_on() == self.enable {
            return Comparison::Same;
        }
        Comparison::Differs(format!(
            "startup entry {}: {} -> {}",
            self.name,
            on_off(live.is_on()),
            on_off(self.enable)
        ))
    }

    fn remark(&self, live: &StartupState) -> Option<String> {
        let ours = self.command.is_some();
        (!live.exists() && !ours).then(|| {
            format!(
                "{} has no entry {}, so nothing starts it now",
                self.from.describe(),
                self.name
            )
        })
    }

    fn write(&self, pc: &Pc, live: &StartupState) -> Result<Outcome> {
        if let Some(wanted) = self.run_value()?
            && let Some(command) = wanted.value.to_raw()
        {
            pc.registry.set(&wanted.key, &wanted.name, &command)?;
        }
        if live.is_on() != self.enable {
            let data = if self.enable { TURNED_ON } else { TURNED_OFF };
            let key = self.from.approved_key()?;
            pc.registry
                .set(&key, &self.name, &RawValue::binary(&data))?;
        }
        Ok(Outcome::changed())
    }

    fn plan_undo(&self, live: &StartupState, record: &Record<StartupState>) -> Undo {
        Undo::of_parts([self.plan_entry(live, record), plan_approved(live, record)])
    }

    fn tells_each_part(&self) -> bool {
        true
    }

    fn after_lost_apply(&self, applied: &StartupState, live: &StartupState) -> StartupState {
        let mut left = applied.clone();
        if let Some(command) = &self.command {
            left.entry = StartupEntry::Run(
                live.run()
                    .after_lost_write(&applied.run(), Data::text(command).to_raw()),
            );
        }
        if live.is_on() == self.enable && applied.is_on() != self.enable {
            left.approved = live.approved.clone();
        }
        left
    }

    fn put_back(
        &self,
        pc: &Pc,
        live: &StartupState,
        record: &Record<StartupState>,
    ) -> Result<Outcome> {
        let (registry, original) = (&*pc.registry, &record.original);
        if plan_approved(live, record) == Undo::PutBack {
            let key = self.from.approved_key()?;
            original.approved.put_back(registry, &key, &self.name)?;
        }
        if self.plan_entry(live, record) == Undo::PutBack
            && let (Some(key), StartupEntry::Run(run)) = (self.from.run_key(), &original.entry)
        {
            run.put_back(registry, &Key::parse(key)?, &self.name)?;
        }
        Ok(Outcome::changed())
    }
}

// Windows writes a time into its value and makes one for a new entry, so what counts as a hand
// edit is that the entry was turned on or off.
fn plan_approved(live: &StartupState, record: &Record<StartupState>) -> Undo {
    let (original, applied) = (&record.original, &record.applied);
    let approved = record.part(|state| state.approved.clone());
    let made_by_us = original.run().value.is_none() && applied.run().value.is_some();
    match live
        .approved
        .plan_undo(&approved)
        .unless_untouched(&approved.part(|state| state.value.clone()))
    {
        Undo::ChangedByHand if live.is_on() == original.is_on() => Undo::Nothing,
        Undo::ChangedByHand if live.is_on() == applied.is_on() => Undo::PutBack,
        // An entry of ours that the user turned off is still ours to take away.
        Undo::ChangedByHand if made_by_us => Undo::Nothing,
        plan => plan,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    fn off(name: &str, from: StartupSource) -> Startup {
        Startup {
            name: name.into(),
            enable: false,
            command: None,
            from,
        }
    }

    fn put(pc: &Pc, key: &str, name: &str, value: RawValue) {
        pc.registry
            .set(&Key::parse(key).unwrap(), name, &value)
            .unwrap();
    }

    #[test]
    fn each_source_is_turned_off_where_task_manager_does_it() {
        for (from, hive, key) in [
            (StartupSource::Hkcu, "hkcu", "run"),
            (StartupSource::Hklm, "hklm", "run"),
            (StartupSource::Hklm32, "hklm", "run32"),
            (StartupSource::Folder, "hkcu", "startupfolder"),
            (StartupSource::CommonFolder, "hklm", "startupfolder"),
        ] {
            let fake = FakePc::default();
            let entry = off("App.lnk", from);
            let done = entry.apply_once(&fake.pc()).unwrap();
            assert!(done.changed);
            assert_eq!(done.notes.len(), 1, "an entry that isn't there is reported");
            let key = format!(
                "{hive}\\software\\microsoft\\windows\\currentversion\\explorer\\startupapproved\\{key}"
            );
            let world = fake.world();
            assert_eq!(
                world.registry[&key]["app.lnk"].1,
                RawValue::binary(&TURNED_OFF)
            );
            assert_eq!(entry.needs_admin(), hive == "hklm");
        }
    }

    #[test]
    fn an_entry_that_task_manager_turned_off_is_off_already() {
        let pc = FakePc::default().pc();
        let entry = off("Steam", StartupSource::Hkcu);
        put(
            &pc,
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "Steam",
            RawValue::text("s"),
        );
        let key = entry.from.approved_key().unwrap().to_string();
        put(
            &pc,
            &key,
            "Steam",
            RawValue::binary(&[3, 0, 0, 0, 9, 8, 7, 6, 5, 4, 3, 2]),
        );
        let done = entry.apply_once(&pc).unwrap();
        assert_eq!(done, Outcome::default());
    }

    #[test]
    fn our_own_entry_is_turned_on_again_and_taken_away() {
        let fake = FakePc::default();
        let pc = fake.pc();
        let entry = Startup {
            name: "Arke".into(),
            enable: true,
            command: Some("\"C:\\a.exe\" --background".into()),
            from: StartupSource::Hkcu,
        };
        let key = entry.from.approved_key().unwrap().to_string();
        put(&pc, &key, "Arke", RawValue::binary(&TURNED_OFF));
        let before = fake.world().clone();
        let mut record = entry.record(&pc, None).unwrap();
        entry.apply(&pc, &mut record).unwrap();
        assert!(entry.read(&pc).unwrap().is_on());
        assert!(!entry.apply(&pc, &mut record).unwrap().changed);
        entry.undo(&pc, &mut record).unwrap();
        assert_eq!(*fake.world(), before);
    }

    #[test]
    fn what_windows_and_the_program_write_is_no_hand_edit() {
        let pc = FakePc::default().pc();
        let ours = Startup {
            name: "Arke".into(),
            enable: true,
            command: Some("arke.exe".into()),
            from: StartupSource::Hkcu,
        };
        let theirs = off("Steam", StartupSource::Hkcu);
        put(&pc, USER_RUN, "Steam", RawValue::text("steam 1"));
        let approved = ours.from.approved_key().unwrap().to_string();
        let mut undone = Vec::new();
        for entry in [&ours, &theirs] {
            let mut record = entry.record(&pc, None).unwrap();
            entry.apply(&pc, &mut record).unwrap();
            undone.push((entry, record));
        }
        put(&pc, &approved, "Arke", RawValue::binary(&TURNED_ON));
        put(&pc, USER_RUN, "Steam", RawValue::text("steam 2"));
        put(&pc, &approved, "Steam", RawValue::binary(&[3, 0, 0, 0, 7]));
        for (entry, record) in &mut undone {
            let done = entry.undo(&pc, record).unwrap();
            assert!(done.changed && done.changed_by_hand.is_none());
        }
        assert!(!ours.read(&pc).unwrap().exists());
        let steam = theirs.read(&pc).unwrap();
        assert!(steam.is_on());
        let StartupEntry::Run(run) = steam.entry else {
            panic!("not in a Run key")
        };
        assert_eq!(run.value, Some(RawValue::text("steam 2")));
    }

    #[test]
    fn a_file_in_the_startup_folder_counts_as_an_entry() {
        let pc = FakePc::default().pc();
        let file = pc.folders.startup.join("App.lnk");
        pc.files.write(&file, b"").unwrap();
        let entry = off("App.lnk", StartupSource::Folder);
        let live = entry.read(&pc).unwrap();
        assert!(live.exists() && entry.remark(&live).is_none());
        assert!(
            off("..\\App.lnk", StartupSource::Folder)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn a_command_goes_only_in_the_users_run_key() {
        let mut entry = off("X", StartupSource::Hklm);
        entry.command = Some("x.exe".into());
        assert!(entry.validate().is_err());
        entry.from = StartupSource::Hkcu;
        entry.validate().unwrap();
        entry.command = Some(" ".into());
        assert!(entry.validate().is_err());
    }
}

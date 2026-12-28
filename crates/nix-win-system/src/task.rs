mod definition;
mod live;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub(crate) use definition::without_enabled;
pub use definition::{Day, RunLevel, TaskDefinition, Trigger};
use definition::{is_complete, is_ours};
pub use live::LiveTasks;

use sha2::{Digest, Sha256};

use crate::Pc;
use crate::feature::on_off;
use crate::record::{Placed, Record};
use crate::setting::{Comparison, Kind, Outcome, Part, Undo};

/// A task as the Task Scheduler has it.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundTask {
    pub enabled: bool,
    pub xml: String,
}

pub trait Tasks: Send + Sync {
    fn get(&self, path: &str) -> Result<Option<FoundTask>>;
    /// Refuse a definition that Windows wouldn't take. It makes no task.
    fn check(&self, xml: &str) -> Result<()>;
    /// Make the task, or replace it.
    fn register(&self, path: &str, xml: &str) -> Result<()>;
    fn set_enabled(&self, path: &str, enabled: bool) -> Result<()>;
    fn delete(&self, path: &str) -> Result<()>;
    fn folder_exists(&self, path: &str) -> Result<bool>;
    fn create_folder(&self, path: &str) -> Result<()>;
    /// Delete a folder without tasks and folders. Any other stays.
    fn delete_folder_if_empty(&self, path: &str) -> Result<()>;
}

fn enabled_by_default() -> bool {
    true
}

/// Whether a task is enabled, and with `create` the whole task, which nix-win then owns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduledTask {
    /// Its folders and name, such as `\Microsoft\Windows\Example`.
    pub path: String,
    #[serde(default = "enabled_by_default")]
    pub enable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<TaskDefinition>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskState {
    #[serde(with = "crate::found")]
    pub task: Option<TaskFound>,
    /// The folders that weren't there either, the topmost first.
    pub missing_folders: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskFound {
    pub enabled: bool,
    /// The whole task, for one that nix-win made.
    #[serde(with = "crate::found")]
    pub own_xml: Option<String>,
    /// Tells one task of someone else from the next one, within a run. An app may make its own
    /// anew at any time, so two states are the same whatever this says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub their_version: Option<String>,
}

impl PartialEq for TaskFound {
    fn eq(&self, other: &Self) -> bool {
        (self.enabled, &self.own_xml) == (other.enabled, &other.own_xml)
    }
}

// After a run that told no end: it may have deleted the task that nix-win made, and what is there
// may have come only then. So nix-win doesn't count its own as there, and never replaces theirs.
fn left_to_them(live: &TaskState, applied: &TaskState) -> TaskState {
    let mut left = applied.clone();
    if live.is_theirs()
        && let Some(task) = &mut left.task
    {
        task.own_xml = None;
    }
    left
}

fn version_of(xml: &str) -> String {
    let hash = Sha256::digest(without_enabled(xml));
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn folders(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('\\')
        .map(|(at, _)| &path[..at])
        .filter(|folder| !folder.is_empty())
}

impl Placed for TaskState {
    type Place = String;

    fn same(&self, other: &Self) -> bool {
        self.task == other.task
    }

    fn missing(&mut self) -> &mut Vec<String> {
        &mut self.missing_folders
    }
}

impl TaskFound {
    // `last` where a write changed nothing: what is there then may be the work of someone else.
    fn written(&self, before: &Self, last: &Self) -> Self {
        let pick = |changed| if changed { self } else { last };
        Self {
            enabled: pick(self.enabled != before.enabled).enabled,
            own_xml: pick(self.own_xml != before.own_xml).own_xml.clone(),
            their_version: None,
        }
    }
}

impl TaskState {
    // Whether there is a task, and the whole of one that nix-win made.
    fn definition(&self) -> Option<Option<String>> {
        self.task.as_ref().map(|task| task.own_xml.clone())
    }

    fn is_on(&self) -> Option<bool> {
        self.task.as_ref().map(|task| task.enabled)
    }

    fn is_theirs(&self) -> bool {
        self.definition() == Some(None)
    }
}

impl ScheduledTask {
    fn is_on_place(&self) -> String {
        format!("{} is on", self.key())
    }

    fn register(&self, pc: &Pc, xml: &str, enabled: bool) -> Result<()> {
        for folder in folders(&self.path) {
            if !pc.tasks.folder_exists(folder)? {
                pc.tasks.create_folder(folder)?;
            }
        }
        pc.tasks.register(&self.path, xml)?;
        pc.tasks.set_enabled(&self.path, enabled)
    }
}

impl Kind for ScheduledTask {
    type State = TaskState;

    fn target(&self) -> String {
        format!("task {}", self.path)
    }

    fn places(&self) -> Vec<String> {
        let definition = self.create.is_some().then(|| self.key());
        definition.into_iter().chain([self.is_on_place()]).collect()
    }

    // A task that nix-win made goes as a whole, so whether it is on goes with it.
    fn parts(&self, live: &TaskState, record: &Record<TaskState>) -> Vec<Part> {
        let undo = self.plan_undo(live, record);
        let (definition, is_on) = (
            record.part(TaskState::definition),
            record.part(TaskState::is_on),
        );
        let is_another = Undo::of(&live.definition(), &definition) == Undo::ChangedByHand;
        let is_switched = Undo::of(&live.is_on(), &is_on) == Undo::ChangedByHand;
        let is_whole = definition.is_ours();
        let only = |it: bool| if it { undo.clone() } else { Undo::Nothing };
        let made = |xml: Option<String>| xml.and_then(|xml| TaskDefinition::from_xml(&xml));
        vec![
            Part {
                place: self.key(),
                name: self.target(),
                undo: only(is_whole),
                is_ours: definition.is_ours(),
                is_edited: is_another,
                is_wanted: self
                    .create
                    .as_ref()
                    .map(|wanted| live.definition().and_then(made).as_ref() == Some(wanted)),
            },
            Part {
                place: self.is_on_place(),
                name: format!("the on or off of {}", self.target()),
                undo: match &record.original.task {
                    // The task from before comes back, on or off as the user turned this one.
                    Some(first)
                        if first.own_xml.is_some() && undo == Undo::PutBack && is_switched =>
                    {
                        Undo::ChangedByHand
                    }
                    _ => only(!is_whole),
                },
                is_ours: is_on.is_ours(),
                is_edited: is_switched && live.task.is_some(),
                is_wanted: Some(live.is_on().is_none_or(|on| on == self.enable)),
            },
        ]
    }

    fn copy_parts(&self, from: &TaskState, to: &mut TaskState, at: &[String]) {
        if at.contains(&self.key()) {
            match (&from.task, &mut to.task) {
                (Some(from), Some(to)) => to.own_xml = from.own_xml.clone(),
                _ => to.task = from.task.clone(),
            }
            to.missing_folders = from.missing_folders.clone();
        }
        if at.contains(&self.is_on_place())
            && let (Some(from), Some(to)) = (&from.task, &mut to.task)
        {
            to.enabled = from.enabled;
        }
    }

    fn validate(&self) -> Result<()> {
        let path = &self.path;
        let bad = |c: char| c.is_control() || "/:*?\"<>|".contains(c);
        let whole = path.strip_prefix('\\').is_some_and(|rest| {
            rest.split('\\')
                .all(|part| !part.is_empty() && part != "." && part != "..")
        });
        if !whole || path.len() > 260 || path.contains(bad) {
            bail!("not the path of a task, such as \\Folder\\Name: {path:?}");
        }
        match &self.create {
            Some(task) => task.validate().with_context(|| format!("task {path}")),
            None => Ok(()),
        }
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn read(&self, pc: &Pc) -> Result<TaskState> {
        if let Some(found) = pc.tasks.get(&self.path)? {
            let own = is_ours(&found.xml);
            return Ok(TaskState {
                task: Some(TaskFound {
                    enabled: found.enabled,
                    own_xml: own.then(|| without_enabled(&found.xml)),
                    their_version: (!own).then(|| version_of(&found.xml)),
                }),
                missing_folders: Vec::new(),
            });
        }
        let mut missing_folders = Vec::new();
        for folder in folders(&self.path) {
            if !missing_folders.is_empty() || !pc.tasks.folder_exists(folder)? {
                missing_folders.push(folder.to_string());
            }
        }
        Ok(TaskState {
            task: None,
            missing_folders,
        })
    }

    fn check_state(&self, recorded: &TaskState) -> Result<()> {
        let path = self.path.to_lowercase();
        let folders: Vec<&str> = folders(&path).collect();
        let own = recorded
            .task
            .as_ref()
            .and_then(|task| task.own_xml.as_ref());
        if !recorded
            .missing_folders
            .iter()
            .all(|folder| folders.contains(&folder.to_lowercase().as_str()))
            || own.is_some_and(|xml| !is_complete(xml))
        {
            bail!("the recorded state isn't that of the task {}", self.path);
        }
        Ok(())
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        match &self.create {
            Some(wanted) => pc.tasks.check(&wanted.to_xml(&pc.user_sid)),
            None => Ok(()),
        }
    }

    // Only the record tells whose place it is: a task that was made again has no mark of nix-win's.
    fn check_replaces(&self, live: &TaskState, record: &Record<TaskState>) -> Result<()> {
        let (original, applied) = (record.original.definition(), record.applied.definition());
        let made_one = matches!(applied, Some(Some(_))) && applied != original;
        if self.create.is_some() && live.is_theirs() && !made_one {
            bail!(
                "a task that nix-win didn't make is at {}; rename yours or delete that one",
                self.path
            );
        }
        Ok(())
    }

    fn is_same_version(&self, one: &TaskState, other: &TaskState) -> bool {
        let version = |state: &TaskState| state.task.as_ref()?.their_version.clone();
        version(one) == version(other)
    }

    fn check_put_back(&self, pc: &Pc, original: &TaskState) -> Result<()> {
        let task = original.task.as_ref();
        match task.and_then(|task| task.own_xml.as_ref()) {
            Some(xml) => pc.tasks.check(xml),
            None => Ok(()),
        }
    }

    fn merge(
        &self,
        record: &Record<TaskState>,
        before: &TaskState,
        after: &TaskState,
    ) -> (TaskState, TaskState) {
        let state = |task| TaskState {
            task: Some(task),
            missing_folders: Vec::new(),
        };
        match (&record.original.task, &record.applied.task) {
            (Some(first), Some(_)) => {
                let (Some(was), Some(is)) = (&before.task, &after.task) else {
                    // A task that someone else made can't be made again once it is gone.
                    return match first.own_xml {
                        None if before.task.is_none() => (before.clone(), after.clone()),
                        _ => record.merged_placed(before, after),
                    };
                };
                let part = record.part(|state| state.task.clone().unwrap_or_else(|| first.clone()));
                let enabled = part.part(|task| task.enabled);
                let enabled = enabled.merged(&was.enabled, &is.enabled);
                let own_xml = part.part(|task| task.own_xml.clone());
                let own_xml = own_xml.merged(&was.own_xml, &is.own_xml);
                let both = |enabled, own_xml| {
                    state(TaskFound {
                        enabled,
                        own_xml,
                        their_version: None,
                    })
                };
                (both(enabled.0, own_xml.0), both(enabled.1, own_xml.1))
            }
            (None, Some(last)) => {
                let (first, applied) = record.merged_placed(before, after);
                match (&before.task, &applied.task) {
                    (Some(was), Some(is)) if before != after => {
                        (first, state(is.written(was, last)))
                    }
                    _ => (first, applied),
                }
            }
            _ => record.merged_placed(before, after),
        }
    }

    fn compare(&self, live: &TaskState) -> Comparison {
        let path = &self.path;
        let (found, wanted) = match (&live.task, &self.create) {
            (None, None) => return Comparison::NotHere(format!("this PC has no task {path}")),
            (None, Some(_)) => return Comparison::Differs(format!("create the task {path}")),
            (Some(found), wanted) => (found, wanted),
        };
        if let Some(wanted) = wanted {
            let Some(xml) = &found.own_xml else {
                return Comparison::Differs(format!(
                    "replace the task {path}, which nix-win didn't make, by one that runs {}",
                    wanted.command()
                ));
            };
            let found = TaskDefinition::from_xml(xml);
            if found.as_ref() != Some(wanted) {
                let (is, will) = (found.map(|found| found.command()), wanted.command());
                let how = match is {
                    Some(is) if is != will => format!(": {is} -> {will}"),
                    Some(_) => format!(", which runs {will}"),
                    None => format!(", so that it runs {will}"),
                };
                return Comparison::Differs(format!("change the task {path}{how}"));
            }
        }
        if found.enabled == self.enable {
            return Comparison::Same;
        }
        Comparison::Differs(format!(
            "task {path}: {} -> {}",
            on_off(found.enabled),
            on_off(self.enable)
        ))
    }

    fn write(&self, pc: &Pc, _: &TaskState) -> Result<Outcome> {
        match &self.create {
            Some(wanted) => self.register(pc, &wanted.to_xml(&pc.user_sid), self.enable)?,
            None => pc.tasks.set_enabled(&self.path, self.enable)?,
        }
        Ok(Outcome::changed())
    }

    fn plan_undo(&self, live: &TaskState, record: &Record<TaskState>) -> Undo {
        let (original, applied) = (&record.original, &record.applied);
        let is_own = |found: &TaskFound| found.own_xml.is_some();
        let xml = |state: &TaskState| state.task.as_ref().and_then(|task| task.own_xml.clone());
        let is_as_applied = xml(live).is_some() && xml(live) == xml(applied);
        match Undo::of(&live.task, &record.part(|state| state.task.clone())) {
            // One that nix-win made is still its own when someone turned it on or off.
            Undo::ChangedByHand if is_as_applied && xml(original) != xml(applied) => Undo::PutBack,
            // There are still the empty folders that nix-win made.
            Undo::Nothing if original != applied && live != original && live.task.is_none() => {
                Undo::PutBack
            }
            // An undo that may have ended between its two writes: the task is back, but not yet
            // turned off. Where nothing is in doubt, someone else turned it on.
            Undo::ChangedByHand
                if record.in_doubt()
                    && xml(live).is_some()
                    && xml(live) == xml(original)
                    && xml(live) != xml(applied) =>
            {
                Undo::PutBack
            }
            // A task that someone else made is never deleted, and can't be made again.
            Undo::PutBack
                if live.task.as_ref().map(is_own) != original.task.as_ref().map(is_own)
                    && !live.task.as_ref().is_some_and(is_own) =>
            {
                Undo::ChangedByHand
            }
            undo => undo,
        }
    }

    fn tells_each_part(&self) -> bool {
        self.create.is_none()
    }

    fn after_lost_apply(&self, applied: &TaskState, live: &TaskState) -> TaskState {
        if self.create.is_none() && live.task.is_some() {
            let mut left = left_to_them(live, applied);
            if live.is_on() == Some(self.enable) {
                self.copy_parts(live, &mut left, &[self.is_on_place()]);
            }
            return left;
        }
        let xml = |state: &TaskState| state.task.as_ref().and_then(|task| task.own_xml.clone());
        let is_new = xml(live) != xml(applied);
        let made = xml(live).and_then(|xml| TaskDefinition::from_xml(&xml));
        if self.compare(live) == Comparison::Same
            || (is_new && made.is_some() && made == self.create)
        {
            let mut left = live.clone();
            // It is on when it is made, and turned off only after that. Someone else turned it off.
            if let Some(task) = &mut left.task {
                task.enabled |= self.enable;
            }
            return left;
        }
        // The folders are made before the task.
        TaskState {
            missing_folders: match live.task {
                None => live.missing_folders.clone(),
                Some(_) => applied.missing_folders.clone(),
            },
            ..applied.clone()
        }
    }

    fn after_lost_undo(&self, live: &TaskState, record: &Record<TaskState>) -> TaskState {
        let is_back = matches!(live.definition(), Some(Some(_)))
            && live.definition() == record.original.definition();
        if is_back && live.definition() != record.applied.definition() {
            // It is on when it is made again, and turned off only after that.
            return live.clone();
        }
        left_to_them(live, &record.applied)
    }

    fn put_back(&self, pc: &Pc, live: &TaskState, record: &Record<TaskState>) -> Result<Outcome> {
        let original = &record.original;
        match &original.task {
            Some(TaskFound {
                enabled,
                own_xml: Some(xml),
                ..
            }) => {
                let is_turned = |now: &&TaskFound| {
                    let applied = record.applied.task.as_ref();
                    applied.is_some_and(|applied| {
                        applied.own_xml == now.own_xml && applied.enabled != now.enabled
                    })
                };
                let now = live.task.as_ref().filter(is_turned);
                let enabled = now.map_or(*enabled, |now| now.enabled);
                self.register(pc, xml, enabled)?;
            }
            Some(TaskFound { enabled, .. }) => pc.tasks.set_enabled(&self.path, *enabled)?,
            None if live.task.is_some() => pc.tasks.delete(&self.path)?,
            None => {}
        }
        for folder in original.missing_folders.iter().rev() {
            pc.tasks.delete_folder_if_empty(folder)?;
        }
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    fn owned(program: &str) -> ScheduledTask {
        ScheduledTask {
            path: "\\nix-win\\Test".into(),
            enable: true,
            create: Some(TaskDefinition {
                program: program.into(),
                arguments: None,
                working_directory: None,
                description: None,
                run_level: RunLevel::User,
                triggers: vec![Trigger::Logon],
            }),
        }
    }

    #[test]
    fn an_owned_task_is_made_changed_and_deleted() {
        let fake = FakePc::default();
        let pc = fake.pc();
        let first = owned("C:\\a.exe");
        let mut record = first.record(&pc, None).unwrap();
        assert_eq!(record.original.missing_folders, ["\\nix-win"]);
        first.apply(&pc, &mut record).unwrap();
        assert!(!first.apply(&pc, &mut record).unwrap().changed);
        let second = owned("C:\\b.exe");
        assert!(second.apply(&pc, &mut record).unwrap().changed);
        assert!(!second.apply(&pc, &mut record).unwrap().changed);
        assert!(matches!(
            first.compare(&first.read(&pc).unwrap()),
            Comparison::Differs(_)
        ));
        second.undo(&pc, &mut record).unwrap();
        assert_eq!(*fake.world(), Default::default());
    }

    #[test]
    fn a_task_of_someone_else_is_never_replaced_or_deleted() {
        let fake = FakePc::default();
        let pc = fake.pc();
        let theirs = FoundTask {
            enabled: true,
            xml: "<Task><RegistrationInfo><Author>AMD</Author></RegistrationInfo></Task>".into(),
        };
        let wanted = owned("C:\\a.exe");
        let mut from_absent = wanted.record(&pc, None).unwrap();
        fake.world()
            .tasks
            .insert(wanted.path.to_lowercase(), theirs);
        let before = fake.world().clone();
        let mut from_theirs = wanted.record(&pc, None).unwrap();
        assert!(wanted.apply(&pc, &mut from_theirs).is_err());
        let mut as_if_ours = from_absent.clone();
        as_if_ours.applied = from_theirs.applied;
        for (record, is_told) in [(&mut from_absent, false), (&mut as_if_ours, true)] {
            let undone = wanted.undo(&pc, record).unwrap();
            assert_eq!(undone.changed_by_hand.is_some(), is_told);
            assert!(!undone.changed);
        }
        assert_eq!(*fake.world(), before);

        let switched_off = ScheduledTask {
            enable: false,
            create: None,
            ..wanted
        };
        let mut record = switched_off.record(&pc, None).unwrap();
        assert!(switched_off.apply(&pc, &mut record).unwrap().changed);
        switched_off.undo(&pc, &mut record).unwrap();
        assert_eq!(*fake.world(), before);
    }

    #[test]
    fn paths_are_checked() {
        for path in ["", "Name", "\\", "\\a\\", "\\a\\..\\b", "\\a/b", "\\a\"b"] {
            let task = ScheduledTask {
                path: path.into(),
                enable: true,
                create: None,
            };
            assert!(task.validate().is_err(), "{path:?}");
        }
    }
}

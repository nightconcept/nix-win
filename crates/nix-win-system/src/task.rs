mod definition;
mod live;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use definition::is_ours;
pub use definition::{Day, RunLevel, TaskDefinition, Trigger};
pub use live::LiveTasks;

use crate::Pc;
use crate::feature::on_off;
use crate::setting::{Comparison, Kind, Outcome, Undo};

/// A task as the Task Scheduler has it.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundTask {
    pub enabled: bool,
    pub xml: String,
}

pub trait Tasks: Send + Sync {
    fn get(&self, path: &str) -> Result<Option<FoundTask>>;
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskFound {
    pub enabled: bool,
    /// The whole task, for one that nix-win made.
    #[serde(with = "crate::found")]
    pub own_xml: Option<String>,
}

fn folders(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('\\')
        .map(|(at, _)| &path[..at])
        .filter(|folder| !folder.is_empty())
}

impl ScheduledTask {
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
                    own_xml: own.then_some(found.xml),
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
        let folders: Vec<&str> = folders(&self.path).collect();
        let own = recorded
            .task
            .as_ref()
            .and_then(|task| task.own_xml.as_ref());
        if !recorded
            .missing_folders
            .iter()
            .all(|f| folders.contains(&f.as_str()))
            || own.is_some_and(|xml| !is_ours(xml))
        {
            bail!("the recorded state isn't that of the task {}", self.path);
        }
        Ok(())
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
                    "create the task {path}, but one that nix-win didn't make is there"
                ));
            };
            if TaskDefinition::from_xml(xml).as_ref() != Some(wanted) {
                return Comparison::Differs(format!("change the task {path}"));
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

    fn write(&self, pc: &Pc, live: &TaskState) -> Result<Outcome> {
        match (&self.create, &live.task) {
            (Some(_), Some(TaskFound { own_xml: None, .. })) => bail!(
                "a task that nix-win didn't make is at {}; rename yours or delete that one",
                self.path
            ),
            (Some(wanted), _) => self.register(pc, &wanted.to_xml(&pc.user_sid), self.enable)?,
            (None, _) => pc.tasks.set_enabled(&self.path, self.enable)?,
        }
        Ok(Outcome::changed())
    }

    fn plan_undo(&self, live: &TaskState, original: &TaskState, applied: &TaskState) -> Undo {
        let is_own = |found: &TaskFound| found.own_xml.is_some();
        match Undo::of(&live.task, &original.task, &applied.task) {
            // There are still the empty folders that nix-win made.
            Undo::Nothing if live != original && live.task.is_none() => Undo::PutBack,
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

    fn put_back(
        &self,
        pc: &Pc,
        live: &TaskState,
        original: &TaskState,
        _: &TaskState,
    ) -> Result<Outcome> {
        match &original.task {
            Some(TaskFound {
                enabled,
                own_xml: Some(xml),
            }) => self.register(pc, xml, *enabled)?,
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
        let original = first.read(&pc).unwrap();
        assert_eq!(original.missing_folders, ["\\nix-win"]);
        first.apply(&pc).unwrap();
        assert!(!first.apply(&pc).unwrap().changed);
        let second = owned("C:\\b.exe");
        assert!(second.apply(&pc).unwrap().changed);
        assert!(!second.apply(&pc).unwrap().changed);
        assert!(matches!(
            first.compare(&first.read(&pc).unwrap()),
            Comparison::Differs(_)
        ));
        let applied = second.read(&pc).unwrap();
        second.undo(&pc, &original, &applied).unwrap();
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
        let absent = wanted.read(&pc).unwrap();
        fake.world()
            .tasks
            .insert(wanted.path.to_lowercase(), theirs);
        let before = fake.world().clone();
        assert!(wanted.apply(&pc).is_err());
        let theirs = wanted.read(&pc).unwrap();
        for applied in [&absent, &theirs] {
            let undone = wanted.undo(&pc, &absent, applied).unwrap();
            assert!(undone.changed_by_hand.is_some() && !undone.changed);
        }
        assert_eq!(*fake.world(), before);

        let switched_off = ScheduledTask {
            enable: false,
            create: None,
            ..wanted
        };
        let original = switched_off.read(&pc).unwrap();
        assert!(switched_off.apply(&pc).unwrap().changed);
        let applied = switched_off.read(&pc).unwrap();
        switched_off.undo(&pc, &original, &applied).unwrap();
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

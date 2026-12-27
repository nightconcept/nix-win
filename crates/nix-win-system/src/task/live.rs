use anyhow::{Context, Result};
use windows::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::TaskScheduler::{
    IRegisteredTask, ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE,
    TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::BSTR;

use super::{FoundTask, Tasks};
use crate::win::Com;

/// The Task Scheduler of this PC.
pub struct LiveTasks;

fn missing(error: &windows::core::Error) -> bool {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
        .iter()
        .any(|code: &WIN32_ERROR| code.to_hresult() == error.code())
}

fn service() -> Result<ITaskService> {
    let none = VARIANT::default();
    // SAFETY: COM is ready, which the callers' `Com` holds.
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        service.Connect(&none, &none, &none, &none)?;
        Ok(service)
    }
}

fn root() -> Result<ITaskFolder> {
    // SAFETY: COM is ready, which the callers' `Com` holds.
    unsafe { service()?.GetFolder(&BSTR::from("\\")) }.context("open the Task Scheduler")
}

fn find(path: &str) -> Result<Option<IRegisteredTask>> {
    // SAFETY: COM is ready, which the callers' `Com` holds.
    match unsafe { root()?.GetTask(&BSTR::from(path)) } {
        Ok(task) => Ok(Some(task)),
        Err(e) if missing(&e) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("open the task {path}")),
    }
}

impl Tasks for LiveTasks {
    fn get(&self, path: &str) -> Result<Option<FoundTask>> {
        let _com = Com::start()?;
        let Some(task) = find(path)? else {
            return Ok(None);
        };
        // SAFETY: COM is ready, which `_com` holds.
        let (enabled, xml) = unsafe { (task.Enabled()?, task.Xml()?) };
        Ok(Some(FoundTask {
            enabled: enabled.as_bool(),
            xml: xml.to_string(),
        }))
    }

    fn check(&self, xml: &str) -> Result<()> {
        let _com = Com::start()?;
        // SAFETY: COM is ready, which `_com` holds. `NewTask` only makes an object in memory.
        unsafe { service()?.NewTask(0)?.SetXmlText(&BSTR::from(xml)) }
            .context("the Task Scheduler doesn't take the task")
    }

    fn register(&self, path: &str, xml: &str) -> Result<()> {
        let _com = Com::start()?;
        let none = VARIANT::default();
        // SAFETY: COM is ready, which `_com` holds.
        unsafe {
            root()?.RegisterTask(
                &BSTR::from(path),
                &BSTR::from(xml),
                TASK_CREATE_OR_UPDATE.0,
                &none,
                &none,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &none,
            )
        }
        .with_context(|| format!("create the task {path}"))?;
        Ok(())
    }

    fn set_enabled(&self, path: &str, enabled: bool) -> Result<()> {
        let _com = Com::start()?;
        let task = find(path)?.with_context(|| format!("there is no task {path}"))?;
        // SAFETY: COM is ready, which `_com` holds.
        unsafe { task.SetEnabled(enabled.into()) }
            .with_context(|| format!("turn the task {path} on or off"))
    }

    fn delete(&self, path: &str) -> Result<()> {
        let _com = Com::start()?;
        // SAFETY: COM is ready, which `_com` holds.
        unsafe { root()?.DeleteTask(&BSTR::from(path), 0) }
            .with_context(|| format!("delete the task {path}"))
    }

    fn folder_exists(&self, path: &str) -> Result<bool> {
        let _com = Com::start()?;
        // SAFETY: COM is ready, which `_com` holds.
        match unsafe { root()?.GetFolder(&BSTR::from(path)) } {
            Ok(_) => Ok(true),
            Err(e) if missing(&e) => Ok(false),
            Err(e) => Err(e).with_context(|| format!("open the task folder {path}")),
        }
    }

    fn create_folder(&self, path: &str) -> Result<()> {
        let _com = Com::start()?;
        // SAFETY: COM is ready, which `_com` holds.
        unsafe { root()?.CreateFolder(&BSTR::from(path), &VARIANT::default()) }
            .with_context(|| format!("create the task folder {path}"))?;
        Ok(())
    }

    fn delete_folder_if_empty(&self, path: &str) -> Result<()> {
        let _com = Com::start()?;
        // SAFETY: COM is ready, which `_com` holds.
        match unsafe { root()?.DeleteFolder(&BSTR::from(path), 0) } {
            Err(e) if !missing(&e) && e.code() != ERROR_DIR_NOT_EMPTY.to_hresult() => {
                Err(e).with_context(|| format!("delete the task folder {path}"))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Day, RunLevel, TaskDefinition, Trigger};
    use super::*;

    fn every_field() -> TaskDefinition {
        TaskDefinition {
            program: "C:\\Program Files\\a & b\\x.exe".into(),
            arguments: Some("--say \"<hi>\" 'x' &amp;".into()),
            working_directory: Some("C:\\w".into()),
            description: Some("Sync & <more>".into()),
            run_level: RunLevel::Highest,
            triggers: vec![
                Trigger::Logon,
                Trigger::Daily { at: "03:05".into() },
                Trigger::Weekly {
                    at: "23:59".into(),
                    days: vec![Day::Monday, Day::Sunday],
                },
                Trigger::Every { minutes: 90 },
                Trigger::Every { minutes: 1440 },
            ],
        }
    }

    #[test]
    fn a_task_is_read_back_from_its_own_xml() {
        let task = every_field();
        task.validate().unwrap();
        let xml = task.to_xml("S-1-5-18");
        assert!(super::super::is_ours(&xml));
        assert_eq!(TaskDefinition::from_xml(&xml), Some(task));
    }

    fn through_windows(xml: &str) -> String {
        let _com = Com::start().unwrap();
        let mut text = BSTR::new();
        // SAFETY: COM is ready, and `text` outlives the call. `NewTask` only makes an object in
        // memory.
        unsafe {
            let task = service().unwrap().NewTask(0).unwrap();
            task.SetXmlText(&BSTR::from(xml)).unwrap();
            task.XmlText(&mut text).unwrap();
        }
        text.to_string()
    }

    #[test]
    #[ignore = "asks the Task Scheduler of this PC; run it with `just smoke`"]
    fn windows_reads_our_tasks_as_we_wrote_them() {
        let small = TaskDefinition {
            program: "notepad.exe".into(),
            arguments: None,
            working_directory: None,
            description: None,
            run_level: RunLevel::User,
            triggers: vec![Trigger::Logon],
        };
        for task in [every_field(), small] {
            let ours = task.to_xml("S-1-5-18");
            let theirs = through_windows(&ours);
            for xml in [&ours, &theirs] {
                assert!(super::super::is_ours(xml), "{xml}");
                assert_eq!(TaskDefinition::from_xml(xml).as_ref(), Some(&task), "{xml}");
            }
            let by_hand = theirs.replace(
                "</StartBoundary>",
                "</StartBoundary><EndBoundary>2027-01-01T00:00:00</EndBoundary>",
            );
            assert!(super::super::is_complete(&ours) && super::super::is_complete(&theirs));
            LiveTasks.check(&ours).unwrap();
            LiveTasks.check(&theirs).unwrap();
            let start = ours.find("<Actions").unwrap();
            assert!(LiveTasks.check(&ours[..start]).is_err());
            if by_hand != theirs {
                assert_eq!(TaskDefinition::from_xml(&by_hand), None);
            }
        }
    }

    #[test]
    fn bad_definitions_are_refused() {
        let good = TaskDefinition {
            program: "x.exe".into(),
            arguments: None,
            working_directory: None,
            description: None,
            run_level: RunLevel::User,
            triggers: vec![Trigger::Logon],
        };
        let trigger = |trigger| TaskDefinition {
            triggers: vec![trigger],
            ..good.clone()
        };
        let weekly = |days: &[Day]| Trigger::Weekly {
            at: "10:00".into(),
            days: days.to_vec(),
        };
        for bad in [
            TaskDefinition {
                program: " ".into(),
                ..good.clone()
            },
            TaskDefinition {
                arguments: Some(String::new()),
                ..good.clone()
            },
            TaskDefinition {
                arguments: Some("a\nb".into()),
                ..good.clone()
            },
            TaskDefinition {
                triggers: vec![],
                ..good.clone()
            },
            trigger(Trigger::Daily { at: "24:00".into() }),
            trigger(Trigger::Daily { at: "3:00".into() }),
            trigger(Trigger::Daily {
                at: "1\u{e9}:0".into(),
            }),
            trigger(Trigger::Daily {
                at: "\u{20ac}00".into(),
            }),
            trigger(weekly(&[])),
            trigger(weekly(&[Day::Sunday, Day::Monday])),
            trigger(Trigger::Every { minutes: 0 }),
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        good.validate().unwrap();
    }

    #[test]
    #[ignore = "asks the Task Scheduler of this PC; run it with `just smoke`"]
    fn a_task_that_is_not_there_is_none() {
        assert_eq!(LiveTasks.get("\\nix-win-test\\none").unwrap(), None);
        assert!(!LiveTasks.folder_exists("\\nix-win-test").unwrap());
    }
}

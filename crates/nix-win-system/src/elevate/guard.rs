use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::Operation;
use crate::environment::{MACHINE, MachineVariable};
use crate::registry::{Hive, Key, RegistryValue, is_policy};
use crate::setting::{Setting, state};
use crate::startup::Startup;
use crate::task::{ScheduledTask, is_ours};

/// Keys that start code, often in an administrator's or a system process, or that decide what runs
/// at boot and sign-in. They and the keys below them are never touched. A key is compared in lower
/// case, without `WOW6432Node`, and with `ControlSet001` as `CurrentControlSet`.
const PROTECTED_KEYS: &[&str] = &[
    "software\\classes",
    "software\\microsoft\\active setup\\installed components",
    "software\\microsoft\\windows nt\\currentversion\\appcompatflags\\custom",
    "software\\microsoft\\windows nt\\currentversion\\appcompatflags\\installedsdb",
    "software\\microsoft\\windows nt\\currentversion\\image file execution options",
    "software\\microsoft\\windows nt\\currentversion\\schedule",
    "software\\microsoft\\windows nt\\currentversion\\silentprocessexit",
    "software\\microsoft\\windows nt\\currentversion\\winlogon\\notify",
    "software\\microsoft\\windows\\currentversion\\explorer\\browser helper objects",
    "software\\microsoft\\windows\\currentversion\\explorer\\shellexecutehooks",
    "software\\microsoft\\windows\\currentversion\\explorer\\shellserviceobjectdelayload",
    "software\\microsoft\\windows\\currentversion\\group policy\\scripts",
    "software\\microsoft\\windows\\currentversion\\policies\\explorer\\run",
    "software\\microsoft\\windows\\currentversion\\run",
    "software\\microsoft\\windows\\currentversion\\runonce",
    "software\\microsoft\\windows\\currentversion\\runonceex",
    "software\\microsoft\\windows\\currentversion\\runservices",
    "software\\microsoft\\windows\\currentversion\\runservicesonce",
    "software\\policies\\microsoft\\windows\\system\\scripts",
    "system\\currentcontrolset\\control\\lsa",
    "system\\currentcontrolset\\control\\networkprovider",
    "system\\currentcontrolset\\control\\print\\monitors",
    "system\\currentcontrolset\\control\\securityproviders",
    "system\\currentcontrolset\\control\\session manager\\appcertdlls",
    "system\\currentcontrolset\\control\\session manager\\environment",
    "system\\currentcontrolset\\control\\session manager\\knowndlls",
    "system\\currentcontrolset\\services",
    "system\\setup",
];

/// Single values of the same kind.
const PROTECTED_VALUES: &[(&str, &[&str])] = &[
    (
        "software\\microsoft\\windows nt\\currentversion\\winlogon",
        &[
            "shell",
            "userinit",
            "taskman",
            "appsetup",
            "vmapplet",
            "gpextensions",
        ],
    ),
    (
        "software\\microsoft\\windows nt\\currentversion\\windows",
        &[
            "appinit_dlls",
            "loadappinit_dlls",
            "requiresignedappinit_dlls",
        ],
    ),
    (
        "software\\microsoft\\windows\\currentversion\\policies\\system",
        &["shell"],
    ),
    (
        "system\\currentcontrolset\\control\\session manager",
        &["bootexecute", "setupexecute", "execute", "s0initialcommand"],
    ),
];

fn folded(key: &Key) -> String {
    let lower = key.path.to_lowercase();
    let parts: Vec<&str> = lower
        .split('\\')
        .filter(|part| *part != "wow6432node")
        .enumerate()
        .map(|(at, part)| match part.strip_prefix("controlset") {
            Some(n) if at == 1 && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                "currentcontrolset"
            }
            _ => part,
        })
        .collect();
    parts.join("\\")
}

fn check_key(key: &Key) -> Result<()> {
    if key.hive == Hive::CurrentUser && !is_policy(key) {
        bail!("{key} is the user's own and needs no administrator");
    }
    let path = format!("{}\\", folded(key));
    if PROTECTED_KEYS
        .iter()
        .any(|protected| path.starts_with(&format!("{protected}\\")))
    {
        bail!("{key} is protected: it starts programs, or has a setting of its own");
    }
    Ok(())
}

fn check_registry(value: &RegistryValue) -> Result<()> {
    check_key(&value.key)?;
    let (key, name) = (folded(&value.key), value.name.to_lowercase());
    if PROTECTED_VALUES
        .iter()
        .any(|(at, names)| *at == key && names.contains(&name.as_str()))
    {
        bail!(
            "{}\\{} is protected: it starts programs",
            value.key,
            value.name
        );
    }
    Ok(())
}

/// The keys to delete again can only be those of the value itself.
fn check_missing_keys(missing: &[Key], key: &Key) -> Result<()> {
    let chain = key.chain();
    match missing.iter().find(|missing| !chain.contains(missing)) {
        Some(other) => bail!("{other} has nothing to do with {key}"),
        None => Ok(()),
    }
}

fn check_original(setting: &Setting, original: &Value) -> Result<()> {
    match setting {
        Setting::Registry(value) => {
            let original = state::<RegistryValue>(original)?;
            check_missing_keys(&original.missing_keys, &value.key)
        }
        Setting::MachineVariable(_) => {
            let original = state::<MachineVariable>(original)?;
            check_missing_keys(&original.missing_keys, &Key::parse(MACHINE)?)
        }
        Setting::Startup(startup) => {
            let original = state::<Startup>(original)?;
            check_missing_keys(&original.approved.missing_keys, &startup.approved_key()?)
        }
        Setting::ScheduledTask(task) => {
            let original = state::<ScheduledTask>(original)?;
            let above = |folder: &String| task.path.starts_with(&format!("{folder}\\"));
            let own = original.task.and_then(|task| task.own_xml);
            if !original.missing_folders.iter().all(above) || own.is_some_and(|xml| !is_ours(&xml))
            {
                bail!("the recorded state isn't that of the task");
            }
            Ok(())
        }
        // Their states hold nothing that names something else.
        Setting::Service(_)
        | Setting::OptionalFeature(_)
        | Setting::RemoveApp(_)
        | Setting::DeprovisionApp(_)
        | Setting::Hibernate(_)
        | Setting::MachinePathEntry(_)
        | Setting::FileManager(_)
        | Setting::Shortcut(_)
        | Setting::Taskbar(_)
        | Setting::ActivationScript(_) => Ok(()),
    }
}

/// Whether the administrator process does an operation. It checks each one itself; a caller can ask
/// earlier, to refuse a config before anything is changed.
pub fn check(operation: &Operation) -> Result<()> {
    let setting = operation.setting();
    (|| {
        setting.validate()?;
        if !setting.needs_admin() {
            bail!("it needs no administrator");
        }
        if let Setting::Registry(value) = setting {
            check_registry(value)?;
        }
        match operation {
            Operation::Apply { .. } => Ok(()),
            Operation::Undo { original, .. } => check_original(setting, original),
        }
    })()
    .with_context(|| format!("{} can't be done as administrator", setting.target()))
}

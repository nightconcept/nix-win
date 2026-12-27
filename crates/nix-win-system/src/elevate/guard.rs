use anyhow::{Context, Result, bail};

use super::Operation;
use crate::registry::{Hive, Key, RegistryValue, is_policy};
use crate::setting::Setting;

/// The known keys that start code, often in an administrator's or a system process, or that decide
/// what runs at boot and sign-in. They and the keys below them are never touched. A key is compared
/// in lower case, without `WOW6432Node`, and with `ControlSet001` as `CurrentControlSet`.
const PROTECTED_KEYS: &[&str] = &[
    "software\\classes",
    "software\\microsoft\\active setup\\installed components",
    "software\\microsoft\\netsh",
    "software\\microsoft\\windows nt\\currentversion\\aedebug",
    "software\\microsoft\\windows nt\\currentversion\\appcompatflags\\custom",
    "software\\microsoft\\windows nt\\currentversion\\appcompatflags\\installedsdb",
    "software\\microsoft\\windows nt\\currentversion\\drivers32",
    "software\\microsoft\\windows nt\\currentversion\\font drivers",
    "software\\microsoft\\windows nt\\currentversion\\image file execution options",
    "software\\microsoft\\windows nt\\currentversion\\schedule",
    "software\\microsoft\\windows nt\\currentversion\\silentprocessexit",
    "software\\microsoft\\windows nt\\currentversion\\terminal server\\install",
    "software\\microsoft\\windows nt\\currentversion\\winlogon\\gpextensions",
    "software\\microsoft\\windows nt\\currentversion\\winlogon\\notify",
    "software\\microsoft\\windows\\currentversion\\authentication\\credential provider filters",
    "software\\microsoft\\windows\\currentversion\\authentication\\credential providers",
    "software\\microsoft\\windows\\currentversion\\authentication\\plap providers",
    "software\\microsoft\\windows\\currentversion\\explorer\\browser helper objects",
    "software\\microsoft\\windows\\currentversion\\explorer\\sharedtaskscheduler",
    "software\\microsoft\\windows\\currentversion\\explorer\\shellexecutehooks",
    "software\\microsoft\\windows\\currentversion\\explorer\\shelliconoverlayidentifiers",
    "software\\microsoft\\windows\\currentversion\\explorer\\shellserviceobjectdelayload",
    "software\\microsoft\\windows\\currentversion\\group policy\\scripts",
    "software\\microsoft\\windows\\currentversion\\policies\\explorer\\run",
    "software\\microsoft\\windows\\currentversion\\run",
    "software\\microsoft\\windows\\currentversion\\runonce",
    "software\\microsoft\\windows\\currentversion\\runonceex",
    "software\\microsoft\\windows\\currentversion\\runservices",
    "software\\microsoft\\windows\\currentversion\\runservicesonce",
    "software\\microsoft\\windows\\windows error reporting\\hangs",
    "software\\microsoft\\windows\\windows error reporting\\runtimeexceptionhelpermodules",
    "software\\policies\\microsoft\\windows\\system\\scripts",
    "system\\currentcontrolset\\control\\bootverificationprogram",
    "system\\currentcontrolset\\control\\lsa",
    "system\\currentcontrolset\\control\\networkprovider",
    "system\\currentcontrolset\\control\\print\\environments",
    "system\\currentcontrolset\\control\\print\\monitors",
    "system\\currentcontrolset\\control\\print\\providers",
    "system\\currentcontrolset\\control\\safeboot",
    "system\\currentcontrolset\\control\\securityproviders",
    "system\\currentcontrolset\\control\\session manager\\appcertdlls",
    "system\\currentcontrolset\\control\\session manager\\environment",
    "system\\currentcontrolset\\control\\session manager\\knowndlls",
    "system\\currentcontrolset\\control\\session manager\\subsystems",
    "system\\currentcontrolset\\control\\terminal server\\wds",
    "system\\currentcontrolset\\control\\terminal server\\winstations",
    "system\\currentcontrolset\\services",
    "system\\setup",
];

/// Single values of the same kind.
const PROTECTED_VALUES: &[(&str, &[&str])] = &[
    ("software\\microsoft\\command processor", &["autorun"]),
    (
        "software\\microsoft\\windows nt\\currentversion\\winlogon",
        &["shell", "userinit", "taskman", "appsetup", "vmapplet"],
    ),
    (
        "software\\microsoft\\windows nt\\currentversion\\windows",
        &[
            "appinit_dlls",
            "iconservicelib",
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
        &[
            "bootexecute",
            "setupexecute",
            "execute",
            "s0initialcommand",
            "pendingfilerenameoperations",
            "pendingfilerenameoperations2",
        ],
    ),
    (
        "software\\policies\\microsoft\\windows\\control panel\\desktop",
        &["scrnsave.exe"],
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
            Operation::Undo {
                original, applied, ..
            } => setting
                .check_state(original)
                .and_then(|()| setting.check_state(applied)),
        }
    })()
    .with_context(|| format!("{} can't be done as administrator", setting.target()))
}

//! Windows' own lists of installed apps.

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::run::run_ok;
use crate::{Cmd, Runner};

/// An app in one of the lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// As [`entry_id`] gives it.
    pub id: String,
    pub name: String,
    pub folder: String,
    /// The commands that uninstall it, and its icon.
    pub commands: String,
}

/// Reads the lists. Tests replace it.
pub trait WindowsApps {
    /// All of the lists, or an error when any part can't be read.
    fn read(&self) -> Result<Vec<Entry>>;
}

/// The lists of this PC: the Uninstall keys in the registry, and the Store apps of this user.
pub struct SystemApps<'a> {
    pub runner: &'a dyn Runner,
}

/// One line for each app, with its parts between tabs.
const LISTS: &str = r"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function Write-App($id, $name, $folder, $commands) {
    ($id, $name, $folder, $commands | ForEach-Object { ([string]$_) -replace '\s+', ' ' }) -join [char]9
}
$roots = [ordered]@{
    'ARP\Machine\X64' = 'HKLM:\SOFTWARE'; 'ARP\Machine\X86' = 'HKLM:\SOFTWARE\WOW6432Node'
    'ARP\User\X64' = 'HKCU:\SOFTWARE'; 'ARP\User\X86' = 'HKCU:\SOFTWARE\WOW6432Node'
}
foreach ($id in $roots.Keys) {
    $list = Join-Path $roots[$id] 'Microsoft\Windows\CurrentVersion\Uninstall'
    if (-not (Test-Path $list)) { continue }
    foreach ($app in Get-ChildItem $list) {
        $commands = foreach ($name in 'UninstallString', 'QuietUninstallString', 'DisplayIcon') { $app.GetValue($name) }
        Write-App ($id + '\' + $app.PSChildName) $app.GetValue('DisplayName') $app.GetValue('InstallLocation') ($commands -join ' ')
    }
}
$packages = [Windows.Management.Deployment.PackageManager, Windows.Management.Deployment, ContentType = WindowsRuntime]::new()
foreach ($package in $packages.FindPackagesForUser('')) {
    Write-App ('MSIX\' + $package.Id.FullName) $package.Id.Name '' ''
}";

impl WindowsApps for SystemApps<'_> {
    fn read(&self) -> Result<Vec<Entry>> {
        let args = ["-NoProfile", "-NonInteractive", "-Command", LISTS];
        // Part of Windows, unlike pwsh.
        let cmd = Cmd::new(Path::new("powershell.exe")).args(args);
        parse(&run_ok(self.runner, &cmd, "Windows' lists of installed apps")?.text())
    }
}

fn parse(text: &str) -> Result<Vec<Entry>> {
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    let entry = |line: &str| {
        let mut parts = line.split('\t').map(|part| part.trim().to_string());
        let id = parts.next().and_then(|id| entry_id(&id));
        Some(Entry {
            id: id?,
            name: parts.next()?,
            folder: parts.next()?,
            commands: parts.next()?,
        })
    };
    let entries = lines.map(|line| {
        entry(line).context("Windows' lists of installed apps have a line that can't be read")
    });
    let entries = entries.collect::<Result<Vec<_>>>()?;
    // Every Windows has some of both, so without them the list isn't whole.
    for list in ["arp\\", "msix\\"] {
        if !entries.iter().any(|entry| entry.id.starts_with(list)) {
            bail!("Windows' lists of installed apps aren't whole");
        }
    }
    Ok(entries)
}

/// The same for an entry in the lists and for what winget calls its local identifier:
/// `ARP\Machine\X86\Steam`, or `MSIX\` and a full name, of which the version and architecture don't count.
pub fn entry_id(text: &str) -> Option<String> {
    let text = text.to_lowercase();
    if let Some(name) = text.strip_prefix("msix\\") {
        let (name, rest) = name.split_once('_')?;
        let (_, publisher) = rest.rsplit_once('_')?;
        return Some(format!("msix\\{name}_{publisher}"));
    }
    let mut parts = text.strip_prefix("arp\\")?.splitn(3, '\\');
    let (scope, arch, key) = (parts.next()?, parts.next()?, parts.next()?);
    // All but x86 is Windows' own architecture, and in the same list.
    let arch = if arch == "x86" { "x86" } else { "x64" };
    Some(format!("arp\\{scope}\\{arch}\\{key}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fake, exit};

    #[test]
    fn the_lists_and_winget_name_an_entry_alike() {
        let same = [
            (r"ARP\Machine\X86\Steam", r"arp\machine\x86\steam"),
            (r"ARP\Machine\Arm64\A\B", r"arp\machine\x64\a\b"),
            (r"MSIX\A.App_1.2.0.0_x64__8wek", r"msix\a.app_8wek"),
            (r"MSIX\A.App_2.0.0.0_neutral_split_8wek", r"msix\a.app_8wek"),
        ];
        for (text, id) in same {
            assert_eq!(entry_id(text).as_deref(), Some(id));
        }
        for text in ["Valve.Steam", r"ARP\Machine\X86", r"MSIX\A.App", ""] {
            assert_eq!(entry_id(text), None, "{text}");
        }
    }

    #[test]
    fn a_list_that_is_not_whole_is_an_error() {
        let read = |code, text: &'static str| {
            let runner = Fake::new(move |_| exit(code, text));
            SystemApps { runner: &runner }.read()
        };
        let whole =
            "ARP\\User\\X64\\One\tOne\tC:\\One\tC:\\One\\x.exe \r\nMSIX\\A_1_x64__b\tA\t\t\r\n";
        let entries = read(0, whole).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].commands, "C:\\One\\x.exe");
        assert_eq!(entries[1].id, "msix\\a_b");
        assert!(read(1, whole).is_err());
        for text in [
            "",
            "ARP\\User\\X64\\One\tOne\t\t\n",
            "MSIX\\A_1_x64__b\tA\t\t\n",
            "ARP\\User\\X64\\One\tOne\nMSIX\\A_1_x64__b\tA\t\t\n",
        ] {
            assert!(read(0, text).is_err(), "{text}");
        }
    }
}

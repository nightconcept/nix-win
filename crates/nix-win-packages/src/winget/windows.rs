//! Windows' own lists of installed apps, and what they say about one install.
//!
//! winget knows no more than these lists. It only adds its ids, and it can miss which app has which id. So
//! whether an app is new is read here, and winget is asked only which entry an id stands for.

use std::collections::BTreeSet;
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
    /// The commands that uninstall it, with and without questions.
    pub uninstall: Vec<String>,
    pub icon: String,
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
function Write-App($id, $name, $folder, $uninstall, $quiet, $icon) {
    ($id, $name, $folder, $uninstall, $quiet, $icon | ForEach-Object { ([string]$_) -replace '\s+', ' ' }) -join [char]9
}
$roots = [ordered]@{
    'ARP\Machine\X64' = 'HKLM:\SOFTWARE'; 'ARP\Machine\X86' = 'HKLM:\SOFTWARE\WOW6432Node'
    'ARP\User\X64' = 'HKCU:\SOFTWARE'; 'ARP\User\X86' = 'HKCU:\SOFTWARE\WOW6432Node'
}
foreach ($id in $roots.Keys) {
    $list = Join-Path $roots[$id] 'Microsoft\Windows\CurrentVersion\Uninstall'
    if (-not (Test-Path $list)) { continue }
    foreach ($app in Get-ChildItem $list) {
        $values = foreach ($name in 'DisplayName', 'InstallLocation', 'UninstallString', 'QuietUninstallString', 'DisplayIcon') {
            [string]$app.GetValue($name)
        }
        Write-App ($id + '\' + $app.PSChildName) @values
    }
}
$packages = [Windows.Management.Deployment.PackageManager, Windows.Management.Deployment, ContentType = WindowsRuntime]::new()
foreach ($package in $packages.FindPackagesForUser('')) {
    Write-App ('MSIX\' + $package.Id.FullName) $package.Id.Name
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
            uninstall: [parts.next()?, parts.next()?].into(),
            icon: parts.next()?,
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

/// The words of a name, without versions and architectures.
fn words(name: &str) -> Vec<String> {
    let name = name.to_lowercase();
    let words = name.split(|c: char| !c.is_alphanumeric());
    let is_version = |word: &str| {
        let digits = word.strip_prefix('v').unwrap_or(word);
        digits.bytes().all(|b| b.is_ascii_digit())
    };
    let is_arch = |word: &str| ["x64", "x86", "amd64", "arm64", "bit"].contains(&word);
    words
        .filter(|word| !is_version(word) && !is_arch(word))
        .map(Into::into)
        .collect()
}

/// The path of the program that a command to uninstall starts. `None` for one that says nothing of whose
/// app it is: msiexec, a part of Windows, or a name without a path.
fn uninstaller(command: &str) -> Option<String> {
    let command = command.to_lowercase().replace('/', "\\");
    let is_quoted = command.trim_start().starts_with('"');
    let text = command.split('"').find(|part| !part.trim().is_empty())?;
    // A path with spaces isn't always between quotes.
    let mut ends = text.match_indices(".exe").map(|(at, end)| at + end.len());
    let path = match ends.find(|end| text[*end..].is_empty() || text[*end..].starts_with(' ')) {
        Some(end) => &text[..end],
        None if is_quoted => text,
        None => text.split_whitespace().next()?,
    };
    let parts: Vec<_> = path.split('\\').filter(|part| !part.is_empty()).collect();
    let path = parts.join("\\");
    let windows = std::env::var("SystemRoot").map(|folder| folder.to_lowercase() + "\\");
    let is_shared = parts.len() < 2
        || path.ends_with("\\msiexec.exe")
        || windows.is_ok_and(|windows| path.starts_with(&windows));
    (!is_shared).then(|| path.trim().to_string())
}

/// Whether both may be the same app: in one folder, with one program to uninstall them, or with a name that
/// is the start of the other's.
fn may_be_same(a: &Entry, b: &Entry) -> bool {
    let folder = |entry: &Entry| {
        let folder = entry.folder.replace('/', "\\").to_lowercase();
        folder.trim_matches(['"', '\\', ' ']).to_string()
    };
    let uninstallers = |entry: &Entry| -> BTreeSet<_> {
        let commands = entry.uninstall.iter();
        commands
            .filter_map(|command| uninstaller(command))
            .collect()
    };
    let (one, other) = (words(&a.name), words(&b.name));
    let has_names = !one.is_empty() && !other.is_empty();
    (has_names && (one.starts_with(&other) || other.starts_with(&one)))
        || (!folder(a).is_empty() && folder(a) == folder(b))
        || !uninstallers(a).is_disjoint(&uninstallers(b))
}

pub fn ids(entries: &[Entry]) -> BTreeSet<&str> {
    entries.iter().map(|entry| entry.id.as_str()).collect()
}

/// Whether one install brought a new app: the one that winget has under the entries `named`. `None` when
/// the lists from right before and right after it don't settle that.
///
/// An entry that went can be the copy that was there, under another name. One that stayed and may be the
/// same app can be that copy too, and the new entry then only stands for its files.
pub fn is_new(before: &[Entry], after: &[Entry], named: &[String]) -> Option<bool> {
    let (old, now) = (ids(before), ids(after));
    if !old.is_subset(&now) {
        return None;
    }
    if named.is_empty() {
        return (old == now).then_some(false);
    }
    let came = |id: &String| {
        let entry = after.iter().find(|entry| entry.id == *id);
        entry.is_some_and(|entry| {
            !words(&entry.name).is_empty()
                && !old.contains(id.as_str())
                && !before.iter().any(|other| may_be_same(entry, other))
        })
    };
    named.iter().all(came).then_some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fake, exit, listed as entry, uninstalled_by};

    #[test]
    fn an_app_is_new_only_when_nothing_else_can_be_it() {
        let old = [
            entry(r"ARP\User\X64\Tool", "Tool 1.0", r"C:\Tool"),
            entry(r"ARP\Machine\X64\AddressBook", "", ""),
        ];
        let with = |entries: &[Entry]| [&old[..], entries].concat();
        let app = entry(r"ARP\Machine\X64\{1}", "The App 2.0 (x64)", r"C:\App");
        let named = [app.id.clone()];
        let new = std::slice::from_ref(&app);
        assert_eq!(is_new(&old, &with(new), &named), Some(true));
        let need = entry(r"ARP\Machine\X64\need", "Need", "");
        let both = with(&[app.clone(), need]);
        assert_eq!(is_new(&old, &both, &named), Some(true));

        assert_eq!(is_new(&old, &old, &[]), Some(false));
        assert_eq!(is_new(&old, &with(new), &[]), None, "it came, but as what?");
        assert_eq!(is_new(&with(new), &with(new), &named), None, "in place");
        assert_eq!(is_new(&old, &old, &named), None, "in no list");
        let replaced = [old[1].clone(), app.clone()];
        assert_eq!(is_new(&old, &replaced, &named), None, "one went");
        assert_eq!(is_new(&old, &old[1..], &[]), None, "one went");
        for (id, name, folder) in [
            (r"ARP\User\X64\app", "The App 1.0", ""),
            (r"ARP\User\X86\app", "The App Preview", ""),
            (r"MSIX\The.App_1.0.0.0_x64__abc", "The.App", ""),
            (r"ARP\Machine\X86\app", "Old Name", "\"c:/app/\""),
        ] {
            let copy = entry(id, name, folder);
            let before = with(&[copy]);
            let after = [&before[..], new].concat();
            assert_eq!(is_new(&before, &after, &named), None, "{name}");
        }
        let two = [named[0].clone(), old[0].id.clone()];
        assert_eq!(is_new(&old, &with(new), &two), None, "two copies");
    }

    #[test]
    fn an_app_with_the_uninstall_program_of_another_may_be_that_one() {
        let is_new = |one: &str, other: &str| {
            let old = uninstalled_by(one, entry(r"ARP\Machine\X86\old", "Old Name", ""));
            let new = uninstalled_by(other, entry(r"ARP\User\X64\new", "The App", ""));
            let named = [new.id.clone()];
            super::is_new(std::slice::from_ref(&old), &[old.clone(), new], &named)
        };
        let program = r#""C:\Program Files\The App\uninstall.exe" /S"#;
        for same in [
            r"C:\Program Files\The App\Uninstall.exe",
            r"c:\program files\the app\UNINSTALL.EXE --mode x.exe",
            r#""C:/Program Files/The App\\uninstall.exe"  "C:\a.exe""#,
            r#"  "C:\Program Files\The App\uninstall.exe" _?=C:\Program Files"#,
        ] {
            assert_eq!(is_new(program, same), None, "{same}");
            assert_eq!(is_new(same, program), None, "{same}");
        }
        let script = r"C:\App\uninstall /S";
        assert_eq!(is_new(script, r"C:\App\uninstall -q"), None);
        assert_eq!(is_new(program, script), Some(true));
        assert_eq!(is_new(program, r"D:\Other\uninstall.exe"), Some(true));
        let windows = std::env::var("SystemRoot").unwrap();
        for shared in [
            "",
            "MsiExec.exe /X{1}",
            r"D:\Tools\msiexec.exe /X{1}",
            &format!(r#""{windows}\SysWOW64\rundll32.exe" x.dll,Uninstall"#),
            &format!("{}/system32/cmd.exe /c x", windows.to_uppercase()),
            "winget uninstall --product-code An.App",
        ] {
            assert_eq!(is_new(shared, shared), Some(true), "{shared}");
        }
    }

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
        let whole = "ARP\\User\\X64\\One\tOne\tC:\\One\tC:\\One\\x.exe /S \t\tx.ico\r\nMSIX\\A_1_x64__b\tA\t\t\t\t\r\n";
        let entries = read(0, whole).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].uninstall, ["C:\\One\\x.exe /S", ""]);
        assert_eq!(entries[0].icon, "x.ico");
        assert_eq!(entries[1].id, "msix\\a_b");
        assert!(read(1, whole).is_err());
        for text in [
            "",
            "ARP\\User\\X64\\One\tOne\t\t\t\t\n",
            "MSIX\\A_1_x64__b\tA\t\t\t\t\n",
            "ARP\\User\\X64\\One\tOne\nMSIX\\A_1_x64__b\tA\t\t\t\t\n",
        ] {
            assert!(read(0, text).is_err(), "{text}");
        }
    }
}

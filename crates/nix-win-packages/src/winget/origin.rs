//! Which of the packages winget lists were installed by Scoop.
//!
//! winget knows every program that Windows can uninstall, and matches it to an id of its own. Scoop runs
//! some installers too, so their programs are in that list.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::Winget;
use crate::Cmd;
use crate::run::{check, run_ok};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Origin {
    /// Not looked up, or winget doesn't say.
    #[default]
    Unknown,
    Scoop,
    /// Scoop has an app of this name, which its installer may have put outside Scoop's folders.
    MaybeScoop,
    Other,
}

/// One line for each value, with the entry's key and a tab before it.
const UNINSTALL_ENTRIES: &str = r"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
foreach ($root in 'HKLM:\SOFTWARE', 'HKLM:\SOFTWARE\WOW6432Node', 'HKCU:\SOFTWARE') {
    $entries = Join-Path $root 'Microsoft\Windows\CurrentVersion\Uninstall'
    if (-not (Test-Path $entries)) { continue }
    foreach ($entry in Get-ChildItem $entries) {
        foreach ($name in 'InstallLocation', 'UninstallString', 'QuietUninstallString', 'DisplayIcon') {
            $value = $entry.GetValue($name)
            if ($value) { $entry.PSChildName + [char]9 + ($value -replace '\s+', ' ') }
        }
    }
}";

/// Scoop's folders of apps, and what is in them.
struct ScoopApps {
    folders: Vec<String>,
    names: BTreeSet<String>,
}

fn plain_path(text: &str) -> String {
    text.replace('/', "\\").to_lowercase()
}

/// `k-lite-codec-pack-full-np` and `K-LiteCodecPack.Full` are the same.
fn plain_name(text: &str) -> String {
    let text = text.to_lowercase();
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

impl ScoopApps {
    fn read(folders: &[PathBuf]) -> Self {
        let mut apps = Self {
            folders: Vec::new(),
            names: BTreeSet::new(),
        };
        for folder in folders {
            // An installer can write down where a link leads.
            let real = folder.canonicalize().unwrap_or_else(|_| folder.clone());
            for path in [folder, &real] {
                let path = path.to_string_lossy();
                let path = plain_path(path.trim_start_matches(r"\\?\"));
                apps.folders
                    .push(format!("{}\\", path.trim_end_matches('\\')));
            }
            let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
            let names = entries.map(|entry| entry.file_name().to_string_lossy().into_owned());
            // The bucket for apps with a real installer ends their names with this.
            apps.names
                .extend(names.map(|name| plain_name(name.trim_end_matches("-np"))));
        }
        apps
    }

    fn are_named_in(&self, text: &str) -> bool {
        let text = plain_path(text);
        self.folders.iter().any(|folder| text.contains(folder))
    }

    /// An id is the publisher, the app and maybe an edition.
    fn have_the_name_of(&self, id: &str) -> bool {
        let parts: Vec<_> = id.split('.').skip(1).collect();
        let ends = (0..parts.len()).map(|start| plain_name(&parts[start..].concat()));
        let mut names = ends.chain(parts.first().map(|part| plain_name(part)));
        names.any(|name| self.names.contains(&name))
    }
}

/// The lines of `winget list --details` about each package. The labels are translated, so only the shape
/// of the first line of each counts: `(3/176) Name [Id]`, without the count when there is only one.
fn details_of<'a>(output: &'a str, id: &str) -> Vec<Vec<&'a str>> {
    let is_count = |word: &str| {
        let count = word
            .strip_prefix('(')
            .and_then(|word| word.strip_suffix(')'));
        let numbers = count.and_then(|count| count.split_once('/'));
        numbers.is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())
    };
    let end = format!(" [{}]", id.to_lowercase());
    let mut found: Vec<Vec<_>> = Vec::new();
    let mut is_inside = false;
    for line in output.split(['\n', '\r']).map(str::trim) {
        let is_ours = line.to_lowercase().ends_with(&end);
        if is_ours || line.split(' ').next().is_some_and(is_count) {
            is_inside = is_ours;
            if is_ours {
                found.push(Vec::new());
            }
        } else if let (true, Some(lines)) = (is_inside, found.last_mut()) {
            lines.push(line);
        }
    }
    found
}

/// The key in the registry, from `ARP\Machine\X64\GnuPG`.
fn uninstall_key(line: &str) -> Option<String> {
    let (_, identifier) = line.split_once(r"ARP\")?;
    Some(identifier.splitn(3, '\\').nth(2)?.to_lowercase())
}

impl Winget<'_> {
    /// The origin of each package, in the order of `ids`. One that is there twice counts as Scoop's when
    /// one of the two is.
    pub(super) fn origins(&self, ids: &[&str]) -> Result<Vec<Origin>> {
        if self.scoop_apps.is_empty() {
            bail!("it is unknown where Scoop is");
        }
        const WHAT: &str = "winget list --details";
        let mut details = check(self.ask(["list", "--details"], WHAT)?, WHAT)?.text();
        // winget only recognises some of them when it is asked for their id.
        for id in ids {
            if details_of(&details, id).is_empty() {
                let one = self.ask(["list", "--id", id, "--exact", "--details"], WHAT)?;
                if one.success() {
                    // The number ends the package before it.
                    details += &format!("\n(1/1)\n{}", one.text());
                }
            }
        }
        let args = [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            UNINSTALL_ENTRIES,
        ];
        // Part of Windows, unlike pwsh.
        let cmd = Cmd::new(Path::new("powershell.exe")).args(args);
        let entries = run_ok(self.runner, &cmd, "the list of installed programs")?.text();
        let entries = entries.lines().filter_map(|line| line.split_once('\t'));
        let entries: Vec<_> = entries.collect();
        if entries.is_empty() {
            bail!("Windows lists no installed programs");
        }

        let scoop = ScoopApps::read(&self.scoop_apps);
        let keys: BTreeSet<_> = entries
            .iter()
            .filter(|(_, value)| scoop.are_named_in(value))
            .map(|(key, _)| key.to_lowercase())
            .collect();
        let is_scoops = |line: &&str| {
            scoop.are_named_in(line) || uninstall_key(line).is_some_and(|key| keys.contains(&key))
        };
        let origin = |id: &&str| {
            let packages = details_of(&details, id);
            if packages.iter().flatten().any(is_scoops) {
                Origin::Scoop
            } else if scoop.have_the_name_of(id) {
                Origin::MaybeScoop
            } else if packages.is_empty() {
                Origin::Unknown
            } else {
                Origin::Other
            }
        };
        Ok(ids.iter().map(origin).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fake, exit, ok};

    const DETAILS: &str = "\r   - \r(1/6) AutoHotkey (user) [AutoHotkey.AutoHotkey]\r\n\
        Version: 2.0.35\r\n\
        Lokale ID: ARP\\User\\X64\\AutoHotkey\r\n\
        Installationsort: C:\\Users\\Zoë\\Scoop\\apps\\autohotkey\\2.0.35\r\n\
        (2/6) Plex [Plex.Plex]\r\n\
        Lokale ID: ARP\\Machine\\X86\\Plex\r\n\
        (3/6) Codecs [CodecGuide.K-LiteCodecPack.Full]\r\n\
        Lokale ID: ARP\\Machine\\X86\\KLite\r\n\
        (4/6) Steam [Valve.Steam]\r\n\
        Lokale ID: ARP\\Machine\\X86\\Steam\r\n\
        Installationsort: C:\\Users\\Zoë\\scoop-apps\\Steam\r\n\
        (5/6) Two [A.Two]\r\n\
        Lokale ID: ARP\\User\\X64\\Two\r\n\
        (6/6) Two [A.Two]\r\n\
        Lokale ID: ARP\\Machine\\X64\\Two_Old\r\n";
    const ENTRIES: &str = "AutoHotkey\tC:\\AutoHotkey\r\n\
        PLEX\t\"C:\\Users\\zoë\\scoop\\apps\\plex-desktop\\current\\Uninstall.exe\" /S\r\n\
        Two_old\tc:/users/zoë/scoop/apps/two/1/x.exe,0\r\n\
        Steam\tC:\\Program Files\\Steam\r\n";

    #[test]
    fn what_scoop_installed_is_known_by_its_folder_or_name() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("k-lite-codec-pack-full-np")).unwrap();
        let ids = [
            "autohotkey.AutoHotkey",
            "Plex.Plex",
            "CodecGuide.K-LiteCodecPack.Full",
            "Valve.Steam",
            "A.Two",
            "A.Lost",
            "A.ById",
            "A.Late",
        ];
        let origins = |folders: &[&Path], details: &'static str, entries: &'static str| {
            let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
                "list" if details.is_empty() => exit(1, "--details isn't known"),
                "list" if cmd.args[1] == "--id" => match cmd.args[2].as_str() {
                    "A.ById" => ok("Id [A.ById]\r\nLokale ID: ARP\\User\\X64\\Id\r\n"),
                    "A.Late" => ok("Late [A.Late]\r\nOrt: C:\\Users\\Zoë\\scoop\\apps\\late\r\n"),
                    _ => exit(1, "no package"),
                },
                "list" => ok(details),
                _ => ok(entries),
            });
            let winget = Winget {
                runner: &runner,
                program: "winget".into(),
                scratch: temp.path().into(),
                scoop_apps: folders.iter().map(|folder| folder.to_path_buf()).collect(),
            };
            winget.origins(&ids)
        };
        let folders = [Path::new("C:/Users/Zoë/scoop/apps"), temp.path()];
        assert_eq!(
            origins(&folders, DETAILS, ENTRIES).unwrap(),
            [
                Origin::Scoop,
                Origin::Scoop,
                Origin::MaybeScoop,
                Origin::Other,
                Origin::Scoop,
                Origin::Unknown,
                Origin::Other,
                Origin::Scoop,
            ]
        );
        assert!(origins(&folders, "", ENTRIES).is_err());
        assert!(origins(&folders, DETAILS, "").is_err());
        assert!(origins(&[], DETAILS, ENTRIES).is_err());
        let one = "Steam [Valve.Steam]\nLocal Identifier: ARP\\Machine\\X86\\Steam\n";
        assert_eq!(origins(&folders, one, ENTRIES).unwrap()[3], Origin::Other);
    }
}

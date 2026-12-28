//! Which of the packages winget lists were installed by Scoop.
//!
//! winget knows every program that Windows can uninstall, and matches it to an id of its own. Scoop runs
//! some installers too, so their programs are in that list.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Result, bail};

use super::windows::entry_id;
use super::{NOT_FOUND, Winget};
use crate::run::check;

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

/// A package in the output of `winget list --details`.
pub(super) struct Listed {
    pub id: String,
    lines: Vec<String>,
}

impl Listed {
    /// The entry in Windows' lists that winget takes for this package.
    pub fn entry(&self) -> Option<String> {
        self.lines.iter().find_map(|line| entry_in(line))
    }
}

/// The labels are translated, so only the shape of the first line of each package counts:
/// `(3/176) Name [Id]`, without the count when there is only one.
fn parse_details(output: &str) -> Vec<Listed> {
    let is_count = |word: &str| {
        let count = word
            .strip_prefix('(')
            .and_then(|word| word.strip_suffix(')'));
        let numbers = count.and_then(|count| count.split_once('/'));
        numbers.is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())
    };
    let mut found: Vec<Listed> = Vec::new();
    for line in output.split(['\n', '\r']).map(str::trim) {
        let id = line
            .strip_suffix(']')
            .and_then(|line| line.rsplit_once(" ["));
        let is_first = found.is_empty() || line.split(' ').next().is_some_and(is_count);
        match (id, found.last_mut()) {
            (Some((_, id)), _) if is_first => found.push(Listed {
                id: id.into(),
                lines: Vec::new(),
            }),
            (_, Some(package)) => package.lines.push(line.into()),
            _ => {}
        }
    }
    found
}

/// From a line such as `Local Identifier: ARP\Machine\X64\GnuPG`, but not from a path with such a part.
fn entry_in(line: &str) -> Option<String> {
    ["ARP\\", "MSIX\\"].iter().find_map(|list| {
        let at = line.find(list)?;
        let is_label = line[..at].trim_end().ends_with([':', '\u{ff1a}']);
        is_label.then(|| entry_id(&line[at..])).flatten()
    })
}

impl Winget<'_> {
    /// Every installed package that winget knows, with its details.
    pub(super) fn details(&self) -> Result<Vec<Listed>> {
        const WHAT: &str = "winget list --details";
        let output = check(self.ask(["list", "--details"], WHAT)?, WHAT)?;
        Ok(parse_details(&output.text()))
    }

    /// The same for one id, once for each copy. winget only recognises some packages this way, and others
    /// only in the list of all.
    pub(super) fn details_of(&self, id: &str) -> Result<Vec<Listed>> {
        const WHAT: &str = "winget list --details";
        let output = self.ask(["list", "--id", id, "--exact", "--details"], WHAT)?;
        let mut packages = match output.code {
            NOT_FOUND => Vec::new(),
            _ => parse_details(&check(output, WHAT)?.text()),
        };
        packages.retain(|package| package.id.eq_ignore_ascii_case(id));
        Ok(packages)
    }

    /// The origin of each package, in the order of `ids`. One that is there twice counts as Scoop's when
    /// one of the two is.
    pub(super) fn origins(&self, ids: &[&str]) -> Result<Vec<Origin>> {
        if self.scoop_apps.is_empty() {
            bail!("it is unknown where Scoop is");
        }
        let is = |id: &str| {
            let id = id.to_string();
            move |package: &&Listed| package.id.eq_ignore_ascii_case(&id)
        };
        let mut details = self.details()?;
        for id in ids {
            if !details.iter().any(|package| is(id)(&package)) {
                details.extend(self.details_of(id).unwrap_or_default());
            }
        }
        let scoop = ScoopApps::read(&self.scoop_apps);
        let mut entries = self.windows.read()?;
        entries.retain(|entry| {
            let mut texts = entry.uninstall.iter().chain([&entry.folder, &entry.icon]);
            texts.any(|text| scoop.are_named_in(text))
        });
        let is_scoops = |package: &Listed| {
            let entry = package.entry();
            let mut lines = package.lines.iter();
            lines.any(|line| scoop.are_named_in(line))
                || entries
                    .iter()
                    .any(|other| Some(&other.id) == entry.as_ref())
        };
        let origin = |id: &&str| {
            if details.iter().filter(is(id)).any(is_scoops) {
                Origin::Scoop
            } else if scoop.have_the_name_of(id) {
                Origin::MaybeScoop
            } else if details.iter().any(|package| is(id)(&package)) {
                Origin::Other
            } else {
                Origin::Unknown
            }
        };
        Ok(ids.iter().map(origin).collect())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::testing::{Fake, Lists, exit, listed, ok};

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
    /// Each with its folder and its uninstall command or icon.
    const ENTRIES: [(&str, &str, &str); 5] = [
        (r"ARP\User\X64\AutoHotkey", r"C:\AutoHotkey", ""),
        (
            r"ARP\Machine\X86\PLEX",
            "",
            r#""C:\Users\zoë\scoop\apps\plex-desktop\current\Uninstall.exe" /S"#,
        ),
        (
            r"ARP\Machine\X64\Two_old",
            "",
            "c:/users/zoë/scoop/apps/two/1/x.exe,0",
        ),
        (r"ARP\Machine\X86\Steam", r"C:\Program Files\Steam", ""),
        // Another entry with the same key, in another list.
        (
            r"ARP\User\X64\Steam",
            r"C:\Users\Zoë\scoop\apps\steam\1",
            "",
        ),
    ];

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
        let origins = |folders: &[&Path], details: &'static str, can_read: bool| {
            let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
                "list" if details.is_empty() => exit(1, "--details isn't known"),
                "list" if cmd.args[1] == "--id" => match cmd.args[2].as_str() {
                    "A.ById" => ok("Id [A.ById]\r\nLokale ID: ARP\\User\\X64\\Id\r\n"),
                    "A.Late" => ok("Late [A.Late]\r\nOrt: C:\\Users\\Zoë\\scoop\\apps\\late\r\n"),
                    _ => exit(1, "no package"),
                },
                _ => ok(details),
            });
            let windows = Lists::new(move || {
                let entry = |(id, folder, text): (&str, &str, &str)| {
                    let mut entry = listed(id, "", folder);
                    match text.ends_with(",0") {
                        true => entry.icon = text.into(),
                        false => entry.uninstall = vec![text.into()],
                    }
                    entry
                };
                anyhow::ensure!(can_read, "access denied");
                Ok(ENTRIES.map(entry).into())
            });
            let winget = Winget {
                runner: &runner,
                windows: &windows,
                program: "winget".into(),
                scratch: temp.path().into(),
                scoop_apps: folders.iter().map(|folder| folder.to_path_buf()).collect(),
            };
            winget.origins(&ids)
        };
        let folders = [Path::new("C:/Users/Zoë/scoop/apps"), temp.path()];
        assert_eq!(
            origins(&folders, DETAILS, true).unwrap(),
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
        assert!(origins(&folders, "", true).is_err());
        assert!(origins(&folders, DETAILS, false).is_err());
        assert!(origins(&[], DETAILS, true).is_err());
        let one = "Steam [Valve.Steam]\nLocal Identifier: ARP\\Machine\\X86\\Steam\n";
        assert_eq!(origins(&folders, one, true).unwrap()[3], Origin::Other);
    }

    #[test]
    fn details_say_which_entry_in_windows_lists_a_package_is() {
        let entry = |details: &str| parse_details(details)[0].entry();
        let plex = parse_details(DETAILS).swap_remove(1);
        assert_eq!(plex.id, "Plex.Plex");
        assert_eq!(plex.entry().as_deref(), Some(r"arp\machine\x86\plex"));
        let store = "ツール [9NBLGGH4]\nローカル識別子： MSIX\\A.App_1.2_x64__8wek\n";
        assert_eq!(entry(store).as_deref(), Some(r"msix\a.app_8wek"));
        let path = "Tool [A.Tool]\nInstalled Location: C:\\ARP\\Machine\\X64\\Tool\n";
        assert_eq!(entry(path), None);
    }
}

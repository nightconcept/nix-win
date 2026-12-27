use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::explorer::{Restart, restart_around, restart_explorer};
use crate::registry::{Data, Key, RawValue, RegistryValue};
use crate::setting::{Comparison, Kind, Outcome};
use crate::shortcut::{Contents, Link, remove_folder_if_empty, save};

const POLICY: &str = "HKCU\\Software\\Policies\\Microsoft\\Windows\\Explorer";
const TASKBAND: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband";
const LAYOUT: &str = "LayoutModification.xml";
const LINKS: &str = "links";
/// The folders below `User Pinned` with the shortcuts of the taskbar's pins.
const PINNED: [&str; 2] = ["TaskBar", "ImplicitAppShortcuts"];

/// Something pinned to the taskbar: a full path to an `.exe` or a `.lnk`, a Store app such as
/// `Package_hash!App`, or the AppUserModelID of a desktop app. `Get-StartApps` lists the IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "PinForm", into = "PinForm")]
pub struct Pin {
    pub target: String,
    /// Someone who unpins it keeps it unpinned until this number changes.
    pub generation: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum PinForm {
    Target(String),
    Full { target: String, generation: u32 },
}

impl From<PinForm> for Pin {
    fn from(form: PinForm) -> Self {
        match form {
            PinForm::Target(target) => Pin {
                target,
                generation: 1,
            },
            PinForm::Full { target, generation } => Pin { target, generation },
        }
    }
}

impl From<Pin> for PinForm {
    fn from(pin: Pin) -> Self {
        match pin.generation {
            1 => PinForm::Target(pin.target),
            generation => PinForm::Full {
                target: pin.target,
                generation,
            },
        }
    }
}

/// The taskbar's pins, in order, through Windows' own Start Layout policy.
///
/// The setting writes the layout file. [`Taskbar::policy`] gives the two registry values that make
/// Windows read it, which need an administrator, and [`Taskbar::restart`] then makes Explorer read
/// it. Windows keeps the pins when the policy goes, so undoing puts the recorded taskbar back while
/// Explorer is down: undo the policy first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Taskbar {
    /// A folder for the layout file and the shortcuts, used for nothing else.
    pub folder: PathBuf,
    pub pins: Vec<Pin>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskbarState {
    /// The layout file and the shortcuts, by their path below the folder.
    pub files: BTreeMap<PathBuf, Contents>,
    /// The values of the `Taskband` key, where Explorer keeps the pins, and of its subkeys.
    pub taskband: Vec<BandValue>,
    /// The pinned shortcuts, by their path below `User Pinned`.
    pub pinned: BTreeMap<PathBuf, Contents>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BandValue {
    /// The subkey, or empty for `Taskband` itself.
    pub key: String,
    pub name: String,
    pub value: RawValue,
}

fn is_path(target: &str, extension: &str) -> bool {
    target.to_lowercase().ends_with(extension)
}

/// The shortcut made for a pinned program, below the taskbar's folder.
fn link_for(target: &str) -> Option<PathBuf> {
    let name = Path::new(target).file_stem()?.to_str()?;
    is_path(target, ".exe").then(|| Path::new(LINKS).join(format!("{name}.lnk")))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Fill in `%NAME%` from the environment.
fn expand(text: &str) -> Result<String> {
    let mut out = String::new();
    for (index, part) in text.split('%').enumerate() {
        if index % 2 == 0 {
            out.push_str(part);
        } else {
            out.push_str(&std::env::var(part).with_context(|| format!("%{part}% isn't set"))?);
        }
    }
    Ok(out)
}

fn walk(root: &Path, below: &Path, files: &mut BTreeMap<PathBuf, Contents>) -> Result<()> {
    let folder = root.join(below);
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("read {}", folder.display())),
    };
    for entry in entries {
        let entry = entry?;
        let path = below.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            walk(root, &path, files)?;
        } else {
            let bytes = std::fs::read(entry.path())
                .with_context(|| format!("read {}", entry.path().display()))?;
            files.insert(path, Contents(bytes));
        }
    }
    Ok(())
}

/// Make the files below `root` those of `wanted` instead of those of `live`.
fn put_files(
    root: &Path,
    live: &BTreeMap<PathBuf, Contents>,
    wanted: &BTreeMap<PathBuf, Contents>,
) -> Result<()> {
    for path in live.keys().filter(|path| !wanted.contains_key(*path)) {
        let file = root.join(path);
        std::fs::remove_file(&file).with_context(|| format!("remove {}", file.display()))?;
        for folder in path
            .ancestors()
            .skip(1)
            .filter(|f| f.components().count() > 1)
        {
            remove_folder_if_empty(&root.join(folder))?;
        }
    }
    for (path, contents) in wanted {
        if live.get(path) != Some(contents) {
            write(&root.join(path), &contents.0)?;
        }
    }
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn read_taskband(pc: &Pc) -> Result<Vec<BandValue>> {
    let root = Key::parse(TASKBAND)?;
    let listing = pc.registry.list(&root)?.unwrap_or_default();
    let mut band = Vec::new();
    for key in std::iter::once(String::new()).chain(listing.keys) {
        let at = if key.is_empty() {
            root.clone()
        } else {
            root.below(&key)
        };
        let values = pc.registry.list(&at)?.unwrap_or_default().values;
        band.extend(values.into_iter().map(|(name, value)| BandValue {
            key: key.clone(),
            name,
            value,
        }));
    }
    band.sort_by(|a, b| (&a.key, &a.name).cmp(&(&b.key, &b.name)));
    Ok(band)
}

fn put_taskband(pc: &Pc, live: &[BandValue], wanted: &[BandValue]) -> Result<()> {
    let root = Key::parse(TASKBAND)?;
    let at = |value: &BandValue| {
        if value.key.is_empty() {
            root.clone()
        } else {
            root.below(&value.key)
        }
    };
    for value in live.iter().filter(|value| !wanted.contains(value)) {
        pc.registry.delete_value(&at(value), &value.name)?;
    }
    for value in wanted {
        pc.registry.set(&at(value), &value.name, &value.value)?;
    }
    Ok(())
}

impl Taskbar {
    fn layout(&self) -> PathBuf {
        self.folder.join(LAYOUT)
    }

    /// The registry values that make Windows read the layout file. On Windows 11 they lock neither
    /// Start nor the taskbar: pins can still be added, removed and moved by hand.
    pub fn policy(&self) -> Result<[RegistryValue; 2]> {
        let layout = self.layout().display().to_string();
        Ok([
            RegistryValue::new(POLICY, "StartLayoutFile", Data::ExpandString(layout))?,
            RegistryValue::new(POLICY, "LockedStartLayout", Data::Dword(1))?,
        ])
    }

    fn policy_is_on(&self, pc: &Pc) -> Result<bool> {
        for value in self.policy()? {
            if value.compare(&value.read(pc)?) != Comparison::Same {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Restart Explorer so that it reads a changed layout. Gives why that still waits, if it does.
    pub fn restart(&self, pc: &Pc) -> Result<Option<String>> {
        if !self.policy_is_on(pc)? {
            return Ok(Some(
                "the taskbar pins wait for the Start Layout policy, which isn't set".into(),
            ));
        }
        Ok(restart_explorer(pc)?.pending())
    }

    /// The layout file. A shortcut path keeps its `%APPDATA%`, which Windows fills in.
    pub fn render(&self) -> String {
        let mut pins = String::new();
        if self.pins.is_empty() {
            pins.push_str(
                "        <taskbar:DesktopApp DesktopApplicationLinkPath=\"#leaveempty\"/>\r\n",
            );
        }
        for Pin { target, generation } in &self.pins {
            let (attribute, value) = match link_for(target) {
                Some(link) => (
                    "DesktopApp DesktopApplicationLinkPath",
                    self.folder.join(link).display().to_string(),
                ),
                None if is_path(target, ".lnk") => {
                    ("DesktopApp DesktopApplicationLinkPath", target.clone())
                }
                None if target.contains('!') => ("UWA AppUserModelID", target.clone()),
                None => ("DesktopApp DesktopApplicationID", target.clone()),
            };
            pins.push_str(&format!(
                "        <taskbar:{attribute}=\"{}\" PinGeneration=\"{generation}\"/>\r\n",
                escape(&value)
            ));
        }
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n\
             <!-- Written by nix-win; edits are overwritten. -->\r\n\
             <LayoutModificationTemplate\r\n\
             \x20   xmlns=\"http://schemas.microsoft.com/Start/2014/LayoutModification\"\r\n\
             \x20   xmlns:defaultlayout=\"http://schemas.microsoft.com/Start/2014/FullDefaultLayout\"\r\n\
             \x20   xmlns:start=\"http://schemas.microsoft.com/Start/2014/StartLayout\"\r\n\
             \x20   xmlns:taskbar=\"http://schemas.microsoft.com/Start/2014/TaskbarLayout\"\r\n\
             \x20   Version=\"1\">\r\n\
             \x20 <CustomTaskbarLayoutCollection PinListPlacement=\"Replace\">\r\n\
             \x20   <defaultlayout:TaskbarLayout>\r\n\
             \x20     <taskbar:TaskbarPinList>\r\n\
             {pins}\
             \x20     </taskbar:TaskbarPinList>\r\n\
             \x20   </defaultlayout:TaskbarLayout>\r\n\
             \x20 </CustomTaskbarLayoutCollection>\r\n\
             </LayoutModificationTemplate>\r\n"
        )
    }
}

impl Kind for Taskbar {
    type State = TaskbarState;

    fn target(&self) -> String {
        "the taskbar pins".into()
    }

    fn validate(&self) -> Result<()> {
        if !self.folder.is_absolute() {
            bail!("the taskbar needs the full path of a folder for its files");
        }
        let mut seen: Vec<String> = Vec::new();
        for Pin { target, .. } in &self.pins {
            let bad = |c: char| c.is_control() || matches!(c, '"' | '<' | '>');
            if target.trim().is_empty() || target.contains(bad) {
                bail!("not a taskbar pin: {target:?}");
            }
            let is_file = is_path(target, ".exe") || is_path(target, ".lnk");
            if !is_file && target.contains(['\\', '/', ':']) {
                bail!("the taskbar pin {target:?} is a path, so it has to name an .exe or a .lnk");
            }
            if is_file && !target.starts_with('%') && !Path::new(target).is_absolute() {
                bail!("the taskbar pin {target:?} needs its full path");
            }
            if is_file && !target.matches('%').count().is_multiple_of(2) {
                bail!("the taskbar pin {target:?} has an unfinished %VARIABLE%");
            }
            let id = match link_for(target) {
                Some(link) => link.display().to_string(),
                None => target.clone(),
            };
            let id = id.to_lowercase();
            if seen.contains(&id) {
                bail!(
                    "the taskbar pin {target:?} is there twice; pin one of two programs with one name by its .lnk"
                );
            }
            seen.push(id);
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        false
    }

    fn read(&self, pc: &Pc) -> Result<TaskbarState> {
        let mut files = BTreeMap::new();
        walk(&self.folder, Path::new(LINKS), &mut files)?;
        match std::fs::read(self.layout()) {
            Ok(bytes) => {
                files.insert(PathBuf::from(LAYOUT), Contents(bytes));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("read the taskbar layout"),
        }
        let mut pinned = BTreeMap::new();
        for folder in PINNED {
            walk(&pc.folders.pinned, Path::new(folder), &mut pinned)?;
        }
        Ok(TaskbarState {
            files,
            taskband: read_taskband(pc)?,
            pinned,
        })
    }

    fn compare(&self, live: &TaskbarState) -> Comparison {
        let layout = Contents(self.render().into_bytes());
        let mut links = self.pins.iter().filter_map(|pin| link_for(&pin.target));
        if live.files.get(Path::new(LAYOUT)) == Some(&layout)
            && links.all(|link| live.files.contains_key(&link))
        {
            return Comparison::Same;
        }
        let names: Vec<&str> = self.pins.iter().map(|pin| pin.target.as_str()).collect();
        let names = if names.is_empty() {
            "nothing".to_string()
        } else {
            names.join(", ")
        };
        Comparison::Differs(format!("pin {names} to the taskbar"))
    }

    fn write(&self, _: &Pc, live: &TaskbarState) -> Result<Outcome> {
        let mut wanted = Vec::new();
        for Pin { target, .. } in &self.pins {
            let Some(link) = link_for(target) else {
                continue;
            };
            let program = expand(target)?;
            let folder = Path::new(&program).parent();
            if !Path::new(&program).is_file() {
                bail!("the taskbar pin {program} isn't there");
            }
            wanted.push((
                link,
                Link {
                    working_directory: folder.unwrap_or(Path::new("")).display().to_string(),
                    target: program,
                    ..Link::default()
                },
            ));
        }
        for (link, says) in &wanted {
            save(&self.folder.join(link), says)?;
        }
        let old = live.files.keys().filter(|path| path.starts_with(LINKS));
        for link in old.filter(|path| !wanted.iter().any(|(link, _)| link == *path)) {
            std::fs::remove_file(self.folder.join(link))?;
        }
        write(&self.layout(), self.render().as_bytes())?;
        Ok(Outcome {
            restart_explorer: true,
            ..Outcome::changed()
        })
    }

    fn put_back(&self, pc: &Pc, live: &TaskbarState, original: &TaskbarState) -> Result<Outcome> {
        if self.policy_is_on(pc)? && !original.files.contains_key(Path::new(LAYOUT)) {
            return Ok(Outcome {
                pending: Some("the Start Layout policy still names the taskbar's layout".into()),
                ..Outcome::default()
            });
        }
        if (&live.taskband, &live.pinned) != (&original.taskband, &original.pinned) {
            // While it runs, Explorer would write its own pins over these.
            let restarted = restart_around(pc, || {
                put_taskband(pc, &live.taskband, &original.taskband)?;
                put_files(&pc.folders.pinned, &live.pinned, &original.pinned)
            })?;
            if restarted != Restart::Done {
                return Ok(Outcome {
                    pending: restarted.pending(),
                    ..Outcome::default()
                });
            }
        }
        put_files(&self.folder, &live.files, &original.files)?;
        remove_folder_if_empty(&self.folder.join(LINKS))?;
        remove_folder_if_empty(&self.folder)?;
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explorer::Shell;
    use crate::testing::FakePc;

    fn taskbar(folder: &Path, pins: &[&str]) -> Taskbar {
        Taskbar {
            folder: folder.into(),
            pins: pins
                .iter()
                .map(|target| Pin {
                    target: target.to_string(),
                    generation: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn the_layout_lists_the_pins_in_order() {
        let read: Taskbar = serde_json::from_str(
            r#"{ "folder": "C:\\t", "pins": [
                "308046B0AF4A39CB",
                { "target": "%APPDATA%\\A & B.lnk", "generation": 3 },
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
                "C:\\Tools\\tool.EXE" ] }"#,
        )
        .unwrap();
        read.validate().unwrap();
        let layout = read.render();
        let pins: Vec<&str> = layout
            .lines()
            .map(str::trim)
            .filter(|line| line.contains("PinGeneration"))
            .collect();
        assert_eq!(
            pins,
            [
                "<taskbar:DesktopApp DesktopApplicationID=\"308046B0AF4A39CB\" PinGeneration=\"1\"/>",
                "<taskbar:DesktopApp DesktopApplicationLinkPath=\"%APPDATA%\\A &amp; B.lnk\" PinGeneration=\"3\"/>",
                "<taskbar:UWA AppUserModelID=\"Microsoft.WindowsCalculator_8wekyb3d8bbwe!App\" PinGeneration=\"1\"/>",
                "<taskbar:DesktopApp DesktopApplicationLinkPath=\"C:\\t\\links\\tool.lnk\" PinGeneration=\"1\"/>",
            ]
        );
        assert!(
            taskbar(Path::new("C:\\t"), &[])
                .render()
                .contains("#leaveempty")
        );
    }

    #[test]
    fn bad_pins_are_refused() {
        for pins in [
            &["C:\\a.txt"][..],
            &[" "],
            &["a\"b"],
            &["tool.exe"],
            &["%APPDATA\\x.lnk"],
            &["MSEdge", "msedge"],
            &["C:\\a\\t.exe", "C:\\b\\T.exe"],
        ] {
            assert!(
                taskbar(Path::new("C:\\t"), pins).validate().is_err(),
                "{pins:?}"
            );
        }
    }

    fn band(pc: &Pc, key: &str, name: &str, bytes: &[u8]) {
        let key = Key::parse(&format!("{TASKBAND}{key}")).unwrap();
        pc.registry
            .set(&key, name, &RawValue::binary(bytes))
            .unwrap();
    }

    fn set_policy(pc: &Pc, taskbar: &Taskbar) -> Vec<(RegistryValue, crate::ValueState)> {
        let values = taskbar.policy().unwrap();
        let originals = values
            .iter()
            .map(|value| (value.clone(), value.read(pc).unwrap()))
            .collect();
        for value in values {
            value.apply(pc).unwrap();
        }
        originals
    }

    #[test]
    fn the_recorded_taskbar_comes_back() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("nix-win").join("taskbar");
        let pinned = temp.path().join("User Pinned");
        let tool = temp.path().join("tool.exe");
        write(&tool, b"").unwrap();
        write(&pinned.join("TaskBar\\Firefox.lnk"), b"ff").unwrap();
        write(&pinned.join("ImplicitAppShortcuts\\abc\\Arke.lnk"), b"arke").unwrap();
        let fake = FakePc::default();
        let mut pc = fake.pc();
        pc.folders.pinned = pinned.clone();
        band(&pc, "", "Favorites", &[1, 2]);
        band(&pc, "\\AuxilliaryPins", "MailPin", &[1]);
        fake.world().shell = Shell {
            taskbar_process: 42,
            folder_windows: 0,
        };

        let wanted = taskbar(&folder, &["308046B0AF4A39CB", tool.to_str().unwrap()]);
        let original = wanted.read(&pc).unwrap();
        let recorded = serde_json::to_string(&original).unwrap();
        let original: TaskbarState = serde_json::from_str(&recorded).unwrap();
        let world = fake.world().clone();

        assert!(wanted.apply(&pc).unwrap().restart_explorer);
        assert!(!wanted.apply(&pc).unwrap().changed);
        assert!(folder.join("links\\tool.lnk").is_file());
        assert!(wanted.restart(&pc).unwrap().unwrap().contains("policy"));
        assert!(fake.explorer_calls().is_empty());
        let policy = set_policy(&pc, &wanted);
        assert_eq!(wanted.restart(&pc).unwrap(), None);
        assert_eq!(fake.explorer_calls(), ["exit", "start"]);

        // What Explorer does with the layout.
        band(&pc, "", "Favorites", &[3, 4]);
        band(&pc, "", "EnterprisePinData", &[5]);
        write(&pinned.join("TaskBar\\new\\tool.lnk"), b"t").unwrap();
        std::fs::remove_file(pinned.join("TaskBar\\Firefox.lnk")).unwrap();

        let fewer = taskbar(&folder, &["308046B0AF4A39CB"]);
        assert!(fewer.apply(&pc).unwrap().changed);
        assert!(!folder.join("links\\tool.lnk").exists());

        let waits = fewer.undo(&pc, &original).unwrap();
        assert!(waits.pending.unwrap().contains("policy") && !waits.changed);
        for (value, original) in policy.iter().rev() {
            value.undo(&pc, original).unwrap();
        }
        fake.world().shell.folder_windows = 2;
        let waits = fewer.undo(&pc, &original).unwrap();
        assert!(waits.pending.unwrap().contains("2 File Explorer windows"));
        assert!(folder.join(LAYOUT).is_file());

        fake.world().shell.folder_windows = 0;
        let done = fewer.undo(&pc, &original).unwrap();
        assert!(done.changed && done.pending.is_none());
        assert_eq!(fewer.read(&pc).unwrap(), original);
        assert!(!folder.exists());
        assert!(!pinned.join("TaskBar\\new").exists());
        assert_eq!(*fake.world(), world);
        assert_eq!(fake.explorer_calls(), ["exit", "start", "exit", "start"]);
    }

    #[test]
    fn a_layout_that_was_edited_is_written_again() {
        let temp = tempfile::tempdir().unwrap();
        let pc = FakePc::default().pc();
        let wanted = taskbar(temp.path(), &["MSEdge"]);
        wanted.apply(&pc).unwrap();
        write(&wanted.layout(), b"edited").unwrap();
        assert!(wanted.apply(&pc).unwrap().changed);
    }

    #[test]
    fn a_pinned_program_that_is_missing_changes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let pc = FakePc::default().pc();
        let gone = temp.path().join("gone.exe");
        let wanted = taskbar(&temp.path().join("t"), &[gone.to_str().unwrap()]);
        assert!(wanted.apply(&pc).is_err());
        assert!(!temp.path().join("t").exists());
    }
}

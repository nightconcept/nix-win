use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::explorer::{Restart, restart_around, restart_explorer};
use crate::files::{Files, check_missing_folders, missing_folders};
use crate::registry::{Data, Key, RawValue, RegistryValue};
use crate::setting::{Comparison, Kind, Outcome, Undo};
use crate::shortcut::{Contents, Link, same_path, saved_form};

const POLICY: &str = "HKCU\\Software\\Policies\\Microsoft\\Windows\\Explorer";
const TASKBAND: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband";
const LAYOUT: &str = "LayoutModification.xml";
const LINKS: &str = "links";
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
/// Explorer is down: undo the policy first. Record the applied state after the restart. Pins that
/// were added, moved or removed by hand since then stay, and with them the whole taskbar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Taskbar {
    pub pins: Vec<Pin>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskbarState {
    /// Where nix-win keeps the layout file and the shortcuts.
    pub folder: PathBuf,
    /// Both, by their path below the folder.
    pub files: BTreeMap<PathBuf, Contents>,
    /// The program each of those shortcuts starts.
    pub programs: BTreeMap<PathBuf, String>,
    /// The folders for them that aren't there, the topmost first.
    pub missing_folders: Vec<PathBuf>,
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

fn files_in(
    files: &dyn Files,
    root: &Path,
    folders: &[&str],
) -> Result<BTreeMap<PathBuf, Contents>> {
    let mut found = BTreeMap::new();
    for folder in folders {
        for (path, bytes) in files.list(&root.join(folder))? {
            found.insert(Path::new(folder).join(path), Contents(bytes));
        }
    }
    Ok(found)
}

// A program may have made its shortcut anew since, which then stays.
fn put_files(
    files: &dyn Files,
    root: &Path,
    live: &BTreeMap<PathBuf, Contents>,
    wanted: &BTreeMap<PathBuf, Contents>,
    applied: &BTreeMap<PathBuf, Contents>,
) -> Result<()> {
    let ours = |path: &PathBuf| !live.contains_key(path) || live.get(path) == applied.get(path);
    let unwanted = live.keys().filter(|path| !wanted.contains_key(*path));
    for path in unwanted.filter(|path| ours(path)) {
        files.remove(&root.join(path))?;
        for folder in path
            .ancestors()
            .skip(1)
            .filter(|f| f.components().count() > 1)
        {
            files.remove_folder_if_empty(&root.join(folder))?;
        }
    }
    for (path, contents) in wanted {
        if ours(path) && live.get(path) != Some(contents) {
            files.write(&root.join(path), &contents.0)?;
        }
    }
    Ok(())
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

// Explorer pins what the layout names some time after it starts. An applied state read before
// that would make the new pins look like a hand edit.
fn wait_for_pins(pc: &Pc) -> Result<()> {
    const QUIET: usize = 3;
    const LONGEST: usize = 20;
    let (mut last, mut quiet) = (read_taskband(pc)?, 0);
    for _ in 0..LONGEST {
        pc.explorer.wait();
        let now = read_taskband(pc)?;
        quiet = if now == last { quiet + 1 } else { 0 };
        if quiet == QUIET {
            break;
        }
        last = now;
    }
    Ok(())
}

impl TaskbarState {
    // What says which pins there are. Explorer also keeps counters and caches in its key, and
    // makes shortcuts of its own beside those of the pins.
    fn pins(&self) -> (Option<&RawValue>, Vec<&PathBuf>) {
        let list = |value: &&BandValue| value.key.is_empty() && value.name == "Favorites";
        let pinned = self
            .pinned
            .keys()
            .filter(|path| path.starts_with(PINNED[0]));
        (
            self.taskband.iter().find(list).map(|value| &value.value),
            pinned.collect(),
        )
    }

    fn plan_pins(&self, original: &Self, applied: &Self) -> Undo {
        if (&self.taskband, &self.pinned) == (&original.taskband, &original.pinned) {
            return Undo::Nothing;
        }
        // The same pins as before may still have the marks of the layout beside them.
        if self.pins() == applied.pins() {
            Undo::PutBack
        } else if self.pins() == original.pins() {
            Undo::Nothing
        } else {
            Undo::ChangedByHand
        }
    }

    fn plan_files(&self, original: &Self, applied: &Self) -> Undo {
        match Undo::of(&self.files, &original.files, &applied.files) {
            // There are still the empty folders that nix-win made.
            Undo::Nothing if self.missing_folders != original.missing_folders => Undo::PutBack,
            undo => undo,
        }
    }
}

impl Taskbar {
    /// The registry values that make Windows read the layout file. On Windows 11 they lock neither
    /// Start nor the taskbar: pins can still be added, removed and moved by hand.
    pub fn policy(pc: &Pc) -> Result<[RegistryValue; 2]> {
        let layout = pc.folders.taskbar.join(LAYOUT).display().to_string();
        Ok([
            RegistryValue::new(POLICY, "StartLayoutFile", Data::ExpandString(layout))?,
            RegistryValue::new(POLICY, "LockedStartLayout", Data::Dword(1))?,
        ])
    }

    fn policy_is_on(pc: &Pc) -> Result<bool> {
        for value in Self::policy(pc)? {
            if value.compare(&value.read(pc)?) != Comparison::Same {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Restart Explorer so that it reads a changed layout. Gives why that still waits, if it does.
    pub fn restart(pc: &Pc) -> Result<Option<String>> {
        if !Self::policy_is_on(pc)? {
            return Ok(Some(
                "the taskbar pins wait for the Start Layout policy, which isn't set".into(),
            ));
        }
        let restarted = restart_explorer(pc)?;
        if restarted == Restart::Done {
            wait_for_pins(pc)?;
        }
        Ok(restarted.pending())
    }

    /// The layout file, for shortcuts below `folder`. The path of a shortcut that isn't ours keeps
    /// its `%APPDATA%`, which Windows fills in.
    pub fn render(&self, folder: &Path) -> String {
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
                    folder.join(link).display().to_string(),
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
        let folder = &pc.folders.taskbar;
        let mut files = files_in(&*pc.files, folder, &[LINKS])?;
        if let Some(layout) = pc.files.read(&folder.join(LAYOUT))? {
            files.insert(LAYOUT.into(), Contents(layout));
        }
        let mut programs = BTreeMap::new();
        for path in files.keys().filter(|path| path.starts_with(LINKS)) {
            if let Some(link) = pc.files.read_link(&folder.join(path))? {
                programs.insert(path.clone(), link.target);
            }
        }
        Ok(TaskbarState {
            folder: folder.clone(),
            files,
            programs,
            missing_folders: missing_folders(&*pc.files, &folder.join(LAYOUT))?,
            taskband: read_taskband(pc)?,
            pinned: files_in(&*pc.files, &pc.folders.pinned, &PINNED)?,
        })
    }

    fn check_state(&self, recorded: &TaskbarState) -> Result<()> {
        check_missing_folders(&recorded.missing_folders, &recorded.folder.join(LAYOUT))?;
        let inside = |path: &PathBuf| path.components().all(|c| matches!(c, Component::Normal(_)));
        let mut files = recorded.files.keys().chain(recorded.pinned.keys());
        if let Some(other) = files.find(|path| !inside(path)) {
            bail!("{} isn't a file of the taskbar", other.display());
        }
        match recorded
            .taskband
            .iter()
            .find(|value| value.key.contains('\\'))
        {
            Some(other) => bail!("{} isn't a key of the taskbar", other.key),
            None => Ok(()),
        }
    }

    fn compare(&self, live: &TaskbarState) -> Comparison {
        let layout = Contents(self.render(&live.folder).into_bytes());
        // The layout names only the shortcut, so it stays the same for a program that moved.
        let starts = |pin: &Pin| match link_for(&pin.target) {
            Some(link) => live.programs.get(&link).is_some_and(|program| {
                expand(&pin.target).is_ok_and(|wanted| same_path(program, &wanted))
            }),
            None => true,
        };
        if live.files.get(Path::new(LAYOUT)) == Some(&layout) && self.pins.iter().all(starts) {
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

    fn write(&self, pc: &Pc, live: &TaskbarState) -> Result<Outcome> {
        let (files, root) = (&*pc.files, &pc.folders.taskbar);
        let mut wanted = Vec::new();
        for Pin { target, .. } in &self.pins {
            let Some(link) = link_for(target) else {
                continue;
            };
            let program = saved_form(&expand(target)?);
            let folder = Path::new(&program).parent();
            if !files.is_file(Path::new(&program))? {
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
            files.write_link(&root.join(link), says)?;
        }
        let old = live.files.keys().filter(|path| path.starts_with(LINKS));
        for link in old.filter(|path| !wanted.iter().any(|(link, _)| link == *path)) {
            files.remove(&root.join(link))?;
        }
        files.write(&root.join(LAYOUT), self.render(root).as_bytes())?;
        Ok(Outcome {
            restart_explorer: true,
            ..Outcome::changed()
        })
    }

    fn plan_undo(
        &self,
        live: &TaskbarState,
        original: &TaskbarState,
        applied: &TaskbarState,
    ) -> Undo {
        Undo::of_parts([
            live.plan_files(original, applied),
            live.plan_pins(original, applied),
        ])
    }

    fn put_back(
        &self,
        pc: &Pc,
        live: &TaskbarState,
        original: &TaskbarState,
        applied: &TaskbarState,
    ) -> Result<Outcome> {
        if Self::policy_is_on(pc)? && !original.files.contains_key(Path::new(LAYOUT)) {
            return Ok(Outcome {
                pending: Some("the Start Layout policy still names the taskbar's layout".into()),
                ..Outcome::default()
            });
        }
        if live.plan_pins(original, applied) == Undo::PutBack {
            let mut plan = Undo::PutBack;
            // While it runs, Explorer would write its own pins over these.
            let restarted = restart_around(pc, || {
                let now = self.read(pc)?;
                plan = now.plan_pins(original, applied);
                if plan != Undo::PutBack {
                    return Ok(());
                }
                put_taskband(pc, &now.taskband, &original.taskband)?;
                let (root, pinned) = (&pc.folders.pinned, &original.pinned);
                put_files(&*pc.files, root, &now.pinned, pinned, &applied.pinned)
            })?;
            if plan == Undo::ChangedByHand
                && let Some(left) = self.nothing_to_undo(&plan)
            {
                return Ok(left);
            }
            if restarted != Restart::Done {
                return Ok(Outcome {
                    pending: restarted.pending(),
                    ..Outcome::default()
                });
            }
        }
        let folder = &pc.folders.taskbar;
        let (now, first) = (&live.files, &original.files);
        put_files(&*pc.files, folder, now, first, &applied.files)?;
        pc.files.remove_folder_if_empty(&folder.join(LINKS))?;
        for folder in original.missing_folders.iter().rev() {
            pc.files.remove_folder_if_empty(folder)?;
        }
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explorer::Shell;
    use crate::testing::FakePc;

    fn taskbar(pins: &[&str]) -> Taskbar {
        Taskbar {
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
            r#"{ "pins": [
                "308046B0AF4A39CB",
                { "target": "%APPDATA%\\A & B.lnk", "generation": 3 },
                "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
                "C:\\Tools\\tool.EXE" ] }"#,
        )
        .unwrap();
        read.validate().unwrap();
        let layout = read.render(Path::new("C:\\t"));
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
        let none = taskbar(&[]).render(Path::new("C:\\t"));
        assert!(none.contains("#leaveempty"));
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
            assert!(taskbar(pins).validate().is_err(), "{pins:?}");
        }
    }

    fn band(pc: &Pc, key: &str, name: &str, bytes: &[u8]) {
        let key = Key::parse(&format!("{TASKBAND}{key}")).unwrap();
        pc.registry
            .set(&key, name, &RawValue::binary(bytes))
            .unwrap();
    }

    fn set_policy(pc: &Pc) -> Vec<(RegistryValue, crate::ValueState)> {
        let values = Taskbar::policy(pc).unwrap();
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
        let fake = FakePc::default();
        let pc = fake.pc();
        let (folder, pinned) = (&pc.folders.taskbar, &pc.folders.pinned);
        let tool = Path::new("C:\\tool.exe");
        let write = |path: &Path, bytes: &[u8]| pc.files.write(path, bytes).unwrap();
        write(tool, b"");
        write(&pinned.join("TaskBar\\Firefox.lnk"), b"ff");
        write(&pinned.join("ImplicitAppShortcuts\\abc\\Arke.lnk"), b"arke");
        band(&pc, "", "Favorites", &[1, 2]);
        band(&pc, "\\AuxilliaryPins", "MailPin", &[1]);
        fake.world().shell = Shell {
            taskbar_process: 42,
            folder_windows: 0,
        };

        let wanted = taskbar(&["308046B0AF4A39CB", "C:\\tool.exe"]);
        let original = wanted.read(&pc).unwrap();
        let recorded = serde_json::to_string(&original).unwrap();
        let original: TaskbarState = serde_json::from_str(&recorded).unwrap();
        let world = fake.world().clone();

        assert!(wanted.apply(&pc).unwrap().restart_explorer);
        assert!(!wanted.apply(&pc).unwrap().changed);
        assert!(pc.files.is_file(&folder.join("links\\tool.lnk")).unwrap());
        assert!(Taskbar::restart(&pc).unwrap().unwrap().contains("policy"));
        assert!(fake.calls().is_empty());
        let policy = set_policy(&pc);
        assert_eq!(Taskbar::restart(&pc).unwrap(), None);
        assert_eq!(fake.calls(), ["exit", "start"]);

        band(&pc, "", "Favorites", &[3, 4]);
        band(&pc, "", "EnterprisePinData", &[5]);
        write(&pinned.join("TaskBar\\new\\tool.lnk"), b"t");
        pc.files
            .remove(&pinned.join("TaskBar\\Firefox.lnk"))
            .unwrap();

        let fewer = taskbar(&["308046B0AF4A39CB"]);
        assert!(fewer.apply(&pc).unwrap().changed);
        assert!(!pc.files.is_file(&folder.join("links\\tool.lnk")).unwrap());

        let applied = fewer.read(&pc).unwrap();
        let waits = fewer.undo(&pc, &original, &applied).unwrap();
        assert!(waits.pending.unwrap().contains("policy") && !waits.changed);
        for (value, original) in policy.iter().rev() {
            let applied = value.read(&pc).unwrap();
            value.undo(&pc, original, &applied).unwrap();
        }
        fake.world().shell.folder_windows = 2;
        let waits = fewer.undo(&pc, &original, &applied).unwrap();
        assert!(waits.pending.unwrap().contains("2 File Explorer windows"));
        assert!(pc.files.is_file(&folder.join(LAYOUT)).unwrap());

        fake.world().shell.folder_windows = 0;
        // Explorer counts on without a change of the pins.
        band(&pc, "", "FavoritesChanges", &[9]);
        let done = fewer.undo(&pc, &original, &applied).unwrap();
        assert!(done.changed && done.pending.is_none());
        assert_eq!(fewer.read(&pc).unwrap(), original);
        assert_eq!(*fake.world(), world);
        assert_eq!(fake.calls(), ["exit", "start", "exit", "start"]);
    }

    #[test]
    fn pins_that_the_user_added_survive_an_undo() {
        let added: [fn(&Pc); 2] = [
            |pc| {
                let link = pc.folders.pinned.join("TaskBar\\Mine.lnk");
                pc.files.write(&link, b"mine").unwrap();
            },
            |pc| band(pc, "", "Favorites", &[3, 4, 5]),
        ];
        for add in added {
            let fake = FakePc::default();
            let pc = fake.pc();
            fake.world().shell.taskbar_process = 42;
            band(&pc, "", "Favorites", &[1]);
            let wanted = taskbar(&["MSEdge"]);
            let original = wanted.read(&pc).unwrap();
            wanted.apply(&pc).unwrap();
            band(&pc, "", "Favorites", &[3, 4]);
            let applied = wanted.read(&pc).unwrap();
            add(&pc);
            let before = fake.world().clone();
            let undone = wanted.undo(&pc, &original, &applied).unwrap();
            assert!(undone.changed_by_hand.is_some() && !undone.changed);
            assert_eq!(*fake.world(), before);
            assert!(fake.calls().is_empty());
        }
    }

    #[test]
    fn a_shortcut_that_its_program_made_anew_stays_that_way() {
        let fake = FakePc::default();
        let pc = fake.pc();
        fake.world().shell.taskbar_process = 42;
        let link = pc.folders.pinned.join("TaskBar\\Firefox.lnk");
        pc.files.write(&link, b"version 1").unwrap();
        band(&pc, "", "Favorites", &[1]);
        let wanted = taskbar(&["MSEdge"]);
        let original = wanted.read(&pc).unwrap();
        wanted.apply(&pc).unwrap();
        band(&pc, "", "Favorites", &[2]);
        let applied = wanted.read(&pc).unwrap();
        pc.files.write(&link, b"version 2").unwrap();
        assert!(wanted.undo(&pc, &original, &applied).unwrap().changed);
        assert_eq!(pc.files.read(&link).unwrap().unwrap(), b"version 2");
        assert_eq!(wanted.read(&pc).unwrap().taskband, original.taskband);
    }

    struct PinsOnExit(FakePc);

    impl crate::Explorer for PinsOnExit {
        fn shell(&self) -> Result<Shell> {
            Ok(Shell {
                taskbar_process: 1,
                folder_windows: 0,
            })
        }

        fn exit(&self, _: u32) -> Result<()> {
            band(&self.0.pc(), "", "Favorites", &[9]);
            Ok(())
        }

        fn start(&self) -> Result<()> {
            Ok(())
        }

        fn wait(&self) {}
    }

    #[test]
    fn a_pin_that_explorer_saves_as_it_exits_survives() {
        let fake = FakePc::default();
        let mut pc = fake.pc();
        pc.explorer = Box::new(PinsOnExit(fake.clone()));
        let wanted = taskbar(&["MSEdge"]);
        let original = wanted.read(&pc).unwrap();
        wanted.apply(&pc).unwrap();
        band(&pc, "", "Favorites", &[3]);
        let applied = wanted.read(&pc).unwrap();
        let undone = wanted.undo(&pc, &original, &applied).unwrap();
        assert!(undone.changed_by_hand.is_some());
        let live = wanted.read(&pc).unwrap();
        assert_eq!(live.pins().0, Some(&RawValue::binary(&[9])));
        assert_eq!(live.files, applied.files);
    }

    #[test]
    fn a_pinned_program_that_moved_is_pinned_at_its_new_place() {
        let pc = FakePc::default().pc();
        for program in ["C:\\a\\tool.exe", "C:\\b\\tool.exe"] {
            pc.files.write(Path::new(program), b"").unwrap();
        }
        taskbar(&["C:\\a\\tool.exe"]).apply(&pc).unwrap();
        let moved = taskbar(&["C:/b/tool.exe"]);
        let done = moved.apply(&pc).unwrap();
        assert!(done.changed && done.restart_explorer);
        let link = pc.folders.taskbar.join("links\\tool.lnk");
        let link = pc.files.read_link(&link).unwrap().unwrap();
        assert_eq!(link.target, "C:\\b\\tool.exe");
        assert_eq!(link.working_directory, "C:\\b");
        assert!(!moved.apply(&pc).unwrap().changed);
    }

    #[test]
    fn a_layout_that_was_edited_is_written_again() {
        let pc = FakePc::default().pc();
        let wanted = taskbar(&["MSEdge"]);
        wanted.apply(&pc).unwrap();
        let layout = pc.folders.taskbar.join(LAYOUT);
        pc.files.write(&layout, b"edited").unwrap();
        assert!(wanted.apply(&pc).unwrap().changed);
    }

    #[test]
    fn a_pinned_program_that_is_missing_changes_nothing() {
        let fake = FakePc::default();
        assert!(taskbar(&["C:\\gone.exe"]).apply(&fake.pc()).is_err());
        assert_eq!(*fake.world(), Default::default());
    }
}

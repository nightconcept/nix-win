use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::explorer::{Restart, restart_around};
use crate::files::{Files, check_missing_folders, missing_folders};
use crate::record::Record;
use crate::registry::{Data, Key, RawValue, RegistryValue};
use crate::setting::{Comparison, Kind, Outcome, Undo};
use crate::shortcut::{Contents, Link, same_path, saved_form};

const POLICY: &str = "HKCU\\Software\\Policies\\Microsoft\\Windows\\Explorer";
pub(crate) const TASKBAND: &str =
    "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband";
/// The value with the pins.
const PINS: &str = "Favorites";
/// Explorer saves here when the layout file that it read was last written, as a FILETIME.
pub(crate) const READ_TIME: &str = "LayoutXMLLastModified";
const MARK: &str = "<!-- Written by nix-win; edits are overwritten. -->";

pub(crate) const LAYOUT: &str = "LayoutModification.xml";
const LINKS: &str = "links";
pub(crate) const PINNED: [&str; 2] = ["TaskBar", "ImplicitAppShortcuts"];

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
/// Explorer is down: undo the policy first. Once pins were added, moved or removed by hand, the
/// whole taskbar stays as it is.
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
    pub layout: LayoutRead,
}

/// Whether Explorer has read the layout that nix-win wrote last. Only a record says anything but
/// `Read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayoutRead {
    Read,
    /// Explorer still has to restart for it. As long as the one with this process runs, none has
    /// read it. With 0 that isn't known, so an earlier one may have.
    WaitsFor(u32),
    /// A write of the layout has begun, which it then waits for like that. Before, it was read.
    MayWaitFor(u32),
    /// Another Explorer did, such as that of the next sign-in, and nobody can tell its pins from
    /// those that the user made since.
    Unseen,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BandValue {
    /// The subkey, or empty for `Taskband` itself.
    pub key: String,
    pub name: String,
    pub value: RawValue,
}

fn same_name(a: &Path, b: &Path) -> bool {
    a.display().to_string().to_lowercase() == b.display().to_string().to_lowercase()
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

/// `text` with its `%VARIABLES%` as this process has them.
pub(crate) fn expand(text: &str) -> Result<String> {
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

type FileMap = BTreeMap<PathBuf, Contents>;

fn plan_files(live: &FileMap, record: &Record<FileMap>) -> BTreeMap<PathBuf, Undo> {
    let (original, applied) = (&record.original, &record.applied);
    let paths = live.keys().chain(original.keys()).chain(applied.keys());
    let paths: BTreeSet<&PathBuf> = paths.collect();
    let plan = |path: &PathBuf| {
        let record = record.part(|files| files.get(path).cloned());
        Undo::of(&live.get(path).cloned(), &record)
    };
    let plans = paths.into_iter().map(|path| (path.clone(), plan(path)));
    plans.collect()
}

fn merge_files(record: &Record<FileMap>, before: &FileMap, after: &FileMap) -> (FileMap, FileMap) {
    let (original, applied) = (&record.original, &record.applied);
    let known = original.keys().chain(applied.keys());
    let paths: BTreeSet<&PathBuf> = known.chain(before.keys()).chain(after.keys()).collect();
    let (mut first, mut last) = (FileMap::new(), FileMap::new());
    for path in paths {
        let record = record.part(|files| files.get(path).cloned());
        let merged = record.merged(&before.get(path).cloned(), &after.get(path).cloned());
        first.extend(merged.0.map(|contents| (path.clone(), contents)));
        last.extend(merged.1.map(|contents| (path.clone(), contents)));
    }
    (first, last)
}

// The paths as `names` spells them. Two spellings of one name are one file.
fn spelled_as(names: &FileMap, files: &FileMap) -> FileMap {
    let spelled = |path: &PathBuf| match names.contains_key(path) {
        true => path.clone(),
        false => {
            let mut names = names.keys();
            let same = names.find(|name| same_name(name, path));
            same.unwrap_or(path).clone()
        }
    };
    let files = files.iter();
    files
        .map(|(path, contents)| (spelled(path), contents.clone()))
        .collect()
}

fn remove_file(files: &dyn Files, root: &Path, path: &Path) -> Result<()> {
    files.remove(&root.join(path))?;
    let folders = path.ancestors().skip(1);
    for folder in folders.filter(|folder| folder.components().count() > 1) {
        files.remove_folder_if_empty(&root.join(folder))?;
    }
    Ok(())
}

// Two spellings of one name are one file, so what goes is deleted before the others are written.
fn put_files(
    files: &dyn Files,
    root: &Path,
    live: &FileMap,
    record: &Record<FileMap>,
) -> Result<()> {
    let plans = plan_files(live, record);
    let ours = || plans.iter().filter(|(_, plan)| **plan == Undo::PutBack);
    for (path, _) in ours().filter(|(path, _)| !record.original.contains_key(*path)) {
        remove_file(files, root, path)?;
    }
    for (path, _) in ours() {
        if let Some(contents) = record.original.get(path) {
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

// The values of `Taskband` itself belong together and go back together. Those of its subkeys are
// notes of their own, such as a mail program that was pinned once. The pins come first, and right
// after them the mark by which `catch_up` tells after a kill that they are back.
fn put_taskband(pc: &Pc, live: &[BandValue], record: &Record<Vec<BandValue>>) -> Result<()> {
    let root = Key::parse(TASKBAND)?;
    let at = |value: &BandValue| {
        if value.key.is_empty() {
            root.clone()
        } else {
            root.below(&value.key)
        }
    };
    let find = |band: &[BandValue], value: &BandValue| {
        let mut band = band.iter();
        band.find(|other| other.key == value.key && other.name == value.name)
            .cloned()
    };
    let goes_back = |value: &BandValue| {
        let part = record.part(|band| find(band, value));
        value.key.is_empty() || Undo::of(&find(live, value), &part) == Undo::PutBack
    };
    let original = &record.original;
    let extra = live.iter().filter(|value| find(original, value).is_none());
    let all = original.iter().chain(extra);
    let mut all: Vec<&BandValue> = all.filter(|value| goes_back(value)).collect();
    all.sort_by_key(|value| {
        let first = [PINS, READ_TIME]
            .iter()
            .position(|name| *name == value.name);
        first.filter(|_| value.key.is_empty()).unwrap_or(2)
    });
    for value in all {
        match find(original, value) {
            Some(value) => pc.registry.set(&at(&value), &value.name, &value.value)?,
            None => pc.registry.delete_value(&at(value), &value.name)?,
        }
    }
    Ok(())
}

// Explorer may start after a kill between any two of these writes, and drops a pin whose link isn't
// there. So the original links come first, then the list and its mark, and nix-win's links go last.
fn put_pins_back(pc: &Pc, live: &TaskbarState, record: &Record<TaskbarState>) -> Result<()> {
    let (files, root) = (&*pc.files, &pc.folders.pinned);
    let mut plans = live.link_plans(record);
    plans.retain(|_, plan| *plan == Undo::PutBack);
    for path in plans.keys() {
        if let Some(contents) = record.original.pinned.get(path) {
            files.write(&root.join(path), &contents.0)?;
        }
    }
    let band = record.part(|state| state.taskband.clone());
    put_taskband(pc, &live.taskband, &band)?;
    let ours = plans.keys();
    for path in ours.filter(|path| !record.original.pinned.contains_key(*path)) {
        remove_file(files, root, path)?;
    }
    Ok(())
}

fn read_time(band: &[BandValue]) -> Option<u64> {
    let mut band = band.iter();
    let time = band.find(|value| value.key.is_empty() && value.name == READ_TIME)?;
    Some(u64::from_le_bytes(
        time.value.bytes.as_slice().try_into().ok()?,
    ))
}

fn written_time(pc: &Pc) -> Result<Option<u64>> {
    pc.files.written_at(&pc.folders.taskbar.join(LAYOUT))
}

// Whether an Explorer has read the layout file that is there now.
fn is_read(pc: &Pc, band: &[BandValue]) -> Result<bool> {
    let written = written_time(pc)?;
    Ok(written.is_some() && written == read_time(band))
}

// Two layouts can be written within one tick of the clock, and a copy that was put back has an old
// time. Neither may look like the layout that Explorer read before.
fn make_unread(pc: &Pc) -> Result<()> {
    if is_read(pc, &read_taskband(pc)?)? {
        pc.files.make_newer(&pc.folders.taskbar.join(LAYOUT))?;
    }
    Ok(())
}

// Explorer pins what the layout names some time after it starts. An applied state read before
// that would make the new pins look like a hand edit. Tells whether Explorer has read the layout
// written at `layout`, if one is given, and left its key alone since.
fn wait_for_pins(pc: &Pc, layout: Option<u64>) -> Result<bool> {
    const QUIET: usize = 3;
    const LONGEST: usize = 30;
    let (mut last, mut quiet) = (read_taskband(pc)?, 0);
    for _ in 0..LONGEST {
        pc.explorer.wait();
        let now = read_taskband(pc)?;
        quiet = if now == last { quiet + 1 } else { 0 };
        if quiet >= QUIET && (layout.is_none() || read_time(&now) == layout) {
            return Ok(true);
        }
        last = now;
    }
    Ok(false)
}

// A file that Windows' own `reg import` reads, which first empties the key. With every type as hex
// digits, it can hold any value.
fn reg_file(key: &str, band: &[BandValue]) -> Vec<u8> {
    let mut text = format!("\u{feff}Windows Registry Editor Version 5.00\r\n\r\n[-{key}]\r\n");
    let keys: BTreeSet<&String> = band.iter().map(|value| &value.key).collect();
    for below in std::iter::once(&String::new()).chain(keys) {
        let key = match below.is_empty() {
            true => key.to_string(),
            false => format!("{key}\\{below}"),
        };
        text.push_str(&format!("\r\n[{key}]\r\n"));
        for BandValue { name, value, .. } in band.iter().filter(|value| value.key == *below) {
            let name = match name.as_str() {
                "" => "@".to_string(),
                name => format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\"")),
            };
            let bytes = value.bytes.chunks(24).map(|bytes| {
                let bytes: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                bytes.join(",")
            });
            let bytes: Vec<String> = bytes.collect();
            let bytes = bytes.join(",\\\r\n  ");
            text.push_str(&format!("{name}=hex({:x}):{bytes}\r\n", value.kind));
        }
    }
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

impl TaskbarState {
    // The links go back to these, each in the spelling of the original.
    fn link_plans(&self, record: &Record<Self>) -> BTreeMap<PathBuf, Undo> {
        let names = &record.original.pinned;
        let links = record.part(|state| spelled_as(names, &state.pinned));
        plan_files(&spelled_as(names, &self.pinned), &links)
    }

    // Whether a link of the original still has what nix-win's Explorer left there.
    fn has_links_to_put_back(&self, record: &Record<Self>) -> bool {
        let mut plans = self.link_plans(record).into_iter();
        plans
            .any(|(path, plan)| plan == Undo::PutBack && record.original.pinned.contains_key(&path))
    }

    // The value with the list of the pins.
    fn list(&self) -> Option<&RawValue> {
        let mut band = self.taskband.iter();
        band.find(|value| value.key.is_empty() && value.name == PINS)
            .map(|value| &value.value)
    }

    // Whether this has all that a record of `original` knows of the pins, byte for byte: the list, and
    // each link in these folders.
    fn has_pins_of(&self, original: &Self, folders: &[&str]) -> bool {
        let live = spelled_as(&original.pinned, &self.pinned);
        let mut links = original.pinned.iter();
        self.list() == original.list()
            && links.all(|(path, link)| {
                live.get(path) == Some(link) || !folders.iter().any(|at| path.starts_with(at))
            })
    }

    // What says which pins there are. Explorer also keeps counters and caches in its key, and
    // makes shortcuts of its own beside those of the pins.
    fn pins(&self) -> (Option<&RawValue>, BTreeSet<String>) {
        let pinned = self.pinned.keys();
        let pinned = pinned.filter(|path| path.starts_with(PINNED[0]));
        (
            self.list(),
            pinned
                .map(|path| path.display().to_string().to_lowercase())
                .collect(),
        )
    }

    fn same_pins(&self, other: &Self) -> bool {
        (&self.taskband, &self.pinned) == (&other.taskband, &other.pinned)
    }

    fn set_pins(&mut self, of: &Self) {
        self.taskband = of.taskband.clone();
        self.pinned = of.pinned.clone();
        self.layout = of.layout;
    }

    // Whether each part of the pins is as in one of the two, as an interrupted undo leaves them.
    fn is_between(&self, original: &Self, applied: &Self) -> bool {
        let ((list, links), (list_a, links_a), (list_b, links_b)) =
            (self.pins(), original.pins(), applied.pins());
        let mut either = links_a.iter().chain(&links_b);
        (list == list_a || list == list_b)
            && links
                .iter()
                .all(|link| links_a.contains(link) || links_b.contains(link))
            && either.all(|link| {
                links.contains(link) || !links_a.contains(link) || !links_b.contains(link)
            })
    }

    fn plan_pins(&self, record: &Record<Self>) -> Undo {
        let (original, applied) = (&record.original, &record.applied);
        let ours = !original.same_pins(applied);
        if !ours && applied.layout == LayoutRead::Unseen {
            // The pins that the user had when Explorer restarted aren't those of the original.
            Undo::ChangedByHand
        } else if self.same_pins(original) {
            Undo::Nothing
        } else if ours && self.pins() == applied.pins() {
            // The same pins as before may still have the marks of the layout beside them.
            Undo::PutBack
        } else if self.pins() == original.pins() {
            if ours && self.has_links_to_put_back(record) {
                Undo::PutBack
            } else if !ours
                && applied.layout != LayoutRead::Read
                && !self.has_pins_of(original, &PINNED[..1])
            {
                // Explorer may have pinned the same apps by the layout, with links of its own.
                Undo::ChangedByHand
            } else {
                Undo::Nothing
            }
        } else if ours && self.is_between(original, applied) {
            Undo::PutBack
        } else if ours || applied.layout != LayoutRead::Read || record.in_doubt() {
            Undo::ChangedByHand
        } else {
            Undo::Nothing
        }
    }

    fn file_plans(&self, record: &Record<Self>) -> BTreeMap<PathBuf, Undo> {
        plan_files(&self.files, &record.part(|state| state.files.clone()))
    }

    fn plan_files(&self, record: &Record<Self>) -> Undo {
        let plans = self.file_plans(record);
        let original = &record.original;
        let folders_left =
            *original != record.applied && self.missing_folders != original.missing_folders;
        match Undo::of_parts(plans.into_values()) {
            // There are still the empty folders that nix-win made.
            Undo::Nothing if folders_left => Undo::PutBack,
            undo => undo,
        }
    }
}

// The pins that `record` tells of after something, not a restart, that found and left these.
fn merge_pins(
    record: &Record<TaskbarState>,
    before: &TaskbarState,
    after: &TaskbarState,
) -> (TaskbarState, TaskbarState) {
    let (first, last) = (&record.original, &record.applied);
    if !first.same_pins(last) {
        // Pins that the user changed stay the user's when nix-win adds others.
        let known = before.is_between(first, last);
        let written = before.pins() != after.pins();
        return match written && known {
            true => (first.clone(), after.clone()),
            false => (first.clone(), last.clone()),
        };
    }
    let unclear = last.layout != LayoutRead::Read || record.is_unclear();
    match unclear && !before.has_pins_of(first, &PINNED) {
        true => (first.clone(), last.clone()),
        false => {
            let mut now = before.clone();
            now.layout = last.layout;
            (before.clone(), now)
        }
    }
}

fn waits_for(record: &Record<TaskbarState>, process: u32) -> LayoutRead {
    match record.applied.layout {
        LayoutRead::Read if !record.is_unclear() => LayoutRead::WaitsFor(process),
        LayoutRead::Read | LayoutRead::Unseen => LayoutRead::WaitsFor(0),
        waits => waits,
    }
}

fn after_restart(
    record: &Record<TaskbarState>,
    process: u32,
    before: &TaskbarState,
    after: &TaskbarState,
) -> (TaskbarState, TaskbarState) {
    let (mut first, mut last) = (record.original.clone(), record.applied.clone());
    let seen = process != 0 && last.layout == LayoutRead::WaitsFor(process);
    let ours = !first.same_pins(&last);
    last.layout = LayoutRead::Read;
    if ours && before.is_between(&first, &last) {
        last.set_pins(after);
    } else if ours {
        // The user's own pins are among them, so none of them count as ours.
    } else if !seen && !before.has_pins_of(&first, &PINNED) {
        last.layout = LayoutRead::Unseen;
    } else {
        first.set_pins(before);
        last.set_pins(after);
    }
    (first, last)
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

    /// Whether Windows reads the layout file.
    pub fn policy_is_on(pc: &Pc) -> Result<bool> {
        for value in Self::policy(pc)? {
            if value.compare(&value.read(pc)?) != Comparison::Same {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether an Explorer that starts now reads the layout for the first time, so that only
    /// [`Taskbar::restart`] may restart it.
    pub fn is_unread(&self, pc: &Pc, record: &Record) -> Result<bool> {
        let layout = record.typed::<TaskbarState>()?.applied.layout;
        Ok(layout != LayoutRead::Read && Self::policy_is_on(pc)?)
    }

    /// Restart Explorer so that it reads a changed layout, and make the record of the taskbar tell
    /// the new pins. Gives why that still waits, if it does. Call it when `apply` asks for a
    /// restart of Explorer, once the policy is set, and save the record afterwards, also after an
    /// error. Until Explorer has read the layout and the record of that is saved, `apply` asks at each
    /// switch.
    pub fn restart(&self, pc: &Pc, record: &mut Record) -> Result<Option<String>> {
        if !Self::policy_is_on(pc)? {
            return Ok(Some(
                "the taskbar pins wait for the Start Layout policy, which isn't set".into(),
            ));
        }
        if self.compare(&self.read(pc)?) != Comparison::Same {
            return Ok(Some(
                "the taskbar's layout isn't as the config wants it, so Explorer isn't to read it"
                    .into(),
            ));
        }
        self.check_targets(pc)?;
        let mut typed = record.typed::<TaskbarState>()?;
        self.check_record(&typed)?;
        let process = pc.explorer.shell()?.taskbar_process;
        typed.applied.layout = waits_for(&typed, process);
        *record = typed.to_json()?;
        let mut found = None;
        // Explorer saves its pins as it exits, so only now they are all there.
        let restarted = restart_around(pc, || {
            let before = self.read(pc)?;
            let read_already = is_read(pc, &before.taskband)?;
            make_unread(pc)?;
            let layout = written_time(pc)?.context("the taskbar layout is gone")?;
            found = Some((before, read_already, layout));
            Ok(())
        })?;
        if restarted == Restart::Done
            && let Some((before, read_already, layout)) = found
        {
            // The new Explorer may read the layout at any time from now on.
            let mut waits = typed.clone();
            waits.applied.layout = LayoutRead::WaitsFor(0);
            *record = waits.to_json()?;
            if !wait_for_pins(pc, Some(layout))? {
                return Ok(Some(
                    "Explorer hasn't finished reading the taskbar layout, so it has to restart again"
                        .into(),
                ));
            }
            let process = if read_already { 0 } else { process };
            typed.set(after_restart(&typed, process, &before, &self.read(pc)?));
            *record = typed.to_json()?;
        }
        Ok(restarted.pending())
    }

    /// An error that names a pin whose app isn't there. Explorer reads a layout once, and leaves out
    /// what isn't there then, so ask this right before anything that may make it read one.
    pub fn check_targets(&self, pc: &Pc) -> Result<()> {
        self.pins
            .iter()
            .try_for_each(|pin| check_is_here(pc, &pin.target))
    }

    /// The pins from before nix-win as files by their paths, with a text that tells how to get them
    /// back. `None` when the PC has the very same, or when there were none. Ask it whenever a record of
    /// the taskbar is about to go, since only that knows them.
    pub fn pins_before(
        &self,
        pc: &Pc,
        record: &Record,
    ) -> Result<Option<BTreeMap<PathBuf, Vec<u8>>>> {
        let record = record.typed::<TaskbarState>()?;
        let (live, original) = (self.read(pc)?, &record.original);
        let had_none = original.list().is_none() && original.pinned.is_empty();
        if had_none || live.has_pins_of(original, &PINNED) {
            return Ok(None);
        }
        let key = TASKBAND.replacen("HKCU", "HKEY_CURRENT_USER", 1);
        let how = format!(
            "The pins of the taskbar from before nix-win. To get them back in place of those that you\r\n\
             have now, open PowerShell in this folder and run these three lines. The last one restarts\r\n\
             Explorer, which closes its open folders.\r\n\r\n\
             reg import Taskband.reg\r\n\
             robocopy \"User Pinned\" \"{}\" /mir\r\n\
             Stop-Process -Name explorer -Force\r\n\r\n\
             If no taskbar comes back, run explorer from Task Manager. If the config has taskbar.pins,\r\n\
             take that out and switch first.\r\n",
            pc.folders.pinned.display()
        );
        let mut files = BTreeMap::from([
            ("Taskband.reg".into(), reg_file(&key, &original.taskband)),
            ("How to get these pins back.txt".into(), how.into_bytes()),
        ]);
        for (path, contents) in &original.pinned {
            files.insert(Path::new("User Pinned").join(path), contents.0.clone());
        }
        Ok(Some(files))
    }

    /// The layout file, for shortcuts below `folder`. The path of a shortcut that isn't ours keeps
    /// its `%APPDATA%`, which Windows fills in. Windows reads no path with a `/`.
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
                    let link = saved_form(&target.replace('/', "\\"));
                    ("DesktopApp DesktopApplicationLinkPath", link)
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
             {MARK}\r\n\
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

fn check_is_here(pc: &Pc, target: &str) -> Result<()> {
    const LONGEST: usize = 15;
    const WAY_OUT: &str = "install its app, or take the pin out of taskbar.pins";
    if is_path(target, ".exe") || is_path(target, ".lnk") {
        let file = saved_form(&expand(target)?);
        if !pc.files.is_file(Path::new(&file))? {
            bail!("the taskbar pin {file} isn't there; {WAY_OUT}");
        }
        if let Some(starts) = started_by(pc, &file)?
            && !pc.files.is_file(&starts)?
            && !pc.files.is_folder(&starts)?
        {
            let starts = starts.display();
            bail!("the taskbar pin {file} starts {starts}, which isn't there; {WAY_OUT}");
        }
        return Ok(());
    }
    for _ in 0..LONGEST {
        if pc.explorer.has_app(target)? {
            return Ok(());
        }
        pc.explorer.wait();
    }
    bail!(
        "the taskbar pin {target} isn't there, since Get-StartApps lists no app with this ID; \
         {WAY_OUT}"
    )
}

// What a shortcut starts, when that is a file or folder by its full path. One to a Store app or to a
// part of Windows names none.
fn started_by(pc: &Pc, file: &str) -> Result<Option<PathBuf>> {
    if !is_path(file, ".lnk") {
        return Ok(None);
    }
    let link = pc.files.read_link(Path::new(file))?;
    let starts = link.and_then(|link| expand(&link.target).ok());
    let starts = starts.map(PathBuf::from);
    Ok(starts.filter(|starts| starts.is_absolute()))
}

fn has_mark(layout: &Contents) -> bool {
    let mark = MARK.as_bytes();
    layout.0.windows(mark.len()).any(|part| part == mark)
}

impl Kind for Taskbar {
    type State = TaskbarState;

    fn open(&self, pc: &Pc, record: &mut Record<TaskbarState>) {
        if record.applied.layout == LayoutRead::Read && !record.is_unclear() {
            let process = pc.explorer.shell().map_or(0, |shell| shell.taskbar_process);
            record.applied.layout = LayoutRead::MayWaitFor(process);
        }
        record.open();
    }

    // The pins are in the record since before the write, with the Explorer that hadn't read it.
    fn settle(&self, live: &TaskbarState, record: &mut Record<TaskbarState>) {
        if !record.in_doubt() {
            return;
        }
        let applied = &record.applied;
        let mut left = applied.clone();
        let layout = PathBuf::from(LAYOUT);
        let render = Contents(self.render(&applied.folder).into_bytes());
        let links = self.pins.iter().filter_map(|pin| link_for(&pin.target));
        let links: Vec<PathBuf> = links.collect();
        let is_wanted = |path: &Path| links.iter().any(|link| same_name(link, path));
        // Anything but what was there and what nix-win writes is an edit of what it wrote.
        if live.files.get(&layout) != applied.files.get(&layout) {
            left.files.insert(layout.clone(), render);
        }
        for (path, contents) in live.files.iter().filter(|(path, _)| is_wanted(path)) {
            left.files.insert(path.clone(), contents.clone());
        }
        left.files
            .retain(|path, _| live.files.contains_key(path) || is_wanted(path) || *path == layout);
        left.missing_folders = live.missing_folders.clone();
        let is_written = left.files != applied.files;
        let waits = match applied.layout {
            LayoutRead::MayWaitFor(process) if is_written => LayoutRead::WaitsFor(process),
            LayoutRead::MayWaitFor(_) => LayoutRead::Read,
            _ if is_written => waits_for(record, 0),
            earlier => earlier,
        };
        record.set(self.merge(record, &record.applied, &left));
        record.applied.layout = waits;
        record.settled();
    }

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
            layout: LayoutRead::Read,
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

    fn merge(
        &self,
        record: &Record<TaskbarState>,
        before: &TaskbarState,
        after: &TaskbarState,
    ) -> (TaskbarState, TaskbarState) {
        let (first, last) = (&record.original, &record.applied);
        let files = record.part(|state| state.files.clone());
        let files = merge_files(&files, &before.files, &after.files);
        let made = first.files != last.files
            || first.missing_folders != last.missing_folders
            || before.files != after.files;
        let missing_folders = match made {
            true if first.missing_folders.len() > before.missing_folders.len() => first,
            _ => before,
        };
        let missing_folders = missing_folders.missing_folders.clone();
        let pins = merge_pins(record, before, after);
        let state = |now: &TaskbarState, files, missing_folders, pins: &TaskbarState| {
            let mut state = TaskbarState {
                files,
                missing_folders,
                ..now.clone()
            };
            state.set_pins(pins);
            state
        };
        (
            state(before, files.0, missing_folders, &pins.0),
            state(after, files.1, after.missing_folders.clone(), &pins.1),
        )
    }

    fn catch_up(&self, pc: &Pc, live: &TaskbarState, record: &mut Record<TaskbarState>) {
        if let LayoutRead::MayWaitFor(_) = record.applied.layout {
            record.applied.layout = LayoutRead::Read;
        }
        // An undo that failed midway took away the mark that Explorer read it.
        if record.applied.layout == LayoutRead::Read
            && record.applied.files.contains_key(Path::new(LAYOUT))
            && matches!(is_read(pc, &live.taskband), Ok(false))
            && let Ok(shell) = pc.explorer.shell()
        {
            // It put back the pins with that mark, so what differs from them now is the user's.
            let is_marked_as =
                |of: &TaskbarState| read_time(&live.taskband) == read_time(&of.taskband);
            let (original, applied) = (&record.original, &record.applied);
            if is_marked_as(original)
                && !is_marked_as(applied)
                && !live.is_between(original, applied)
            {
                record.original.set_pins(live);
                record.applied.set_pins(live);
            }
            record.applied.layout = LayoutRead::WaitsFor(shell.taskbar_process);
            // One that an earlier record left there. The next Explorer would read it, so it isn't
            // what to go back to.
            let layout = Path::new(LAYOUT);
            if (record.original.files.get(layout)).is_some_and(has_mark) {
                record.original.files.remove(layout);
            }
        }
        // The Explorer from before the layout is still there, so what changed is the user's.
        if let LayoutRead::WaitsFor(process @ 1..) = record.applied.layout
            && record.original.same_pins(&record.applied)
            && !record.original.same_pins(live)
            && matches!(is_read(pc, &live.taskband), Ok(false))
            && matches!(pc.explorer.shell(), Ok(shell) if shell.taskbar_process == process)
        {
            record.original.set_pins(live);
            record.applied.set_pins(live);
            record.applied.layout = LayoutRead::WaitsFor(process);
        }
    }

    fn write_recorded(
        &self,
        pc: &Pc,
        live: &TaskbarState,
        record: &mut Record<TaskbarState>,
    ) -> Result<Outcome> {
        // Asked before the write: an Explorer that starts later may read the new layout.
        let process = pc.explorer.shell().map_or(0, |shell| shell.taskbar_process);
        if let LayoutRead::MayWaitFor(_) = record.applied.layout {
            record.applied.layout = LayoutRead::Read;
        }
        let (earlier, waits) = (record.applied.layout, waits_for(record, process));
        let done = self.write(pc, live);
        let written = self.write_down(pc, record, live);
        let changed = record.applied.files != live.files;
        record.applied.layout = if changed { waits } else { earlier };
        let outcome = done?;
        written?;
        Ok(outcome)
    }

    fn restart_due(&self, applied: &TaskbarState) -> bool {
        matches!(applied.layout, LayoutRead::WaitsFor(_))
    }

    fn compare(&self, live: &TaskbarState) -> Comparison {
        let layout = Contents(self.render(&live.folder).into_bytes());
        // The layout names only the shortcut, so it stays the same for a program that moved.
        let starts = |pin: &Pin| match link_for(&pin.target) {
            Some(link) => live.programs.iter().any(|(path, program)| {
                same_name(path, &link)
                    && expand(&pin.target).is_ok_and(|wanted| same_path(program, &wanted))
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
        self.check_targets(pc)?;
        let (files, root) = (&*pc.files, &pc.folders.taskbar);
        let mut wanted = Vec::new();
        for Pin { target, .. } in &self.pins {
            let Some(link) = link_for(target) else {
                continue;
            };
            let program = saved_form(&expand(target)?);
            let folder = Path::new(&program).parent();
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
        for link in old.filter(|path| !wanted.iter().any(|(link, _)| same_name(link, path))) {
            files.remove(&root.join(link))?;
        }
        files.write(&root.join(LAYOUT), self.render(root).as_bytes())?;
        Ok(Outcome {
            restart_explorer: true,
            ..Outcome::changed()
        })
    }

    // An edit here is a pin that the user made, and no config asks for that.
    fn take_over(&self, _: &TaskbarState, _: &mut Record<TaskbarState>) {}

    fn plan_undo(&self, live: &TaskbarState, record: &Record<TaskbarState>) -> Undo {
        // The user's pins may start what nix-win keeps in its folder.
        match live.plan_pins(record) {
            Undo::ChangedByHand => Undo::ChangedByHand,
            pins => Undo::of_parts([live.plan_files(record), pins]),
        }
    }

    fn changed_by_hand(
        &self,
        live: &TaskbarState,
        record: &Record<TaskbarState>,
    ) -> Option<String> {
        let as_it_is = "is no longer as nix-win left it, so it stays as it is";
        if live.plan_pins(record) == Undo::ChangedByHand {
            let why = match record.applied.layout {
                LayoutRead::Read => as_it_is,
                _ => {
                    "stays as it is: Explorer may have read nix-win's layout while no win-rebuild ran, \
                     so nobody can tell nix-win's pins from those that you made since"
                }
            };
            return Some(format!("{} {why}", self.target()));
        }
        let mut plans = live.file_plans(record).into_iter();
        let edited = plans.find(|(_, plan)| *plan == Undo::ChangedByHand);
        edited.map(|(path, _)| format!("{} of {} {as_it_is}", path.display(), self.target()))
    }

    // Pins that the user made have a place in the record of their own.
    fn is_foreign(
        &self,
        _: Option<&Self>,
        found: Option<&TaskbarState>,
        live: &TaskbarState,
        record: &Record<TaskbarState>,
    ) -> bool {
        let plans = live.file_plans(record);
        found.is_none_or(|found| found.files != live.files)
            && self.compare(live) != Comparison::Same
            && plans.values().any(|plan| *plan == Undo::ChangedByHand)
    }

    fn put_back(
        &self,
        pc: &Pc,
        live: &TaskbarState,
        record: &Record<TaskbarState>,
    ) -> Result<Outcome> {
        let original = &record.original;
        let mut outcome = Outcome::changed();
        if Self::policy_is_on(pc)? && !original.files.contains_key(Path::new(LAYOUT)) {
            return Ok(Outcome {
                pending: Some("the Start Layout policy still names the taskbar's layout".into()),
                ..Outcome::default()
            });
        }
        if live.plan_pins(record) == Undo::PutBack {
            let mut plan = Undo::PutBack;
            // While it runs, Explorer would write its own pins over these.
            let restarted = restart_around(pc, || {
                let now = self.read(pc)?;
                plan = now.plan_pins(record);
                if plan != Undo::PutBack {
                    return Ok(());
                }
                put_pins_back(pc, &now, record)
            });
            if restarted.is_err() {
                // The record is to tell the pins that the new Explorer ends up with.
                wait_for_pins(pc, None)?;
            }
            let restarted = restarted?;
            if plan == Undo::ChangedByHand {
                // Read again for the words: it changed while Explorer was down.
                let left = self.changed_by_hand(&self.read(pc)?, record);
                return Ok(Outcome {
                    changed_by_hand: left,
                    restarted_explorer: true,
                    ..Outcome::default()
                });
            }
            if restarted != Restart::Done {
                return Ok(Outcome {
                    pending: restarted.pending(),
                    ..Outcome::default()
                });
            }
            outcome.restarted_explorer = true;
        }
        let folder = &pc.folders.taskbar;
        let files = record.part(|state| state.files.clone());
        put_files(&*pc.files, folder, &live.files, &files)?;
        pc.files.remove_folder_if_empty(&folder.join(LINKS))?;
        for folder in original.missing_folders.iter().rev() {
            pc.files.remove_folder_if_empty(folder)?;
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ValueState;
    use crate::explorer::Shell;
    use crate::testing::{
        FakePc, Fault, NextFault, Pinning, Random, band, pins_of, restart_unseen, set_pins,
    };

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

    // Windows' own parser of paths refuses the others.
    #[test]
    fn the_layout_names_a_shortcut_with_backslashes() {
        for (target, written) in [
            ("C:/menu/Arke.lnk", "C:\\menu\\Arke.lnk"),
            ("C:\\menu\\\\in/../Arke.lnk", "C:\\menu\\Arke.lnk"),
            ("%APPDATA%/menu/Arke.lnk", "%APPDATA%\\menu\\Arke.lnk"),
        ] {
            let layout = taskbar(&[target]).render(Path::new("C:\\t"));
            let line = format!("DesktopApplicationLinkPath=\"{written}\"");
            assert!(layout.contains(&line), "{line} in {layout}");
        }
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

    fn set_policy(pc: &Pc) -> Vec<(RegistryValue, Record<ValueState>)> {
        let values = Taskbar::policy(pc).unwrap();
        let mut set = Vec::new();
        for value in values {
            let mut record = value.record(pc, None).unwrap();
            value.apply(pc, &mut record).unwrap();
            set.push((value, record));
        }
        set
    }

    fn restart(wanted: &Taskbar, pc: &Pc, record: &mut Record<TaskbarState>) -> Option<String> {
        let mut json = record.to_json().unwrap();
        let waits = wanted.restart(pc, &mut json).unwrap();
        *record = json.typed().unwrap();
        waits
    }

    const NEVER: usize = 1000;

    #[test]
    fn the_recorded_taskbar_comes_back() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        let (folder, pinned) = (&pc.folders.taskbar, &pc.folders.pinned);
        let tool = Path::new("C:\\tool.exe");
        let write = |path: &Path, bytes: &[u8]| pc.files.write(path, bytes).unwrap();
        write(tool, b"");
        write(&pinned.join("TaskBar\\Firefox.lnk"), b"ff");
        write(&pinned.join("ImplicitAppShortcuts\\abc\\Arke.lnk"), b"arke");
        band(&pc, "", "Favorites", &[1, 2]);
        band(&pc, "\\AuxilliaryPins", "MailPin", &[1]);
        let wanted = taskbar(&["308046B0AF4A39CB", "C:\\tool.exe"]);
        let mut record = wanted.record(&pc, None).unwrap();
        let original = wanted.read(&pc).unwrap();
        let world = fake.world().clone();

        assert!(wanted.apply(&pc, &mut record).unwrap().restart_explorer);
        assert!(!wanted.apply(&pc, &mut record).unwrap().changed);
        assert!(pc.files.is_file(&folder.join("links\\tool.lnk")).unwrap());
        let waits = restart(&wanted, &pc, &mut record);
        assert!(waits.unwrap().contains("policy"));
        assert!(fake.calls().is_empty());
        let mut policy = set_policy(&pc);
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        assert_eq!(fake.calls(), ["exit", "start"]);
        assert_eq!(pins_of(&pc).len(), 2);

        let fewer = taskbar(&["308046B0AF4A39CB"]);
        assert!(fewer.apply(&pc, &mut record).unwrap().changed);
        assert!(!pc.files.is_file(&folder.join("links\\tool.lnk")).unwrap());

        let waits = fewer.undo(&pc, &mut record).unwrap();
        assert!(waits.pending.unwrap().contains("policy") && !waits.changed);
        for (value, record) in policy.iter_mut().rev() {
            value.undo(&pc, record).unwrap();
        }
        fake.world().shell.folder_windows = 2;
        let waits = fewer.undo(&pc, &mut record).unwrap();
        assert!(waits.pending.unwrap().contains("2 File Explorer windows"));
        assert!(pc.files.is_file(&folder.join(LAYOUT)).unwrap());

        fake.world().shell.folder_windows = 0;
        // Explorer counts on without a change of the pins.
        band(&pc, "", "FavoritesChanges", &[9]);
        let done = fewer.undo(&pc, &mut record).unwrap();
        assert!(done.changed && done.pending.is_none());
        assert_eq!(fewer.read(&pc).unwrap(), original);
        fake.world().shell = world.shell;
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
            let pc = Pinning::on(&fake);
            set_policy(&pc);
            set_pins(&pc, &["Firefox".into()]);
            let wanted = taskbar(&["MSEdge"]);
            let mut record = wanted.record(&pc, None).unwrap();
            wanted.apply(&pc, &mut record).unwrap();
            assert_eq!(restart(&wanted, &pc, &mut record), None);
            add(&pc);
            let before = fake.world().clone();
            let undone = wanted.undo(&pc, &mut record).unwrap();
            assert!(undone.changed_by_hand.is_some() && !undone.changed);
            assert_eq!(*fake.world(), before);
        }
    }

    #[test]
    fn a_shortcut_that_its_program_made_anew_stays_that_way() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        let policy = set_policy(&pc);
        let link = pc
            .folders
            .pinned
            .join("ImplicitAppShortcuts\\x\\Firefox.lnk");
        pc.files.write(&link, b"version 1").unwrap();
        set_pins(&pc, &["Firefox".into()]);
        let wanted = taskbar(&["MSEdge"]);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        pc.files.write(&link, b"version 2").unwrap();
        for (value, mut record) in policy {
            value.undo(&pc, &mut record).unwrap();
        }
        assert!(wanted.undo(&pc, &mut record).unwrap().changed);
        assert_eq!(pc.files.read(&link).unwrap().unwrap(), b"version 2");
        assert_eq!(pins_of(&pc), ["Firefox"]);
    }

    struct PinsOnExit(FakePc);

    impl crate::Explorer for PinsOnExit {
        fn shell(&self) -> Result<Shell> {
            Ok(Shell {
                taskbar_process: 1,
                folder_windows: 0,
            })
        }

        fn exit(&self, _: u32) -> Result<u32> {
            band(&self.0.pc(), "", "Favorites", &[9]);
            Ok(0)
        }

        fn start(&self) -> Result<()> {
            Ok(())
        }

        fn wait(&self) {}

        fn has_app(&self, _: &str) -> Result<bool> {
            Ok(true)
        }
    }

    #[test]
    fn a_pin_that_explorer_saves_as_it_exits_survives() {
        let fake = FakePc::default();
        let mut pc = fake.pc();
        pc.explorer = Box::new(PinsOnExit(fake.clone()));
        let wanted = taskbar(&["MSEdge"]);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        band(&pc, "", "Favorites", &[3]);
        record.applied = wanted.read(&pc).unwrap();
        let undone = wanted.undo(&pc, &mut record).unwrap();
        assert!(undone.changed_by_hand.is_some());
        let live = wanted.read(&pc).unwrap();
        assert_eq!(live.pins().0, Some(&RawValue::binary(&[9])));
        assert_eq!(live.files, record.applied.files);
    }

    #[test]
    fn a_pinned_program_that_moved_is_pinned_at_its_new_place() {
        let pc = FakePc::default().pc();
        for program in ["C:\\a\\tool.exe", "C:\\b\\tool.exe"] {
            pc.files.write(Path::new(program), b"").unwrap();
        }
        taskbar(&["C:\\a\\tool.exe"]).apply_once(&pc).unwrap();
        let moved = taskbar(&["C:/b/tool.exe"]);
        let done = moved.apply_once(&pc).unwrap();
        assert!(done.changed && done.restart_explorer);
        let link = pc.folders.taskbar.join("links\\tool.lnk");
        let link = pc.files.read_link(&link).unwrap().unwrap();
        assert_eq!(link.target, "C:\\b\\tool.exe");
        assert_eq!(link.working_directory, "C:\\b");
        assert!(!moved.apply_once(&pc).unwrap().changed);
    }

    #[test]
    fn a_layout_that_was_edited_is_written_again() {
        let pc = FakePc::default().pc();
        let wanted = taskbar(&["MSEdge"]);
        wanted.apply_once(&pc).unwrap();
        let layout = pc.folders.taskbar.join(LAYOUT);
        pc.files.write(&layout, b"edited").unwrap();
        assert!(wanted.apply_once(&pc).unwrap().changed);
    }

    #[test]
    fn a_pinned_program_that_is_missing_changes_nothing() {
        let fake = FakePc::default();
        assert!(taskbar(&["C:\\gone.exe"]).apply_once(&fake.pc()).is_err());
        assert_eq!(*fake.world(), Default::default());
    }

    #[test]
    fn a_pin_waits_for_its_app_and_is_refused_without_it() {
        for (waits, comes) in [(3, true), (1000, false)] {
            let fake = FakePc::default();
            fake.world().unknown_apps.insert("App.1".into(), waits);
            let done = taskbar(&["MSEdge", "App.1"]).apply_once(&fake.pc());
            assert_eq!(done.is_ok(), comes, "{done:?}");
            assert_eq!(fake.world().files.is_empty(), !comes);
        }
        let done = taskbar(&["C:\\menu\\gone.lnk"]).apply_once(&FakePc::default().pc());
        assert!(
            done.unwrap_err()
                .to_string()
                .contains("gone.lnk isn't there")
        );
    }

    #[test]
    fn a_pinned_shortcut_needs_what_it_starts() {
        let link = "C:\\menu\\a.lnk";
        let apply = |target: &str| {
            let fake = FakePc::default();
            let pc = fake.pc();
            pc.files.write(Path::new("C:\\tool.exe"), b"").unwrap();
            let says = Link {
                target: target.into(),
                ..Link::default()
            };
            pc.files.write_link(Path::new(link), &says).unwrap();
            taskbar(&[link]).apply_once(&pc)
        };
        // The last ones start a folder, a Store app and what no variable of ours tells.
        for target in ["C:\\tool.exe", "C:\\menu", "", "%nix-win-none%\\x.exe"] {
            apply(target).unwrap();
        }
        for target in ["C:\\gone.exe", "%SystemRoot%\\nix-win-none.exe"] {
            let why = apply(target).unwrap_err().to_string();
            assert!(why.contains("a.lnk starts C:\\"), "{why}");
            assert!(why.contains("out of taskbar.pins"), "{why}");
        }
    }

    #[test]
    fn explorer_does_not_restart_for_a_layout_with_a_pin_that_is_gone() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        let wanted = taskbar(&["C:\\tool.exe", "App.1"]);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        set_policy(&pc);
        let try_it = |record: &mut Record<TaskbarState>| {
            let mut json = record.to_json().unwrap();
            let done = wanted.restart(&pc, &mut json);
            *record = json.typed().unwrap();
            done
        };
        pc.files.remove(Path::new("C:\\tool.exe")).unwrap();
        let why = try_it(&mut record).unwrap_err().to_string();
        assert!(why.contains("tool.exe isn't there"), "{why}");
        pc.files.write(Path::new("C:\\tool.exe"), b"").unwrap();
        fake.world().unknown_apps.insert("App.1".into(), 1000);
        let why = try_it(&mut record).unwrap_err().to_string();
        assert!(why.contains("App.1 isn't there"), "{why}");
        fake.world().unknown_apps.clear();
        let layout = pc.folders.taskbar.join(LAYOUT);
        let ours = pc.files.read(&layout).unwrap().unwrap();
        pc.files.write(&layout, b"an older one").unwrap();
        assert!(try_it(&mut record).unwrap().unwrap().contains("layout"));
        assert!(fake.calls().is_empty());
        pc.files.write(&layout, &ours).unwrap();
        assert!(wanted.restart_due(&record.applied));
        assert_eq!(try_it(&mut record).unwrap(), None);
        assert_eq!(pins_of(&pc).len(), 2);
    }

    #[test]
    fn links_go_back_whatever_the_case_of_their_names() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["msedge"], &pc);
        let wanted = taskbar(&["MSEdge", "Other"]);
        let policy = set_policy(&pc);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        let undone = undo_all(&wanted, &pc, policy, &mut record);
        assert_eq!(undone.changed_by_hand, None);
        assert_eq!(pins_of(&pc), ["msedge"]);
        let links: Vec<Contents> = wanted.read(&pc).unwrap().pinned.into_values().collect();
        assert_eq!(links, [Contents(b"msedge".to_vec())]);
        let again = wanted.record(&pc, Some(&record)).unwrap();
        let live = wanted.read(&pc).unwrap();
        assert_eq!(wanted.plan_undo(&live, &again), Undo::Nothing);
    }

    #[test]
    fn an_undo_is_done_only_with_the_very_links_of_before() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["MSEdge"], &pc);
        let wanted = taskbar(&["MSEdge", "Other"]);
        let before = contents(&wanted, &pc);
        let list = read_taskband(&pc).unwrap();
        let policy = set_policy(&pc);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        // The list and the names are as before, and the link is still the one of the layout.
        for value in read_taskband(&pc).unwrap() {
            let key = Key::parse(TASKBAND).unwrap();
            pc.registry.delete_value(&key, &value.name).unwrap();
        }
        for BandValue { name, value, .. } in &list {
            let key = Key::parse(TASKBAND).unwrap();
            pc.registry.set(&key, name, value).unwrap();
        }
        let other = pc.folders.pinned.join("TaskBar\\Other.lnk");
        pc.files.remove(&other).unwrap();
        assert_eq!(pins_of(&pc), ["MSEdge"]);
        assert_ne!(contents(&wanted, &pc), before);
        let undone = undo_all(&wanted, &pc, policy, &mut record);
        assert_eq!(undone.changed_by_hand, None);
        assert_eq!(contents(&wanted, &pc), before);
    }

    #[test]
    fn the_pins_from_before_can_be_read_back_from_their_copy() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        band(&pc, "", "a \"b\\", &(0..60).collect::<Vec<u8>>());
        let original = read_taskband(&pc).unwrap();
        let wanted = taskbar(&["MSEdge"]);
        let policy = set_policy(&pc);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        set_pins(&pc, &["MSEdge".into(), "Mine".into()]);
        assert!(
            undo_all(&wanted, &pc, policy, &mut record)
                .changed_by_hand
                .is_some()
        );
        let copy = wanted.pins_before(&pc, &record.to_json().unwrap());
        let copy = copy.unwrap().unwrap();
        let link = &copy[Path::new("User Pinned\\TaskBar\\Firefox.lnk")];
        assert_eq!(link, b"Firefox");
        let how = String::from_utf8(copy[Path::new("How to get these pins back.txt")].clone());
        assert!(how.unwrap().contains("reg import Taskband.reg"));
        let text = &copy[Path::new("Taskband.reg")];
        let name = "[\0-\0H\0K\0E\0Y\0_\0C\0U\0R\0R\0E\0N\0T\0_\0U\0S\0E\0R\0\\\0";
        assert!(String::from_utf8_lossy(text).contains(name));

        // Windows' own program reads it, into a key of the test's own.
        let temp = tempfile::tempdir().unwrap();
        let name = temp.path().file_name().unwrap().to_string_lossy();
        let key = format!("HKEY_CURRENT_USER\\Software\\nix-win-test-{}", &name[1..]);
        let file = temp.path().join("Taskband.reg");
        std::fs::write(&file, reg_file(&key, &original)).unwrap();
        let tools = crate::tools::Tools::default();
        let run = |args: &[&str]| {
            let done = tools.run("reg.exe", args).unwrap();
            crate::tools::succeeded(&done, "reg").unwrap();
        };
        run(&["import", &file.display().to_string()]);
        use crate::Registry;
        let registry = crate::LiveRegistry::new();
        let root = Key::parse(&key.replacen("HKEY_CURRENT_USER", "HKCU", 1)).unwrap();
        let read = original.iter().map(|value| {
            let at = match value.key.as_str() {
                "" => root.clone(),
                below => root.below(below),
            };
            registry.get(&at, &value.name).unwrap()
        });
        let read: Vec<Option<RawValue>> = read.collect();
        run(&["delete", &key, "/f"]);
        let all: Vec<_> = original
            .into_iter()
            .map(|value| Some(value.value))
            .collect();
        assert_eq!(read, all);
    }

    fn on_taskbar_with(pins: &[&str], pc: &Pc) {
        let pins: Vec<String> = pins.iter().map(|pin| pin.to_string()).collect();
        pc.files.write(Path::new("C:\\tool.exe"), b"").unwrap();
        set_pins(pc, &pins);
        band(pc, "\\AuxilliaryPins", "MailPin", &[1]);
    }

    // What the user sees, and what nix-win keeps for itself.
    fn contents(wanted: &Taskbar, pc: &Pc) -> (Vec<String>, FileMap, FileMap) {
        let live = wanted.read(pc).unwrap();
        (pins_of(pc), live.pinned, live.files)
    }

    #[test]
    fn pins_that_the_user_added_between_switches_survive_an_undo() {
        for shown in [false, true] {
            let fake = FakePc::default();
            let pc = Pinning::on(&fake);
            on_taskbar_with(&["Firefox"], &pc);
            let mut policy = set_policy(&pc);
            let wanted = taskbar(&["MSEdge"]);
            let mut record = wanted.record(&pc, None).unwrap();
            wanted.apply(&pc, &mut record).unwrap();
            if shown {
                assert_eq!(restart(&wanted, &pc, &mut record), None);
            }
            let pins = [pins_of(&pc), vec!["Mine".into()]].concat();
            set_pins(&pc, &pins);
            let mut record = wanted.record(&pc, Some(&record)).unwrap();
            assert!(!wanted.apply(&pc, &mut record).unwrap().changed);
            for (value, record) in policy.iter_mut().rev() {
                value.undo(&pc, record).unwrap();
            }
            let undone = wanted.undo(&pc, &mut record).unwrap();
            assert_eq!(pins_of(&pc), pins);
            assert_eq!(undone.changed_by_hand.is_some(), shown);
        }
    }

    #[test]
    fn pins_of_the_user_are_named_also_with_a_layout_that_someone_edited_to_what_is_wanted() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        set_policy(&pc);
        let first = taskbar(&["MSEdge"]);
        let mut record = first.record(&pc, None).unwrap();
        first.apply(&pc, &mut record).unwrap();
        assert_eq!(restart(&first, &pc, &mut record), None);
        let pins = [pins_of(&pc), vec!["Mine".into()]].concat();
        set_pins(&pc, &pins);
        let next = taskbar(&["MSEdge", "Other"]);
        let root = &pc.folders.taskbar;
        let layout = next.render(root);
        pc.files
            .write(&root.join(LAYOUT), layout.as_bytes())
            .unwrap();
        let mut record = next.record(&pc, Some(&record)).unwrap();
        assert!(!next.apply(&pc, &mut record).unwrap().changed);
        let undone = next.undo(&pc, &mut record).unwrap();
        assert_eq!(pins_of(&pc), pins);
        assert!(undone.changed_by_hand.is_some());
    }

    #[test]
    fn pins_that_explorer_reads_after_a_wait_go_back() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        let wanted = taskbar(&["MSEdge", "C:\\tool.exe"]);
        let before = contents(&wanted, &pc);
        let mut policy = set_policy(&pc);
        let mut record = wanted.record(&pc, None).unwrap();
        assert!(wanted.apply(&pc, &mut record).unwrap().restart_explorer);
        fake.world().shell.folder_windows = 1;
        let waits = restart(&wanted, &pc, &mut record);
        assert!(waits.unwrap().contains("File Explorer window"));

        let mut record = wanted.record(&pc, Some(&record)).unwrap();
        let again = wanted.apply(&pc, &mut record).unwrap();
        assert!(again.restart_explorer && !again.changed);
        fake.world().shell.folder_windows = 0;
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        assert!(!wanted.apply(&pc, &mut record).unwrap().restart_explorer);
        assert_eq!(pins_of(&pc).len(), 2);
        for (value, record) in policy.iter_mut().rev() {
            value.undo(&pc, record).unwrap();
        }
        assert!(wanted.undo(&pc, &mut record).unwrap().changed);
        assert_eq!(contents(&wanted, &pc), before);
    }

    #[test]
    fn pins_that_a_sign_in_read_unseen_stay_and_are_reported() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        let policy = set_policy(&pc);
        let wanted = taskbar(&["MSEdge"]);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        fake.world().shell.folder_windows = 1;
        assert!(restart(&wanted, &pc, &mut record).is_some());
        restart_unseen(&pc);
        fake.world().shell.folder_windows = 0;
        for (value, mut record) in policy {
            value.undo(&pc, &mut record).unwrap();
        }
        let undone = wanted.undo(&pc, &mut record).unwrap();
        assert!(undone.changed_by_hand.is_some() && !undone.changed);
        assert_eq!(pins_of(&pc), ["MSEdge"]);
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Restarting {
        Fails(Fault),
        EndsBeforeItsRecordIsSaved,
        IsNeverCalled,
        WaitsForThePolicy,
    }

    fn try_restart(
        how: Restarting,
        wanted: &Taskbar,
        pc: &Pc,
        fault: &NextFault,
        record: &mut Record<TaskbarState>,
    ) {
        match how {
            Restarting::Fails(which) => {
                *fault.lock().unwrap() = Some(which);
                let mut json = record.to_json().unwrap();
                wanted.restart(pc, &mut json).unwrap_err();
                *record = json.typed().unwrap();
            }
            Restarting::EndsBeforeItsRecordIsSaved => {
                restart(wanted, pc, &mut record.clone());
            }
            Restarting::IsNeverCalled => {}
            Restarting::WaitsForThePolicy => {
                assert!(restart(wanted, pc, record).unwrap().contains("policy"));
            }
        }
    }

    #[test]
    fn a_restart_that_did_not_finish_stays_due_and_loses_no_pins() {
        use Restarting::*;
        for (how, sign_in, comes_back) in [
            (Fails(Fault::ExitFails), false, true),
            (Fails(Fault::ExitFails), true, false),
            (Fails(Fault::StartFailsAfterPinning), false, false),
            (EndsBeforeItsRecordIsSaved, false, false),
            (EndsBeforeItsRecordIsSaved, true, false),
            (IsNeverCalled, false, true),
            (IsNeverCalled, true, false),
            (WaitsForThePolicy, false, true),
            (WaitsForThePolicy, true, true),
        ] {
            for switches_again in [true, false] {
                let case = format!("{how:?}, sign-in {sign_in}, again {switches_again}");
                let fake = FakePc::default();
                let (pc, fault) = Pinning::with_faults(&fake);
                on_taskbar_with(&["Firefox", "Notes"], &pc);
                let wanted = taskbar(&["MSEdge"]);
                let before = contents(&wanted, &pc);
                let mut policy = Vec::new();
                if how != WaitsForThePolicy {
                    policy = set_policy(&pc);
                }
                let mut record = wanted.record(&pc, None).unwrap();
                assert!(wanted.apply(&pc, &mut record).unwrap().restart_explorer);
                try_restart(how, &wanted, &pc, &fault, &mut record);
                if sign_in {
                    restart_unseen(&pc);
                }
                if switches_again {
                    record = wanted.record(&pc, Some(&record)).unwrap();
                    let again = wanted.apply(&pc, &mut record).unwrap();
                    assert!(again.restart_explorer && !again.changed, "{case}");
                    if policy.is_empty() {
                        policy = set_policy(&pc);
                    }
                    assert_eq!(restart(&wanted, &pc, &mut record), None, "{case}");
                    assert_eq!(pins_of(&pc), ["MSEdge"], "{case}");
                    let done = wanted.apply(&pc, &mut record).unwrap();
                    assert!(!done.restart_explorer, "{case}");
                }
                for (value, record) in policy.iter_mut().rev() {
                    value.undo(&pc, record).unwrap();
                }
                let pins = pins_of(&pc);
                let undone = wanted.undo(&pc, &mut record).unwrap();
                assert_eq!(undone.changed_by_hand.is_none(), comes_back, "{case}");
                match comes_back {
                    true => assert_eq!(contents(&wanted, &pc), before, "{case}"),
                    false => assert_eq!(pins_of(&pc), pins, "{case}"),
                }
            }
        }
    }

    fn undo_all(
        wanted: &Taskbar,
        pc: &Pc,
        policy: Vec<(RegistryValue, Record<ValueState>)>,
        record: &mut Record<TaskbarState>,
    ) -> Outcome {
        for (value, mut record) in policy.into_iter().rev() {
            value.undo(pc, &mut record).unwrap();
        }
        wanted.undo(pc, record).unwrap()
    }

    // Such as while the administrator's prompt is open.
    #[test]
    fn a_pin_that_the_user_adds_before_the_restart_comes_back() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        set_pins(&pc, &["Firefox".into()]);
        let policy = set_policy(&pc);
        let wanted = taskbar(&["MSEdge"]);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        set_pins(&pc, &["Firefox".into(), "Mine".into()]);
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        assert_eq!(pins_of(&pc), ["MSEdge"]);
        let undone = undo_all(&wanted, &pc, policy, &mut record);
        assert_eq!(undone.changed_by_hand, None);
        assert_eq!(pins_of(&pc), ["Firefox", "Mine"]);
    }

    // The user kept their pins once, and so the file stayed too.
    #[test]
    fn a_layout_that_was_left_unread_still_counts_as_unread() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        set_pins(&pc, &["Firefox".into()]);
        let wanted = taskbar(&["MSEdge"]);
        wanted
            .apply(&pc, &mut wanted.record(&pc, None).unwrap())
            .unwrap();
        let mut record = wanted.record(&pc, None).unwrap();
        let policy = set_policy(&pc);
        assert!(wanted.apply(&pc, &mut record).unwrap().restart_explorer);
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        assert_eq!(pins_of(&pc), ["MSEdge"]);
        assert!(undo_all(&wanted, &pc, policy, &mut record).changed);
        assert_eq!(pins_of(&pc), ["Firefox"]);
    }

    #[test]
    fn a_layout_that_was_left_unread_goes_only_after_the_policy() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        set_pins(&pc, &["Firefox".into()]);
        let wanted = taskbar(&["MSEdge"]);
        wanted
            .apply(&pc, &mut wanted.record(&pc, None).unwrap())
            .unwrap();
        let mut record = wanted.record(&pc, None).unwrap();
        set_policy(&pc);
        wanted.apply(&pc, &mut record).unwrap();
        let undone = wanted.undo(&pc, &mut record).unwrap();
        assert!(undone.pending.is_some_and(|why| why.contains("policy")));
    }

    #[test]
    fn pins_that_explorer_makes_late_go_back() {
        for late in [1, 2, 3, 4, 5, 10, 20] {
            let fake = FakePc::default();
            let (pc, fault) = Pinning::with_faults(&fake);
            on_taskbar_with(&["Firefox"], &pc);
            let wanted = taskbar(&["MSEdge"]);
            let before = contents(&wanted, &pc);
            let policy = set_policy(&pc);
            let mut record = wanted.record(&pc, None).unwrap();
            wanted.apply(&pc, &mut record).unwrap();
            *fault.lock().unwrap() = Some(Fault::ReadsAfter(late));
            assert_eq!(restart(&wanted, &pc, &mut record), None);
            assert_eq!(pins_of(&pc), ["MSEdge"], "{late}");
            assert!(!wanted.apply(&pc, &mut record).unwrap().restart_explorer);
            assert!(undo_all(&wanted, &pc, policy, &mut record).changed);
            assert_eq!(contents(&wanted, &pc), before, "{late}");
        }
    }

    #[test]
    fn a_layout_that_explorer_may_not_have_read_stays_due() {
        use Fault::*;
        for (which, reads_later) in [
            (ReadsAfter(NEVER), false),
            (ReadsAfter(NEVER), true),
            (TellsNoTime, false),
            (NeverQuiet, false),
        ] {
            for (first_layout, switches_again) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let case =
                    format!("{which:?}, {reads_later}, {first_layout}, again {switches_again}");
                let fake = FakePc::default();
                let (pc, fault) = Pinning::with_faults(&fake);
                on_taskbar_with(&["Firefox"], &pc);
                let mut wanted = taskbar(&["MSEdge"]);
                let before = contents(&wanted, &pc);
                let policy = set_policy(&pc);
                let mut record = wanted.record(&pc, None).unwrap();
                if first_layout {
                    wanted.apply(&pc, &mut record).unwrap();
                    assert_eq!(restart(&wanted, &pc, &mut record), None);
                    wanted = taskbar(&["Other"]);
                    record = wanted.record(&pc, Some(&record)).unwrap();
                }
                wanted.apply(&pc, &mut record).unwrap();
                let pins = pins_of(&pc);
                *fault.lock().unwrap() = Some(which);
                let waits = restart(&wanted, &pc, &mut record);
                assert!(waits.is_some_and(|why| why.contains("layout")), "{case}");
                if reads_later {
                    (0..NEVER).for_each(|_| pc.explorer.wait());
                }
                let read = which != ReadsAfter(NEVER) || reads_later;
                assert_eq!(pins_of(&pc) != pins, read, "{case}");
                record = wanted.record(&pc, Some(&record)).unwrap();
                let again = wanted.apply(&pc, &mut record).unwrap();
                assert!(again.restart_explorer && !again.changed, "{case}");
                if switches_again {
                    assert_eq!(restart(&wanted, &pc, &mut record), None, "{case}");
                    assert!(!wanted.apply(&pc, &mut record).unwrap().restart_explorer);
                }
                let pins = pins_of(&pc);
                let undone = undo_all(&wanted, &pc, policy, &mut record);
                assert_eq!(undone.changed_by_hand.is_some(), read, "{case}");
                match read {
                    true => assert_eq!(pins_of(&pc), pins, "{case}"),
                    false => assert_eq!(contents(&wanted, &pc), before, "{case}"),
                }
            }
        }
    }

    #[test]
    fn pins_from_an_explorer_that_was_slow_are_not_taken_for_the_users() {
        for restarts in [false, true] {
            let fake = FakePc::default();
            let (pc, fault) = Pinning::with_faults(&fake);
            on_taskbar_with(&["Firefox"], &pc);
            let (first, second) = (taskbar(&["MSEdge"]), taskbar(&["Other"]));
            let policy = set_policy(&pc);
            let mut record = first.record(&pc, None).unwrap();
            first.apply(&pc, &mut record).unwrap();
            *fault.lock().unwrap() = Some(Fault::ReadsAfter(NEVER));
            assert!(restart(&first, &pc, &mut record).is_some());
            undo_all(&first, &pc, policy, &mut record);

            let policy = set_policy(&pc);
            let mut record = second.record(&pc, None).unwrap();
            second.apply(&pc, &mut record).unwrap();
            (0..NEVER).for_each(|_| pc.explorer.wait());
            assert_eq!(pins_of(&pc), ["Other"]);
            if restarts {
                assert_eq!(restart(&second, &pc, &mut record), None);
            }
            let undone = undo_all(&second, &pc, policy, &mut record);
            assert!(undone.changed_by_hand.is_some(), "restarts: {restarts}");
        }
    }

    #[test]
    fn a_layout_with_the_time_of_the_one_before_does_not_look_read() {
        for reads in [true, false] {
            let fake = FakePc::default();
            let (pc, fault) = Pinning::with_faults(&fake);
            on_taskbar_with(&["Firefox"], &pc);
            let path = pc.folders.taskbar.join(LAYOUT);
            set_policy(&pc);
            let (first, second) = (taskbar(&["MSEdge"]), taskbar(&["Other"]));
            let mut record = first.record(&pc, None).unwrap();
            first.apply(&pc, &mut record).unwrap();
            assert_eq!(restart(&first, &pc, &mut record), None);
            let time = pc.files.written_at(&path).unwrap().unwrap();
            let mut record = second.record(&pc, Some(&record)).unwrap();
            second.apply(&pc, &mut record).unwrap();
            fake.set_written_at(&path, time);
            if !reads {
                *fault.lock().unwrap() = Some(Fault::ReadsAfter(NEVER));
            }
            let waits = restart(&second, &pc, &mut record);
            assert_eq!(waits.is_none(), reads);
            assert_eq!(pins_of(&pc), [if reads { "Other" } else { "MSEdge" }]);
            let again = second.apply(&pc, &mut record).unwrap();
            assert_eq!(again.restart_explorer, !reads);
        }
    }

    #[test]
    fn a_restart_that_fails_after_a_change_of_the_config_keeps_the_first_pins() {
        let fake = FakePc::default();
        let (pc, fault) = Pinning::with_faults(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        let mut policy = set_policy(&pc);
        let wanted = taskbar(&["MSEdge"]);
        let before = contents(&wanted, &pc);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        let other = taskbar(&["Other"]);
        let mut record = other.record(&pc, Some(&record)).unwrap();
        other.apply(&pc, &mut record).unwrap();
        let fails = Restarting::Fails(Fault::ExitFails);
        try_restart(fails, &other, &pc, &fault, &mut record);
        let mut record = other.record(&pc, Some(&record)).unwrap();
        assert!(other.apply(&pc, &mut record).unwrap().restart_explorer);
        assert_eq!(restart(&other, &pc, &mut record), None);
        assert_eq!(pins_of(&pc), ["Other"]);
        for (value, record) in policy.iter_mut().rev() {
            value.undo(&pc, record).unwrap();
        }
        assert!(other.undo(&pc, &mut record).unwrap().changed);
        assert_eq!(contents(&other, &pc), before);
    }

    #[test]
    fn pins_that_nobody_can_tell_apart_stay_so_when_the_config_changes() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        let policy = set_policy(&pc);
        let mut record = None;
        for pins in ["MSEdge", "Other", "Third"] {
            let wanted = taskbar(&[pins]);
            let mut now = wanted.record(&pc, record.as_ref()).unwrap();
            assert!(wanted.apply(&pc, &mut now).unwrap().restart_explorer);
            match pins {
                "MSEdge" => restart_unseen(&pc),
                _ => assert_eq!(restart(&wanted, &pc, &mut now), None),
            }
            record = Some(now);
        }
        for (value, mut record) in policy {
            value.undo(&pc, &mut record).unwrap();
        }
        let undone = taskbar(&["Third"]).undo(&pc, &mut record.unwrap());
        assert!(undone.unwrap().changed_by_hand.is_some());
    }

    #[test]
    fn a_pin_that_went_with_a_restart_is_reported() {
        let fake = FakePc::default();
        let pc = Pinning::on(&fake);
        on_taskbar_with(&["Firefox"], &pc);
        let wanted = taskbar(&["Firefox"]);
        let mut record = wanted.record(&pc, None).unwrap();
        wanted.apply(&pc, &mut record).unwrap();
        restart_unseen(&pc);
        set_pins(&pc, &["Firefox".into(), "Mine".into()]);
        let policy = set_policy(&pc);
        assert_eq!(restart(&wanted, &pc, &mut record), None);
        assert_eq!(pins_of(&pc), ["Firefox"]);
        for (value, mut record) in policy {
            value.undo(&pc, &mut record).unwrap();
        }
        let undone = wanted.undo(&pc, &mut record).unwrap();
        assert!(undone.changed_by_hand.is_some());
    }

    #[test]
    fn an_apply_that_ended_without_a_record_still_asks_for_the_restart() {
        for sign_in in [false, true] {
            let fake = FakePc::default();
            let pc = Pinning::on(&fake);
            on_taskbar_with(&["Firefox"], &pc);
            let policy = set_policy(&pc);
            let wanted = taskbar(&["MSEdge"]);
            let mut saved = wanted.record(&pc, None).unwrap();
            wanted.open(&pc, &mut saved);
            wanted.apply(&pc, &mut saved.clone()).unwrap();
            if sign_in {
                restart_unseen(&pc);
            }
            wanted.settle(&wanted.read(&pc).unwrap(), &mut saved);
            let mut record = wanted.record(&pc, Some(&saved)).unwrap();
            assert!(wanted.apply(&pc, &mut record).unwrap().restart_explorer);
            assert_eq!(restart(&wanted, &pc, &mut record), None);
            for (value, mut record) in policy {
                value.undo(&pc, &mut record).unwrap();
            }
            let undone = wanted.undo(&pc, &mut record).unwrap();
            assert_eq!(undone.changed_by_hand.is_some(), sign_in);
            let left = if sign_in { "MSEdge" } else { "Firefox" };
            assert_eq!(pins_of(&pc), [left]);
        }
    }

    #[test]
    fn an_undo_of_the_taskbar_that_was_interrupted_finishes_when_it_runs_again() {
        for (for_good, saved, sign_in) in [
            (false, true, false),
            (true, true, false),
            (true, false, false),
            (true, false, true),
        ] {
            for writes in 0.. {
                let fake = FakePc::default();
                let pc = Pinning::on(&fake);
                on_taskbar_with(&["Firefox", "MSEdge"], &pc);
                let wanted = taskbar(&["MSEdge", "Other", "C:\\tool.exe"]);
                let before = contents(&wanted, &pc);
                let policy = set_policy(&pc);
                let mut record = wanted.record(&pc, None).unwrap();
                wanted.apply(&pc, &mut record).unwrap();
                assert_eq!(restart(&wanted, &pc, &mut record), None);
                for (value, mut record) in policy {
                    value.undo(&pc, &mut record).unwrap();
                }
                let earlier = record.clone();
                fake.refuse_after(writes, for_good);
                let first = wanted.undo(&pc, &mut record);
                if !fake.refuse_none() {
                    first.unwrap();
                    assert!(writes > 6);
                    break;
                }
                if !saved {
                    record = earlier;
                }
                // The user starts Explorer, which drops the pins that have no link.
                if sign_in {
                    restart_unseen(&pc);
                }
                let again = wanted.undo(&pc, &mut record).unwrap();
                assert_eq!(again.changed_by_hand, None, "after {writes} writes");
                assert_eq!(contents(&wanted, &pc), before, "after {writes} writes");
            }
        }
    }

    #[test]
    fn undoing_the_taskbar_never_loses_a_pin_of_the_user() {
        for seed in 0..1000 {
            let random = &mut Random::new(seed);
            let edits = seed % 4 != 0;
            let fake = FakePc::default();
            let (pc, fault) = Pinning::with_faults(&fake);
            on_taskbar_with(&["Firefox", "Notes"], &pc);
            let mut wanted = taskbar(&[]);
            let mut before = contents(&wanted, &pc);
            let mut last: Option<Record<TaskbarState>> = None;
            let (mut policy, mut shown, mut edited) = (Vec::new(), false, false);
            // A restart that hasn't finished, and an Explorer whose pins no record tells.
            let (mut due, mut unseen) = (false, false);
            let mut recorded = Vec::new();
            let mut steps = Vec::new();
            for _ in 0..2 + random.below(8) {
                match random.below(5) {
                    0 if edits => {
                        let mut pins = pins_of(&pc);
                        match random.below(3) {
                            0 if !pins.is_empty() => {
                                pins.remove(random.below(pins.len()));
                            }
                            1 => pins.reverse(),
                            _ => pins.push(format!("Mine{}", steps.len())),
                        }
                        edited |= last.is_some() && pins != pins_of(&pc);
                        set_pins(&pc, &pins);
                        steps.push(format!("user: {pins:?}"));
                        if !shown {
                            (before.0, before.1, _) = contents(&wanted, &pc);
                        }
                    }
                    1 => {
                        let Some(mut record) = last.take() else {
                            continue;
                        };
                        for (value, mut record) in std::mem::take(&mut policy) {
                            RegistryValue::undo(&value, &pc, &mut record).unwrap();
                        }
                        let pins = pins_of(&pc);
                        let undone = wanted.undo(&pc, &mut record).unwrap();
                        steps.push(format!("undo: {:?}, {undone:?}", pins_of(&pc)));
                        let after = contents(&wanted, &pc);
                        let reported = undone.changed_by_hand.is_some();
                        let ours = |pin: &String| {
                            !pin.starts_with("Mine")
                                && !before.0.contains(pin)
                                && !recorded.contains(pin)
                        };
                        let ours_stay = after.0.iter().any(ours);
                        assert!(reported || !ours_stay, "seed {seed}: {steps:#?}");
                        if !(edited || unseen && reported) {
                            assert_eq!(after, before, "seed {seed}: {steps:#?}");
                        } else if pins_of(&pc) != pins {
                            assert_eq!(after, before, "seed {seed}: {steps:#?}");
                            let lost = pins
                                .iter()
                                .any(|pin| pin.starts_with("Mine") && !pins_of(&pc).contains(pin));
                            assert!(!lost, "seed {seed}: {steps:#?}");
                        }
                        (before, shown, edited) = (after, false, false);
                        (due, unseen) = (false, false);
                        // What stays is the layout that Explorer has read already.
                        if undone.changed_by_hand.is_some() {
                            break;
                        }
                    }
                    2 => {
                        let band = read_taskband(&pc).unwrap();
                        match random.chance() {
                            true => restart_unseen(&pc),
                            // An Explorer that was slow may read it now.
                            false => (0..NEVER).for_each(|_| pc.explorer.wait()),
                        }
                        unseen |= due;
                        shown |= band != read_taskband(&pc).unwrap();
                        steps.push(format!("sign-in or wait: {:?}", pins_of(&pc)));
                    }
                    _ => {
                        if policy.is_empty() && random.below(4) > 0 {
                            policy = set_policy(&pc);
                        }
                        let mut pins = vec!["MSEdge", "Notes", "C:\\tool.exe"];
                        pins.retain(|_| random.chance());
                        wanted = taskbar(&pins);
                        if last.is_none() {
                            recorded = pins_of(&pc);
                        }
                        let mut record = wanted.record(&pc, last.as_ref()).unwrap();
                        let done = wanted.apply(&pc, &mut record).unwrap();
                        assert!(done.restart_explorer || !due, "seed {seed}: {steps:#?}");
                        due |= done.restart_explorer;
                        let windows = random.below(3) / 2;
                        fake.world().shell.folder_windows = windows as u32;
                        let how = random.below(14);
                        if due && how > 0 {
                            let (first, band) = (!shown, read_taskband(&pc).unwrap());
                            *fault.lock().unwrap() = match how {
                                1 => Some(Fault::ExitFails),
                                2 => Some(Fault::StartFailsAfterPinning),
                                10 => Some(Fault::ReadsAfter(1 + random.below(20))),
                                11 => Some(Fault::ReadsAfter(NEVER)),
                                12 => Some(Fault::TellsNoTime),
                                13 => Some(Fault::NeverQuiet),
                                _ => None,
                            };
                            let process = fake.world().shell.taskbar_process;
                            let mut json = record.to_json().unwrap();
                            let restarted = wanted.restart(&pc, &mut json);
                            *fault.lock().unwrap() = None;
                            if how != 3 {
                                record = json.typed().unwrap();
                            }
                            due = how == 3 || !matches!(restarted, Ok(None));
                            unseen |= due && fake.world().shell.taskbar_process != process;
                            shown |= band != read_taskband(&pc).unwrap();
                            // Those edits came before the first pins of nix-win.
                            edited &= !(first && shown);
                        }
                        fake.world().shell.folder_windows = 0;
                        steps.push(format!("pin {pins:?}, restart {how}: {:?}", pins_of(&pc)));
                        last = Some(record);
                    }
                }
            }
        }
    }

    #[test]
    fn a_pinned_program_whose_name_changes_its_case_stays_pinned() {
        let temp = tempfile::tempdir().unwrap();
        let mut pc = FakePc::default().pc();
        pc.files = Box::new(crate::files::LiveFiles);
        pc.folders.taskbar = temp.path().join("taskbar");
        pc.folders.pinned = temp.path().join("pinned");
        let program = temp.path().join("Tool.exe");
        std::fs::write(&program, "").unwrap();
        let mut last = None;
        for name in ["Tool.exe", "tool.exe", "TOOL.exe"] {
            let wanted = taskbar(&[&temp.path().join(name).display().to_string()]);
            let mut record = wanted.record(&pc, last.as_ref()).unwrap();
            assert!(wanted.apply(&pc, &mut record).unwrap().changed);
            let live = wanted.read(&pc).unwrap();
            assert_eq!(live.programs.len(), 1, "{name}");
            assert_eq!(wanted.compare(&live), Comparison::Same, "{name}");
            last = Some(record);
        }
        let wanted = taskbar(&[&program.display().to_string()]);
        wanted.undo(&pc, &mut last.unwrap()).unwrap();
        assert!(!pc.folders.taskbar.exists());
    }
}

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::w;

use crate::Pc;
use crate::record::Record;
use crate::registry::{Data, Key, RawValue, Registry, ValueState, shown, wide_bytes};
use crate::setting::{Comparison, Kind, Outcome, Undo, registry_place};

pub(crate) const MACHINE: &str =
    "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";

const SEPARATOR: u16 = b';' as u16;

pub trait Announcer: Send + Sync {
    /// Tell running programs that variables changed, so that new terminals get them.
    fn environment_changed(&self);
}

/// Tells every window of this session.
pub struct LiveAnnouncer;

impl Announcer for LiveAnnouncer {
    fn environment_changed(&self) {
        // SAFETY: the string is static, and a window that hangs is skipped after a second.
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(w!("Environment").0 as isize),
                SMTO_ABORTIFHUNG,
                1000,
                None,
            );
        }
    }
}

fn done() -> Outcome {
    Outcome {
        environment_changed: true,
        ..Outcome::changed()
    }
}

/// A variable for every user of the PC. A value that names another, like `%SystemRoot%\x`, is
/// written so that Windows fills it in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineVariable {
    pub name: String,
    pub value: String,
}

impl MachineVariable {
    fn wanted(&self) -> Option<RawValue> {
        Data::text(&self.value).to_raw()
    }
}

impl Kind for MachineVariable {
    type State = ValueState;

    fn target(&self) -> String {
        format!("machine variable {}", self.name)
    }

    fn places(&self) -> Vec<String> {
        vec![registry_place(MACHINE, &self.name)]
    }

    fn validate(&self) -> Result<()> {
        if self.name.is_empty() || self.name.contains(|c: char| c == '=' || c.is_control()) {
            bail!("not the name of a variable: {:?}", self.name);
        }
        if self.name.eq_ignore_ascii_case("path") {
            bail!("the machine Path is changed by the entry, not as a variable");
        }
        if self.value.contains('\0') {
            bail!("the variable {} can't hold a NUL", self.name);
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn read(&self, pc: &Pc) -> Result<ValueState> {
        ValueState::read(&*pc.registry, &Key::parse(MACHINE)?, &self.name)
    }

    fn check_state(&self, recorded: &ValueState) -> Result<()> {
        recorded.check(&Key::parse(MACHINE)?)
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        pc.registry.check_write(&Key::parse(MACHINE)?)
    }

    fn merge(
        &self,
        record: &Record<ValueState>,
        before: &ValueState,
        after: &ValueState,
    ) -> (ValueState, ValueState) {
        record.merged_placed(before, after)
    }

    fn compare(&self, live: &ValueState) -> Comparison {
        let wanted = self.wanted();
        if live.is(wanted.as_ref()) {
            return Comparison::Same;
        }
        Comparison::Differs(format!(
            "machine variable {}: {} -> {}",
            self.name,
            shown(live.value.as_ref()),
            shown(wanted.as_ref())
        ))
    }

    fn write(&self, pc: &Pc, _: &ValueState) -> Result<Outcome> {
        if let Some(wanted) = self.wanted() {
            pc.registry
                .set(&Key::parse(MACHINE)?, &self.name, &wanted)?;
        }
        Ok(done())
    }

    fn has_more_than_folders(&self, record: &Record<ValueState>) -> bool {
        ValueState::is_ours(record)
    }

    fn plan_undo(&self, live: &ValueState, record: &Record<ValueState>) -> Undo {
        live.plan_undo(record)
    }

    fn put_back(&self, pc: &Pc, _: &ValueState, record: &Record<ValueState>) -> Result<Outcome> {
        let original = &record.original;
        original.put_back(&*pc.registry, &Key::parse(MACHINE)?, &self.name)?;
        Ok(done())
    }
}

/// A folder at the end of the machine Path. The entries that were there stay, in their order and
/// to the letter. A `;` at the end of the Path is no entry: the new one goes right after it, and
/// undoing leaves the `;` as it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachinePathEntry {
    pub entry: String,
}

/// What undoing needs to know. The rest of the Path isn't recorded, because other programs may
/// change it in between.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PathState {
    /// The entries of the Path that name the folder, as they are written there.
    pub entries: Vec<String>,
    /// Whether the PC has no machine Path at all.
    pub no_path: bool,
    /// Whether the Path ends in a `;`.
    pub ends_open: bool,
}

// How Windows sees an entry: case, the kind of slash and one at the end don't matter.
fn folded(entry: &str) -> String {
    entry
        .trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

// Entries are UTF-16 as found, so that text which isn't valid Unicode survives.
fn split(path: &[u16]) -> Vec<Vec<u16>> {
    path.split(|unit| *unit == SEPARATOR)
        .map(<[u16]>::to_vec)
        .collect()
}

fn with_entry(path: &[u16], entry: &[u16]) -> Vec<u16> {
    let mut entries = split(path);
    if entries.last().is_some_and(Vec::is_empty) {
        entries.pop();
    }
    entries.push(entry.to_vec());
    entries.join(&SEPARATOR)
}

fn without_entry(path: &[u16], entry: &str, ends_open: bool) -> Vec<u16> {
    let mut entries = split(path);
    let ours = |found: &Vec<u16>| String::from_utf16_lossy(found) == entry;
    let Some(at) = entries.iter().rposition(ours) else {
        return path.to_vec();
    };
    if ends_open && at + 1 == entries.len() {
        entries[at].clear();
    } else {
        entries.remove(at);
    }
    entries.join(&SEPARATOR)
}

impl MachinePathEntry {
    fn units(&self) -> Vec<u16> {
        self.entry.encode_utf16().collect()
    }

    fn names(&self, entry: &str) -> bool {
        folded(entry) == folded(&self.entry)
    }

    // The type and text of the Path with the entry added.
    fn added(&self, pc: &Pc) -> Result<(u32, Vec<u16>)> {
        // What Windows allows for one variable. A longer Path would leave programs without any.
        const LONGEST: usize = 32_766;
        let path = read_path(&*pc.registry)?;
        let expands = Data::ExpandString(String::new())
            .to_raw()
            .map(|raw| raw.kind);
        let kind = path.as_ref().map(|path| path.kind).or(expands);
        if self.entry.contains('%') && kind != expands {
            bail!(
                "{} names a variable, and the machine Path is of a type that doesn't fill them in",
                self.entry
            );
        }
        let old = path.map(|path| path.units()).unwrap_or_default();
        let new = with_entry(&old, &self.units());
        if new.len() > LONGEST {
            bail!("the machine Path is full; {} doesn't fit", self.entry);
        }
        Ok((kind.unwrap_or_default(), new))
    }
}

fn read_path(registry: &dyn Registry) -> Result<Option<RawValue>> {
    let path = registry.get(&Key::parse(MACHINE)?, "Path")?;
    if let Some(path) = path.as_ref().filter(|path| !path.is_text()) {
        bail!("the machine Path isn't text ({path}); left alone");
    }
    Ok(path)
}

impl Kind for MachinePathEntry {
    type State = PathState;

    fn target(&self) -> String {
        format!("machine Path entry {}", self.entry)
    }

    fn key(&self) -> String {
        format!("machine path entry {}", folded(&self.entry))
    }

    fn validate(&self) -> Result<()> {
        let bad = |c: char| c.is_control() || matches!(c, ';' | '"');
        if self.entry.trim().is_empty() || self.entry.contains(bad) {
            bail!("not a folder for the Path: {:?}", self.entry);
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn read(&self, pc: &Pc) -> Result<PathState> {
        let path = read_path(&*pc.registry)?;
        let entries = split(&path.as_ref().map(RawValue::units).unwrap_or_default());
        Ok(PathState {
            no_path: path.is_none(),
            ends_open: entries.last().is_some_and(Vec::is_empty),
            entries: entries
                .iter()
                .map(|entry| String::from_utf16_lossy(entry))
                .filter(|entry| self.names(entry))
                .collect(),
        })
    }

    fn check_state(&self, recorded: &PathState) -> Result<()> {
        match recorded.entries.iter().find(|entry| !self.names(entry)) {
            Some(other) => bail!("{other} isn't {}", self.entry),
            None => Ok(()),
        }
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        pc.registry.check_write(&Key::parse(MACHINE)?)?;
        self.added(pc).map(drop)
    }

    fn check_put_back(&self, pc: &Pc, _: &PathState) -> Result<()> {
        pc.registry.check_write(&Key::parse(MACHINE)?)
    }

    fn merge(
        &self,
        record: &Record<PathState>,
        before: &PathState,
        after: &PathState,
    ) -> (PathState, PathState) {
        let same = |a: &PathState, b: &PathState| a.entries == b.entries;
        if before == after && same(before, &record.original) {
            // Nothing of ours is there, so the rest of the Path is as others left it.
            return (before.clone(), after.clone());
        }
        record.merged_by(before, after, same)
    }

    fn compare(&self, live: &PathState) -> Comparison {
        if !live.entries.is_empty() {
            return Comparison::Same;
        }
        Comparison::Differs(format!("add {} to the machine Path", self.entry))
    }

    fn write(&self, pc: &Pc, _: &PathState) -> Result<Outcome> {
        let (kind, path) = self.added(pc)?;
        write_path(pc, kind, path)?;
        Ok(done())
    }

    fn plan_undo(&self, live: &PathState, record: &Record<PathState>) -> Undo {
        let original = &record.original;
        match Undo::of(&live.entries, &record.part(|state| state.entries.clone())) {
            // An apply adds one entry, and only to a Path that has none for the folder.
            Undo::PutBack if !original.entries.is_empty() || live.entries.len() != 1 => {
                Undo::ChangedByHand
            }
            undo => undo,
        }
    }

    fn put_back(&self, pc: &Pc, live: &PathState, record: &Record<PathState>) -> Result<Outcome> {
        let original = &record.original;
        let (Some(path), [entry]) = (read_path(&*pc.registry)?, live.entries.as_slice()) else {
            return Ok(Outcome::default());
        };
        let new = without_entry(&path.units(), entry, original.ends_open);
        if original.no_path && new.is_empty() {
            pc.registry.delete_value(&Key::parse(MACHINE)?, "Path")?;
        } else {
            write_path(pc, path.kind, new)?;
        }
        Ok(done())
    }
}

fn write_path(pc: &Pc, kind: u32, units: Vec<u16>) -> Result<()> {
    let bytes = wide_bytes(units.into_iter().chain([0]));
    pc.registry
        .set(&Key::parse(MACHINE)?, "Path", &RawValue { kind, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakePc, Random};

    const EXPAND: u32 = 2;

    fn set_path(pc: &Pc, kind: u32, path: &str) {
        write_path(pc, kind, path.encode_utf16().collect()).unwrap();
    }

    fn path(pc: &Pc) -> Option<(u32, String)> {
        let path = read_path(&*pc.registry).unwrap()?;
        Some((path.kind, path.as_text().unwrap()))
    }

    fn entry(text: &str) -> MachinePathEntry {
        MachinePathEntry { entry: text.into() }
    }

    fn random_path(random: &mut Random) -> String {
        let parts = [
            "C:\\a",
            "c:\\A\\",
            "%SystemRoot%\\system32",
            "",
            "C:\\b c",
            "\"C:\\q;r\"",
            "D:/x",
        ];
        let some: Vec<&str> = (0..random.below(7)).map(|_| *random.pick(&parts)).collect();
        some.join(";")
    }

    #[test]
    fn entries_that_were_there_are_never_lost_or_moved() {
        for seed in 0..3000 {
            let random = &mut Random::new(seed);
            let fake = FakePc::default();
            let pc = fake.pc();
            let before = random_path(random);
            if random.below(10) > 0 {
                set_path(&pc, EXPAND, &before);
            }
            let world = fake.world().clone();
            let old = path(&pc).map(|(_, text)| text).unwrap_or_default();

            let wanted = [entry("C:\\new"), entry("%ProgramFiles%\\n"), entry("C:\\A")];
            let begin = |w| (w, MachinePathEntry::record(w, &pc, None).unwrap());
            let mut records: Vec<_> = wanted.iter().map(begin).collect();
            for (w, record) in &mut records {
                w.apply(&pc, record).unwrap();
                let (kind, text) = path(&pc).unwrap();
                assert_eq!(kind, EXPAND);
                assert!(text.starts_with(&old), "seed {seed}: {old:?} -> {text:?}");
                assert!(!w.apply(&pc, record).unwrap().changed, "seed {seed}");
            }
            while !records.is_empty() {
                let (w, mut record) = records.swap_remove(random.below(records.len()));
                w.undo(&pc, &mut record).unwrap();
            }
            if world.registry.is_empty() {
                assert_eq!(path(&pc), None, "seed {seed}");
            } else {
                assert_eq!(*fake.world(), world, "seed {seed}");
            }
        }
    }

    #[test]
    fn entries_others_added_since_stay_when_ours_goes() {
        let pc = FakePc::default().pc();
        set_path(&pc, EXPAND, "C:\\a;");
        let ours = entry("C:\\new");
        let mut record = ours.record(&pc, None).unwrap();
        ours.apply(&pc, &mut record).unwrap();
        set_path(&pc, EXPAND, "C:\\a;C:\\new;C:\\theirs");
        ours.undo(&pc, &mut record).unwrap();
        assert_eq!(path(&pc), Some((EXPAND, "C:\\a;C:\\theirs".into())));
    }

    #[test]
    fn an_entry_spelled_or_repeated_by_hand_stays() {
        let pc = FakePc::default().pc();
        set_path(&pc, EXPAND, "C:\\a");
        let ours = entry("C:\\new");
        let mut record = ours.record(&pc, None).unwrap();
        ours.apply(&pc, &mut record).unwrap();
        for by_hand in ["C:\\New\\;C:\\a", "C:\\new;C:\\a;C:\\new"] {
            set_path(&pc, EXPAND, by_hand);
            let left = ours.undo(&pc, &mut record).unwrap();
            assert!(!left.changed && left.changed_by_hand.is_some());
            assert_eq!(path(&pc), Some((EXPAND, by_hand.into())));
        }
        set_path(&pc, EXPAND, "C:\\a");
        let gone = ours.undo(&pc, &mut record).unwrap();
        assert_eq!(gone, Outcome::default());
    }

    #[test]
    fn a_later_spelling_takes_off_the_entry_as_it_was_added() {
        let pc = FakePc::default().pc();
        set_path(&pc, EXPAND, "C:\\a;");
        let mut record = entry("C:\\New").record(&pc, None).unwrap();
        entry("C:\\New").apply(&pc, &mut record).unwrap();
        let respelled = entry("c:/new/");
        assert!(!respelled.apply(&pc, &mut record).unwrap().changed);
        assert!(respelled.undo(&pc, &mut record).unwrap().changed);
        assert_eq!(path(&pc), Some((EXPAND, "C:\\a;".into())));
    }

    #[test]
    fn text_that_is_no_valid_unicode_survives() {
        let pc = FakePc::default().pc();
        let old = [0x43, 0xD800, 0x3B, 0x44];
        write_path(&pc, EXPAND, old.to_vec()).unwrap();
        let ours = entry("E");
        let mut record = ours.record(&pc, None).unwrap();
        ours.apply(&pc, &mut record).unwrap();
        let units = |pc: &Pc| read_path(&*pc.registry).unwrap().unwrap().units();
        assert_eq!(units(&pc), [&old[..], &[0x3B, 0x45]].concat());
        ours.undo(&pc, &mut record).unwrap();
        assert_eq!(units(&pc), old);
    }

    #[test]
    fn a_path_that_does_not_fill_in_variables_keeps_its_type() {
        let pc = FakePc::default().pc();
        set_path(&pc, 1, "C:\\a");
        entry("C:\\b").apply_once(&pc).unwrap();
        assert_eq!(path(&pc), Some((1, "C:\\a;C:\\b".into())));
        assert!(entry("%X%\\b").apply_once(&pc).is_err());
        let text = "x".repeat(32_760);
        set_path(&pc, 1, &text);
        assert!(entry("C:\\too long").apply_once(&pc).is_err());
        assert_eq!(path(&pc), Some((1, text)));
    }

    #[test]
    fn variables_that_name_others_are_filled_in_by_windows() {
        let pc = FakePc::default().pc();
        let wanted = |value: &str| MachineVariable {
            name: "X".into(),
            value: value.into(),
        };
        assert!(
            wanted("%SystemRoot%\\x")
                .apply_once(&pc)
                .unwrap()
                .environment_changed
        );
        let live = wanted("").read(&pc).unwrap().value.unwrap();
        assert_eq!(live.kind, EXPAND);
        wanted("100%").apply_once(&pc).unwrap();
        assert_eq!(wanted("").read(&pc).unwrap().value.unwrap().kind, 1);
        let path = MachineVariable {
            name: "PATH".into(),
            value: "x".into(),
        };
        assert!(path.apply_once(&pc).is_err());
    }
}

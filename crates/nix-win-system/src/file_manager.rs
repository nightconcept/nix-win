use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::record::Record;
use crate::registry::{Data, RegistryValue, ValueState};
use crate::setting::{Comparison, Kind, Outcome, Part, Undo};
use crate::taskbar::expand;

const WIN_E_CLASS: &str = "{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";

const ARKE_CLASS: &str = "{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";

/// Where a [`State`] has the program of Arke's class.
const SERVER: usize = 0;

/// Where it has the `DelegateExecute` and the command of each way to open a folder.
const VERBS: [(usize, usize); 3] = [(1, 2), (3, 4), (6, 5)];

/// The states of `values_of_any`, in their order.
type State = [ValueState; 7];

/// The program that opens folders, in place of File Explorer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileManager {
    pub program: String,
}

impl FileManager {
    fn program(&self) -> String {
        self.program.replace('/', "\\")
    }

    /// The registry values that send folders to the program, in the order they are written.
    ///
    /// For `arke.exe` they are those that Arke itself writes when it is told to open folders, so
    /// neither changes what the other wrote. Its folder verbs call Arke's class, which Windows
    /// starts as `arke.exe -Embedding`. No other program answers to that class, so any other gets
    /// an empty `DelegateExecute`, which makes Windows run the command.
    pub fn values(&self) -> Result<Vec<RegistryValue>> {
        let exe = self.program();
        let is_arke = Path::new(&exe)
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("arke.exe"));
        let text = |key: String, name: &str, data: String| {
            RegistryValue::new(&key, name, Data::String(data))
        };
        let classes = "HKCU\\Software\\Classes";
        let mut values = Vec::new();
        if is_arke {
            let key = format!("{classes}\\CLSID\\{ARKE_CLASS}\\LocalServer32");
            values.push(text(key, "", format!("\"{exe}\""))?);
        }
        let class = if is_arke { ARKE_CLASS } else { "" };
        for verb in ["open", "explore"] {
            let key = format!("{classes}\\Folder\\shell\\{verb}\\command");
            values.push(text(key.clone(), "DelegateExecute", class.into())?);
            values.push(text(key, "", format!("\"{exe}\" \"%1\""))?);
        }
        let key = format!("{classes}\\CLSID\\{WIN_E_CLASS}\\shell\\opennewwindow\\command");
        let home = if is_arke { " --home" } else { "" };
        values.push(text(key.clone(), "", format!("\"{exe}\"{home}"))?);
        values.push(text(key, "DelegateExecute", String::new())?);
        Ok(values)
    }

    // The values for Arke include those for any other program.
    fn values_of_any() -> Result<Vec<RegistryValue>> {
        let arke = Self {
            program: "C:\\arke.exe".into(),
        };
        arke.values()
    }

    /// The program, when it isn't there.
    pub fn missing_program(&self, pc: &Pc) -> Result<Option<String>> {
        let program = self.program();
        let is_there = pc.files.is_file(Path::new(&program))?;
        Ok((!is_there).then_some(program))
    }

    /// Why folders don't open in the program, when it isn't there.
    pub fn check_program(&self, pc: &Pc) -> Result<()> {
        match self.missing_program(pc)? {
            Some(program) => bail!(
                "{program} isn't there, so folders don't open in it; install its app, or change \
                 shell.fileManager"
            ),
            None => Ok(()),
        }
    }

    /// Whether folders would open in a program that isn't there any more.
    pub fn opens_nothing(&self, pc: &Pc) -> Result<bool> {
        let live = self.read(pc)?;
        VERBS
            .iter()
            .try_fold(false, |dead, verb| Ok(dead || is_dead(pc, &live, *verb)?))
    }
}

fn plan_values(live: &State, record: &Record<State>) -> [Undo; 7] {
    std::array::from_fn(|at| live[at].plan_undo(&record.part(|values| values[at].clone())))
}

fn text(state: &ValueState) -> Option<String> {
    state.value.as_ref()?.as_text()
}

fn calls_arke(state: &State, (delegate, _): (usize, usize)) -> bool {
    text(&state[delegate]).is_some_and(|class| class.eq_ignore_ascii_case(ARKE_CLASS))
}

// The program that a command starts, when it names it by its full path.
fn program_of(command: &str) -> Option<PathBuf> {
    let command = command.trim_start();
    let program = match command.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?,
        None => {
            let end = command.to_ascii_lowercase().find(".exe")? + ".exe".len();
            command.get(..end)?
        }
    };
    let program = PathBuf::from(expand(program).ok()?);
    program.is_absolute().then_some(program)
}

// Whether this way to open a folder leads to nothing. Without a `DelegateExecute` of the user, that
// of every user counts, which is File Explorer's. A class other than Arke's, or a command without
// a full path, is taken to work.
fn is_dead(pc: &Pc, state: &State, verb: (usize, usize)) -> Result<bool> {
    let command = match text(&state[verb.0]) {
        Some(_) if calls_arke(state, verb) => &state[SERVER],
        Some(class) if class.is_empty() => &state[verb.1],
        _ => return Ok(false),
    };
    let Some(command) = text(command) else {
        return Ok(command.value.is_none());
    };
    match program_of(&command) {
        Some(program) => Ok(!pc.files.is_file(&program)?),
        None => Ok(false),
    }
}

// The order of the writes towards `target`, in which a folder opens in something after each of them:
// a program is there before anything leads to it, and goes after everything that did.
fn order_towards(target: &State) -> Vec<usize> {
    let mut order = Vec::new();
    for (delegate, command) in VERBS {
        order.extend(match target[delegate].value {
            None => [delegate, command],
            Some(_) => [command, delegate],
        });
    }
    let calls_arke = VERBS.iter().any(|verb| calls_arke(target, *verb));
    order.insert(if calls_arke { 0 } else { order.len() }, SERVER);
    order
}

impl Kind for FileManager {
    type State = State;

    fn target(&self) -> String {
        "the program that opens folders".into()
    }

    fn places(&self) -> Vec<String> {
        let values = self.values().into_iter().flatten();
        values.map(|value| value.key()).collect()
    }

    fn parts(&self, live: &Self::State, record: &Record<Self::State>) -> Vec<Part> {
        let values = Self::values_of_any().into_iter().flatten();
        let plans = plan_values(live, record).into_iter().enumerate();
        let wanted = self.values().unwrap_or_default();
        let parts = values.zip(plans).map(|(value, (at, undo))| {
            let one = record.part(|values| values[at].clone());
            let mut wanted = wanted.iter().filter(|wanted| wanted.key() == value.key());
            Part {
                place: value.key(),
                name: format!("{}, for {},", value.target(), self.target()),
                is_edited: undo == Undo::ChangedByHand,
                undo,
                is_ours: ValueState::is_ours(&one),
                is_wanted: wanted
                    .next()
                    .map(|wanted| wanted.compare(&live[at]) == Comparison::Same),
            }
        });
        parts.collect()
    }

    fn copy_parts(&self, from: &Self::State, to: &mut Self::State, at: &[String]) {
        let values = Self::values_of_any().into_iter().flatten();
        for (index, value) in values.enumerate() {
            if at.contains(&value.key()) {
                to[index] = from[index].clone();
            }
        }
    }

    fn validate(&self) -> Result<()> {
        let program = PathBuf::from(self.program());
        if !program.is_absolute()
            || self
                .program
                .contains(|c: char| c.is_control() || matches!(c, '"' | '%'))
            || !program
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            bail!(
                "the file manager needs the full path of an .exe, not {:?}",
                self.program
            );
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        false
    }

    fn read(&self, pc: &Pc) -> Result<Self::State> {
        let places = Self::values_of_any()?;
        let found: Vec<ValueState> = places
            .iter()
            .map(|value| value.read(pc))
            .collect::<Result<_>>()?;
        found
            .try_into()
            .map_err(|_| anyhow!("not the values of a file manager"))
    }

    fn check_state(&self, recorded: &Self::State) -> Result<()> {
        let places = Self::values_of_any()?;
        let mut states = places.iter().zip(recorded);
        states.try_for_each(|(place, state)| place.check_state(state))
    }

    fn merge(
        &self,
        record: &Record<Self::State>,
        before: &Self::State,
        after: &Self::State,
    ) -> (Self::State, Self::State) {
        let merged: [_; 7] = std::array::from_fn(|at| {
            let record = record.part(|values| values[at].clone());
            record.merged_placed(&before[at], &after[at])
        });
        let first = std::array::from_fn(|at| merged[at].0.clone());
        (first, merged.map(|(_, last)| last))
    }

    fn compare(&self, live: &Self::State) -> Comparison {
        let places = Self::values_of_any().unwrap_or_default();
        let wanted = self.values().unwrap_or_default();
        let mut compared = wanted.iter().filter_map(|value| {
            let mut found = places.iter().zip(live);
            let (_, live) = found.find(|(place, _)| place.target() == value.target())?;
            Some(value.compare(live))
        });
        match compared.find(|compared| *compared != Comparison::Same) {
            Some(Comparison::Differs(text)) => {
                Comparison::Differs(format!("open folders with {}: {text}", self.program()))
            }
            _ => Comparison::Same,
        }
    }

    // What opens folders now stays while the program isn't there.
    fn check_ready(&self, pc: &Pc) -> Result<()> {
        self.check_program(pc)
    }

    // The class of Arke goes only after the verbs that call it.
    fn drops_last(&self) -> bool {
        true
    }

    fn write(&self, pc: &Pc, live: &Self::State) -> Result<Outcome> {
        let places = Self::values_of_any()?;
        let values = self.values()?;
        let wanted = |at: usize| values.iter().find(|value| value.key() == places[at].key());
        let mut target = live.clone();
        for (at, state) in target.iter_mut().enumerate() {
            if let Some(value) = wanted(at) {
                state.value = value.value.to_raw();
            }
        }
        for at in order_towards(&target) {
            if let Some(value) = wanted(at)
                && value.compare(&live[at]) != Comparison::Same
            {
                value.write(pc, &live[at])?;
            }
        }
        Ok(Outcome::changed())
    }

    fn plan_undo(&self, live: &Self::State, record: &Record<Self::State>) -> Undo {
        Undo::of_parts(plan_values(live, record))
    }

    fn tells_each_part(&self) -> bool {
        true
    }

    fn after_lost_apply(&self, applied: &Self::State, live: &Self::State) -> Self::State {
        let (Ok(places), Ok(values)) = (Self::values_of_any(), self.values()) else {
            return applied.clone();
        };
        std::array::from_fn(|at| {
            let mut wanted = values.iter();
            match wanted.find(|value| value.key() == places[at].key()) {
                Some(value) => live[at].after_lost_write(&applied[at], value.value.to_raw()),
                None => applied[at].clone(),
            }
        })
    }

    // Each write of an undo either was made or wasn't. What it took away can be the original too,
    // whose program was gone.
    fn after_lost_undo(&self, live: &Self::State, record: &Record<Self::State>) -> Self::State {
        std::array::from_fn(|at| {
            let (is, original) = (&live[at].value, &record.original[at].value);
            let is_ours = *original != record.applied[at].value;
            match is_ours && (is.is_none() || is == original) {
                true => live[at].clone(),
                false => record.applied[at].clone(),
            }
        })
    }

    // Not to a program that is gone: then File Explorer opens the folders.
    fn goes_back_to(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> Result<(Self::State, Option<String>)> {
        let mut original = record.original.clone();
        let mut gone = BTreeSet::new();
        for verb in VERBS {
            if is_dead(pc, &record.original, verb)? {
                gone.extend([verb.0, verb.1]);
                gone.extend(calls_arke(&record.original, verb).then_some(SERVER));
            }
        }
        // What someone else wrote since isn't about the original.
        gone.retain(|at| {
            let live = &live[*at].value;
            [
                &None,
                &record.original[*at].value,
                &record.applied[*at].value,
            ]
            .contains(&live)
        });
        for at in &gone {
            original[*at].value = None;
        }
        let note = "what opened folders before isn't there any more, so File Explorer opens them";
        Ok((original, (!gone.is_empty()).then(|| note.to_string())))
    }

    fn put_back(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> Result<Outcome> {
        let mut plans = plan_values(live, record);
        let target = |plans: &[Undo; 7]| -> State {
            std::array::from_fn(|at| match plans[at] {
                Undo::PutBack => record.original[at].clone(),
                _ => live[at].clone(),
            })
        };
        // Someone else changed a part of this way, and with the rest of the original it would lead to
        // nothing.
        for verb in VERBS {
            if is_dead(pc, &target(&plans), verb)? && !is_dead(pc, live, verb)? {
                for at in [verb.0, verb.1] {
                    plans[at] = Undo::Nothing;
                }
                if calls_arke(live, verb) {
                    plans[SERVER] = Undo::Nothing;
                }
            }
        }
        let places = Self::values_of_any()?;
        for at in order_towards(&target(&plans)) {
            if plans[at] == Undo::PutBack {
                let place = &places[at];
                record.original[at].put_back(&*pc.registry, &place.key, &place.name)?;
            }
        }
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::RawValue;
    use crate::testing::{FakePc, opens_folders};

    fn listed(program: &str) -> Vec<(String, String, String)> {
        let manager = FileManager {
            program: program.into(),
        };
        manager.validate().unwrap();
        let values = manager.values().unwrap();
        values
            .into_iter()
            .map(|value| {
                let Data::String(data) = value.value else {
                    panic!("not text")
                };
                (
                    value.key.path.replace("Software\\Classes\\", ""),
                    value.name,
                    data,
                )
            })
            .collect()
    }

    fn line(key: &str, name: &str, data: &str) -> (String, String, String) {
        (key.into(), name.into(), data.into())
    }

    #[test]
    fn arke_gets_the_values_it_writes_itself() {
        let class = "{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";
        let win_e = "CLSID\\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\\shell\\opennewwindow\\command";
        assert_eq!(
            listed("D:/My Apps/Arke.exe"),
            [
                line(
                    "CLSID\\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\\LocalServer32",
                    "",
                    "\"D:\\My Apps\\Arke.exe\""
                ),
                line("Folder\\shell\\open\\command", "DelegateExecute", class),
                line(
                    "Folder\\shell\\open\\command",
                    "",
                    "\"D:\\My Apps\\Arke.exe\" \"%1\""
                ),
                line("Folder\\shell\\explore\\command", "DelegateExecute", class),
                line(
                    "Folder\\shell\\explore\\command",
                    "",
                    "\"D:\\My Apps\\Arke.exe\" \"%1\""
                ),
                line(win_e, "", "\"D:\\My Apps\\Arke.exe\" --home"),
                line(win_e, "DelegateExecute", ""),
            ]
        );
    }

    #[test]
    fn another_program_is_started_by_its_command() {
        let values = listed("C:\\fm.exe");
        assert_eq!(values.len(), 6);
        assert!(values.iter().all(|v| v.1.is_empty() || v.2.is_empty()));
        assert!(!values.iter().any(|v| v.2.contains("--home")));
    }

    #[test]
    fn folders_go_back_to_explorer() {
        let fake = FakePc::default();
        let pc = fake.pc();
        let manager = FileManager {
            program: "C:\\Arke\\arke.exe".into(),
        };
        let mut record = manager.record(&pc, None).unwrap();
        assert!(
            manager.apply(&pc, &mut record).is_err(),
            "the program isn't there yet"
        );
        assert!(fake.world().registry.is_empty());
        pc.files.write(Path::new(&manager.program), b"").unwrap();
        assert!(manager.apply(&pc, &mut record).unwrap().changed);
        assert!(!manager.apply(&pc, &mut record).unwrap().changed);
        manager.undo(&pc, &mut record).unwrap();
        assert!(fake.world().registry.is_empty());
    }

    #[test]
    fn folders_open_in_something_after_a_kill_at_any_write() {
        let all = ["C:\\old\\arke.exe", "C:\\new\\arke.exe", "C:\\a.exe"];
        let manager = |program: &str| FileManager {
            program: program.into(),
        };
        let programs = || [None].into_iter().chain(all.map(Some));
        let mut kills = 0;
        for (before, from) in programs().flat_map(|one| all.map(|other| (one, other))) {
            // To another program, or back.
            for to in programs() {
                for writes in 0.. {
                    let case = format!("{before:?}, {from} to {to:?} after {writes}");
                    let fake = FakePc::default();
                    let pc = fake.pc();
                    for program in all {
                        pc.files.write(program.as_ref(), b"").unwrap();
                    }
                    if let Some(before) = before {
                        manager(before).apply_once(&pc).unwrap();
                    }
                    let registry = fake.world().registry.clone();
                    let mut record = manager(from).record(&pc, None).unwrap();
                    manager(from).apply(&pc, &mut record).unwrap();
                    let run = |record: &mut Record<State>| match to {
                        Some(to) => {
                            *record = manager(to).record(&pc, Some(record)).unwrap();
                            manager(to).open(&pc, record);
                            let mut saved = record.clone();
                            let done = manager(to).apply(&pc, record);
                            if done.is_err() {
                                std::mem::swap(record, &mut saved);
                                manager(to).settle(&manager(to).read(&pc).unwrap(), record);
                            }
                            done.is_ok()
                        }
                        None => {
                            record.begin_undo();
                            let saved = record.clone();
                            let done = manager(from).undo(&pc, record);
                            if done.is_err() {
                                *record = saved;
                                manager(from).settle(&manager(from).read(&pc).unwrap(), record);
                            }
                            done.is_ok_and(|done| done.changed_by_hand.is_none())
                        }
                    };
                    fake.refuse_after(writes, true);
                    run(&mut record);
                    let was_refused = fake.refuse_none();
                    let ways = opens_folders(&pc);
                    assert!(ways.iter().all(Option::is_some), "{case}: {ways:?}");
                    assert!(run(&mut record), "{case}");
                    let program = to.or(before).unwrap_or("explorer");
                    assert_eq!(
                        opens_folders(&pc),
                        [0; 3].map(|_| Some(program.into())),
                        "{case}"
                    );
                    let last = manager(to.unwrap_or(from));
                    last.undo(&pc, &mut record).unwrap();
                    assert_eq!(fake.world().registry, registry, "{case}");
                    if !was_refused {
                        break;
                    }
                    kills += 1;
                }
            }
        }
        assert!(kills > 200, "{kills}");
    }

    #[test]
    fn a_command_tells_its_program_only_by_a_full_path() {
        let windows = std::env::var("SystemRoot").unwrap();
        for (command, program) in [
            ("\"C:\\My Apps\\a.exe\" \"%1\"", Some("C:\\My Apps\\a.exe")),
            ("C:\\My Apps\\a.EXE \"%1\"", Some("C:\\My Apps\\a.EXE")),
            (
                "%SystemRoot%\\explorer.exe /e",
                Some(&*format!("{windows}\\explorer.exe")),
            ),
            ("explorer.exe %1", None),
            ("%nix-win-none%\\a.exe", None),
            ("mine", None),
            ("", None),
        ] {
            assert_eq!(program_of(command), program.map(PathBuf::from), "{command}");
        }
    }

    // What opens a folder is made of several values, and someone else changed one of them.
    #[test]
    fn an_edit_is_told_apart_from_a_program_that_is_gone() {
        let manager = |program: &str| FileManager {
            program: program.into(),
        };
        let (old, new, other) = ("C:\\old\\arke.exe", "C:\\new\\arke.exe", "C:\\a.exe");
        // The program that opened folders before, that of nix-win, the value that someone changes and
        // to what, and whether they changed something of nix-win.
        for (before, from, at, text, is_ours) in [
            (old, other, SERVER, "C:\\mine.exe", false),
            (old, new, 2, "\"C:\\mine.exe\"", true),
            (other, new, 2, "\"C:\\gone.exe\"", true),
        ] {
            let fake = FakePc::default();
            let pc = fake.pc();
            for program in [old, new, other, "C:\\mine.exe"] {
                pc.files.write(program.as_ref(), b"").unwrap();
            }
            manager(before).apply_once(&pc).unwrap();
            let mut record = manager(from).record(&pc, None).unwrap();
            manager(from).apply(&pc, &mut record).unwrap();
            let edited = &FileManager::values_of_any().unwrap()[at];
            let value = RawValue::text(text);
            pc.registry.set(&edited.key, &edited.name, &value).unwrap();
            pc.files.remove(old.as_ref()).unwrap();

            let undone = manager(from).undo(&pc, &mut record).unwrap();
            assert_eq!(
                undone.changed_by_hand.is_some(),
                is_ours,
                "{before}, {from}"
            );
            let now = pc.registry.get(&edited.key, &edited.name).unwrap();
            assert_eq!(now, Some(value));
            let ways = opens_folders(&pc);
            assert!(
                ways.iter().all(Option::is_some),
                "{before}, {from}: {ways:?}"
            );
        }
    }

    #[test]
    fn only_the_full_path_of_a_program_is_taken() {
        for program in ["arke.exe", "C:\\a.txt", "C:\\a\".exe", "%X%\\a.exe", ""] {
            let manager = FileManager {
                program: program.into(),
            };
            assert!(manager.validate().is_err(), "{program:?}");
        }
    }
}

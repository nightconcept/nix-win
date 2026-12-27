use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::record::Record;
use crate::registry::{Data, RegistryValue, ValueState};
use crate::setting::{Comparison, Kind, Outcome, Part, Undo};

const WIN_E_CLASS: &str = "{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";

const ARKE_CLASS: &str = "{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";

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
}

// Not every program has every value, and one that nix-win didn't write is that of another program.
fn plan_values(live: &[ValueState; 7], record: &Record<[ValueState; 7]>) -> [Undo; 7] {
    std::array::from_fn(|at| {
        let record = record.part(|values| values[at].clone());
        let value = record.part(|state| state.value.clone());
        live[at].plan_undo(&record).unless_untouched(&value)
    })
}

impl Kind for FileManager {
    /// The states of `values_of_any`, in their order.
    type State = [ValueState; 7];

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
                undo,
                is_ours: one.part(|state| state.value.clone()).is_ours(),
                is_edited: live[at].plan_undo(&one) == Undo::ChangedByHand,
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
        let same = || -> Result<bool> {
            let places = Self::values_of_any()?;
            Ok(self.values()?.iter().all(|value| {
                let mut found = places.iter().zip(live);
                found.any(|(place, live)| {
                    place.target() == value.target() && value.compare(live) == Comparison::Same
                })
            }))
        };
        if same().unwrap_or(false) {
            return Comparison::Same;
        }
        Comparison::Differs(format!("open folders with {}", self.program()))
    }

    fn write(&self, pc: &Pc, _: &Self::State) -> Result<Outcome> {
        let program = self.program();
        if !pc.files.is_file(Path::new(&program))? {
            bail!("{program} isn't there, so folders keep opening as they do now");
        }
        for value in self.values()? {
            value.write(pc, &value.read(pc)?)?;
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

    fn put_back(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> Result<Outcome> {
        let plans = plan_values(live, record);
        let places = Self::values_of_any()?;
        for ((place, original), plan) in places.iter().zip(&record.original).zip(plans).rev() {
            if plan == Undo::PutBack {
                original.put_back(&*pc.registry, &place.key, &place.name)?;
            }
        }
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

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
    fn only_the_full_path_of_a_program_is_taken() {
        for program in ["arke.exe", "C:\\a.txt", "C:\\a\".exe", "%X%\\a.exe", ""] {
            let manager = FileManager {
                program: program.into(),
            };
            assert!(manager.validate().is_err(), "{program:?}");
        }
    }
}

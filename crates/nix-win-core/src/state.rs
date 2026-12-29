//! What nix-win remembers about this PC between two runs.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use nix_win_system::elevate::{Turn, is_taken};
use nix_win_system::{Record, Setting};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::switch::{Administrator, Target};

const VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct State {
    version: u64,
    pub generations: Vec<Generation>,
    /// The generation this PC was last brought to, or was on the way to.
    pub current: Option<u64>,
    /// What win-rebuild set and hasn't put back, in the order it was first set.
    pub settings: Vec<Kept>,
    /// Each time a generation was applied, the oldest first.
    pub runs: Vec<Run>,
    /// nova-nix may hold settings of a generation.
    pub nova_nix: bool,
    /// Explorer has to restart before a change shows.
    pub explorer: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Generation {
    pub number: u64,
    /// Seconds since 1970.
    pub made: u64,
    /// The folder of its plan, below `plans`.
    pub plan: String,
    pub ended: Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Ended {
    Unfinished,
    Partial(Vec<String>),
    Finished,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Kept {
    pub option: String,
    pub setting: Setting,
    pub record: Record,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Run {
    pub generation: u64,
    /// It went back from a later generation, or goes on with a run that did.
    pub back: bool,
    /// The package managers did all that this generation asks, and what an earlier run left beside the
    /// apps is cleaned up.
    pub apps_done: bool,
    pub apps: Option<Value>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: VERSION,
            generations: Vec::new(),
            current: None,
            settings: Vec::new(),
            runs: Vec::new(),
            nova_nix: false,
            explorer: false,
        }
    }
}

impl State {
    pub fn generation(&self, number: u64) -> Result<&Generation> {
        let found = self.generations.iter().find(|g| g.number == number);
        found.with_context(|| format!("there is no generation {number}"))
    }

    pub fn kept(&self, key: &str) -> Option<&Kept> {
        self.settings.iter().find(|kept| kept.setting.key() == key)
    }

    /// Whether Explorer still has to restart for something that a run changed.
    pub fn explorer_waits(&self) -> bool {
        let mut settings = self.settings.iter();
        self.explorer
            || settings.any(|kept| kept.setting.restart_due(&kept.record).is_ok_and(|due| due))
    }

    /// The generation that a rollback went to without finishing.
    pub fn unfinished_rollback(&self) -> Option<u64> {
        let run = self.runs.last().filter(|run| run.back)?;
        let generation = self.generation(self.current?).ok()?;
        let unfinished = generation.ended != Ended::Finished;
        (unfinished && generation.number == run.generation).then_some(run.generation)
    }

    /// The generation that `--rollback` goes to.
    pub fn rollback_target(&self) -> Result<u64> {
        if let Some(number) = self.unfinished_rollback() {
            return Ok(number);
        }
        let current = self.current.context(
            "no generation is current; win-rebuild --list-generations shows them, and win-rebuild \
             --switch-generation NUMBER goes to one",
        )?;
        let older = self.generations.iter().map(|g| g.number);
        older
            .filter(|number| *number < current)
            .max()
            .with_context(|| format!("there is no generation before {current}"))
    }

    /// What the user last asked for, unless that was a `restore`. A new config is always the newest
    /// generation, so any other was asked for by its number.
    pub fn target(&self) -> Option<Target> {
        let newest = self.generations.iter().map(|g| g.number).max();
        self.current.map(|number| match newest == Some(number) {
            true => Target::Config,
            false => Target::Generation(number),
        })
    }

    /// The command that goes on with that.
    pub fn command_to_go_on(&self) -> String {
        match self.target() {
            None => "win-rebuild restore".into(),
            Some(Target::Config) => "win-rebuild switch".into(),
            Some(Target::Generation(number)) => {
                format!("win-rebuild --switch-generation {number}")
            }
        }
    }

    /// Whether a run that was at the package managers was killed or couldn't do it all, and none did
    /// since. A killed one can have left something behind.
    pub fn apps_were_stopped(&self) -> bool {
        let since = self.runs.iter().rev().take_while(|run| !run.apps_done);
        since.filter(|run| run.apps.is_some()).count() > 0
    }

    /// The records of the apps that came and went since the apps were last as a generation asks, or
    /// since the first try of it. Those of a rollback to it that didn't get that far are among them.
    pub fn apps_since(&self, generation: u64) -> Vec<Value> {
        let of_it = |run: &Run| run.generation == generation;
        let runs = &self.runs;
        let last = runs.iter().rposition(|run| of_it(run) && run.apps_done);
        let first = || runs.iter().position(of_it);
        let start = last.or_else(first).map_or(runs.len(), |at| at + 1);
        let since = runs[start..].iter();
        since.filter_map(|run| run.apps.clone()).collect()
    }

    pub(crate) fn parse(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        if value["version"] != VERSION {
            bail!(
                "it has the version {}, and this win-rebuild reads version {VERSION}",
                value["version"]
            );
        }
        Ok(serde_json::from_value(value)?)
    }
}

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// Where a state is kept. Tests have it in memory.
pub trait Disk {
    fn load(&self) -> Result<State>;
    fn save(&self, state: &str) -> Result<()>;
    /// Keep a copy of something that is about to be replaced. Gives the path of the copy.
    fn keep_replaced(&self, name: &str, contents: &[u8]) -> Result<PathBuf>;
    /// The same for several files, by their paths below a folder of their own. Gives its path.
    fn keep_folder(&self, name: &str, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<PathBuf>;
}

/// The folder of the state.
#[derive(Debug, Clone)]
pub struct Store {
    folder: PathBuf,
}

/// A state that no other run can change.
pub struct Open {
    pub state: State,
    saved: String,
    disk: Box<dyn Disk>,
    pub(crate) turn: Turn,
}

impl Store {
    pub fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    pub fn plans(&self) -> PathBuf {
        self.folder.join("plans")
    }

    pub fn plan_of(&self, generation: &Generation) -> PathBuf {
        self.plans().join(&generation.plan).join("plan.json")
    }

    /// The state to look at. Another run may be changing it.
    pub fn read(&self) -> Result<State> {
        let path = self.folder.join("state.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
            Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
        };
        State::parse(&text).with_context(|| format!("failed to read {}", path.display()))
    }

    /// The state to change. Waits for another run of this user, and says so.
    pub fn open(&self, say: &dyn Fn(&str), administrator: &dyn Administrator) -> Result<Open> {
        Open::new(&self.folder, Box::new(self.clone()), administrator, say)
    }

    /// Whether another run may be changing the PC and the state now.
    pub fn is_busy(&self) -> Result<bool> {
        is_taken(&self.folder)
    }
}

impl Disk for Store {
    fn load(&self) -> Result<State> {
        self.read()
    }

    fn save(&self, state: &str) -> Result<()> {
        let path = self.folder.join("state.json");
        let write = || -> Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
            file.write_all(state.as_bytes())?;
            file.as_file().sync_all()?;
            // A program that reads the file, such as a virus scanner, holds this up for a moment.
            let mut wait = Duration::from_millis(20);
            loop {
                match file.persist(&path) {
                    Ok(_) => return Ok(()),
                    Err(e) if wait > Duration::from_secs(2) => return Err(e.error.into()),
                    Err(e) => file = e.file,
                }
                std::thread::sleep(wait);
                wait *= 2;
            }
        };
        write().with_context(|| format!("failed to write {}", path.display()))
    }

    fn keep_replaced(&self, name: &str, contents: &[u8]) -> Result<PathBuf> {
        let folder = self.folder.join("replaced");
        // The end tells more than the start, which is the same for many keys.
        let long = name.chars().count().saturating_sub(100);
        let name: String = name
            .chars()
            .skip(long)
            .map(|c| {
                if c.is_control() || "\\/:*?\"<>|".contains(c) {
                    '-'
                } else {
                    c
                }
            })
            .collect();
        let mut number = 1;
        let mut write = || -> std::io::Result<PathBuf> {
            std::fs::create_dir_all(&folder)?;
            loop {
                let copy = folder.join(format!("{}-{number}-{name}", now()));
                match File::create_new(&copy) {
                    Ok(mut file) => {
                        file.write_all(contents)?;
                        file.sync_all()?;
                        return Ok(copy);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
                    Err(e) => return Err(e),
                }
            }
        };
        write().with_context(|| format!("failed to keep a copy of {name}"))
    }

    fn keep_folder(&self, name: &str, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<PathBuf> {
        let above = self.folder.join("replaced");
        let mut number = 1;
        let mut write = || -> std::io::Result<PathBuf> {
            std::fs::create_dir_all(&above)?;
            let folder = loop {
                let folder = above.join(format!("{}-{number}-{name}", now()));
                match std::fs::create_dir(&folder) {
                    Ok(()) => break folder,
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => number += 1,
                    Err(e) => return Err(e),
                }
            };
            for (path, contents) in files {
                let path = folder.join(path);
                std::fs::create_dir_all(path.parent().unwrap_or(&folder))?;
                let mut file = File::create_new(&path)?;
                file.write_all(contents)?;
                file.sync_all()?;
            }
            Ok(folder)
        };
        write().with_context(|| format!("failed to keep a copy of {name}"))
    }
}

impl Open {
    /// Take the turn of this user, with its lock in `folder`. Read the state only once nobody else
    /// can change it or the PC.
    pub fn new(
        folder: &Path,
        disk: Box<dyn Disk>,
        administrator: &dyn Administrator,
        say: &dyn Fn(&str),
    ) -> Result<Self> {
        let turn = Turn::take(folder, say)?;
        administrator.wait_for_earlier(say)?;
        let state = disk.load()?;
        Ok(Self {
            saved: serde_json::to_string(&state)?,
            state,
            disk,
            turn,
        })
    }

    /// Write the state down if it changed. After an error nothing more may be changed on the PC.
    pub fn save(&mut self) -> Result<()> {
        let text = serde_json::to_string(&self.state)?;
        if text != self.saved {
            self.disk.save(&text)?;
            self.saved = text;
        }
        Ok(())
    }

    pub fn keep_replaced(&self, name: &str, contents: &[u8]) -> Result<PathBuf> {
        self.disk.keep_replaced(name, contents)
    }

    pub fn keep_folder(&self, name: &str, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<PathBuf> {
        self.disk.keep_folder(name, files)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use serde_json::json;

    use super::*;
    use crate::commands::Nobody;

    fn state(runs: &[(u64, bool)]) -> State {
        let runs = runs.iter().enumerate().map(|(at, (generation, done))| Run {
            generation: *generation,
            back: false,
            apps_done: *done,
            apps: Some(json!(at)),
        });
        State {
            runs: runs.collect(),
            ..State::default()
        }
    }

    #[test]
    fn a_rollback_gets_the_apps_since_its_generation_was_current() {
        for (runs, to, since) in [
            (&[(1, true), (2, true)][..], 1, json!([1])),
            (&[(1, true), (2, true), (3, true)], 1, json!([1, 2])),
            (&[(1, true), (2, true), (1, true), (3, true)], 1, json!([3])),
            (
                &[(1, true), (2, true), (1, true), (3, true)],
                2,
                json!([2, 3]),
            ),
            // A rollback that was ended is tried again, and one that finished isn't.
            (&[(1, true), (2, true), (1, false)], 1, json!([1, 2])),
            (&[(1, true), (2, true), (1, true)], 1, json!([])),
            // The first try of the older generation didn't finish either.
            (&[(1, false), (2, true)], 1, json!([1])),
            (&[(1, false), (2, true), (1, false)], 1, json!([1, 2])),
            // One that couldn't uninstall an app forgets it neither with the next config nor when
            // something always fails there.
            (
                &[(1, true), (2, true), (1, false), (3, true)],
                1,
                json!([1, 2, 3]),
            ),
            (
                &[(1, false), (2, true), (1, false), (3, true)],
                1,
                json!([1, 2, 3]),
            ),
        ] {
            assert_eq!(json!(state(runs).apps_since(to)), since, "{runs:?} to {to}");
        }
    }

    #[test]
    fn a_state_is_saved_whole_and_a_newer_one_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path().join("state"));
        assert_eq!(store.read().unwrap(), State::default());
        let say = |text: &str| panic!("{text}");
        let mut open = store.open(&say, &Nobody).unwrap();
        open.save().unwrap();
        let path = temp.path().join("state/state.json");
        assert!(!path.exists(), "nothing changed");
        open.state.explorer = true;
        open.state.current = Some(3);
        open.save().unwrap();
        assert_eq!(store.read().unwrap(), open.state);
        let copies = [b"a", b"b"].map(|bytes| {
            let copy = open.keep_replaced("HKLM\\X\\\"f\".txt", bytes);
            std::fs::read(copy.unwrap()).unwrap()
        });
        assert_eq!(copies, [b"a", b"b"]);
        let files = BTreeMap::from([(PathBuf::from("in\\a.lnk"), b"a".to_vec())]);
        for number in 0..2 {
            let folder = open.keep_folder("pins", &files).unwrap();
            assert_eq!(
                std::fs::read(folder.join("in/a.lnk")).unwrap(),
                b"a",
                "{number}"
            );
        }
        drop(open);

        let text = std::fs::read_to_string(&path).unwrap();
        for damaged in [
            text.replace("\"version\":1", "\"version\":2"),
            text.replace("\"explorer\"", "\"other\""),
            text[..text.len() / 2].to_string(),
            String::new(),
        ] {
            std::fs::write(&path, &damaged).unwrap();
            assert!(store.open(&say, &Nobody).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        }
    }

    #[test]
    fn a_second_run_waits_and_then_sees_what_the_first_one_saved() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(temp.path().to_path_buf());
        let mut first = store
            .open(&|_| panic!("nothing to wait for"), &Nobody)
            .unwrap();
        let (send, events) = mpsc::channel();
        std::thread::scope(|scope| {
            let store = store.clone();
            scope.spawn(move || {
                let said = |_: &str| send.send(None).unwrap();
                let second = store.open(&said, &Nobody).unwrap();
                send.send(second.state.current).unwrap();
            });
            assert_eq!(events.recv().unwrap(), None);
            first.state.current = Some(7);
            first.save().unwrap();
            drop(first);
            assert_eq!(events.recv().unwrap(), Some(7));
        });
    }
}

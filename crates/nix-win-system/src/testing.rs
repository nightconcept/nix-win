//! A PC in memory, for tests that must not touch the real one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};

use crate::Pc;
use crate::app::Apps;
use crate::environment::Announcer;
use crate::explorer::{Explorer, Shell};
use crate::feature::Features;
use crate::files::{Files, check_no_link};
use crate::hibernate::Power;
use crate::pc::Folders;
use crate::registry::{Key, Listing, RawValue, Registry};
use crate::script::{ScriptRun, Scripts};
use crate::service::{Services, StartType};
use crate::shortcut::Link;
use crate::task::{FoundTask, Tasks, without_enabled};

mod explorer;
mod folders;

pub use explorer::{Fault, NextFault, Pinning, band, pins_of, restart_unseen, set_pins};
pub use folders::opens_folders;

#[derive(Debug, Clone, PartialEq)]
pub struct FakeService {
    pub startup_type: StartType,
    pub running: bool,
    pub driver: bool,
}

/// What the PC holds. Two equal worlds are the same PC.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct World {
    /// Keys and value names in lower case. The names as written are kept beside the data.
    pub registry: BTreeMap<String, BTreeMap<String, (String, RawValue)>>,
    /// Full paths in lower case. The paths as written are kept beside the bytes. A shortcut is its
    /// [`Link`] as JSON.
    pub files: BTreeMap<String, (PathBuf, Vec<u8>)>,
    /// Those of the files that are symbolic links.
    pub symbolic_links: BTreeSet<String>,
    /// Drives are always there and not listed.
    pub folders: BTreeSet<String>,
    /// The other names are in lower case too.
    pub services: BTreeMap<String, FakeService>,
    pub features: BTreeMap<String, bool>,
    pub tasks: BTreeMap<String, FoundTask>,
    pub task_folders: BTreeSet<String>,
    /// Full names of packages.
    pub installed: BTreeSet<String>,
    pub provisioned: BTreeSet<String>,
    pub hibernate: bool,
    /// The services of which Windows tells only an administrator whether they run.
    pub hidden_services: BTreeSet<String>,
    pub shell: Shell,
    /// So many folder windows open between a look at the shell and the exit of Explorer.
    pub opens_later: u32,
    /// The IDs of apps that Windows doesn't know until Explorer was waited for so many more times.
    pub unknown_apps: BTreeMap<String, usize>,
    /// The scripts that ran.
    pub scripts: Vec<String>,
}

/// A handle to a [`World`]. Its copies share the world.
#[derive(Debug, Clone, Default)]
pub struct FakePc {
    world: Arc<Mutex<World>>,
    calls: Arc<Mutex<Vec<&'static str>>>,
    refusal: Arc<Mutex<Refusal>>,
    times: Arc<Mutex<Times>>,
    /// The read after so many more fails.
    failing_read: Arc<Mutex<Option<usize>>>,
    is_administrator: bool,
}

/// When each file was last written. It isn't part of the world, so putting a file back makes the
/// same PC again.
#[derive(Debug, Default)]
struct Times {
    now: u64,
    of: BTreeMap<String, u64>,
}

#[derive(Debug, Default)]
struct Refusal {
    after: Option<usize>,
    for_good: bool,
    refused: bool,
    /// At the write that `after` names, tell the one and wait for the other instead of refusing it.
    pause: Option<(Sender<()>, Receiver<()>)>,
}

impl FakePc {
    /// The same PC for another process: this one's refused writes don't stop it. It stands still
    /// before the write after `writes` more: it tells `reached`, and waits for `go_on`.
    pub fn of_another_process(
        &self,
        writes: usize,
        reached: Sender<()>,
        go_on: Receiver<()>,
    ) -> Self {
        let pause = Refusal {
            after: Some(writes),
            pause: Some((reached, go_on)),
            ..Refusal::default()
        };
        Self {
            refusal: Arc::new(Mutex::new(pause)),
            ..self.as_administrator()
        }
    }

    /// The same PC for Windows, whose own writes are never refused.
    pub fn of_windows(&self) -> Self {
        Self {
            refusal: Arc::default(),
            ..self.as_administrator()
        }
    }

    /// The same PC for a process that Windows tells everything.
    pub fn as_administrator(&self) -> Self {
        Self {
            is_administrator: true,
            ..self.with_reads_of_its_own()
        }
    }

    /// The same PC for a process whose reads fail apart from those of the others.
    pub fn with_reads_of_its_own(&self) -> Self {
        Self {
            failing_read: Arc::default(),
            ..self.clone()
        }
    }

    /// Let `reads` more reads through and fail the one after them, once. `None` fails none.
    pub fn fail_read_after(&self, reads: Option<usize>) {
        *self.failing_read.lock().unwrap() = reads;
    }

    fn reads(&self) -> Result<()> {
        let mut left = self.failing_read.lock().unwrap();
        let is_due = *left == Some(0);
        *left = left.and_then(|left| left.checked_sub(1));
        anyhow::ensure!(!is_due, "this read failed");
        Ok(())
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    /// Let `writes` more writes through and refuse the one after them, and with `for_good` every
    /// later one too, as when the process ends there.
    pub fn refuse_after(&self, writes: usize, for_good: bool) {
        *self.refusal.lock().unwrap() = Refusal {
            after: Some(writes),
            for_good,
            ..Refusal::default()
        };
    }

    /// Let every write through again. Tells whether one was refused.
    pub fn refuse_none(&self) -> bool {
        std::mem::take(&mut *self.refusal.lock().unwrap()).refused
    }

    /// Count one more write, as every change to the world does. A test calls it for what it writes
    /// elsewhere, so that the refused write can be any of them.
    pub fn wrote(&self) -> Result<()> {
        let mut refusal = self.refusal.lock().unwrap();
        match refusal.after {
            None => return Ok(()),
            Some(0) => {}
            Some(left) => {
                refusal.after = Some(left - 1);
                return Ok(());
            }
        }
        if let Some((reached, go_on)) = refusal.pause.take() {
            refusal.after = None;
            let _ = reached.send(());
            let _ = go_on.recv();
            return Ok(());
        }
        refusal.refused = true;
        if !refusal.for_good {
            refusal.after = None;
        }
        anyhow::bail!("this write was refused")
    }

    /// The PC to hand to the settings.
    pub fn pc(&self) -> Pc {
        Pc {
            registry: Box::new(self.clone()),
            files: Box::new(self.clone()),
            services: Box::new(self.clone()),
            features: Box::new(self.clone()),
            tasks: Box::new(self.clone()),
            apps: Box::new(self.clone()),
            power: Box::new(self.clone()),
            explorer: Box::new(self.clone()),
            scripts: Box::new(self.clone()),
            announcer: Box::new(self.clone()),
            folders: Folders {
                programs: "C:\\Users\\Fake\\Programs".into(),
                usual_programs: "C:\\Users\\Fake\\Programs".into(),
                startup: "C:\\Users\\Fake\\Startup".into(),
                common_startup: "C:\\ProgramData\\Startup".into(),
                pinned: "C:\\Users\\Fake\\User Pinned".into(),
                taskbar: "C:\\Users\\Fake\\Local\\nix-win\\taskbar".into(),
                nova_nix: "C:\\Users\\Fake\\Local\\nova-nix".into(),
            },
            user_sid: "S-1-5-21-1-2-3-1001".into(),
        }
    }
}

fn id(key: &Key) -> String {
    key.to_string().to_lowercase()
}

impl Registry for FakePc {
    fn get(&self, key: &Key, name: &str) -> Result<Option<RawValue>> {
        self.reads()?;
        let world = self.world();
        let found = world
            .registry
            .get(&id(key))
            .and_then(|values| values.get(&name.to_lowercase()));
        Ok(found.map(|(_, value)| value.clone()))
    }

    fn set(&self, key: &Key, name: &str, value: &RawValue) -> Result<()> {
        self.wrote()?;
        let mut world = self.world();
        for made in key.chain() {
            world.registry.entry(id(&made)).or_default();
        }
        world
            .registry
            .entry(id(key))
            .or_default()
            .insert(name.to_lowercase(), (name.to_string(), value.clone()));
        Ok(())
    }

    fn delete_value(&self, key: &Key, name: &str) -> Result<()> {
        self.wrote()?;
        if let Some(values) = self.world().registry.get_mut(&id(key)) {
            values.remove(&name.to_lowercase());
        }
        Ok(())
    }

    fn key_exists(&self, key: &Key) -> Result<bool> {
        Ok(self.world().registry.contains_key(&id(key)))
    }

    fn delete_key_if_empty(&self, key: &Key) -> Result<()> {
        self.wrote()?;
        let mut world = self.world();
        let below = format!("{}\\", id(key));
        let has_keys = world.registry.keys().any(|other| other.starts_with(&below));
        let has_values = world.registry.get(&id(key)).is_some_and(|v| !v.is_empty());
        if !has_keys && !has_values {
            world.registry.remove(&id(key));
        }
        Ok(())
    }

    fn check_write(&self, _: &Key) -> Result<()> {
        Ok(())
    }

    fn list(&self, key: &Key) -> Result<Option<Listing>> {
        let world = self.world();
        let Some(values) = world.registry.get(&id(key)) else {
            return Ok(None);
        };
        let below = format!("{}\\", id(key));
        Ok(Some(Listing {
            values: values.values().cloned().collect(),
            keys: world
                .registry
                .keys()
                .filter_map(|other| other.strip_prefix(&below))
                .filter(|rest| !rest.contains('\\'))
                .map(str::to_string)
                .collect(),
        }))
    }
}

fn path_id(path: &Path) -> String {
    path.display().to_string().to_lowercase()
}

impl FakePc {
    /// Give a file another time of its last write, such as that of a copy that was put back.
    pub fn set_written_at(&self, path: &Path, time: u64) {
        self.times.lock().unwrap().of.insert(path_id(path), time);
    }

    /// Make a folder and those above it.
    pub fn add_folder(&self, path: impl AsRef<Path>) {
        let mut world = self.world();
        let above = path.as_ref().ancestors();
        for folder in above.filter(|folder| folder.parent().is_some()) {
            world.folders.insert(path_id(folder));
        }
    }
}

impl Files for FakePc {
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        self.reads()?;
        let world = self.world();
        Ok(world
            .files
            .get(&path_id(path))
            .map(|(_, bytes)| bytes.clone()))
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        check_no_link(self, path)?;
        self.wrote()?;
        self.add_folder(path.parent().context("not a file")?);
        let file = (path.to_path_buf(), bytes.to_vec());
        self.world().files.insert(path_id(path), file);
        let mut times = self.times.lock().unwrap();
        times.now += 10;
        let now = times.now;
        times.of.insert(path_id(path), now);
        Ok(())
    }

    fn remove(&self, path: &Path) -> Result<()> {
        self.wrote()?;
        self.world().files.remove(&path_id(path));
        self.world().symbolic_links.remove(&path_id(path));
        self.times.lock().unwrap().of.remove(&path_id(path));
        Ok(())
    }

    fn written_at(&self, path: &Path) -> Result<Option<u64>> {
        Ok(self.times.lock().unwrap().of.get(&path_id(path)).copied())
    }

    fn make_newer(&self, path: &Path) -> Result<()> {
        self.wrote()?;
        let mut times = self.times.lock().unwrap();
        *times.of.get_mut(&path_id(path)).context("no such file")? += 1;
        Ok(())
    }

    fn is_file(&self, path: &Path) -> Result<bool> {
        Ok(self.world().files.contains_key(&path_id(path)))
    }

    fn is_symbolic_link(&self, path: &Path) -> Result<bool> {
        Ok(self.world().symbolic_links.contains(&path_id(path)))
    }

    fn is_folder(&self, path: &Path) -> Result<bool> {
        Ok(path.parent().is_none() || self.world().folders.contains(&path_id(path)))
    }

    fn list(&self, folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
        let below = format!("{}\\", path_id(folder));
        let depth = folder.components().count();
        let world = self.world();
        let inside = world.files.iter().filter(|(id, _)| id.starts_with(&below));
        Ok(inside
            .map(|(_, (path, bytes))| (path.components().skip(depth).collect(), bytes.clone()))
            .collect())
    }

    fn remove_folder_if_empty(&self, folder: &Path) -> Result<()> {
        self.wrote()?;
        let mut world = self.world();
        let below = format!("{}\\", path_id(folder));
        let used = world.files.keys().any(|file| file.starts_with(&below))
            || world.folders.iter().any(|f| f.starts_with(&below));
        if !used {
            world.folders.remove(&path_id(folder));
        }
        Ok(())
    }

    fn read_link(&self, path: &Path) -> Result<Option<Link>> {
        let bytes = Files::read(self, path)?.unwrap_or_default();
        Ok(serde_json::from_slice(&bytes).ok())
    }

    fn write_link(&self, path: &Path, link: &Link) -> Result<()> {
        self.write(path, &serde_json::to_vec(link)?)
    }
}

impl FakePc {
    fn service<T>(&self, name: &str, change: impl FnOnce(&mut FakeService) -> T) -> Result<T> {
        let mut world = self.world();
        let service = world.services.get_mut(&name.to_lowercase());
        Ok(change(service.context("no such service")?))
    }
}

impl Services for FakePc {
    fn start_type(&self, name: &str) -> Result<Option<StartType>> {
        self.reads()?;
        let world = self.world();
        let service = world.services.get(&name.to_lowercase());
        Ok(service.map(|service| service.startup_type))
    }

    fn is_program(&self, name: &str) -> Result<bool> {
        let world = self.world();
        let service = world.services.get(&name.to_lowercase());
        Ok(service.is_none_or(|service| !service.driver))
    }

    fn is_running(&self, name: &str) -> Result<Option<bool>> {
        let hidden = self.world().hidden_services.contains(&name.to_lowercase());
        self.service(name, |service| {
            (self.is_administrator || !hidden).then_some(service.running)
        })
    }

    fn set_start_type(&self, name: &str, start: StartType) -> Result<()> {
        // As on Windows, where the delay is a second write.
        let was = self.start_type(name)?;
        let was_automatic = [StartType::Automatic, start].map(Some).contains(&was);
        if start == StartType::AutomaticDelayed && !was_automatic {
            self.wrote()?;
            self.service(name, |service| service.startup_type = StartType::Automatic)?;
        }
        self.wrote()?;
        self.service(name, |service| service.startup_type = start)
    }

    fn set_running(&self, name: &str, running: bool) -> Result<()> {
        self.wrote()?;
        self.service(name, |service| {
            anyhow::ensure!(
                !running || service.startup_type != StartType::Disabled,
                "Windows doesn't start a disabled service"
            );
            service.running = running;
            Ok(())
        })?
    }
}

impl Features for FakePc {
    fn is_on(&self, name: &str) -> Result<Option<bool>> {
        Ok(self.world().features.get(&name.to_lowercase()).copied())
    }

    fn set(&self, name: &str, on: bool) -> Result<bool> {
        self.wrote()?;
        self.world().features.insert(name.to_lowercase(), on);
        Ok(true)
    }
}

// Windows writes it into the task. One that was never turned off can do without.
fn with_enabled(xml: &str, on: bool) -> String {
    let end = format!("<Enabled>{on}</Enabled></Settings>");
    without_enabled(xml).replace("</Settings>", &end)
}

impl Tasks for FakePc {
    fn get(&self, path: &str) -> Result<Option<FoundTask>> {
        self.reads()?;
        let found = self.world().tasks.get(&path.to_lowercase()).cloned();
        Ok(found.map(|mut task| {
            if !task.enabled || task.xml != without_enabled(&task.xml) {
                task.xml = with_enabled(&task.xml, task.enabled);
            }
            task
        }))
    }

    fn check(&self, _: &str) -> Result<()> {
        Ok(())
    }

    fn register(&self, path: &str, xml: &str) -> Result<()> {
        self.wrote()?;
        let task = FoundTask {
            enabled: xml == without_enabled(xml) || xml != with_enabled(xml, false),
            xml: xml.to_string(),
        };
        self.world().tasks.insert(path.to_lowercase(), task);
        Ok(())
    }

    fn set_enabled(&self, path: &str, enabled: bool) -> Result<()> {
        self.wrote()?;
        let mut world = self.world();
        let task = world.tasks.get_mut(&path.to_lowercase());
        let task = task.context("no such task")?;
        task.enabled = enabled;
        task.xml = with_enabled(&task.xml, enabled);
        Ok(())
    }

    fn delete(&self, path: &str) -> Result<()> {
        self.wrote()?;
        self.world().tasks.remove(&path.to_lowercase());
        Ok(())
    }

    fn folder_exists(&self, path: &str) -> Result<bool> {
        Ok(self.world().task_folders.contains(&path.to_lowercase()))
    }

    fn create_folder(&self, path: &str) -> Result<()> {
        self.wrote()?;
        self.world().task_folders.insert(path.to_lowercase());
        Ok(())
    }

    fn delete_folder_if_empty(&self, path: &str) -> Result<()> {
        self.wrote()?;
        let mut world = self.world();
        let below = format!("{}\\", path.to_lowercase());
        let used = world.tasks.keys().any(|task| task.starts_with(&below))
            || world.task_folders.iter().any(|f| f.starts_with(&below));
        if !used {
            world.task_folders.remove(&path.to_lowercase());
        }
        Ok(())
    }
}

fn packages(of: &BTreeSet<String>, name: &str) -> Vec<String> {
    let start = format!("{}_", name.to_lowercase());
    of.iter()
        .filter(|package| package.to_lowercase().starts_with(&start))
        .cloned()
        .collect()
}

impl Apps for FakePc {
    fn installed(&self, name: &str) -> Result<Vec<String>> {
        Ok(packages(&self.world().installed, name))
    }

    fn remove(&self, full_name: &str) -> Result<()> {
        self.wrote()?;
        self.world().installed.remove(full_name);
        Ok(())
    }

    fn provisioned(&self, name: &str) -> Result<Vec<String>> {
        Ok(packages(&self.world().provisioned, name))
    }

    fn deprovision(&self, full_name: &str) -> Result<()> {
        self.wrote()?;
        self.world().provisioned.remove(full_name);
        Ok(())
    }
}

impl Power for FakePc {
    fn can_hibernate(&self) -> Result<bool> {
        Ok(self.world().hibernate)
    }

    fn set_hibernate(&self, on: bool) -> Result<()> {
        self.wrote()?;
        self.world().hibernate = on;
        Ok(())
    }
}

impl FakePc {
    /// `exit` and `start` of Explorer and `announce` of changed variables, in their order.
    pub fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }

    fn called(&self, call: &'static str) -> Result<()> {
        self.calls.lock().unwrap().push(call);
        Ok(())
    }
}

impl Explorer for FakePc {
    fn shell(&self) -> Result<Shell> {
        Ok(self.world().shell)
    }

    fn exit(&self, _: u32) -> Result<u32> {
        let opened = self.world().opens_later;
        if opened == 0 {
            self.called("exit")?;
        }
        Ok(opened)
    }

    fn start(&self) -> Result<()> {
        self.called("start")
    }

    fn wait(&self) {
        let mut world = self.world();
        world.unknown_apps.values_mut().for_each(|left| *left -= 1);
        world.unknown_apps.retain(|_, left| *left > 0);
    }

    fn has_app(&self, id: &str) -> Result<bool> {
        Ok(!self.world().unknown_apps.contains_key(id))
    }
}

impl Announcer for FakePc {
    fn environment_changed(&self) {
        self.calls.lock().unwrap().push("announce");
    }
}

/// `exit 5` exits with that code; any other text is fine.
impl Scripts for FakePc {
    fn run(&self, text: &str) -> Result<ScriptRun> {
        self.wrote()?;
        self.world().scripts.push(text.to_string());
        let code = text.strip_prefix("exit ").map(str::parse);
        Ok(ScriptRun {
            exit_code: Some(code.transpose()?.unwrap_or(0)),
            output: format!("ran: {text}"),
        })
    }
}

/// Repeatable random numbers (xorshift64*), so that a failing case can be run again.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % end
    }

    pub fn chance(&mut self) -> bool {
        self.below(2) == 0
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn bytes(&mut self, most: usize) -> Vec<u8> {
        let length = self.below(most + 1);
        (0..length).map(|_| self.below(256) as u8).collect()
    }

    /// Any type and bytes, also types Windows doesn't define and bytes that don't fit the type.
    pub fn raw_value(&mut self) -> RawValue {
        const KINDS: [u32; 15] = [
            0,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            9,
            10,
            11,
            12,
            0x4242,
            0xFFFF_0012,
        ];
        RawValue {
            kind: *self.pick(&KINDS),
            bytes: self.bytes(40),
        }
    }
}

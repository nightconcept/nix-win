//! An Explorer in memory, which reads the layout of the taskbar as Windows' own does.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};

use super::FakePc;
use crate::Pc;
use crate::explorer::{Explorer, Shell};
use crate::registry::{Key, RawValue};
use crate::taskbar::{LAYOUT, PINNED, READ_TIME, TASKBAND, Taskbar};

/// What goes wrong at the next restart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fault {
    ExitFails,
    StartFailsAfterPinning,
    /// Explorer reads the layout only after so many waits.
    ReadsAfter(usize),
    /// As a Windows that doesn't tell which layout it read.
    TellsNoTime,
    /// Its key changes at every wait.
    NeverQuiet,
    /// It saves one more pin of the user, `Mine`, as it exits.
    PinsAsItExits,
}

pub type NextFault = Arc<Mutex<Option<Fault>>>;

type Look = Box<dyn FnMut() + Send>;

/// An Explorer that pins what a changed layout names as it starts, and keeps the pins that the
/// user made since the last one. It drops a pin whose link isn't there, and gives the pins of the layout
/// links of its own. Asking it to exit or to start counts as a write of nix-win; what it writes
/// itself is never refused.
#[derive(Clone)]
pub struct Pinning {
    fake: FakePc,
    windows: FakePc,
    fault: NextFault,
    now: Arc<Mutex<Now>>,
    look: Arc<Mutex<Option<Look>>>,
}

#[derive(Default)]
struct Now {
    /// The lines of the pins in the layout that Explorer read last.
    read: Option<Vec<String>>,
    /// What the Explorer that runs now has, and for how many waits.
    trouble: Option<(Fault, usize)>,
    is_down: bool,
}

impl Pinning {
    pub fn new(fake: &FakePc) -> Self {
        Self {
            fake: fake.clone(),
            windows: fake.of_windows(),
            fault: NextFault::default(),
            now: Arc::default(),
            look: Arc::default(),
        }
    }

    pub fn next_has(&self, fault: Fault) {
        *self.fault.lock().unwrap() = Some(fault);
    }

    /// Do this at each start, before it reads anything.
    pub fn at_each_start(&self, look: impl FnMut() + Send + 'static) {
        *self.look.lock().unwrap() = Some(Box::new(look));
    }

    /// A PC with a taskbar.
    pub fn on(fake: &FakePc) -> Pc {
        Self::with_faults(fake).0
    }

    pub fn with_faults(fake: &FakePc) -> (Pc, NextFault) {
        fake.world().shell.taskbar_process = 1;
        let explorer = Self::new(fake);
        let fault = explorer.fault.clone();
        (explorer.pc(), fault)
    }

    pub fn pc(&self) -> Pc {
        Pc {
            explorer: Box::new(self.clone()),
            ..self.fake.pc()
        }
    }

    /// Whether something ended Explorer and nothing started it again.
    pub fn is_down(&self) -> bool {
        self.now.lock().unwrap().is_down
    }

    /// The user signs in, or starts Explorer. Tells whether it read a layout.
    pub fn sign_in(&self) -> bool {
        self.begin(None).unwrap()
    }

    fn begin(&self, fault: Option<Fault>) -> Result<bool> {
        self.windows.start()?;
        if let Some(look) = &mut *self.look.lock().unwrap() {
            look();
        }
        self.windows.world().shell.taskbar_process += 1;
        let mut now = self.now.lock().unwrap();
        now.is_down = false;
        now.trouble = fault.map(|fault| (fault, 0));
        self.drop_pins_without_a_link()?;
        match fault {
            Some(Fault::ReadsAfter(_)) => Ok(false),
            _ => self.pin_the_layout(&mut now, fault != Some(Fault::TellsNoTime)),
        }
    }

    fn drop_pins_without_a_link(&self) -> Result<()> {
        let pc = self.windows.pc();
        let pins = pins_of(&pc);
        let mut left = pins.clone();
        left.retain(|pin| pc.files.is_file(&link_of(&pc, pin)).unwrap());
        if left != pins {
            band(&pc, "", "Favorites", &serde_json::to_vec(&left)?);
        }
        Ok(())
    }

    fn pin_the_layout(&self, now: &mut Now, tells_time: bool) -> Result<bool> {
        let pc = self.windows.pc();
        let path = pc.folders.taskbar.join(LAYOUT);
        let layout = pc.files.read(&path)?;
        let (true, Some(layout)) = (Taskbar::policy_is_on(&pc)?, layout) else {
            return Ok(false);
        };
        let time = pc.files.written_at(&path)?.unwrap();
        if band_value(&pc, READ_TIME) == Some(time.to_le_bytes().into()) {
            return Ok(false);
        }
        if tells_time {
            band(&pc, "", READ_TIME, &time.to_le_bytes());
        }
        let layout = String::from_utf8(layout)?;
        // With its generation, since a pin with another one is new.
        let lines = layout.lines().filter(|line| line.contains("PinGeneration"));
        let lines: Vec<String> = lines.map(str::to_string).collect();
        let names = |lines: &[String]| -> Vec<String> {
            let names = lines.iter().filter_map(|line| line.split('"').nth(1));
            names.map(str::to_string).collect()
        };
        if band_value(&pc, "EnterprisePinData").is_none() {
            now.read = None;
        }
        if now.read.as_ref() == Some(&lines) {
            return Ok(true);
        }
        let named = names(&lines);
        let users = match now.read.replace(lines) {
            Some(last) => {
                let ours = [names(&last), named.clone()].concat();
                let pins = pins_of(&pc).into_iter();
                pins.filter(|pin| !ours.contains(pin)).collect()
            }
            None => Vec::new(),
        };
        set_pins(&pc, &[named.clone(), users].concat());
        for pin in named {
            let link = format!("{pin} of the layout");
            pc.files.write(&link_of(&pc, &pin), link.as_bytes())?;
        }
        band(&pc, "", "EnterprisePinData", &[1]);
        Ok(true)
    }
}

impl Explorer for Pinning {
    fn shell(&self) -> Result<Shell> {
        self.fake.shell()
    }

    fn has_app(&self, id: &str) -> Result<bool> {
        self.fake.has_app(id)
    }

    fn exit(&self, process: u32) -> Result<u32> {
        if *self.fault.lock().unwrap() == Some(Fault::ExitFails) {
            bail!("Explorer didn't exit");
        }
        self.fake.wrote()?;
        let opened = self.fake.exit(process)?;
        self.now.lock().unwrap().is_down = opened == 0;
        if opened == 0 && *self.fault.lock().unwrap() == Some(Fault::PinsAsItExits) {
            let pc = self.windows.pc();
            set_pins(&pc, &[pins_of(&pc), vec!["Mine".into()]].concat());
        }
        Ok(opened)
    }

    fn start(&self) -> Result<()> {
        let fault = self.fault.lock().unwrap().take();
        if !self.is_down() {
            return Ok(());
        }
        self.fake.wrote()?;
        self.begin(fault)?;
        match fault {
            Some(Fault::StartFailsAfterPinning) => bail!("no taskbar came back"),
            _ => Ok(()),
        }
    }

    fn wait(&self) {
        self.fake.wait();
        let mut now = self.now.lock().unwrap();
        let Some((fault, waits)) = &mut now.trouble else {
            return;
        };
        *waits += 1;
        match *fault {
            Fault::ReadsAfter(late) if *waits == late => {
                self.pin_the_layout(&mut now, true).unwrap();
            }
            Fault::NeverQuiet => {
                let count = waits.to_le_bytes();
                band(&self.windows.pc(), "", "FavoritesChanges", &count);
            }
            _ => {}
        }
    }
}

/// Another Explorer than the one that runs, as at the next sign-in.
pub fn restart_unseen(pc: &Pc) {
    pc.explorer.exit(0).unwrap();
    pc.explorer.start().unwrap();
}

/// Write one of the values in which Explorer keeps the pins.
pub fn band(pc: &Pc, key: &str, name: &str, bytes: &[u8]) {
    let key = Key::parse(&format!("{TASKBAND}{key}")).unwrap();
    pc.registry
        .set(&key, name, &RawValue::binary(bytes))
        .unwrap();
}

fn band_value(pc: &Pc, name: &str) -> Option<Vec<u8>> {
    let key = Key::parse(TASKBAND).unwrap();
    let value = pc.registry.get(&key, name).unwrap();
    value.map(|value| value.bytes)
}

pub fn pins_of(pc: &Pc) -> Vec<String> {
    band_value(pc, "Favorites")
        .and_then(|list| serde_json::from_slice(&list).ok())
        .unwrap_or_default()
}

/// The link beside a pin.
fn link_of(pc: &Pc, pin: &str) -> PathBuf {
    let name = format!("{}.lnk", pin.replace(['\\', ':'], "_"));
    pc.folders.pinned.join(PINNED[0]).join(name)
}

/// Pin these and no others. A pin that was there keeps its link.
pub fn set_pins(pc: &Pc, pins: &[String]) {
    band(pc, "", "Favorites", &serde_json::to_vec(pins).unwrap());
    let folder = pc.folders.pinned.join(PINNED[0]);
    let links: Vec<PathBuf> = pins.iter().map(|pin| link_of(pc, pin)).collect();
    for link in pc.files.list(&folder).unwrap().into_keys() {
        let link = folder.join(link);
        if !links.contains(&link) {
            pc.files.remove(&link).unwrap();
        }
    }
    for (pin, link) in pins.iter().zip(links) {
        if !pc.files.is_file(&link).unwrap() {
            pc.files.write(&link, pin.as_bytes()).unwrap();
        }
    }
}

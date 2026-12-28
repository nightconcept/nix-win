use std::cell::RefCell;
use std::io;

use anyhow::Result;

use crate::winget::{Entry, WindowsApps, entry_id};
use crate::{Cmd, Output, Runner};

pub struct Fake {
    answer: Box<dyn Fn(&Cmd) -> Output>,
    pub ran: RefCell<Vec<Cmd>>,
}

impl Fake {
    pub fn new(answer: impl Fn(&Cmd) -> Output + 'static) -> Self {
        Self {
            answer: Box::new(answer),
            ran: RefCell::default(),
        }
    }

    pub fn lines(&self) -> Vec<String> {
        let line = |cmd: &Cmd| {
            let program = cmd.program.to_string_lossy().into_owned();
            [vec![program], cmd.args.clone()].concat().join(" ")
        };
        self.ran.borrow().iter().map(line).collect()
    }
}

impl Runner for Fake {
    fn run(&self, cmd: &Cmd) -> io::Result<Output> {
        self.ran.borrow_mut().push(cmd.clone());
        Ok((self.answer)(cmd))
    }
}

/// Windows' lists of installed apps as a test has them.
pub struct Lists(pub Box<dyn Fn() -> Result<Vec<Entry>>>);

impl Lists {
    pub fn new(read: impl Fn() -> Result<Vec<Entry>> + 'static) -> Self {
        Self(Box::new(read))
    }
}

impl WindowsApps for Lists {
    fn read(&self) -> Result<Vec<Entry>> {
        (self.0)()
    }
}

/// A PC on which no install changes Windows' lists.
pub struct Unchanging;

impl WindowsApps for Unchanging {
    fn read(&self) -> Result<Vec<Entry>> {
        Ok(vec![listed(r"ARP\User\X64\App", "App", r"C:\App")])
    }
}

pub fn listed(id: &str, name: &str, folder: &str) -> Entry {
    Entry {
        id: entry_id(id).expect("a local identifier of winget"),
        name: name.into(),
        folder: folder.into(),
        uninstall: Vec::new(),
        icon: String::new(),
    }
}

/// The same, with the command that uninstalls it.
pub fn uninstalled_by(command: &str, entry: Entry) -> Entry {
    Entry {
        uninstall: vec![String::new(), command.into()],
        ..entry
    }
}

pub fn exit(code: i32, stdout: &str) -> Output {
    Output {
        code,
        stdout: stdout.into(),
        stderr: Vec::new(),
    }
}

pub fn ok(stdout: &str) -> Output {
    exit(0, stdout)
}

/// The same numbers on every run.
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    /// Each of the names with this chance.
    pub fn some(&mut self, names: &[&str], percent: usize) -> Vec<String> {
        let mut names = names.to_vec();
        names.retain(|_| self.chance(percent));
        names.into_iter().map(Into::into).collect()
    }
}

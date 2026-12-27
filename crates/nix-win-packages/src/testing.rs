use std::cell::RefCell;
use std::io;

use crate::{Cmd, Output, Runner};

/// A runner that records every command and answers from a function.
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

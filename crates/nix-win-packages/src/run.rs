use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::redact;

/// A command to run. A `None` in `env` removes the variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, Option<String>)>,
    pub stdin: Option<String>,
}

impl Cmd {
    pub fn new(program: &Path) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            stdin: None,
        }
    }

    pub fn args<S: Into<String>>(mut self, args: impl IntoIterator<Item = S>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn env(mut self, name: &str, value: impl Into<String>) -> Self {
        self.env.push((name.into(), Some(value.into())));
        self
    }

    pub fn env_remove(mut self, name: &str) -> Self {
        self.env.push((name.into(), None));
        self
    }

    pub fn stdin(mut self, text: String) -> Self {
        self.stdin = Some(text);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == 0
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// The same output without `secret`. [`reason`](Self::reason) cuts the text, and half a secret would
    /// not be recognised after that.
    pub(crate) fn without(&self, secret: &str) -> Self {
        let clean = |bytes: &[u8]| {
            let text = String::from_utf8_lossy(bytes);
            text.replace(secret, "<token>").into_bytes()
        };
        Self {
            code: self.code,
            stdout: clean(&self.stdout),
            stderr: clean(&self.stderr),
        }
    }

    /// The lines that say what went wrong, short and without credentials.
    pub fn reason(&self) -> String {
        const LIMIT: usize = 300;
        let all = [self.text(), String::from_utf8_lossy(&self.stderr).into()].concat();
        let all = strip_colours(&all);
        let lines: Vec<&str> = all
            .split(['\n', '\r'])
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.eq_ignore_ascii_case("error"))
            .collect();
        let telling: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| {
                let line = line.to_ascii_lowercase();
                ["error", "fatal", "exception"]
                    .iter()
                    .any(|word| line.contains(word))
            })
            .take(3)
            .collect();
        let picked = if telling.is_empty() {
            &lines[lines.len().saturating_sub(2)..]
        } else {
            &telling
        };
        let text = redact(&picked.join("; "));
        match text.char_indices().nth(LIMIT) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None if text.is_empty() => format!("exit code {}", self.code),
            None => text,
        }
    }
}

fn strip_colours(text: &str) -> String {
    let mut pieces = text.split("\u{1b}[");
    let mut plain = pieces.next().unwrap_or_default().to_string();
    for piece in pieces {
        let end = piece.find(|c: char| c.is_ascii_alphabetic());
        plain += end.map_or("", |end| &piece[end + 1..]);
    }
    plain
}

/// Runs every command this crate needs. Tests replace it.
pub trait Runner {
    fn run(&self, cmd: &Cmd) -> io::Result<Output>;
}

/// Runs commands for real, with no window input and all output captured.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, cmd: &Cmd) -> io::Result<Output> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in &cmd.env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let output = match &cmd.stdin {
            None => command.stdin(Stdio::null()).output()?,
            Some(text) => {
                let mut child = command.stdin(Stdio::piped()).spawn()?;
                let mut stdin = child.stdin.take().expect("stdin was piped");
                let text = text.clone();
                // Written from a thread: a child that fills its output pipe stops reading its input.
                let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
                let output = child.wait_with_output()?;
                writer.join().expect("the stdin writer does not panic")?;
                output
            }
        };
        Ok(Output {
            code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

pub(crate) fn run(runner: &dyn Runner, cmd: &Cmd, what: &str) -> Result<Output> {
    runner
        .run(cmd)
        .with_context(|| format!("couldn't run {what} ({})", cmd.program.display()))
}

pub(crate) fn run_ok(runner: &dyn Runner, cmd: &Cmd, what: &str) -> Result<Output> {
    check(run(runner, cmd, what)?, what)
}

pub(crate) fn check(output: Output, what: &str) -> Result<Output> {
    if !output.success() {
        bail!("{what} failed: {}", output.reason());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_short_and_has_no_credentials() {
        let output = Output {
            code: 1,
            stdout: b"Checking\n\x1b[31;1mERROR\x1b[0m can't reach https://me:s3cret@h/x\n"
                .to_vec(),
            stderr: "error ".repeat(200).into_bytes(),
        };
        let reason = output.reason();
        assert!(
            reason.starts_with("ERROR can't reach https://h/x"),
            "{reason}"
        );
        assert!(!reason.contains("s3cret"));
        assert!(reason.chars().count() <= 301);
        let silent = Output {
            code: 7,
            ..Output::default()
        };
        assert_eq!(silent.reason(), "exit code 7");
    }

    #[test]
    fn large_input_and_output_do_not_deadlock() {
        let text = "a line of text\n".repeat(20_000);
        let cmd = Cmd::new(Path::new("findstr.exe")).args(["a"]).stdin(text);
        let output = SystemRunner.run(&cmd).unwrap();
        assert_eq!(output.text().lines().count(), 20_000);
    }
}

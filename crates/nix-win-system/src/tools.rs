use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn directory(ask: unsafe fn(Option<&mut [u16]>) -> u32) -> Result<PathBuf> {
    let mut buffer = [0u16; 512];
    // SAFETY: both functions passed here fill the buffer they are given, up to its length.
    let length = unsafe { ask(Some(&mut buffer)) } as usize;
    if length == 0 || length > buffer.len() {
        bail!("Windows didn't name its own folder");
    }
    Ok(PathBuf::from(String::from_utf16(&buffer[..length])?))
}

/// `C:\Windows\System32`, from Windows itself: the user can change environment variables.
pub fn system32() -> Result<PathBuf> {
    directory(GetSystemDirectoryW)
}

/// Starts Windows' own programs by their full path.
#[derive(Debug, Clone, Default)]
pub struct Tools {
    /// The whole environment of what is started. `None` passes on this program's own.
    pub environment: Option<Vec<(String, String)>>,
}

impl Tools {
    pub fn command(&self, program: impl Into<PathBuf>) -> Command {
        let mut command = Command::new(program.into());
        command
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null());
        match &self.environment {
            Some(environment) => {
                command.env_clear().envs(environment.iter().cloned());
            }
            // PowerShell 7 puts its modules here, and Windows PowerShell can't load them.
            None => {
                command.env_remove("PSModulePath");
            }
        }
        command
    }

    /// Run a program of `System32` and give what it printed, whatever its exit code.
    pub fn run(&self, program: &str, args: &[&str]) -> Result<Output> {
        self.command(system32()?.join(program))
            .args(args)
            .output()
            .with_context(|| format!("start {program}"))
    }

    pub fn windows_powershell(&self, script: &str) -> Result<String> {
        let args = ["-NoProfile", "-NonInteractive", "-Command", script];
        let output = self.run("WindowsPowerShell\\v1.0\\powershell.exe", &args)?;
        succeeded(&output, "Windows PowerShell")?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

pub fn succeeded(output: &Output, what: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    bail!(
        "{what} failed ({}): {} {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

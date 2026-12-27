use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};

use crate::environment::MACHINE;
use crate::registry::{Key, LiveRegistry, Registry};
use crate::script::program_files;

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

fn windows_dir() -> Result<PathBuf> {
    directory(GetSystemWindowsDirectoryW)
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

/// The environment for what the administrator process starts, made without this process's own: the
/// user can set variables that load code into a program, such as `COR_PROFILER`.
pub fn administrator_environment(folder: &Path) -> Result<Vec<(String, String)>> {
    let registry = LiveRegistry::new();
    let windows = windows_dir()?.display().to_string();
    let files = program_files(&registry)?.display().to_string();
    let drive = windows[..2].to_string();
    let machine = registry.get(&Key::parse(MACHINE)?, "Path")?;
    let machine = machine.and_then(|path| path.as_text()).unwrap_or_default();
    let known = [
        ("%systemroot%", &windows),
        ("%windir%", &windows),
        ("%programfiles%", &files),
    ];
    let path: Vec<String> = machine
        .split(';')
        .map(|entry| {
            let lower = entry.to_ascii_lowercase();
            let named = known.iter().find(|(name, _)| lower.starts_with(name));
            match named {
                Some((name, value)) => format!("{value}{}", &entry[name.len()..]),
                None => entry.to_string(),
            }
        })
        .filter(|entry| !entry.is_empty() && !entry.contains('%'))
        .collect();
    let folder = folder.display().to_string();
    let variables = [
        ("SystemRoot", windows.clone()),
        ("windir", windows.clone()),
        ("SystemDrive", drive.clone()),
        ("ComSpec", format!("{windows}\\System32\\cmd.exe")),
        ("PATH", path.join(";")),
        ("PATHEXT", ".COM;.EXE;.BAT;.CMD".into()),
        ("TEMP", folder.clone()),
        ("TMP", folder),
        ("ProgramData", format!("{drive}\\ProgramData")),
        ("ProgramFiles", files.clone()),
        ("ProgramW6432", files.clone()),
        ("ProgramFiles(x86)", format!("{files} (x86)")),
        ("CommonProgramFiles", format!("{files}\\Common Files")),
        ("OS", "Windows_NT".into()),
        ("PROCESSOR_ARCHITECTURE", processor().into()),
    ];
    Ok(variables
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect())
}

fn processor() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "ARM64"
    } else {
        "AMD64"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_own_programs_work_in_the_environment_of_the_administrator() {
        let temp = tempfile::tempdir().unwrap();
        let tools = Tools {
            environment: Some(administrator_environment(temp.path()).unwrap()),
        };
        let printed = tools
            .windows_powershell(
                "$env:COR_PROFILER; $env:USERPROFILE; $env:TEMP; (Get-Item .).Exists",
            )
            .unwrap();
        let lines: Vec<&str> = printed.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines, [temp.path().to_str().unwrap(), "True"]);
        let found = tools.run("where.exe", &["cmd.exe"]).unwrap();
        succeeded(&found, "where").unwrap();
    }
}

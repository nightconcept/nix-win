//! Programs that nix-win waits for, and that must not go on changing the PC without it.

use std::io::{Result, Write};
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::core::PCWSTR;

use crate::win::Handle;

/// Run a program that Windows ends when this process ends, however that happens. What the program
/// itself starts goes on.
pub fn output_with_us(command: &mut Command) -> Result<Output> {
    output_of(command, None)
}

/// [`output_with_us`], for a program that reads `input`.
pub fn output_with_us_for(command: &mut Command, input: &str) -> Result<Output> {
    output_of(command, Some(input))
}

fn output_of(command: &mut Command, input: Option<&str>) -> Result<Output> {
    let mut child = command
        .stdin(input.map_or_else(Stdio::null, |_| Stdio::piped()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let _job = end_with_us(&child);
    let Some((mut stdin, text)) = child.stdin.take().zip(input) else {
        return child.wait_with_output();
    };
    // Written from a thread: a child that fills its output pipe stops reading its input.
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(text.as_bytes()));
        let output = child.wait_with_output()?;
        writer.join().expect("the stdin writer does not panic")?;
        Ok(output)
    })
}

/// [`output_with_us`], for a program that already has a place for its output.
pub fn status_with_us(command: &mut Command) -> Result<ExitStatus> {
    let mut child = command.spawn()?;
    let _job = end_with_us(&child);
    child.wait()
}

// Closing the last handle of the job ends the process in it, and Windows closes ours when this
// process ends. A process that is over by now can't join a job, so an error says nothing.
fn end_with_us(child: &Child) -> Option<Handle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    // SAFETY: `limits` has the size that is given and outlives the call, and both handles are open.
    unsafe {
        let job = Handle(CreateJobObjectW(None, PCWSTR::null()).ok()?);
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
        .ok()?;
        AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())).ok()?;
        Some(job)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::script::{LiveScripts, Scripts};
    use crate::tools::Tools;

    const STAND_IN: &str = "NIX_WIN_TEST_RUNS_A_SCRIPT_IN";
    const AS_TOOL: &str = "NIX_WIN_TEST_RUNS_IT_AS_A_TOOL";

    #[test]
    fn stand_in_that_runs_a_script() {
        let Some(folder) = std::env::var_os(STAND_IN).map(PathBuf::from) else {
            return;
        };
        let at = |name: &str| folder.join(name).display().to_string();
        let script = format!(
            "Set-Content '{}' ''\nwhile (-not (Test-Path '{}')) {{ Start-Sleep -Milliseconds 20 }}\n\
             Set-Content '{}' ''",
            at("runs"),
            at("go on"),
            at("wrote")
        );
        let tools = Tools::default();
        match std::env::var_os(AS_TOOL) {
            Some(_) => drop(tools.windows_powershell(&script).unwrap()),
            None => {
                let scripts = LiveScripts::new(tools, folder.clone(), false);
                scripts.run(&script).unwrap();
            }
        }
        std::fs::write(folder.join("told"), "").unwrap();
    }

    #[test]
    fn a_program_ends_with_the_process_that_waits_for_it() {
        for (kill, as_tool) in [(false, false), (true, false), (false, true), (true, true)] {
            let temp = tempfile::tempdir().unwrap();
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child::tests::stand_in_that_runs_a_script"])
                .env(STAND_IN, temp.path())
                .envs(as_tool.then_some((AS_TOOL, "1")))
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            while !temp.path().join("runs").exists() {
                assert!(process.try_wait().unwrap().is_none());
                std::thread::sleep(Duration::from_millis(20));
            }
            let go_on = || std::fs::write(temp.path().join("go on"), "").unwrap();
            match kill {
                true => process.kill().unwrap(),
                false => go_on(),
            }
            assert_eq!(process.wait().unwrap().success(), !kill);
            if kill {
                go_on();
                std::thread::sleep(Duration::from_secs(1));
            }
            assert_eq!(temp.path().join("wrote").exists(), !kill);
            assert_eq!(temp.path().join("told").exists(), !kill);
        }
    }
}

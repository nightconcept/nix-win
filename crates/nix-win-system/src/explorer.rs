use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
use windows::core::HSTRING;

use crate::Pc;
use crate::tools::Tools;
use crate::win::Com;

/// The taskbar's Explorer and the folder windows that are open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Shell {
    /// The process that owns the taskbar, or 0 where there is none, such as over SSH.
    pub taskbar_process: u32,
    /// Folder windows usually live in the taskbar's process, so restarting it closes them.
    pub folder_windows: u32,
}

pub trait Explorer: Send + Sync {
    fn shell(&self) -> Result<Shell>;
    /// Ask the taskbar's Explorer to exit, as "Exit Explorer" does, and wait until it has.
    fn exit(&self, process: u32) -> Result<()>;
    /// Wait for a taskbar, and start Explorer only when none is coming.
    fn start(&self) -> Result<()>;
    /// Wait a moment for a new Explorer to pin what the layout names.
    fn wait(&self);
    /// Whether Windows knows an app by this AppUserModelID, as `Get-StartApps` lists them. It learns
    /// of a new one a moment after its shortcut in the Start menu.
    fn has_app(&self, id: &str) -> Result<bool>;
}

/// Whether Explorer was restarted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    Done,
    NoTaskbar,
    FoldersOpen(u32),
}

impl Restart {
    /// Why the restart still waits. `None` when it was done.
    pub fn pending(self) -> Option<String> {
        let why = match self {
            Restart::Done => return None,
            Restart::NoTaskbar => "this session has no taskbar".to_string(),
            Restart::FoldersOpen(1) => "a File Explorer window is open".to_string(),
            Restart::FoldersOpen(count) => format!("{count} File Explorer windows are open"),
        };
        Some(format!("restart of Explorer pending: {why}"))
    }
}

/// Restart Explorer for changes whose outcome has `restart_explorer`. It exits by itself and is
/// never killed, and it is left alone while a folder window is open or where there is no taskbar.
pub fn restart_explorer(pc: &Pc) -> Result<Restart> {
    restart_around(pc, || Ok(()))
}

pub(crate) fn restart_around(pc: &Pc, work: impl FnOnce() -> Result<()>) -> Result<Restart> {
    let explorer = &*pc.explorer;
    let shell = explorer.shell()?;
    if shell.taskbar_process == 0 {
        return Ok(Restart::NoTaskbar);
    }
    if shell.folder_windows > 0 {
        return Ok(Restart::FoldersOpen(shell.folder_windows));
    }
    let worked = explorer.exit(shell.taskbar_process).and_then(|()| work());
    explorer.start()?;
    worked?;
    Ok(Restart::Done)
}

fn is_in_apps_folder(id: &str) -> Result<bool> {
    let _com = Com::start()?;
    let path = HSTRING::from(format!("shell:AppsFolder\\{id}"));
    // SAFETY: COM is ready, which `_com` holds, and `path` outlives the call.
    let found = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&path, None) };
    Ok(found.is_ok())
}

/// For a try that is to leave Explorer alone.
pub struct NoExplorer;

impl Explorer for NoExplorer {
    fn shell(&self) -> Result<Shell> {
        Ok(Shell::default())
    }

    fn exit(&self, _: u32) -> Result<()> {
        bail!("there is no Explorer to exit")
    }

    fn start(&self) -> Result<()> {
        Ok(())
    }

    fn wait(&self) {}

    fn has_app(&self, id: &str) -> Result<bool> {
        is_in_apps_folder(id)
    }
}

/// The Explorer of this session.
#[derive(Default)]
pub struct LiveExplorer(Tools);

impl LiveExplorer {
    fn run(&self, call: &str) -> Result<String> {
        self.0
            .windows_powershell(&format!("{SCRIPT}\n{call}"))
            .context("control Explorer")
    }
}

impl Explorer for LiveExplorer {
    fn shell(&self) -> Result<Shell> {
        let found = self.run("Show-Shell")?;
        serde_json::from_str(found.trim())
            .with_context(|| format!("read the state of Explorer from {found:?}"))
    }

    fn exit(&self, process: u32) -> Result<()> {
        self.run(&format!("Exit-Shell {process}")).map(drop)
    }

    fn start(&self) -> Result<()> {
        self.run("Start-Shell").map(drop)
    }

    fn wait(&self) {
        std::thread::sleep(Duration::from_secs(1));
    }

    fn has_app(&self, id: &str) -> Result<bool> {
        is_in_apps_folder(id)
    }
}

// `Exit-Shell` posts the message of the taskbar's "Exit Explorer", so Explorer saves its state.
// `Start-Shell` gives Windows the time to bring a taskbar back by itself, so that there are never
// two. `Start-Process` hands the new Explorer none of our handles: one that kept our output open
// would keep a pipe such as `win-rebuild switch | ...` from ending.
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class NixWinTaskbar {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindow(string cls, string name);
    [DllImport("user32.dll")]
    static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")]
    static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    public static uint Process() {
        IntPtr window = FindWindow("Shell_TrayWnd", null);
        if (window == IntPtr.Zero) { return 0; }
        uint pid;
        GetWindowThreadProcessId(window, out pid);
        return pid;
    }
    public static bool Exit() {
        IntPtr window = FindWindow("Shell_TrayWnd", null);
        return window != IntPtr.Zero && PostMessage(window, 0x5B4, IntPtr.Zero, IntPtr.Zero);
    }
}
'@
function Show-Shell {
    $taskbar = [NixWinTaskbar]::Process()
    $folders = 0
    if ($taskbar -ne 0) {
        $folders = @((New-Object -ComObject Shell.Application).Windows() | Where-Object {
            $_.FullName -and [IO.Path]::GetFileName($_.FullName) -ieq 'explorer.exe'
        }).Count
    }
    [pscustomobject]@{ taskbar_process = [uint32]$taskbar; folder_windows = [uint32]$folders } |
        ConvertTo-Json -Compress
}
function Exit-Shell([uint32]$old) {
    if ([NixWinTaskbar]::Process() -ne $old) { throw "the taskbar is no longer that of process $old" }
    if (-not [NixWinTaskbar]::Exit()) { throw "couldn't ask Explorer to exit" }
    $deadline = (Get-Date).AddSeconds(30)
    while ([NixWinTaskbar]::Process() -eq $old -or (Get-Process -Id $old -ErrorAction SilentlyContinue)) {
        if ((Get-Date) -gt $deadline) {
            if ([NixWinTaskbar]::Process() -eq $old) { throw "Explorer didn't exit within 30 seconds" }
            break
        }
        Start-Sleep -Milliseconds 250
    }
}
function Start-Shell {
    $session = (Get-Process -Id $PID).SessionId
    $begun = Get-Date
    $started = $false
    while ([NixWinTaskbar]::Process() -eq 0) {
        $waited = ((Get-Date) - $begun).TotalSeconds
        if ($waited -gt 50) { throw 'no taskbar came back; start explorer.exe from Task Manager' }
        $running = @(Get-Process explorer -ErrorAction SilentlyContinue |
            Where-Object { $_.SessionId -eq $session }).Count
        if (-not $started -and (($waited -gt 3 -and $running -eq 0) -or $waited -gt 20)) {
            Start-Process explorer.exe
            $started = $true
        }
        Start-Sleep -Milliseconds 250
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    fn fake(taskbar_process: u32, folder_windows: u32) -> FakePc {
        let fake = FakePc::default();
        fake.world().shell = Shell {
            taskbar_process,
            folder_windows,
        };
        fake
    }

    #[test]
    fn explorer_stays_with_a_folder_open_or_without_a_taskbar() {
        for (fake, expected) in [
            (fake(0, 0), Restart::NoTaskbar),
            (fake(7, 1), Restart::FoldersOpen(1)),
            (fake(7, 3), Restart::FoldersOpen(3)),
        ] {
            let done = restart_explorer(&fake.pc()).unwrap();
            assert_eq!(done, expected);
            assert!(done.pending().unwrap().contains("pending"));
            assert!(fake.calls().is_empty());
        }
        let fake = fake(7, 0);
        assert_eq!(restart_explorer(&fake.pc()).unwrap().pending(), None);
        assert_eq!(fake.calls(), ["exit", "start"]);
    }

    #[test]
    #[ignore = "asks the Start menu of this PC; run it with `just smoke`"]
    fn an_app_is_found_by_its_id() {
        let explorer = LiveExplorer::default();
        assert!(explorer.has_app("Microsoft.Windows.Explorer").unwrap());
        assert!(!explorer.has_app("nix-win-test.None").unwrap());
    }

    #[test]
    fn explorer_comes_back_when_the_work_fails() {
        let fake = fake(7, 0);
        let failed = restart_around(&fake.pc(), || anyhow::bail!("disk full"));
        assert!(failed.unwrap_err().to_string().contains("disk full"));
        assert_eq!(fake.calls(), ["exit", "start"]);
    }
}

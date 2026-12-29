use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::child::status_with_us;
use crate::environment::MACHINE;
use crate::record::Record;
use crate::registry::{Key, LiveRegistry, Registry};
use crate::setting::{Comparison, Kind, Outcome, Undo};
use crate::shortcut::same_path;
use crate::taskbar::expand;
use crate::tools::{Tools, system32};

pub struct ScriptRun {
    /// `None` when something ended it from outside.
    pub exit_code: Option<i32>,
    /// What it printed, errors included, in the order it was printed.
    pub output: String,
}

pub trait Scripts: Send + Sync {
    fn run(&self, text: &str) -> Result<ScriptRun>;
    /// Delete what a run that was killed in a script left behind. Only while no other can be in one.
    fn clear(&self) {}
}

/// PowerShell code that runs at every switch. It fails when it throws or exits with a code other
/// than 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActivationScript {
    pub name: String,
    pub text: String,
    /// Run it as administrator, in the elevated step.
    #[serde(default)]
    pub admin: bool,
}

impl Kind for ActivationScript {
    type State = ();

    fn target(&self) -> String {
        let who = if self.admin { "system" } else { "user" };
        format!("{who} activation script {}", self.name)
    }

    // The names are the config's own, and Nix tells `a` from `A`.
    fn key(&self) -> String {
        self.target()
    }

    fn validate(&self) -> Result<()> {
        if self.name.is_empty() || self.name.contains(char::is_control) {
            bail!("not the name of an activation script: {:?}", self.name);
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        self.admin
    }

    fn reversible(&self) -> bool {
        false
    }

    fn read(&self, _: &Pc) -> Result<()> {
        Ok(())
    }

    fn compare(&self, _: &()) -> Comparison {
        Comparison::Runs(format!("run the activation script {}", self.name))
    }

    fn write(&self, pc: &Pc, _: &()) -> Result<Outcome> {
        let run = pc
            .scripts
            .run(&self.text)
            .with_context(|| format!("run the activation script {}", self.name))?;
        if run.exit_code != Some(0) {
            let code = run
                .exit_code
                .map_or_else(|| "no exit code".into(), |code| format!("exit code {code}"));
            bail!(
                "the activation script {} failed with {code}:\n{}",
                self.name,
                run.output
            );
        }
        Ok(Outcome {
            output: Some(run.output),
            ..Outcome::changed()
        })
    }

    fn plan_undo(&self, _: &(), _: &Record<()>) -> Undo {
        Undo::Impossible(format!(
            "what the activation script {} did stays; nix-win can't undo a script",
            self.name
        ))
    }

    fn put_back(&self, _: &Pc, _: &(), _: &Record<()>) -> Result<Outcome> {
        Ok(Outcome::default())
    }
}

/// Runs scripts with PowerShell 7, or with Windows PowerShell where it isn't installed.
pub struct LiveScripts {
    tools: Tools,
    registry: Box<dyn Registry>,
    folder: PathBuf,
    admin: bool,
}

// The user can change the variable that names this folder, so the registry has to.
pub(crate) fn program_files(registry: &dyn Registry) -> Result<PathBuf> {
    let key = Key::parse("HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion")?;
    let found = registry.get(&key, "ProgramFilesDir")?;
    let folder = found.and_then(|value| value.as_text());
    folder
        .map(PathBuf::from)
        .context("Windows didn't name its Program Files folder")
}

/// Path as this process got it, and the entries that a package manager or nova-nix has added since.
fn path_now(registry: &dyn Registry, at_start: &OsStr) -> Result<OsString> {
    let mut folders: Vec<PathBuf> = std::env::split_paths(at_start).collect();
    for key in [MACHINE, "HKCU\\Environment"] {
        let path = registry.get(&Key::parse(key)?, "Path")?;
        let path = path.and_then(|path| path.as_text()).unwrap_or_default();
        for entry in path.split(';').filter(|entry| !entry.is_empty()) {
            let Ok(entry) = expand(entry) else {
                continue;
            };
            let is_known = |folder: &PathBuf| same_path(&folder.to_string_lossy(), &entry);
            if !entry.contains('"') && !folders.iter().any(is_known) {
                folders.push(entry.into());
            }
        }
    }
    Ok(std::env::join_paths(folders)?)
}

const OWN: &str = "nix-win-script-";

impl LiveScripts {
    /// Someone else may keep files in `folder` too.
    pub(crate) fn new(tools: Tools, folder: PathBuf, admin: bool) -> Self {
        Self {
            tools,
            registry: Box::new(LiveRegistry::new()),
            folder,
            admin,
        }
    }

    fn path(&self) -> Result<OsString> {
        let at_start = std::env::var_os("PATH").unwrap_or_default();
        path_now(&*self.registry, &at_start)
    }

    pub(crate) fn powershells(&self) -> Result<Vec<PathBuf>> {
        let mut found = vec![program_files(&*self.registry)?.join("PowerShell\\7\\pwsh.exe")];
        if !self.admin {
            let path = self.path()?;
            found.extend(std::env::split_paths(&path).map(|folder| folder.join("pwsh.exe")));
        }
        found.push(system32()?.join("WindowsPowerShell\\v1.0\\powershell.exe"));
        Ok(found)
    }

    fn run_with(&self, powershell: &Path, text: &str) -> Result<ScriptRun> {
        std::fs::create_dir_all(&self.folder)
            .with_context(|| format!("make {}", self.folder.display()))?;
        let folder = tempfile::Builder::new()
            .prefix(OWN)
            .tempdir_in(&self.folder)
            .with_context(|| format!("make a folder in {}", self.folder.display()))?;
        let script = folder.path().join("script.ps1");
        // Windows PowerShell reads a file as UTF-8 only with this mark.
        std::fs::write(&script, format!("\u{feff}{text}"))?;
        let start = folder.path().join("start.ps1");
        std::fs::write(&start, format!("\u{feff}{}", self.starter(&script)?))?;

        // A file and not a pipe: a program the script leaves running would keep a pipe open.
        let printed = folder.path().join("output.txt");
        let output = File::create(&printed)?;
        let mut command = self.tools.command(powershell);
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
            ])
            .arg("-File")
            .arg(&start)
            .stdout(output.try_clone()?)
            .stderr(output);
        if !self.admin {
            command.env("PATH", self.path()?);
        }
        let status = status_with_us(&mut command)
            .with_context(|| format!("start {}", powershell.display()))?;
        let output = std::fs::read(&printed)?;
        Ok(ScriptRun {
            exit_code: status.code(),
            output: String::from_utf8_lossy(&output)
                .trim_start_matches('\u{feff}')
                .trim_end()
                .to_string(),
        })
    }

    // PowerShell also loads modules from the user's Documents, where any program can put one that
    // takes the name of a cmdlet. An administrator's script doesn't look there.
    fn starter(&self, script: &Path) -> Result<String> {
        let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "''"));
        let modules = if self.admin {
            let shared = program_files(&*self.registry)?;
            let system = system32()?.join("WindowsPowerShell\\v1.0\\Modules");
            format!(
                "$env:PSModulePath = \"$PSHOME\\Modules;\" + {} + ';' + {}\n",
                quote(&shared.join("WindowsPowerShell\\Modules")),
                quote(&system)
            )
        } else {
            String::new()
        };
        Ok(format!(
            "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false\n\
             {modules}& {}\nif (-not $?) {{ exit $(if ($LASTEXITCODE) {{ $LASTEXITCODE }} else {{ 1 }}) }}\n\
             exit 0\n",
            quote(script)
        ))
    }
}

impl Scripts for LiveScripts {
    fn run(&self, text: &str) -> Result<ScriptRun> {
        let powershells = self.powershells()?;
        let powershell = powershells
            .iter()
            .find(|path| path.is_file())
            .context("this PC has no PowerShell")?;
        self.run_with(powershell, text)
    }

    // A program that a script started may still have its output open. A later run deletes that.
    fn clear(&self) {
        let found = std::fs::read_dir(&self.folder).into_iter().flatten();
        let own = found.flatten().filter(|entry| {
            let name = entry.file_name();
            name.to_string_lossy().starts_with(OWN)
        });
        for folder in own {
            let _ = std::fs::remove_dir_all(folder.path());
        }
        // Only an empty one goes.
        let _ = std::fs::remove_dir(&self.folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    #[test]
    fn only_folders_of_nix_win_are_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("scripts");
        let scripts = LiveScripts::new(Tools::default(), folder.clone(), false);
        scripts.clear();
        std::fs::create_dir_all(folder.join("nix-win-script-a").join("b")).unwrap();
        std::fs::create_dir_all(folder.join("theirs")).unwrap();
        std::fs::write(folder.join("theirs.ps1"), "").unwrap();
        scripts.clear();
        let left = std::fs::read_dir(&folder).unwrap();
        let left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["theirs", "theirs.ps1"]);
        std::fs::remove_dir(folder.join("theirs")).unwrap();
        std::fs::remove_file(folder.join("theirs.ps1")).unwrap();
        scripts.clear();
        assert!(!folder.exists());
    }

    #[test]
    fn a_script_finds_what_was_added_to_path_since_win_rebuild_started() {
        let pc = FakePc::default().pc();
        for (key, path) in [
            (MACHINE, "C:\\Windows;C:\\new for all\\"),
            (
                "HKCU\\Environment",
                "%SystemRoot%\\mine;%nix-win-none%\\x;c:\\old;;C:\\scoop\\shims",
            ),
        ] {
            let path = crate::registry::RawValue::text(path);
            pc.registry
                .set(&Key::parse(key).unwrap(), "Path", &path)
                .unwrap();
        }
        let path = path_now(&*pc.registry, "C:\\windows\\;C:\\old".as_ref()).unwrap();
        let mine = format!("{}\\mine", std::env::var("SystemRoot").unwrap());
        let wanted = [
            "C:\\windows\\",
            "C:\\old",
            "C:\\new for all\\",
            &mine,
            "C:\\scoop\\shims",
        ];
        assert_eq!(path.to_str().unwrap(), wanted.join(";"));
    }

    #[test]
    fn a_powershell_and_a_program_that_came_with_this_switch_are_found() {
        let temp = tempfile::tempdir().unwrap();
        let pc = FakePc::default().pc();
        let new = temp.path().join("new");
        for (key, name, folder) in [
            (
                "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion",
                "ProgramFilesDir",
                &temp.path().join("programs"),
            ),
            ("HKCU\\Environment", "Path", &new),
        ] {
            let value = crate::registry::RawValue::text(&folder.display().to_string());
            let key = Key::parse(key).unwrap();
            pc.registry.set(&key, name, &value).unwrap();
        }
        let folder = temp.path().join("scripts");
        let mut scripts = LiveScripts::new(Tools::default(), folder, false);
        scripts.registry = pc.registry;
        let powershells = scripts.powershells().unwrap();
        assert!(powershells.contains(&new.join("pwsh.exe")));
        let powershell = powershells.last().unwrap();
        let path = scripts.run_with(powershell, "$env:PATH").unwrap().output;
        let new = new.display().to_string();
        assert!(path.split(';').any(|folder| folder == new), "{path}");
    }

    fn each_powershell(check: impl Fn(&dyn Fn(&str) -> ScriptRun, &Path)) {
        let temp = tempfile::tempdir().unwrap();
        for admin in [false, true] {
            let folder = temp.path().join("it's a folder");
            std::fs::create_dir_all(&folder).unwrap();
            let scripts = LiveScripts::new(Tools::default(), folder, admin);
            let found = scripts.powershells().unwrap();
            for powershell in [&found[0], found.last().unwrap()] {
                if powershell.is_file() {
                    check(
                        &|text| scripts.run_with(powershell, text).unwrap(),
                        powershell,
                    );
                }
            }
        }
        assert_eq!(
            std::fs::read_dir(temp.path().join("it's a folder"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn exit_codes_and_output_come_back() {
        each_powershell(|run, powershell| {
            for (text, code, output) in [
                ("'caf\u{e9} \u{1F600}'", 0, "caf\u{e9} \u{1F600}"),
                ("'before'\nexit 5\n'after'", 5, "before"),
                ("cmd /d /c exit 3\n'went on'", 0, "went on"),
                ("throw 'broken'", 1, "broken"),
                ("[Console]::Error.WriteLine('to stderr')", 0, "to stderr"),
                ("", 0, ""),
            ] {
                let found = run(text);
                let at = powershell.display();
                assert_eq!(
                    found.exit_code,
                    Some(code),
                    "{at}: {text}: {}",
                    found.output
                );
                assert!(found.output.contains(output), "{at}: {}", found.output);
                assert!(!found.output.contains("after"), "{at}");
            }
        });
    }

    #[test]
    fn an_administrators_script_loads_no_modules_of_the_user() {
        let temp = tempfile::tempdir().unwrap();
        let scripts = LiveScripts::new(Tools::default(), temp.path().into(), true);
        for powershell in scripts.powershells().unwrap() {
            if powershell.is_file() {
                let found = scripts.run_with(&powershell, "$env:PSModulePath").unwrap();
                assert!(
                    !found.output.to_lowercase().contains("\\users\\"),
                    "{}",
                    found.output
                );
            }
        }
    }

    #[test]
    fn a_script_that_fails_is_an_error_with_what_it_printed() {
        let fake = FakePc::default();
        let script = |text: &str| ActivationScript {
            name: "x".into(),
            text: text.into(),
            admin: false,
        };
        let done = script("fine").apply_once(&fake.pc()).unwrap();
        assert_eq!(done.output.as_deref(), Some("ran: fine"));
        let failed = script("exit 5")
            .apply_once(&fake.pc())
            .unwrap_err()
            .to_string();
        assert!(failed.contains("exit code 5") && failed.contains("ran: exit 5"));
        assert_eq!(fake.world().scripts, ["fine", "exit 5"]);
    }
}

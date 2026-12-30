//! The copy of the pins from before nix-win, for someone who wants them back in place of their own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{BandValue, TaskbarState};
use crate::explorer::{FUNCTIONS, TASKBAR};

const SCRIPT: &str = "Get these pins back.ps1";
const LINKS: &str = "User Pinned";

/// What the script needs of Explorer. Tests have a stand-in for the taskbar here.
pub const EXPLORER: [&str; 2] = [TASKBAR, FUNCTIONS];

// Explorer saves its own pins as it exits, so all the rest comes after that. It comes back whatever
// fails. Only what the copy has is written: other shortcuts there are someone else's. Copy-Item
// can't replace a hidden file, such as a desktop.ini, so those are shown first. The list is last:
// Explorer drops the pins of a list whose links aren't there. What is there now is saved first, so
// whatever fails later loses nothing.
const PUT_BACK: &str = r#"
try {
    $open = 0
    $taskbar = [NixWinTaskbar]::Owner()
    if ($taskbar -ne 0) { $open = Exit-Shell $taskbar }
    if ($open -ne 0) { throw 'close every folder window and run this again; nothing was changed' }
    $reg = "$env:SystemRoot\System32\reg.exe"
    $list = "$PSScriptRoot\Taskband.reg"
    if (-not (Test-Path -LiteralPath $list)) { throw "$list is missing; nothing was changed" }
    $now = "$PSScriptRoot\Pins before $(Get-Date -Format 'yyyy-MM-dd HH-mm-ss-fff')"
    $null = New-Item -ItemType Directory $now
    if (Test-Path -LiteralPath "Registry::$key") {
        $null = & $reg export $key "$now\Taskband.reg"
        if ($LASTEXITCODE -ne 0) { throw "couldn't save the pins that you have now; nothing was changed" }
    }
    if (Test-Path -LiteralPath $pinned) {
        Copy-Item -LiteralPath $pinned -Destination "$now\User Pinned" -Recurse -Force
    }
    "The pins that you had until now are saved in $now"
    if (Test-Path -LiteralPath $links) {
        $null = New-Item -ItemType Directory -Force $pinned
        $from = (Get-Item -LiteralPath $links).FullName
        foreach ($link in Get-ChildItem -LiteralPath $from -Recurse -File) {
            $there = $pinned + $link.FullName.Substring($from.Length)
            if (Test-Path -LiteralPath $there) {
                (Get-Item -LiteralPath $there -Force).Attributes = 'Normal'
            }
        }
        Get-ChildItem -LiteralPath $links | Copy-Item -Destination $pinned -Recurse -Force
    }
    & $reg import $list
    if ($LASTEXITCODE -ne 0) { throw "the list of the pins couldn't be read back" }
} finally {
    Start-Shell
}
'The pins from before nix-win are back.'
"#;

pub fn files(
    key: &str,
    pinned: &Path,
    original: &TaskbarState,
    explorer: [&str; 2],
) -> BTreeMap<PathBuf, Vec<u8>> {
    let how = format!(
        "The pins of the taskbar from before nix-win. To get them back in place of those that you\r\n\
         have now, close every folder window, open PowerShell in this folder, not as administrator,\r\n\
         and run this. It restarts Explorer, and first saves the pins that you have now in a folder\r\n\
         beside it.\r\n\r\n\
         powershell -NoProfile -ExecutionPolicy Bypass -File \".\\{SCRIPT}\"\r\n\r\n\
         If it says that something failed, run it again. If no taskbar comes back, run explorer from\r\n\
         Task Manager. If the config has taskbar.pins, take that out and switch first.\r\n"
    );
    let mut files = BTreeMap::from([
        ("Taskband.reg".into(), reg_file(key, &original.taskband)),
        ("How to get these pins back.txt".into(), how.into_bytes()),
        (SCRIPT.into(), script(key, pinned, explorer).into_bytes()),
    ]);
    for (path, contents) in &original.pinned {
        files.insert(Path::new(LINKS).join(path), contents.0.clone());
    }
    files
}

// Windows PowerShell reads a file as UTF-8 only with the mark at its start. PowerShell also ends a
// text in single quotes at a curly one.
fn script(key: &str, pinned: &Path, explorer: [&str; 2]) -> String {
    let mut quoted = String::new();
    for c in pinned.display().to_string().chars() {
        quoted.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            quoted.push(c);
        }
    }
    let text = format!(
        "\u{feff}$ErrorActionPreference = 'Stop'\n\
         $PSNativeCommandUseErrorActionPreference = $false\n\
         $key = '{key}'\n\
         $pinned = '{quoted}'\n\
         $links = \"$PSScriptRoot\\{LINKS}\"\n\
         {}{PUT_BACK}",
        explorer.concat()
    );
    text.replace('\n', "\r\n")
}

// A file that Windows' own `reg import` reads, which first empties the key. With every type as hex
// digits, it can hold any value.
fn reg_file(key: &str, band: &[BandValue]) -> Vec<u8> {
    let mut text = format!("\u{feff}Windows Registry Editor Version 5.00\r\n\r\n[-{key}]\r\n");
    let keys: BTreeSet<&String> = band.iter().map(|value| &value.key).collect();
    for below in std::iter::once(&String::new()).chain(keys) {
        let key = match below.is_empty() {
            true => key.to_string(),
            false => format!("{key}\\{below}"),
        };
        text.push_str(&format!("\r\n[{key}]\r\n"));
        for BandValue { name, value, .. } in band.iter().filter(|value| value.key == *below) {
            let name = match name.as_str() {
                "" => "@".to_string(),
                name => format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\"")),
            };
            let bytes = value.bytes.chunks(24).map(|bytes| {
                let bytes: Vec<String> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                bytes.join(",")
            });
            let bytes: Vec<String> = bytes.collect();
            let bytes = bytes.join(",\\\r\n  ");
            text.push_str(&format!("{name}=hex({:x}):{bytes}\r\n", value.kind));
        }
    }
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

#[cfg(test)]
mod tests {
    use std::process::Output;

    use super::*;
    use crate::registry::{Key, RawValue};
    use crate::script::LiveScripts;
    use crate::shortcut::Contents;
    use crate::taskbar::LayoutRead;
    use crate::tools::Tools;
    use crate::{LiveRegistry, Registry};

    // An Explorer that saves pins of its own as it exits, and notes what it finds as it starts.
    // It has `KEY` and `OPEN` filled in.
    const STAND_IN: &str = r#"
Add-Type @'
public static class NixWinTaskbar {
    static uint now = 2147483646;
    public static uint Owner() { return now; }
    public static bool Exit() {
        now = 0;
        Microsoft.Win32.Registry.SetValue(@"KEY", "Favorites", new byte[] { 9 });
        return true;
    }
}
'@
"#;
    const STAND_INS: &str = r#"
function Measure-Folders($shell) { OPEN }
function Start-Shell {
    $list = [Microsoft.Win32.Registry]::GetValue('KEY', 'Favorites', $null)
    Add-Content -LiteralPath "$PSScriptRoot\starts.txt" "$list"
}
"#;

    /// What stands in for this PC.
    struct Bench {
        temp: tempfile::TempDir,
        key: String,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = Tools::default().run("reg.exe", &["delete", &self.key, "/f"]);
        }
    }

    impl Bench {
        fn new() -> Self {
            // A place whose name PowerShell could take for something else.
            let temp = tempfile::Builder::new()
                .prefix("nix-win-test-it's O’B‘r‚i‛en [é] ")
                .tempdir()
                .unwrap();
            let name = temp.path().file_name().unwrap().to_string_lossy();
            let id = name.rsplit(' ').next().unwrap();
            let key = format!("HKEY_CURRENT_USER\\Software\\nix-win-test-{id}");
            let bench = Self { temp, key };
            bench.set("Favorites", &[7]);
            bench.set("Later", &[7]);
            for link in [
                "TaskBar\\Firefox.lnk",
                "TaskBar\\Mine.lnk",
                "StartMenu\\C.lnk",
            ] {
                bench.write(&Path::new("pinned").join(link), b"of the user");
            }
            bench
        }

        fn write(&self, path: &Path, bytes: &[u8]) {
            let path = self.temp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }

        fn root(&self) -> Key {
            Key::parse(&self.key.replacen("HKEY_CURRENT_USER", "HKCU", 1)).unwrap()
        }

        fn set(&self, name: &str, bytes: &[u8]) {
            let value = RawValue::binary(bytes);
            LiveRegistry::new().set(&self.root(), name, &value).unwrap();
        }

        fn get(&self, key: &str, name: &str) -> Option<RawValue> {
            let at = match key {
                "" => self.root(),
                below => self.root().below(below),
            };
            LiveRegistry::new().get(&at, name).unwrap()
        }

        fn copy(&self, original: &TaskbarState, open: usize) {
            let fill = |text: &str| {
                let text = text.replace("KEY", &self.key);
                text.replace("OPEN", &open.to_string())
            };
            let (stand_in, overrides) = (fill(STAND_IN), fill(STAND_INS));
            let functions = format!("{FUNCTIONS}{overrides}");
            let pinned = self.temp.path().join("pinned");
            let explorer = [stand_in.as_str(), functions.as_str()];
            for (path, bytes) in files(&self.key, &pinned, original, explorer) {
                self.write(&Path::new("copy").join(path), &bytes);
            }
        }

        fn run(&self, powershell: &Path) -> Output {
            let mut command = Tools::default().command(powershell);
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
            ]);
            command
                .arg("-File")
                .arg(self.temp.path().join("copy").join(SCRIPT));
            command.output().unwrap()
        }

        fn links(&self) -> BTreeMap<PathBuf, String> {
            links_in(&self.temp.path().join("pinned"))
        }

        /// The folders with what was there before each run.
        fn saved(&self) -> Vec<PathBuf> {
            let folder = std::fs::read_dir(self.temp.path().join("copy")).unwrap();
            let all = folder.map(|entry| entry.unwrap().path());
            all.filter(|path| path.display().to_string().contains("Pins before "))
                .collect()
        }

        /// The list of the pins that each Explorer found as it started.
        fn starts(&self) -> String {
            let path = self.temp.path().join("copy\\starts.txt");
            std::fs::read_to_string(path)
                .unwrap_or_default()
                .trim()
                .to_string()
        }
    }

    fn links_in(folder: &Path) -> BTreeMap<PathBuf, String> {
        use crate::files::{Files, LiveFiles};
        let links = LiveFiles.list(folder).unwrap().into_iter();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        links.map(|(path, bytes)| (path, text(bytes))).collect()
    }

    fn original(links: &[&str]) -> TaskbarState {
        let value = |key: &str, name: &str, bytes: Vec<u8>| BandValue {
            key: key.into(),
            name: name.into(),
            value: RawValue::binary(&bytes),
        };
        let link = |link: &&str| (PathBuf::from(link), Contents(b"of before".to_vec()));
        TaskbarState {
            folder: PathBuf::new(),
            files: BTreeMap::new(),
            programs: BTreeMap::new(),
            missing_folders: Vec::new(),
            taskband: vec![
                value("", "Favorites", vec![1, 2]),
                value("", "a \"b\\", (0..60).collect()),
                value("Aux", "", vec![3]),
            ],
            pinned: links.iter().map(link).collect(),
            layout: LayoutRead::Read,
        }
    }

    fn with_each_powershell(check: impl Fn(&Path) + Sync) {
        let scripts = LiveScripts::new(Tools::default(), PathBuf::new(), false);
        let mut found = scripts.powershells().unwrap();
        found.retain(|powershell| powershell.is_file());
        std::thread::scope(|scope| {
            for powershell in BTreeSet::from([&found[0], found.last().unwrap()]) {
                scope.spawn(|| check(powershell));
            }
        });
    }

    fn shown(output: &Output) -> String {
        String::from_utf8_lossy(&[&output.stdout[..], &output.stderr].concat()).into_owned()
    }

    fn assert_is_back(bench: &Bench, original: TaskbarState, wanted: BTreeMap<PathBuf, String>) {
        for BandValue { key, name, value } in original.taskband {
            assert_eq!(bench.get(&key, &name), Some(value), "{key} {name}");
        }
        assert_eq!(bench.get("", "Later"), None);
        assert_eq!(bench.links(), wanted);
    }

    // Each start of PowerShell takes a while, so one place shows several things.
    #[test]
    fn the_script_of_a_copy_puts_back_what_the_copy_has_and_nothing_else() {
        use std::os::windows::fs::OpenOptionsExt;
        with_each_powershell(|powershell| {
            let bench = Bench::new();
            let links = [
                "TaskBar\\Firefox.lnk",
                "TaskBar\\desktop.ini",
                "ImplicitAppShortcuts\\a1\\Notes.lnk",
            ];
            let original = original(&links);
            bench.write(Path::new("pinned\\TaskBar\\desktop.ini"), b"of the user");
            let hidden = bench.temp.path().join("pinned\\TaskBar\\desktop.ini");
            let hide = ["+h", "+s", hidden.to_str().unwrap()];
            Tools::default().run("attrib.exe", &hide).unwrap();
            let before = bench.links();
            let mut wanted = before.clone();
            wanted.extend(links.map(|link| (link.into(), "of before".into())));
            bench.copy(&original, 0);
            // Someone has a link open. Once they don't, the same again does it.
            let mut open = std::fs::File::options();
            let link = bench.temp.path().join("pinned\\TaskBar\\Firefox.lnk");
            let open = open.read(true).share_mode(1).open(link).unwrap();
            let done = bench.run(powershell);
            assert!(!done.status.success(), "{}", shown(&done));
            assert!(!shown(&done).contains("are back"));
            assert_eq!(bench.starts(), "9");
            // The hidden file too.
            assert_eq!(links_in(&bench.saved()[0].join(LINKS)), before);
            drop(open);
            let done = bench.run(powershell);
            assert!(done.status.success(), "{}", shown(&done));
            assert_eq!(bench.starts(), "9\r\n1 2");
            assert_is_back(&bench, original, wanted);
        });
    }

    #[test]
    fn a_copy_without_links_puts_back_the_list() {
        with_each_powershell(|powershell| {
            let bench = Bench::new();
            let (original, before) = (original(&[]), bench.links());
            bench.copy(&original, 0);
            let done = bench.run(powershell);
            assert!(done.status.success(), "{}", shown(&done));
            assert_eq!(bench.starts(), "1 2");
            assert_is_back(&bench, original, before);
        });
    }

    #[test]
    fn a_step_that_fails_stops_the_script_of_a_copy_and_explorer_comes_back() {
        with_each_powershell(|powershell| {
            let original = original(&["TaskBar\\Firefox.lnk"]);
            // Explorer stays while a folder is open, and nothing changes.
            let bench = Bench::new();
            let before = bench.links();
            bench.copy(&original, 2);
            let done = bench.run(powershell);
            assert!(!done.status.success());
            let said = shown(&done);
            assert!(said.contains("close every folder"), "{said}");
            assert_eq!(bench.get("", "Favorites"), Some(RawValue::binary(&[7])));
            assert_eq!((bench.links(), bench.starts()), (before, "7".into()));

            // Nothing changes either where the list is missing.
            let bench = Bench::new();
            let before = bench.links();
            bench.copy(&original, 0);
            let list = bench.temp.path().join("copy\\Taskband.reg");
            std::fs::remove_file(&list).unwrap();
            let done = bench.run(powershell);
            assert!(!done.status.success(), "{}", shown(&done));
            assert_eq!(
                (bench.links(), bench.starts()),
                (before.clone(), "9".into())
            );
            assert!(bench.saved().is_empty());

            // Windows can't read the list, and what was there is saved.
            std::fs::write(&list, "no list").unwrap();
            let done = bench.run(powershell);
            assert!(!done.status.success(), "{}", shown(&done));
            assert!(!shown(&done).contains("are back"));
            let saved = bench.saved();
            assert_eq!(saved.len(), 1);
            assert_eq!(links_in(&saved[0].join(LINKS)), before);
            assert!(saved[0].join("Taskband.reg").is_file());
        });
    }
}

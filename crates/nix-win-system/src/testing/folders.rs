//! What Windows starts for a folder.

use crate::Pc;
use crate::registry::{Key, RawValue};

const CLASSES: &str = "HKCU\\Software\\Classes";

const ARKE: &str = "{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";

/// The program of each way to open a folder: a double click, `explore` and Win+E. `None` where
/// Windows would find nothing to start. What the user doesn't have comes from the PC's own values,
/// which are those of File Explorer.
pub fn opens_folders(pc: &Pc) -> [Option<String>; 3] {
    let get = |key: &str, name: &str| {
        let key = Key::parse(&format!("{CLASSES}\\{key}")).unwrap();
        let value = pc.registry.get(&key, name).unwrap();
        value.map(|value: RawValue| value.as_text().unwrap_or(value.to_string()))
    };
    let win_e = "CLSID\\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\\shell\\opennewwindow\\command";
    [
        "Folder\\shell\\open\\command",
        "Folder\\shell\\explore\\command",
        win_e,
    ]
    .map(|key| {
        let command = match get(key, "DelegateExecute").as_deref() {
            None => return Some("explorer".into()),
            Some("") => get(key, "")?,
            Some(ARKE) => get(&format!("CLSID\\{ARKE}\\LocalServer32"), "")?,
            Some(other) => return Some(other.into()),
        };
        // What a test wrote there as someone else has no quotes.
        let Some(program) = command.split('"').nth(1) else {
            return Some(command);
        };
        let program = program.to_string();
        let is_there = pc.files.is_file(program.as_ref()).unwrap();
        is_there.then_some(program)
    })
}

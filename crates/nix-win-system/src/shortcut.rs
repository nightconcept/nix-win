use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToStringAlloc};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SHStrDupW, SLGP_RAWPATH, ShellLink};
use windows::core::{HSTRING, Interface};

use crate::Pc;
use crate::files::{check_missing_folders, check_no_link, missing_folders};
use crate::record::{Placed, Record};
use crate::setting::{Comparison, Kind, Outcome, Undo, file_place};
use crate::win::Com;

/// A shortcut file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Shortcut {
    /// The full path of the `.lnk` file.
    pub path: PathBuf,
    pub link: Link,
}

/// What a shortcut says.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Link {
    pub target: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub arguments: String,
    /// The folder the program starts in. Empty is the target's own.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub working_directory: String,
    /// The file that holds the icon. Empty is the target.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// The AppUserModelID. The taskbar puts windows and shortcuts with one ID under one button.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub app_id: String,
}

impl Link {
    fn icon_file(&self) -> &str {
        if self.icon.is_empty() {
            &self.target
        } else {
            &self.icon
        }
    }
}

/// The bytes of a file, as base64 in JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct Contents(pub Vec<u8>);

impl Serialize for Contents {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Contents {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        BASE64
            .decode(text)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutState {
    /// The whole file.
    #[serde(with = "crate::found")]
    pub file: Option<Contents>,
    /// What it says, when it is a shortcut.
    #[serde(with = "crate::found")]
    pub link: Option<Link>,
    /// The folders above it that aren't there, the topmost first. Undoing deletes them again once
    /// they are empty.
    pub missing_folders: Vec<PathBuf>,
    /// The file is a symbolic link to where it really is.
    #[serde(default)]
    pub is_symbolic_link: bool,
}

fn text(get: impl FnOnce(&mut [u16]) -> windows::core::Result<()>) -> Result<String> {
    let mut buffer = vec![0u16; 32 * 1024];
    get(&mut buffer)?;
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
    Ok(String::from_utf16_lossy(&buffer[..end]))
}

pub(crate) fn save(path: &Path, link: &Link) -> Result<()> {
    let _com = Com::start()?;
    // SAFETY: COM is ready, which `_com` holds, and every string outlives its call. The text in
    // `id` is allocated the way `PROPVARIANT` frees it.
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(&HSTRING::from(link.target.as_str()))?;
        shell.SetArguments(&HSTRING::from(link.arguments.as_str()))?;
        shell.SetWorkingDirectory(&HSTRING::from(link.working_directory.as_str()))?;
        if !link.icon.is_empty() {
            shell.SetIconLocation(&HSTRING::from(link.icon.as_str()), 0)?;
        }
        if !link.app_id.is_empty() {
            let store: IPropertyStore = shell.cast()?;
            let mut id = PROPVARIANT::default();
            let inner = &mut *id.Anonymous.Anonymous;
            inner.vt = VT_LPWSTR;
            inner.Anonymous.pwszVal = SHStrDupW(&HSTRING::from(link.app_id.as_str()))?;
            store.SetValue(&PKEY_AppUserModel_ID, &id)?;
            store.Commit()?;
        }
        let file: IPersistFile = shell.cast()?;
        file.Save(&HSTRING::from(path), true)?;
    }
    Ok(())
}

pub(crate) fn load(path: &Path) -> Result<Link> {
    let _com = Com::start()?;
    // SAFETY: COM is ready, which `_com` holds, and every buffer outlives its call. The ID is a
    // copy that is freed once it is read.
    unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = shell.cast()?;
        file.Load(&HSTRING::from(path), STGM_READ)?;
        let store: IPropertyStore = shell.cast()?;
        let id = PropVariantToStringAlloc(&store.GetValue(&PKEY_AppUserModel_ID)?)?;
        let app_id = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        let mut icon_index = 0;
        Ok(Link {
            target: text(|to| shell.GetPath(to, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32))?,
            arguments: text(|to| shell.GetArguments(to))?,
            working_directory: text(|to| shell.GetWorkingDirectory(to))?,
            icon: text(|to| shell.GetIconLocation(to, &mut icon_index))?,
            app_id: app_id?,
        })
    }
}

impl Placed for ShortcutState {
    type Place = PathBuf;

    fn same(&self, other: &Self) -> bool {
        self.file == other.file
    }

    fn missing(&mut self) -> &mut Vec<PathBuf> {
        &mut self.missing_folders
    }
}

impl Shortcut {
    // In one spelling, so that a record fits every spelling with the same key.
    fn file(&self) -> PathBuf {
        saved_form(&self.path.display().to_string()).into()
    }

    fn wanted(&self) -> Link {
        let mut link = Link {
            target: saved_form(&self.link.target),
            working_directory: saved_form(&self.link.working_directory),
            icon: saved_form(&self.link.icon),
            ..self.link.clone()
        };
        if link.working_directory.is_empty()
            && let Some(folder) = Path::new(&link.target).parent()
        {
            link.working_directory = folder.display().to_string();
        }
        link
    }
}

// The form in which Windows saves the target of a shortcut: with `\`, without `.` and `..`, and
// without a `\` at the end. A text that is no full path stays as it is.
pub(crate) fn saved_form(path: &str) -> String {
    let given = Path::new(path);
    if !given.is_absolute() {
        return path.to_string();
    }
    let full = std::path::absolute(given).unwrap_or_else(|_| given.to_path_buf());
    // Components drop the `\` at the end, but not that of a drive.
    full.components().as_path().display().to_string()
}

pub(crate) fn same_path(a: &str, b: &str) -> bool {
    saved_form(a).to_lowercase() == saved_form(b).to_lowercase()
}

impl Kind for Shortcut {
    type State = ShortcutState;

    fn target(&self) -> String {
        format!("shortcut {}", self.path.display())
    }

    fn key(&self) -> String {
        format!("shortcut {}", self.file().display()).to_lowercase()
    }

    fn places(&self) -> Vec<String> {
        vec![file_place(&self.path)]
    }

    fn validate(&self) -> Result<()> {
        let path = &self.path;
        let is_link = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"));
        if !path.is_absolute() || !is_link {
            bail!("a shortcut needs the full path of a .lnk file, not {path:?}");
        }
        let link = &self.link;
        for text in [
            &link.target,
            &link.arguments,
            &link.working_directory,
            &link.icon,
            &link.app_id,
        ] {
            if text.contains(char::is_control) {
                bail!(
                    "shortcut {}: {text:?} holds a control character",
                    path.display()
                );
            }
        }
        if !Path::new(&link.target).is_absolute() {
            bail!(
                "shortcut {}: not a full path: {:?}",
                path.display(),
                link.target
            );
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        false
    }

    fn read(&self, pc: &Pc) -> Result<ShortcutState> {
        let path = self.file();
        let file = pc.files.read(&path)?.map(Contents);
        let link = match file {
            Some(_) => pc.files.read_link(&path)?,
            None => None,
        };
        Ok(ShortcutState {
            file,
            link,
            missing_folders: missing_folders(&*pc.files, &path)?,
            is_symbolic_link: pc.files.is_symbolic_link(&path)?,
        })
    }

    fn merge(
        &self,
        record: &Record<ShortcutState>,
        before: &ShortcutState,
        after: &ShortcutState,
    ) -> (ShortcutState, ShortcutState) {
        record.merged_placed(before, after)
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        check_no_link(&*pc.files, &self.file())
    }

    fn check_state(&self, recorded: &ShortcutState) -> Result<()> {
        check_missing_folders(&recorded.missing_folders, &self.path)
    }

    fn compare(&self, live: &ShortcutState) -> Comparison {
        let wanted = self.wanted();
        let same = live.link.as_ref().is_some_and(|live| {
            same_path(&live.target, &wanted.target)
                && same_path(&live.working_directory, &wanted.working_directory)
                && same_path(live.icon_file(), wanted.icon_file())
                && live.arguments == wanted.arguments
                && live.app_id == wanted.app_id
        });
        if same {
            return Comparison::Same;
        }
        let verb = if live.file.is_some() {
            "change"
        } else {
            "create"
        };
        Comparison::Differs(format!("{verb} the shortcut {}", self.path.display()))
    }

    fn write(&self, pc: &Pc, _: &ShortcutState) -> Result<Outcome> {
        pc.files.write_link(&self.file(), &self.wanted())?;
        Ok(Outcome::changed())
    }

    fn has_more_than_folders(&self, record: &Record<ShortcutState>) -> bool {
        record.part(|state| state.file.clone()).is_ours()
    }

    fn is_edited(&self, live: &ShortcutState, record: &Record<ShortcutState>) -> bool {
        live.file != record.applied.file || self.plan_undo(live, record) == Undo::ChangedByHand
    }

    // Else the original would look as if someone else had put it back.
    fn after_lost_undo(
        &self,
        live: &ShortcutState,
        record: &Record<ShortcutState>,
    ) -> ShortcutState {
        match live.file == record.original.file {
            true => live.clone(),
            false => record.applied.clone(),
        }
    }

    fn plan_undo(&self, live: &ShortcutState, record: &Record<ShortcutState>) -> Undo {
        let ours = record.original != record.applied;
        let undo = match Undo::of(&live.file, &record.part(|state| state.file.clone())) {
            // There are still the empty folders that nix-win made.
            Undo::Nothing if ours && *live != record.original && live.file.is_none() => {
                Undo::PutBack
            }
            undo => undo,
        };
        match undo {
            // Someone moved the file away since, and left the link. It may lead nowhere for now.
            Undo::PutBack if live.is_symbolic_link => Undo::ChangedByHand,
            undo => undo,
        }
    }

    fn put_back(
        &self,
        pc: &Pc,
        _: &ShortcutState,
        record: &Record<ShortcutState>,
    ) -> Result<Outcome> {
        match &record.original.file {
            Some(Contents(bytes)) => pc.files.write(&self.file(), bytes)?,
            None => pc.files.remove(&self.file())?,
        }
        for folder in record.original.missing_folders.iter().rev() {
            pc.files.remove_folder_if_empty(folder)?;
        }
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::LiveFiles;
    use crate::testing::FakePc;

    fn pc_with_real_files() -> Pc {
        Pc {
            files: Box::new(LiveFiles),
            ..FakePc::default().pc()
        }
    }

    #[test]
    fn a_shortcut_in_a_fake_pc_stays_there_and_leaves_no_folders() {
        let temp = tempfile::tempdir().unwrap();
        let fake = FakePc::default();
        let real = pc_with_real_files();
        let shortcut = Shortcut {
            path: temp.path().join("a\\b\\c\\x.lnk"),
            link: Link {
                target: "C:\\x.exe".into(),
                ..Link::default()
            },
        };
        let before = fake.world().clone();
        for pc in [fake.pc(), real] {
            let original = shortcut.read(&pc).unwrap();
            let mut record = shortcut.record(&pc, None).unwrap();
            assert!(shortcut.apply(&pc, &mut record).unwrap().changed);
            assert!(!shortcut.apply(&pc, &mut record).unwrap().changed);
            assert_eq!(shortcut.path.exists(), fake.world().files.is_empty());
            shortcut.undo(&pc, &mut record).unwrap();
            assert_eq!(shortcut.read(&pc).unwrap(), original);
            assert!(!temp.path().join("a").exists());
        }
        assert_eq!(*fake.world(), before);
    }

    #[test]
    fn a_shortcut_carries_its_id_and_is_put_back_to_the_byte() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc_with_real_files();
        let program = temp.path().join("Caf\u{e9} & co.exe");
        std::fs::write(&program, "").unwrap();
        let mut shortcut = Shortcut {
            path: temp.path().join("Menu").join("App.lnk"),
            link: Link {
                target: program.display().to_string(),
                arguments: "--x \"a b\"".into(),
                app_id: "NixWin.Test.App".into(),
                ..Link::default()
            },
        };
        let absent = shortcut.read(&pc).unwrap();
        assert!(absent.file.is_none());
        assert_eq!(absent.missing_folders, [temp.path().join("Menu")]);
        let mut from_absent = shortcut.record(&pc, None).unwrap();
        assert!(shortcut.apply(&pc, &mut from_absent).unwrap().changed);
        assert!(!shortcut.apply(&pc, &mut from_absent).unwrap().changed);
        let first = shortcut.read(&pc).unwrap();
        assert_eq!(first.link.as_ref().unwrap().app_id, "NixWin.Test.App");

        shortcut.link.icon = program.display().to_string();
        let mut from_first = shortcut.record(&pc, None).unwrap();
        let own_icon = shortcut.apply(&pc, &mut from_first).unwrap();
        assert!(!own_icon.changed, "the program is its own icon");
        shortcut.link.app_id = String::new();
        assert!(shortcut.apply(&pc, &mut from_first).unwrap().changed);
        let second = shortcut.read(&pc).unwrap();
        let link = second.link.as_ref().unwrap();
        assert_eq!(link.app_id, "");
        assert_eq!(link.working_directory, temp.path().display().to_string());

        let saved = serde_json::to_string(&from_first).unwrap();
        let mut from_first = serde_json::from_str(&saved).unwrap();
        shortcut.undo(&pc, &mut from_first).unwrap();
        assert_eq!(shortcut.read(&pc).unwrap(), first);
        shortcut.undo(&pc, &mut from_absent).unwrap();
        assert_eq!(shortcut.read(&pc).unwrap(), absent);
    }

    #[test]
    fn any_spelling_of_a_path_is_saved_once() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc_with_real_files();
        for (index, target) in [
            "C:/Windows/notepad.exe",
            "C:\\Windows\\..\\Windows\\.\\notepad.exe",
            "C:\\Windows\\\\notepad.exe",
            "c:\\windows\\NOTEPAD.EXE",
            "C:\\nope/a/../b.exe",
            "C:\\nope\\b.exe.",
            "C:\\nope\\b.exe ",
            "C:\\nope\\",
            "C:\\PROGRA~1\\x.exe",
            "\\\\server\\share\\x.exe",
        ]
        .into_iter()
        .enumerate()
        {
            let mut shortcut = Shortcut {
                path: temp.path().join(format!("{index}.lnk")),
                link: Link {
                    target: target.into(),
                    ..Link::default()
                },
            };
            assert!(shortcut.apply_once(&pc).unwrap().changed, "{target}");
            assert!(!shortcut.apply_once(&pc).unwrap().changed, "{target}");
            shortcut.link.working_directory = target.into();
            shortcut.link.icon = target.into();
            shortcut.apply_once(&pc).unwrap();
            assert!(!shortcut.apply_once(&pc).unwrap().changed, "{target}");
        }
    }

    #[test]
    fn a_file_that_is_no_shortcut_is_replaced_and_put_back() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc_with_real_files();
        let path = temp.path().join("App.lnk");
        std::fs::write(&path, "not a link").unwrap();
        let shortcut = Shortcut {
            path: path.clone(),
            link: Link {
                target: "C:\\x.exe".into(),
                ..Link::default()
            },
        };
        let mut record = shortcut.record(&pc, None).unwrap();
        assert!(record.original.link.is_none());
        shortcut.apply(&pc, &mut record).unwrap();
        shortcut.undo(&pc, &mut record).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"not a link");
    }

    #[test]
    fn paths_are_checked() {
        for (path, target) in [
            ("App.lnk", "C:\\x.exe"),
            ("C:\\App.txt", "C:\\x.exe"),
            ("C:\\App.lnk", "x.exe"),
        ] {
            let shortcut = Shortcut {
                path: path.into(),
                link: Link {
                    target: target.into(),
                    ..Link::default()
                },
            };
            assert!(shortcut.validate().is_err(), "{path} {target}");
        }
    }
}

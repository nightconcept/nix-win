use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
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
use crate::setting::{Comparison, Kind, Outcome};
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
    /// The whole file, or `None` when there is none.
    pub file: Option<Contents>,
    /// What it says, when it is a shortcut.
    pub link: Option<Link>,
    /// Whether its folder isn't there either.
    pub no_folder: bool,
}

/// Call a getter that fills a buffer with text.
fn text(get: impl FnOnce(&mut [u16]) -> windows::core::Result<()>) -> Result<String> {
    let mut buffer = vec![0u16; 32 * 1024];
    get(&mut buffer)?;
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
    Ok(String::from_utf16_lossy(&buffer[..end]))
}

/// Write a shortcut file, in place of one that is there.
pub(crate) fn save(path: &Path, link: &Link) -> Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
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

fn load(path: &Path) -> Result<Link> {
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

impl Shortcut {
    fn wanted(&self) -> Link {
        let mut link = self.link.clone();
        if link.working_directory.is_empty()
            && let Some(folder) = Path::new(&link.target).parent()
        {
            link.working_directory = folder.display().to_string();
        }
        link
    }
}

impl Kind for Shortcut {
    type State = ShortcutState;

    fn target(&self) -> String {
        format!("shortcut {}", self.path.display())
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

    fn read(&self, _: &Pc) -> Result<ShortcutState> {
        let file = match std::fs::read(&self.path) {
            Ok(bytes) => Some(Contents(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("read {}", self.path.display())),
        };
        let link = file.as_ref().and_then(|_| load(&self.path).ok());
        Ok(ShortcutState {
            file,
            link,
            no_folder: self.path.parent().is_some_and(|folder| !folder.exists()),
        })
    }

    fn compare(&self, live: &ShortcutState) -> Comparison {
        let wanted = self.wanted();
        let same_path = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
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

    fn write(&self, _: &Pc, _: &ShortcutState) -> Result<Outcome> {
        save(&self.path, &self.wanted())
            .with_context(|| format!("write the shortcut {}", self.path.display()))?;
        Ok(Outcome::changed())
    }

    fn put_back(&self, _: &Pc, live: &ShortcutState, original: &ShortcutState) -> Result<Outcome> {
        match &original.file {
            Some(Contents(bytes)) => std::fs::write(&self.path, bytes)?,
            None if live.file.is_some() => std::fs::remove_file(&self.path)?,
            None => {}
        }
        if original.no_folder
            && let Some(folder) = self.path.parent()
        {
            remove_folder_if_empty(folder)?;
        }
        Ok(Outcome::changed())
    }
}

pub(crate) fn remove_folder_if_empty(folder: &Path) -> Result<()> {
    use std::io::ErrorKind::{DirectoryNotEmpty, NotFound};
    match std::fs::remove_dir(folder) {
        Err(e) if !matches!(e.kind(), DirectoryNotEmpty | NotFound) => {
            Err(e).with_context(|| format!("remove {}", folder.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakePc;

    #[test]
    fn a_shortcut_carries_its_id_and_is_put_back_to_the_byte() {
        let temp = tempfile::tempdir().unwrap();
        let pc = FakePc::default().pc();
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
        assert!(absent.file.is_none() && absent.no_folder);
        assert!(shortcut.apply(&pc).unwrap().changed);
        assert!(!shortcut.apply(&pc).unwrap().changed);
        let first = shortcut.read(&pc).unwrap();
        assert_eq!(first.link.as_ref().unwrap().app_id, "NixWin.Test.App");

        shortcut.link.icon = program.display().to_string();
        let own_icon = shortcut.apply(&pc).unwrap();
        assert!(!own_icon.changed, "the program is its own icon");
        shortcut.link.app_id = String::new();
        assert!(shortcut.apply(&pc).unwrap().changed);
        let second = shortcut.read(&pc).unwrap().link.unwrap();
        assert_eq!(second.app_id, "");
        assert_eq!(second.working_directory, temp.path().display().to_string());

        let recorded = serde_json::to_string(&first).unwrap();
        shortcut
            .undo(&pc, &serde_json::from_str(&recorded).unwrap())
            .unwrap();
        assert_eq!(shortcut.read(&pc).unwrap(), first);
        shortcut.undo(&pc, &absent).unwrap();
        assert_eq!(shortcut.read(&pc).unwrap(), absent);
    }

    #[test]
    fn a_file_that_is_no_shortcut_is_replaced_and_put_back() {
        let temp = tempfile::tempdir().unwrap();
        let pc = FakePc::default().pc();
        let path = temp.path().join("App.lnk");
        std::fs::write(&path, "not a link").unwrap();
        let shortcut = Shortcut {
            path: path.clone(),
            link: Link {
                target: "C:\\x.exe".into(),
                ..Link::default()
            },
        };
        let original = shortcut.read(&pc).unwrap();
        assert!(original.link.is_none());
        shortcut.apply(&pc).unwrap();
        shortcut.undo(&pc, &original).unwrap();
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

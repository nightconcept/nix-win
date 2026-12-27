use anyhow::{Context, Result, bail};
use windows::Wdk::System::Registry::{
    KeyNameInformation, KeyValuePartialInformation, NtDeleteKey, NtQueryKey, NtQueryValueKey,
    NtSetValueKey,
};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, HANDLE,
    STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL, STATUS_OBJECT_NAME_NOT_FOUND, UNICODE_STRING,
    WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::DELETE;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_CREATE_SUB_KEY, KEY_QUERY_VALUE, KEY_READ,
    KEY_SET_VALUE, KEY_WOW64_64KEY, REG_OPEN_CREATE_OPTIONS, REG_OPTION_NON_VOLATILE,
    REG_OPTION_OPEN_LINK, REG_SAM_FLAGS, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
    RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use super::{Hive, Key, Listing, RawValue, Registry};
use crate::win::own_sid;

/// The registry of this PC, in the 64-bit view.
#[derive(Debug, Default)]
pub struct LiveRegistry {
    below: Option<String>,
    refuse_links: bool,
}

struct Open(HKEY);

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the key was opened by this module and is closed only here.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn is_missing(error: WIN32_ERROR) -> bool {
    error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND
}

fn check(error: WIN32_ERROR, what: impl FnOnce() -> String) -> Result<()> {
    error.ok().with_context(what)
}

impl LiveRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Both hives below a key of HKCU, as `<path>\HKCU` and `<path>\HKLM`: a registry for tests.
    pub fn below(path: &str) -> Self {
        Self {
            below: Some(path.to_string()),
            refuse_links: false,
        }
    }

    /// Refuse to change a key that a registry link leads elsewhere. The administrator process
    /// needs this: the user can plant links below HKCU.
    pub fn refusing_links(mut self) -> Self {
        self.refuse_links = true;
        self
    }

    fn locate(&self, key: &Key) -> (HKEY, String) {
        match (&self.below, key.hive) {
            (Some(below), _) => (HKEY_CURRENT_USER, format!("{below}\\{key}")),
            (None, Hive::CurrentUser) => (HKEY_CURRENT_USER, key.path.clone()),
            (None, Hive::LocalMachine) => (HKEY_LOCAL_MACHINE, key.path.clone()),
        }
    }

    fn open(&self, key: &Key, access: REG_SAM_FLAGS) -> windows::core::Result<Option<Open>> {
        let (root, path) = self.locate(key);
        Self::open_at(root, &path, access, REG_OPEN_CREATE_OPTIONS(0))
    }

    fn open_at(
        root: HKEY,
        path: &str,
        access: REG_SAM_FLAGS,
        options: REG_OPEN_CREATE_OPTIONS,
    ) -> windows::core::Result<Option<Open>> {
        let mut opened = HKEY::default();
        // SAFETY: the strings and `opened` outlive the call.
        let error = unsafe {
            RegOpenKeyExW(
                root,
                &HSTRING::from(path),
                Some(options.0),
                access | KEY_WOW64_64KEY,
                &mut opened,
            )
        };
        match error {
            e if e.is_ok() => Ok(Some(Open(opened))),
            e if is_missing(e) => Ok(None),
            e => Err(e.to_hresult().into()),
        }
    }

    fn open_to_read(&self, key: &Key) -> Result<Option<Open>> {
        self.open(key, KEY_READ)
            .with_context(|| format!("open {key}"))
    }

    fn check_link(&self, opened: &Open, key: &Key) -> Result<()> {
        let (root, path) = self.locate(key);
        self.check_link_at(opened, root, &path)
    }

    // What is changed afterwards is changed through the same handle: another process can put a link
    // at the path in the meantime.
    fn check_link_at(&self, opened: &Open, root: HKEY, path: &str) -> Result<()> {
        if !self.refuse_links {
            return Ok(());
        }
        let wanted = if root == HKEY_LOCAL_MACHINE {
            format!("\\REGISTRY\\MACHINE\\{path}")
        } else {
            format!("\\REGISTRY\\USER\\{}\\{path}", own_sid()?)
        };
        let actual = full_name(opened).with_context(|| format!("look up {wanted}"))?;
        if fold(&actual) != fold(&wanted) {
            bail!("{wanted} is a link to {actual}; left alone");
        }
        Ok(())
    }

    // The deepest key of the path that is there, and how many keys are.
    fn open_above(
        &self,
        root: HKEY,
        path: &str,
        access: REG_SAM_FLAGS,
    ) -> Result<(Option<Open>, usize)> {
        let ends = ends(path);
        let mut above = (None, 0);
        for (index, end) in ends.iter().enumerate().rev() {
            let options = REG_OPEN_CREATE_OPTIONS(0);
            if let Some(found) = Self::open_at(root, &path[..*end], access, options)? {
                self.check_link_at(&found, root, &path[..*end])?;
                above = (Some(found), index + 1);
                break;
            }
        }
        // A link to a key that isn't there doesn't open, but making its key would make that one.
        if self.refuse_links
            && let Some(end) = ends.get(above.1)
        {
            let missing = &path[..*end];
            if Self::open_at(root, missing, KEY_QUERY_VALUE, REG_OPTION_OPEN_LINK)?.is_some() {
                bail!("{missing} is a link that leads nowhere; left alone");
            }
        }
        Ok(above)
    }

    fn open_or_create(&self, key: &Key) -> Result<Open> {
        const WRITE: REG_SAM_FLAGS = REG_SAM_FLAGS(KEY_SET_VALUE.0 | KEY_QUERY_VALUE.0);
        if let Some(opened) = self.open(key, WRITE)? {
            self.check_link(&opened, key)?;
            return Ok(opened);
        }
        let (root, path) = self.locate(key);
        let ends = ends(&path);
        let (mut above, missing) =
            self.open_above(root, &path, KEY_CREATE_SUB_KEY | KEY_QUERY_VALUE)?;
        for index in missing..ends.len() {
            let start = index.checked_sub(1).map_or(0, |before| ends[before] + 1);
            let parent = above.as_ref().map_or(root, |open: &Open| open.0);
            let made = create(
                parent,
                &path[start..ends[index]],
                WRITE | KEY_CREATE_SUB_KEY,
            )?;
            self.check_link_at(&made, root, &path[..ends[index]])?;
            above = Some(made);
        }
        above.context("a registry key has no name")
    }
}

fn ends(path: &str) -> Vec<usize> {
    let ends = path.match_indices('\\').map(|(at, _)| at);
    ends.chain([path.len()]).collect()
}

fn create(parent: HKEY, name: &str, access: REG_SAM_FLAGS) -> Result<Open> {
    let mut made = HKEY::default();
    // SAFETY: the parent is open, and the name and `made` outlive the call.
    let error = unsafe {
        RegCreateKeyExW(
            parent,
            &HSTRING::from(name),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            access | KEY_WOW64_64KEY,
            None,
            &mut made,
            None,
        )
    };
    error.ok()?;
    Ok(Open(made))
}

// Windows links `CurrentControlSet` to a numbered set, and shares some keys between the views.
fn fold(name: &str) -> String {
    name.to_lowercase()
        .split('\\')
        .filter(|part| *part != "wow6432node")
        .map(|part| match part.strip_prefix("controlset") {
            Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                "currentcontrolset"
            }
            _ => part,
        })
        .collect::<Vec<_>>()
        .join("\\")
}

// The result points into `text`, which has to outlive it.
fn unicode(text: &mut [u16]) -> Result<UNICODE_STRING> {
    let length = u16::try_from(text.len() * 2).context("the name of a value is too long")?;
    Ok(UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: PWSTR(text.as_mut_ptr()),
    })
}

fn full_name(opened: &Open) -> Result<String> {
    let mut buffer = vec![0u32; 1 + 32 * 1024 / 2];
    let mut size = 0;
    // SAFETY: the length given is that of `buffer`, which is aligned for a KEY_NAME_INFORMATION: a
    // u32 with the length of the name in bytes, then the name.
    let status = unsafe {
        NtQueryKey(
            HANDLE(opened.0.0),
            KeyNameInformation,
            Some(buffer.as_mut_ptr().cast()),
            (buffer.len() * 4) as u32,
            &mut size,
        )
    };
    status.ok()?;
    let units: Vec<u16> = buffer[1..]
        .iter()
        .flat_map(|two| [*two as u16, (*two >> 16) as u16])
        .take(buffer[0] as usize / 2)
        .collect();
    Ok(String::from_utf16(&units)?)
}

impl Registry for LiveRegistry {
    fn get(&self, key: &Key, name: &str) -> Result<Option<RawValue>> {
        let Some(opened) = self.open_to_read(key)? else {
            return Ok(None);
        };
        let mut wide: Vec<u16> = name.encode_utf16().collect();
        let mut buffer = vec![0u32; 64];
        loop {
            let mut needed = 0;
            // SAFETY: the length given is that of `buffer`, which is aligned for a
            // KEY_VALUE_PARTIAL_INFORMATION: an index, the type and the length as u32, then the
            // data.
            let status = unsafe {
                NtQueryValueKey(
                    HANDLE(opened.0.0),
                    &unicode(&mut wide)?,
                    KeyValuePartialInformation,
                    Some(buffer.as_mut_ptr().cast()),
                    (buffer.len() * 4) as u32,
                    &mut needed,
                )
            };
            match status {
                STATUS_OBJECT_NAME_NOT_FOUND => return Ok(None),
                STATUS_BUFFER_OVERFLOW | STATUS_BUFFER_TOO_SMALL => {
                    buffer.resize((needed as usize).div_ceil(4), 0);
                    continue;
                }
                status => status.ok().with_context(|| format!("read {key}\\{name}"))?,
            }
            let bytes = buffer[3..].iter().flat_map(|four| four.to_le_bytes());
            return Ok(Some(RawValue {
                kind: buffer[1],
                bytes: bytes.take(buffer[2] as usize).collect(),
            }));
        }
    }

    fn set(&self, key: &Key, name: &str, value: &RawValue) -> Result<()> {
        let opened = self
            .open_or_create(key)
            .with_context(|| format!("open {key} to write"))?;
        let mut wide: Vec<u16> = name.encode_utf16().collect();
        // `RegSetValueExW` looks past the data for a NUL and stores it too, so it can't put back a
        // string that had none.
        // SAFETY: the name and the bytes outlive the call.
        let status = unsafe {
            NtSetValueKey(
                HANDLE(opened.0.0),
                &unicode(&mut wide)?,
                None,
                value.kind,
                Some(value.bytes.as_ptr().cast()),
                value.bytes.len() as u32,
            )
        };
        status.ok().with_context(|| format!("write {key}\\{name}"))
    }

    fn delete_value(&self, key: &Key, name: &str) -> Result<()> {
        let opened = self
            .open(key, KEY_SET_VALUE | KEY_QUERY_VALUE)
            .with_context(|| format!("open {key} to write"))?;
        let Some(opened) = opened else {
            return Ok(());
        };
        self.check_link(&opened, key)?;
        // SAFETY: the name outlives the call.
        match unsafe { RegDeleteValueW(opened.0, &HSTRING::from(name)) } {
            error if is_missing(error) => Ok(()),
            error => check(error, || format!("delete {key}\\{name}")),
        }
    }

    fn key_exists(&self, key: &Key) -> Result<bool> {
        match self.open(key, KEY_QUERY_VALUE) {
            Ok(opened) => Ok(opened.is_some()),
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Ok(true),
            Err(e) => Err(e).with_context(|| format!("open {key}")),
        }
    }

    fn delete_key_if_empty(&self, key: &Key) -> Result<()> {
        let opened = self
            .open(key, KEY_READ | REG_SAM_FLAGS(DELETE.0))
            .with_context(|| format!("open {key} to delete it"))?;
        let Some(opened) = opened else {
            return Ok(());
        };
        self.check_link(&opened, key)?;
        let (mut keys, mut values) = (0, 0);
        // SAFETY: the two counts outlive the call; the rest isn't asked for.
        let error = unsafe {
            RegQueryInfoKeyW(
                opened.0,
                None,
                None,
                None,
                Some(&mut keys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            )
        };
        check(error, || format!("inspect {key}"))?;
        if keys + values > 0 {
            return Ok(());
        }
        // SAFETY: the handle is open until `opened` drops.
        let status = unsafe { NtDeleteKey(HANDLE(opened.0.0)) };
        status.ok().with_context(|| format!("delete {key}"))
    }

    fn check_write(&self, key: &Key) -> Result<()> {
        let (root, path) = self.locate(key);
        self.open_above(root, &path, KEY_QUERY_VALUE)
            .map(drop)
            .with_context(|| format!("open {key}"))
    }

    fn list(&self, key: &Key) -> Result<Option<Listing>> {
        let Some(opened) = self.open_to_read(key)? else {
            return Ok(None);
        };
        // The longest name Windows allows, of a value and of a key, with its NUL.
        let mut name = vec![0u16; 16384];
        let mut listing = Listing::default();
        for index in 0.. {
            let mut length = name.len() as u32;
            // SAFETY: `length` is that of `name`, and both outlive the call.
            let error = unsafe {
                RegEnumValueW(
                    opened.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut length,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if error == ERROR_NO_MORE_ITEMS {
                break;
            }
            check(error, || format!("list {key}"))?;
            let found = String::from_utf16(&name[..length as usize])
                .with_context(|| format!("a value name in {key}"))?;
            if let Some(value) = self.get(key, &found)? {
                listing.values.push((found, value));
            }
        }
        for index in 0.. {
            let mut length = name.len() as u32;
            // SAFETY: `length` is that of `name`, and both outlive the call.
            let error = unsafe {
                RegEnumKeyExW(
                    opened.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut length,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if error == ERROR_NO_MORE_ITEMS {
                break;
            }
            check(error, || format!("list {key}"))?;
            listing
                .keys
                .push(String::from_utf16_lossy(&name[..length as usize]));
        }
        Ok(Some(listing))
    }
}

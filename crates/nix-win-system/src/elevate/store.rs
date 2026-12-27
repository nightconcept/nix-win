use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_READ, GetFileInformationByHandle, OPEN_EXISTING,
};
use windows::core::{HSTRING, PWSTR};

use crate::registry::LiveRegistry;
use crate::script::program_files;
use crate::win::take_local;

const PLAN: &str = "plan.json";
const RESULTS: &str = "results.jsonl";
const OLD: Duration = Duration::from_secs(24 * 60 * 60);

/// The folder where the administrator process keeps its copy of a plan and its results, one folder
/// for each run.
pub struct Store {
    root: PathBuf,
    /// The account that owns everything in it, as SDDL writes it.
    owner: String,
}

/// The folder of one run.
pub struct Run {
    folder: PathBuf,
    security: String,
}

struct Security(PSECURITY_DESCRIPTOR);

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it with `LocalAlloc` for this value alone.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

const OWNER_AND_ACCESS: OBJECT_SECURITY_INFORMATION =
    OBJECT_SECURITY_INFORMATION(OWNER_SECURITY_INFORMATION.0 | DACL_SECURITY_INFORMATION.0);

impl Security {
    fn parse(text: &str) -> Result<Self> {
        let mut parsed = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the text and `parsed` outlive the call.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(text),
                SDDL_REVISION_1,
                &mut parsed,
                None,
            )
        }
        .context("read the access rights")?;
        Ok(Self(parsed))
    }

    fn of(file: HANDLE) -> Result<Self> {
        let mut found = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the handle is open, and `found` outlives the call.
        unsafe {
            GetSecurityInfo(
                file,
                SE_FILE_OBJECT,
                OWNER_AND_ACCESS,
                None,
                None,
                None,
                None,
                Some(&mut found),
            )
        }
        .ok()
        .context("read the access rights of a file")?;
        Ok(Self(found))
    }

    /// Two that mean the same give the same text.
    fn text(&self) -> Result<String> {
        let mut text = PWSTR::null();
        // SAFETY: the descriptor is valid while `self` lives, and `text` outlives the call.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0,
                SDDL_REVISION_1,
                OWNER_AND_ACCESS,
                &mut text,
                None,
            )
        }?;
        // `AI` says that inheritance was worked out, which changes nothing.
        Ok(take_local(text)?.replace("D:PAI(", "D:P("))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

/// Open something that is there, or with `security` make a new file. A link isn't followed.
fn open(path: &Path, access: u32, security: Option<&str>) -> Result<File> {
    let security = security.map(Security::parse).transpose()?;
    let attributes = security.as_ref().map(Security::attributes);
    // SAFETY: everything passed outlives the call, and the `File` alone owns the handle.
    unsafe {
        let handle = CreateFileW(
            &HSTRING::from(path),
            access,
            FILE_SHARE_READ,
            attributes.as_ref().map(|a| &raw const *a),
            if security.is_some() {
                CREATE_NEW
            } else {
                OPEN_EXISTING
            },
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .with_context(|| format!("open {}", path.display()))?;
        Ok(File::from_raw_handle(handle.0))
    }
}

/// Check that an open file or folder is no link and has exactly these owner and rights. A normal
/// process can't give anything an administrator as its owner.
fn check(file: &File, path: &Path, folder: bool, security: &str) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open, and `info` outlives the call.
    unsafe { GetFileInformationByHandle(handle, &mut info) }?;
    let has = |attribute: FILE_FLAGS_AND_ATTRIBUTES| info.dwFileAttributes & attribute.0 != 0;
    if has(FILE_ATTRIBUTE_REPARSE_POINT) || has(FILE_ATTRIBUTE_DIRECTORY) != folder {
        bail!("{} is a link or not what it should be", path.display());
    }
    if Security::of(handle)?.text()? != Security::parse(security)?.text()? {
        bail!(
            "{} wasn't made by nix-win's administrator process, or its access rights were changed; \
             delete it",
            path.display()
        );
    }
    Ok(())
}

fn create_folder(path: &Path, security: &str) -> windows::core::Result<()> {
    let security = Security::parse(security).map_err(|_| windows::core::Error::from_thread())?;
    let attributes = security.attributes();
    // SAFETY: the path and the attributes outlive the call.
    unsafe { CreateDirectoryW(&HSTRING::from(path), Some(&raw const attributes)) }
}

/// A name that no other process can guess.
pub fn new_run_name() -> Result<String> {
    let id = windows::core::GUID::new().context("make a name for this run")?;
    Ok(format!("{:032x}", id.to_u128()))
}

impl Store {
    pub fn of_administrators() -> Result<Self> {
        Ok(Self {
            root: program_files(&LiveRegistry::new())?.join("nix-win-elevated"),
            owner: "BA".into(),
        })
    }

    #[cfg(test)]
    pub fn of_user(root: PathBuf, sid: &str) -> Self {
        Self {
            root,
            owner: sid.into(),
        }
    }

    fn folder_security(&self) -> String {
        let owner = &self.owner;
        format!("O:{owner}D:P(A;OICI;FA;;;{owner})(A;OICI;FA;;;SY)")
    }

    fn result_security(&self, reader: &str) -> String {
        let owner = &self.owner;
        format!("O:{owner}D:P(A;;FA;;;{owner})(A;;FA;;;SY)(A;;FR;;;{reader})")
    }

    pub fn create_run(&self, name: &str) -> Result<Run> {
        let security = self.folder_security();
        if !self.root.exists() {
            create_folder(&self.root, &security)
                .with_context(|| format!("make {}", self.root.display()))?;
        }
        let root = open(&self.root, FILE_GENERIC_READ.0, None)?;
        check(&root, &self.root, true, &security)?;
        self.remove_old_runs()?;
        let folder = self.root.join(name);
        // Fails when it is there already.
        create_folder(&folder, &security).with_context(|| format!("make {}", folder.display()))?;
        Ok(Run {
            folder,
            security: self.result_security("{reader}"),
        })
    }

    /// The user who started a run can't delete its folder, so a later one does.
    fn remove_old_runs(&self) -> Result<()> {
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
            if age > OLD {
                std::fs::remove_dir_all(entry.path())
                    .with_context(|| format!("remove {}", entry.path().display()))?;
            }
        }
        Ok(())
    }

    /// The results of a run, from a file that its administrator process made for `reader`.
    pub fn read_results(&self, name: &str, reader: &str) -> Result<String> {
        let path = self.root.join(name).join(RESULTS);
        let mut file = open(&path, FILE_GENERIC_READ.0, None)?;
        check(&file, &path, false, &self.result_security(reader))?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(text)
    }
}

impl Run {
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Copy the plan in and give the bytes of the copy.
    pub fn keep_plan(&self, bytes: &[u8]) -> Result<Vec<u8>> {
        let path = self.folder.join(PLAN);
        let mut copy = File::create_new(&path).context("copy the plan")?;
        copy.write_all(bytes)?;
        drop(copy);
        std::fs::read(&path).context("read the copy of the plan")
    }

    pub fn create_results(&self, reader: &str) -> Result<File> {
        open(
            &self.folder.join(RESULTS),
            FILE_GENERIC_WRITE.0,
            Some(&self.security.replace("{reader}", reader)),
        )
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // It may hold scripts, and the results are all that is read later.
        let _ = std::fs::remove_file(self.folder.join(PLAN));
    }
}

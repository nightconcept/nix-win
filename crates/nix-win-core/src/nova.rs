//! The pinned nova-nix, which does all Nix evaluation and applies the user's part.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
use nix_win_system::output_with_us;
use sha2::{Digest, Sha256};

use crate::fetch::{Download, download, move_into_place};
use crate::plan::pc_file;
use crate::switch::{UserChanges, UserPart};

mod edits;

pub use edits::with_entry;

pub const VERSION: &str = "0.24.0.0";
const URL: &str =
    "https://github.com/Novavero-AI/nova-nix/releases/download/v0.24.0.0/nova-nix-windows-x64.zip";
const SHA256: &str = "3b9879da3bf5fbbb30897aa411b3f593cba48347a3f4b6a98bea108053d16356";
const PROGRAM: &str = "nova-nix-windows-x64/bin/nova-nix.exe";

/// Names another nova-nix.exe to use, for tests and development.
pub const OVERRIDE: &str = "NIX_WIN_NOVA_NIX";

pub struct NovaNix {
    program: PathBuf,
    /// Given to every evaluation, so that a fetch in someone's Nix code writes to our cache and
    /// not to `C:\nix`.
    store: PathBuf,
    /// Where nova-nix writes down what it set.
    record: PathBuf,
    pub show_trace: bool,
}

impl NovaNix {
    /// `folder` is nova-nix's own, below the user's local AppData.
    pub fn find(
        cache: &Path,
        folder: &Path,
        program: Option<PathBuf>,
        say: &dyn Fn(&str),
    ) -> Result<Self> {
        let store = cache.join("store");
        let record = folder.join("pc").join("state.json");
        if let Some(program) = program {
            if !program.is_file() {
                bail!("{OVERRIDE} names {}, which isn't a file", program.display());
            }
            return Ok(Self {
                program,
                store,
                record,
                show_trace: false,
            });
        }
        let home = cache.join("nova-nix").join(VERSION);
        let program = home.join(PROGRAM);
        if !program.is_file() {
            say(&format!("Downloading nova-nix {VERSION}"));
            let Download::Got(zip) = download(URL)? else {
                bail!("nova-nix {VERSION} is no longer at {URL}");
            };
            install(&zip, SHA256, &home)?;
        }
        Ok(Self {
            program,
            store,
            record,
            show_trace: false,
        })
    }

    /// Evaluate a file fully to JSON. The error output holds traces and warnings.
    pub fn eval(&self, file: &Path) -> Result<Output> {
        let mut command = Command::new(&self.program);
        command
            .args(["eval", "--strict", "--json"])
            .args(["--extra-experimental-features", "flakes"])
            .arg("--store")
            .arg(&self.store)
            .arg(file)
            // As in a flake, the result doesn't depend on who runs it or on NIX_PATH.
            .env_clear();
        for name in [
            "SystemRoot",
            "SystemDrive",
            "LOCALAPPDATA",
            "APPDATA",
            "USERPROFILE",
            "TEMP",
            "TMP",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command.output().with_context(|| self.not_started())
    }

    fn pc(&self, arguments: &[&str], plan: Option<&Path>) -> Result<String> {
        let mut command = Command::new(&self.program);
        command.arg("pc").args(arguments);
        if let Some(plan) = plan {
            command.arg(pc_file(plan));
        }
        let output = output_with_us(&mut command).with_context(|| self.not_started())?;
        let text = String::from_utf8_lossy(&output.stdout);
        let text = format!("{text}{}", String::from_utf8_lossy(&output.stderr));
        if !output.status.success() {
            bail!("{}", text.trim());
        }
        Ok(text)
    }

    fn not_started(&self) -> String {
        format!("failed to start {}", self.program.display())
    }
}

impl UserPart for NovaNix {
    fn changes(&self, plan: &Path) -> Result<UserChanges> {
        let text = self.pc(&["switch", "--dry-run"], Some(plan));
        let changes = text.and_then(|text| edits::read_dry_run(&text, &self.record));
        changes.with_context(|| {
            let part = pc_file(plan);
            format!(
                "nova-nix refuses the user's part of the plan ({})",
                part.display()
            )
        })
    }

    fn switch(&self, plan: &Path, force: bool) -> Result<String> {
        let mut arguments = vec!["switch"];
        arguments.extend(force.then_some("--force"));
        self.pc(&arguments, Some(plan))
    }

    fn remove(&self) -> Result<String> {
        self.pc(&["remove"], None)
    }
}

fn install(zip: &[u8], sha256: &str, home: &Path) -> Result<()> {
    let found = format!("{:x}", Sha256::digest(zip));
    if found != sha256 {
        bail!("the nova-nix download isn't the pinned one\n  wanted: {sha256}\n  got:    {found}");
    }
    let parent = home.parent().context("the cache has no folder")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to make {}", parent.display()))?;
    let staging = tempfile::Builder::new()
        .prefix(".partial-")
        .tempdir_in(parent)
        .context("failed to make a folder in the cache")?;
    let mut archive =
        zip::ZipArchive::new(Cursor::new(zip)).context("the nova-nix zip is damaged")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).context("the nova-nix zip is damaged")?;
        let name = entry
            .enclosed_name()
            .with_context(|| format!("the nova-nix zip has the path '{}'", entry.name()))?;
        let path = staging.path().join(name);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut contents = Vec::new();
        entry
            .read_to_end(&mut contents)
            .context("the nova-nix zip is damaged")?;
        std::fs::write(&path, contents)
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    move_into_place(staging.path(), home)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn zip_with(name: &str) -> Vec<u8> {
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        out.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        out.write_all(b"program").unwrap();
        out.finish().unwrap().into_inner()
    }

    #[test]
    fn only_the_pinned_zip_is_unpacked() {
        let cache = tempfile::tempdir().unwrap();
        let home = cache.path().join("nova-nix").join("1");
        let zip = zip_with(PROGRAM);
        let err = install(&zip, SHA256, &home).unwrap_err().to_string();
        assert!(err.contains("isn't the pinned one"), "{err}");
        assert!(!home.exists());

        install(&zip, &format!("{:x}", Sha256::digest(&zip)), &home).unwrap();
        assert_eq!(std::fs::read(home.join(PROGRAM)).unwrap(), b"program");
    }

    #[test]
    fn a_zip_that_leaves_its_folder_is_refused() {
        let cache = tempfile::tempdir().unwrap();
        let zip = zip_with("../../out.exe");
        let hash = format!("{:x}", Sha256::digest(&zip));
        let home = cache.path().join("a").join("b");
        assert!(install(&zip, &hash, &home).is_err());
        assert!(!cache.path().join("out.exe").exists());
    }

    #[test]
    fn an_override_must_be_a_file() {
        let cache = tempfile::tempdir().unwrap();
        let missing = Some(cache.path().join("none.exe"));
        let found = NovaNix::find(cache.path(), cache.path(), missing, &|_| ());
        let err = found.err().unwrap();
        assert!(err.to_string().contains(OVERRIDE));
    }
}

//! The file with the versions of winget and npm packages, which `update-versions` writes.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use nix_win_packages::npm::is_exact;
use nix_win_packages::{Latest, Manager, Problem};
use serde_json::Value;

use super::Packages;
use super::wanted::Declared;

/// What `update-versions` did.
#[derive(Debug)]
pub struct Updated {
    /// What moved, as text.
    pub text: String,
    /// The packages whose newest version couldn't be read. They keep the version they had.
    pub problems: Vec<Problem>,
}

type Versions = BTreeMap<String, BTreeMap<String, String>>;

/// A versions file that can be written.
struct VersionsFile {
    path: PathBuf,
    versions: Versions,
    /// Made before anything is looked up, since a folder that can't be written to is known only by trying.
    new: tempfile::NamedTempFile,
}

impl VersionsFile {
    fn open(path: &str, flake: &Path) -> Result<Self> {
        let path = PathBuf::from(path.replace('/', "\\"));
        let folder = path.parent().context("the versions file has no folder")?;
        let real = |folder: &Path| {
            folder
                .canonicalize()
                .with_context(|| format!("failed to find {}", folder.display()))
        };
        if !real(folder)?.starts_with(real(flake)?) {
            bail!(
                "nix-win.versionsFile is {}, outside the flake in {}, so it isn't changed",
                path.display(),
                flake.display()
            );
        }
        let cannot = || format!("can't write to {}", path.display());
        let versions = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .with_context(|| format!("{} isn't a list of versions", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Versions::new(),
            Err(e) => return Err(e).with_context(cannot),
        };
        if path.metadata().is_ok_and(|m| m.permissions().readonly()) {
            bail!("{}: it is read-only", cannot());
        }
        let new = tempfile::Builder::new()
            .prefix(".versions-")
            .tempfile_in(folder)
            .with_context(cannot)?;
        Ok(Self {
            path,
            versions,
            new,
        })
    }

    fn write(mut self) -> Result<()> {
        let text = format!("{}\n", serde_json::to_string_pretty(&self.versions)?);
        self.new.write_all(text.as_bytes())?;
        self.new
            .persist(&self.path)
            .with_context(|| format!("can't write to {}", self.path.display()))?;
        Ok(())
    }
}

/// Take the newest versions over, and say what moved.
fn record(
    versions: &mut Versions,
    manager: Manager,
    latest: Latest,
) -> (Vec<String>, Vec<Problem>) {
    let mut moved = Vec::new();
    let mut problems = latest.problems;
    for (name, newest) in latest.versions {
        // The next build would refuse it.
        if manager == Manager::Npm && !is_exact(&newest) {
            problems.push(Problem {
                manager,
                name,
                message: format!("npm gave {newest:?}, which isn't an exact version"),
            });
            continue;
        }
        let known = versions.entry(manager.to_string()).or_default();
        match known.insert(name.clone(), newest.clone()) {
            Some(before) if before == newest => {}
            Some(before) => moved.push(format!("{manager}: {name} {before} -> {newest}")),
            None => moved.push(format!("{manager}: {name} {newest}, new here")),
        }
    }
    (moved, problems)
}

impl Packages<'_> {
    /// Ask winget and npm for the newest versions of what an evaluated config declares, and write them to
    /// its versions file, which has to be in the folder `flake`. Installs nothing.
    pub fn update_versions(&self, evaluated: &Value, flake: &Path) -> Result<Updated> {
        let declared = Declared::of_evaluation(evaluated)?;
        let file = declared.versions_file.as_deref().context(
            "the config names no file for the versions; set nix-win.versionsFile to one in your flake, \
             such as ./versions.json",
        )?;
        let mut file = VersionsFile::open(file, flake)?;

        let winget = self.winget().latest(&declared.winget);
        let (mut moved, mut problems) = record(&mut file.versions, Manager::Winget, winget);
        if !declared.npm.packages.is_empty() {
            match self.npm() {
                Ok(npm) => {
                    let latest = npm.latest(&declared.npm);
                    let (more, failed) = record(&mut file.versions, Manager::Npm, latest);
                    moved.extend(more);
                    problems.extend(failed);
                }
                Err(e) => problems.push(Problem {
                    manager: Manager::Npm,
                    name: "every package".into(),
                    message: format!("{e:#}"),
                }),
            }
        }
        let text = if moved.is_empty() {
            "No version moved\n".to_string()
        } else {
            let path = file.path.display().to_string();
            file.write()?;
            format!("{}\nWrote {path}\n", moved.join("\n"))
        };
        Ok(Updated { text, problems })
    }
}

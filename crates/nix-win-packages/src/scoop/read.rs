use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

use super::bucket::Index;
use super::{
    Architecture, Bucket, Checkout, Desired, Installed, Manifest, Observed, ObservedBucket, Scoop,
    app_key, is_under, valid_name,
};
use crate::Cmd;
use crate::redact::clean;
use crate::run::run_ok;

#[derive(Deserialize)]
struct Export {
    apps: Vec<ExportedApp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportedApp {
    name: String,
    version: Option<String>,
    source: Option<String>,
    info: String,
}

fn parse_export(output: &str, root: &Path) -> Result<(Vec<Installed>, Vec<String>)> {
    let export: Export = serde_json::from_str(output.trim_start_matches('\u{feff}'))
        .context("scoop export gave no list of apps")?;
    let (apps, others): (Vec<_>, Vec<_>) = export
        .apps
        .into_iter()
        .partition(|app| valid_name(&app.name));
    let apps = apps
        .into_iter()
        .map(|app| {
            let has = |what| app.info.split(',').any(|part| part.trim() == what);
            let mut info = app.info.split(',');
            let architecture = info.find_map(|part| Architecture::parse(part.trim()));
            let bucket = app.source.as_deref().and_then(|source| {
                if valid_name(source) {
                    return Some(source.to_string());
                }
                let inside = is_under(source, &root.join("buckets"))?;
                inside.split('\\').next().map(Into::into)
            });
            Installed {
                held: has("Held package"),
                unreadable: false,
                global: has("Global install"),
                broken: false,
                failed: has("Install failed") || app.version.is_none(),
                name: app.name,
                version: app.version,
                bucket,
                depends: None,
                architecture,
            }
        })
        .collect();
    Ok((apps, others.into_iter().map(|app| app.name).collect()))
}

fn running_in(apps: &Path, programs: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut running: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for path in programs.lines().map(str::trim) {
        if let Some(inside) = is_under(path, apps)
            && let Some((app, file)) = inside.split_once('\\')
        {
            let file = file.rsplit('\\').next().unwrap_or(file);
            running
                .entry(app.to_string())
                .or_default()
                .insert(file.to_string());
        }
    }
    running
}

/// What Scoop writes when an install has ended, under the names of now and of older versions.
const WRITTEN_LAST: [&str; 4] = [
    "scoop-manifest.json",
    "manifest.json",
    "scoop-install.json",
    "install.json",
];

/// What Scoop writes last into an installed version. An unfinished install has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Record {
    Missing,
    Unreadable,
    Present { held: bool },
}

impl Record {
    pub fn of_version(folder: &Path) -> Self {
        for file in ["scoop-install.json", "install.json"] {
            let bytes = match std::fs::read(folder.join(file)) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(_) => return Self::Unreadable,
            };
            let text = String::from_utf8_lossy(&bytes);
            return match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
                Ok(Value::Object(record)) => Self::Present {
                    held: !matches!(
                        record.get("hold"),
                        None | Some(Value::Null | Value::Bool(false))
                    ),
                },
                _ => Self::Unreadable,
            };
        }
        Self::Missing
    }

    /// The record of the linked version of the app in `folder`. After an update that stopped half way
    /// that one has none, and then any other version that is held or can't be read counts.
    pub fn of_app(folder: &Path) -> Self {
        let mut found = Self::of_version(&folder.join("current"));
        if found != Self::Missing {
            return found;
        }
        let versions = match std::fs::read_dir(folder) {
            Ok(versions) => versions,
            Err(error) if error.kind() == ErrorKind::NotFound => return found,
            Err(_) => return Self::Unreadable,
        };
        for version in versions {
            let Ok(version) = version else {
                return Self::Unreadable;
            };
            let name = version.file_name().to_string_lossy().into_owned();
            let replaced = name.starts_with('_') && name.contains(".old");
            if replaced || name == "current" || !version.path().is_dir() {
                continue;
            }
            match Self::of_version(&version.path()) {
                Self::Missing => {}
                Self::Present { held: false } if found != Self::Missing => {}
                Self::Unreadable => return Self::Unreadable,
                record => found = record,
            }
        }
        found
    }
}

/// What an app on the disk needs.
pub(super) enum NeedsNow {
    Known(Vec<String>),
    /// No install of it ever ended.
    NotInstalled,
    Unknown,
}

impl Scoop<'_> {
    /// Read what an app needs, which is what its linked version says. An older version counts only when no
    /// other was installed over it: nothing is linked, or `seen` was unfinished already and still is.
    pub(super) fn needs_now(&self, app: &str, seen: Option<&Installed>) -> NeedsNow {
        let folder = self.setup.app_dir(app);
        let current = folder.join("current");
        let known = |manifest: Manifest| NeedsNow::Known(manifest.depends);
        if let Some(manifest) = Manifest::installed(&current) {
            return known(manifest);
        }
        // A link that leads nowhere is there.
        let is_absent = |path: &Path| {
            let found = path.symlink_metadata();
            found.is_err_and(|error| error.kind() == ErrorKind::NotFound)
        };
        let is_unfinished = || {
            seen.is_some_and(|seen| seen.failed || seen.broken)
                && WRITTEN_LAST
                    .iter()
                    .all(|file| is_absent(&current.join(file)))
        };
        if !is_absent(&current) && !is_unfinished() {
            return NeedsNow::Unknown;
        }
        match seen.and_then(|seen| seen.version.as_deref()) {
            None => NeedsNow::NotInstalled,
            Some(version) => Some(version)
                .filter(|version| valid_name(version))
                .and_then(|version| Manifest::installed(&folder.join(version)))
                .map_or(NeedsNow::Unknown, known),
        }
    }

    /// Look at the installed apps, the buckets and the running programs. Changes nothing outside
    /// [`Setup::scratch`](super::Setup::scratch).
    ///
    /// A list that can't be read is an error, so that it is never taken for an empty one. One app or
    /// bucket that can't be read is marked so in the result, for [`compare`](super::compare) to leave.
    pub fn read(&self, desired: &Desired) -> Result<Observed> {
        clean(self.look(desired))
    }

    fn look(&self, desired: &Desired) -> Result<Observed> {
        super::config::delete_token(&self.setup).context("scoop")?;
        desired.validate()?;
        if !self.setup.core().join("bin/scoop.ps1").exists() {
            bail!(
                "scoop: Scoop is not installed in {}",
                self.setup.root.display()
            );
        }
        let config = super::config::read(&self.setup.config).context("scoop")?;
        let paused = super::config::left_paused(&self.setup.config).context("scoop")?;
        if config
            .get("no_junction")
            .is_some_and(|value| *value == true)
        {
            bail!("scoop: the no_junction setting is on, which nix-win doesn't support");
        }
        let export = run_ok(self.runner, &self.command(["export"]), "scoop export")?;
        let (mut apps, mut unlisted) = parse_export(&export.text(), &self.setup.root)?;
        for app in apps.iter_mut().filter(|app| !app.global) {
            let folder = self.setup.app_dir(&app.name);
            let record = Record::of_app(&folder);
            app.held |= record == Record::Present { held: true };
            app.unreadable = record == Record::Unreadable;
            app.broken =
                !app.failed && Record::of_version(&folder.join("current")) == Record::Missing;
            app.depends = match self.needs_now(&app.name, Some(app)) {
                NeedsNow::Known(depends) => Some(depends),
                NeedsNow::NotInstalled | NeedsNow::Unknown => None,
            };
        }
        let listed = apps.iter().filter(|app| !app.global);
        let listed: BTreeSet<_> = listed.map(|app| &app.name).chain(&unlisted).collect();
        let more = self.app_folders()?.into_iter();
        let more: Vec<_> = more.filter(|name| !listed.contains(name)).collect();
        unlisted.extend(more);

        let mut buckets = self.read_buckets(desired, &apps)?;
        for manifest in buckets.iter_mut().flat_map(|b| b.manifests.values_mut()) {
            let is_on = |setting: &str| config.get(setting).is_some_and(|value| *value == true);
            manifest.helpers.retain(|helper| match helper.as_str() {
                "7zip" => !is_on("use_external_7zip"),
                "lessmsi" => is_on("use_lessmsi"),
                _ => true,
            });
        }
        // Where Scoop itself looks.
        let is_arm = std::env::var_os("ProgramFiles(Arm)").is_some_and(|path| !path.is_empty());
        let private = self.setup.private_hosts.iter();
        Ok(Observed {
            apps,
            unlisted,
            buckets,
            running: self.running()?,
            architecture: Architecture::of_scoop(config.get("default_architecture"), is_arm),
            without_token: private
                .filter(|host| !host.token_file.is_file())
                .cloned()
                .collect(),
            config_left_changed: paused.is_some(),
        })
    }

    pub(super) fn app_folders(&self) -> Result<Vec<String>> {
        let folder = self.setup.root.join("apps");
        let list = || -> std::io::Result<Vec<String>> {
            let mut names = Vec::new();
            for entry in std::fs::read_dir(&folder)? {
                let entry = entry?;
                if entry.path().is_dir() && entry.file_name() != "scoop" {
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
            Ok(names)
        };
        list().with_context(|| format!("scoop: couldn't list {}", folder.display()))
    }

    pub(super) fn running(&self) -> Result<BTreeMap<String, BTreeSet<String>>> {
        let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
                      Get-Process | ForEach-Object Path";
        let args = ["-NoProfile", "-NonInteractive", "-Command", script];
        let cmd = Cmd::new(&self.setup.powershell).args(args);
        let programs = run_ok(self.runner, &cmd, "Get-Process")?.text();
        if programs.trim().is_empty() {
            bail!("scoop: Get-Process listed no programs");
        }
        Ok(running_in(&self.setup.root.join("apps"), &programs))
    }

    fn in_search_order<'b>(&self, desired: &'b Desired) -> Result<Vec<&'b Bucket>> {
        let known = super::config::read(&self.setup.core().join("buckets.json"))?;
        let mut buckets: Vec<_> = desired.buckets.iter().collect();
        buckets.sort_by_key(|bucket| {
            let name = &bucket.name;
            let place = known.keys().position(|k| k.eq_ignore_ascii_case(name));
            (place.unwrap_or(usize::MAX), name.to_ascii_lowercase())
        });
        Ok(buckets)
    }

    pub(super) fn read_bucket(&self, bucket: &Bucket) -> Result<(Checkout, Option<Index>)> {
        let checkout = self.checkout(&bucket.name)?;
        if let Checkout::Present { url, refusal, .. } = &checkout
            && (refusal.is_some() || !super::same_repository(url, &bucket.url))
        {
            let folder = self.setup.bucket_dir(&bucket.name);
            // Without a .git of its own, git would answer for a repository around it.
            let has_locked = folder.join(".git").exists()
                && self.has_commit(&folder, &bucket.rev).unwrap_or(false);
            let index = has_locked.then(|| self.index(bucket).ok()).flatten();
            return Ok((checkout, index));
        }
        let index = self.index(bucket)?;
        Ok((checkout, Some(index)))
    }

    fn read_buckets(&self, desired: &Desired, apps: &[Installed]) -> Result<Vec<ObservedBucket>> {
        let unknown = |error: anyhow::Error| Checkout::Unknown {
            why: format!("{error:#}"),
        };
        let mut buckets = Vec::new();
        for bucket in self.in_search_order(desired)? {
            let (checkout, index) = self
                .read_bucket(bucket)
                .unwrap_or_else(|error| (unknown(error), None));
            let observed = ObservedBucket {
                name: bucket.name.clone(),
                checkout,
                readable: index.is_some(),
                manifests: BTreeMap::new(),
            };
            buckets.push((observed, index));
        }

        let declared = desired.apps.iter().map(|app| app.name.as_str());
        let mut seen = BTreeSet::new();
        let mut pending: BTreeSet<String> = declared
            .chain(apps.iter().map(|app| app.name.as_str()))
            .map(str::to_ascii_lowercase)
            .collect();
        let needs = apps
            .iter()
            .filter_map(|app| app.depends.as_deref())
            .flatten();
        pending.extend(needs.filter_map(|dep| app_key(dep).ok()));
        while !pending.is_empty() {
            let mut next = BTreeSet::new();
            for (bucket, state) in &mut buckets {
                let Some(index) = state else { continue };
                let here: Vec<&str> = pending
                    .iter()
                    .map(String::as_str)
                    .filter(|app| index.paths.contains_key(*app))
                    .collect();
                if here.is_empty() {
                    continue;
                }
                match self.manifests(index, &here) {
                    Ok(manifests) => {
                        let needs = manifests
                            .values()
                            .flat_map(|manifest| manifest.depends.iter().chain(&manifest.helpers));
                        next.extend(needs.filter_map(|dep| app_key(dep).ok()));
                        bucket.manifests.extend(manifests);
                    }
                    Err(error) => {
                        bucket.checkout = unknown(error);
                        bucket.readable = false;
                        bucket.manifests.clear();
                        *state = None;
                    }
                }
            }
            seen.append(&mut pending);
            pending = next.difference(&seen).cloned().collect();
        }
        Ok(buckets.into_iter().map(|(bucket, _)| bucket).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> &'static Path {
        Path::new("C:/Users/me/scoop")
    }

    #[test]
    fn an_export_gives_versions_buckets_and_states() {
        let output = r#"{
  "buckets": [],
  "apps": [
    { "Name": "git", "Version": "2.44.0", "Source": "main", "Info": "" },
    { "Name": "t3code", "Version": "0.1.17", "Source": "extras", "Info": "Held package, 32bit" },
    { "Name": "vlc", "Version": "3.0", "Source": "extras", "Info": "Global install" },
    { "Name": "plex", "Version": null, "Info": "Install failed" },
    { "Name": "opencode", "Version": "1.0", "Source": "C:\\Users\\Me\\scoop\\buckets\\main\\bucket\\opencode.json", "Info": "" },
    { "Name": "pinned", "Version": "1.0", "Source": "<auto-generated>", "Info": "" },
    { "Name": "my app", "Version": "1.0", "Source": "main", "Info": "" }
  ]
}"#;
        let (apps, others) = parse_export(output, root()).unwrap();
        assert_eq!(others, ["my app"]);
        let app = |name: &str| apps.iter().find(|app| app.name == name).unwrap();
        assert_eq!(apps.len(), 6);
        assert_eq!(app("git").version.as_deref(), Some("2.44.0"));
        assert_eq!(app("git").bucket.as_deref(), Some("main"));
        assert!(app("t3code").held && !app("git").held);
        assert_eq!(app("t3code").architecture, Some(Architecture::X86));
        assert_eq!(app("vlc").architecture, None);
        assert!(app("vlc").global);
        assert!(app("plex").failed);
        assert_eq!(app("opencode").bucket.as_deref(), Some("main"));
        assert_eq!(app("pinned").bucket, None);
    }

    #[test]
    fn an_export_without_a_list_is_an_error() {
        let (apps, others) = parse_export(r#"{ "apps": [], "buckets": [] }"#, root()).unwrap();
        assert!(apps.is_empty() && others.is_empty());
        for output in [
            "",
            "not json",
            "{}",
            r#"{"buckets": []}"#,
            r#"{"apps": null}"#,
        ] {
            let error = parse_export(output, root()).unwrap_err();
            assert!(error.to_string().contains("no list of apps"), "{output}");
        }
    }

    #[test]
    fn a_record_that_is_held_or_unreadable_in_any_version_counts() {
        let held = r#"{"hold":true}"#;
        let free = r#"{"bucket":"main","hold":null}"#;
        let present = |held| Record::Present { held };
        for (files, record) in [
            (&[][..], Record::Missing),
            (&[("1/x.exe", "")], Record::Missing),
            (&[("current/scoop-install.json", held)], present(true)),
            (&[("current/install.json", held)], present(true)),
            (&[("current/scoop-install.json", "")], Record::Unreadable),
            (&[("current/scoop-install.json", "[]")], Record::Unreadable),
            (
                &[
                    ("1/scoop-install.json", held),
                    ("2/scoop-install.json", free),
                ],
                present(true),
            ),
            (
                &[
                    ("1/scoop-install.json", free),
                    ("2/scoop-install.json", "{"),
                ],
                Record::Unreadable,
            ),
            (
                &[
                    ("_1.old/scoop-install.json", held),
                    ("2/scoop-install.json", free),
                ],
                present(false),
            ),
            (
                &[
                    ("1/scoop-install.json", held),
                    ("current/scoop-install.json", free),
                ],
                present(false),
            ),
        ] {
            let app = tempfile::tempdir().unwrap();
            for (file, text) in files {
                let path = app.path().join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            assert_eq!(Record::of_app(app.path()), record, "{files:?}");
        }
    }

    #[test]
    fn running_programs_are_grouped_by_app() {
        let programs = "C:\\Windows\\explorer.exe\r\n\
                        C:\\Users\\ME\\scoop\\apps\\Zed\\current\\zed.exe\r\n\
                        C:\\Users\\me\\scoop\\apps\\zed\\0.9\\bin\\helper.exe\r\n\
                        C:\\Users\\me\\scoop\\shims\\git.exe\r\n";
        let running = running_in(&root().join("apps"), programs);
        assert_eq!(running.len(), 1);
        assert_eq!(
            super::super::compare::list(&running["zed"]),
            "helper.exe, zed.exe"
        );
    }
}

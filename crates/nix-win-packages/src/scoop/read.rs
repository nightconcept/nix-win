use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::{
    Checkout, Desired, Installed, Manifest, Observed, ObservedBucket, Scoop, app_key, is_under,
    valid_name,
};
use crate::Cmd;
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

/// Parse `scoop export`. `root` is Scoop's folder.
fn parse_export(output: &str, root: &Path) -> Result<Vec<Installed>> {
    let export: Export = serde_json::from_str(output.trim_start_matches('\u{feff}'))
        .context("scoop export gave no list of apps")?;
    let apps = export.apps.into_iter().filter(|app| valid_name(&app.name));
    Ok(apps
        .map(|app| {
            let has = |what| app.info.split(',').any(|part| part.trim() == what);
            let bucket = app.source.as_deref().and_then(|source| {
                if valid_name(source) {
                    return Some(source.to_string());
                }
                let inside = is_under(source, &root.join("buckets"))?;
                inside.split('\\').next().map(Into::into)
            });
            Installed {
                held: has("Held package"),
                global: has("Global install"),
                broken: false,
                failed: has("Install failed") || app.version.is_none(),
                name: app.name,
                version: app.version,
                bucket,
                depends: None,
            }
        })
        .collect())
}

/// Group the running programs by the app folder under `apps` they were started from.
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

/// Scoop writes this record last, so an unfinished install has none.
pub(super) fn has_record(version: &Path) -> bool {
    ["scoop-install.json", "install.json"]
        .iter()
        .any(|file| version.join(file).exists())
}

impl Scoop<'_> {
    /// Look at the installed apps, the buckets and the running programs. Changes nothing outside
    /// [`Setup::scratch`](super::Setup::scratch).
    ///
    /// Any part that can't be read is an error, so that it is never taken for an empty one.
    pub fn read(&self, desired: &Desired) -> Result<Observed> {
        desired.validate()?;
        if !self.setup.core().join("bin/scoop.ps1").exists() {
            bail!(
                "scoop: Scoop is not installed in {}",
                self.setup.root.display()
            );
        }
        let config = super::config::read(&self.setup.config).context("scoop")?;
        if config
            .get("no_junction")
            .is_some_and(|value| *value == true)
        {
            bail!("scoop: the no_junction setting is on, which nix-win doesn't support");
        }
        let export = run_ok(self.runner, &self.command(["export"]), "scoop export")?;
        let mut apps = parse_export(&export.text(), &self.setup.root)?;
        for app in &mut apps {
            app.depends = self.installed_depends(app);
            app.broken = !app.failed
                && !app.global
                && !has_record(&self.setup.app_dir(&app.name).join("current"));
        }
        let buckets = self.read_buckets(desired, &apps)?;
        Ok(Observed {
            apps,
            buckets,
            running: self.running()?,
        })
    }

    fn installed_depends(&self, app: &Installed) -> Option<Vec<String>> {
        let version = app.version.as_deref().filter(|v| valid_name(v));
        let folder = self
            .setup
            .app_dir(&app.name)
            .join(version.unwrap_or("current"));
        let read = |file| std::fs::read(folder.join(file)).ok();
        let bytes = read("scoop-manifest.json").or_else(|| read("manifest.json"))?;
        Some(Manifest::parse(&bytes)?.depends)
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

    /// Every bucket Scoop would search, in its order: the ones it knows first, then by name.
    fn bucket_names(&self, desired: &Desired) -> Result<Vec<String>> {
        let folder = self.setup.root.join("buckets");
        let mut names: Vec<String> = desired.buckets.iter().map(|b| b.name.clone()).collect();
        if folder.exists() {
            let entries = std::fs::read_dir(&folder)
                .with_context(|| format!("scoop: couldn't list {}", folder.display()))?;
            for entry in entries {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if valid_name(&name) && !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                    names.push(name);
                }
            }
        }
        let known = super::config::read(&self.setup.core().join("buckets.json"))?;
        names.sort_by_key(|name| {
            let place = known.keys().position(|k| k.eq_ignore_ascii_case(name));
            (place.unwrap_or(usize::MAX), name.to_ascii_lowercase())
        });
        Ok(names)
    }

    fn read_buckets(&self, desired: &Desired, apps: &[Installed]) -> Result<Vec<ObservedBucket>> {
        let mut buckets = Vec::new();
        for name in self.bucket_names(desired)? {
            let mut declared = desired.buckets.iter();
            let declared = declared.find(|b| b.name.eq_ignore_ascii_case(&name));
            let state = self.checkout(&name).and_then(|checkout| {
                // A blocked bucket stops the whole plan, so its manifests don't matter.
                let index = match (&checkout, declared) {
                    (Checkout::Present { url, refusal, .. }, Some(bucket))
                        if refusal.is_some() || !super::same_repository(url, &bucket.url) =>
                    {
                        None
                    }
                    _ => Some(self.index(&name, declared)?),
                };
                Ok((checkout, index))
            });
            match state {
                Ok((checkout, index)) => buckets.push((
                    ObservedBucket {
                        name,
                        checkout,
                        manifests: BTreeMap::new(),
                    },
                    index,
                )),
                Err(error) if declared.is_some() => {
                    return Err(error.context(format!("scoop: bucket {name}")));
                }
                // An undeclared bucket nix-win can't read is none of its business.
                Err(_) => {}
            }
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
            for (bucket, index) in &mut buckets {
                let Some(index) = index else { continue };
                let here: Vec<&str> = pending
                    .iter()
                    .map(String::as_str)
                    .filter(|app| index.paths.contains_key(*app))
                    .collect();
                if here.is_empty() {
                    continue;
                }
                let manifests = self
                    .manifests(index, &here)
                    .with_context(|| format!("scoop: bucket {}", bucket.name))?;
                let needs = manifests.values().flat_map(|manifest| &manifest.depends);
                next.extend(needs.filter_map(|dep| app_key(dep).ok()));
                bucket.manifests.extend(manifests);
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
    { "Name": "pinned", "Version": "1.0", "Source": "<auto-generated>", "Info": "" }
  ]
}"#;
        let apps = parse_export(output, root()).unwrap();
        let app = |name: &str| apps.iter().find(|app| app.name == name).unwrap();
        assert_eq!(apps.len(), 6);
        assert_eq!(app("git").version.as_deref(), Some("2.44.0"));
        assert_eq!(app("git").bucket.as_deref(), Some("main"));
        assert!(app("t3code").held && !app("git").held);
        assert!(app("vlc").global);
        assert!(app("plex").failed);
        assert_eq!(app("opencode").bucket.as_deref(), Some("main"));
        assert_eq!(app("pinned").bucket, None);
    }

    #[test]
    fn an_export_without_a_list_is_an_error() {
        assert!(
            parse_export(r#"{ "apps": [], "buckets": [] }"#, root())
                .unwrap()
                .is_empty()
        );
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

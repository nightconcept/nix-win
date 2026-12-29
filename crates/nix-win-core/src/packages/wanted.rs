use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use nix_win_packages::scoop::PrivateHost;
use nix_win_packages::{AppRecord, Manager, Since, npm, scoop, winget};
use serde::Deserialize;
use serde_json::Value;

use crate::plan::{Entry, Plan};

/// What a plan asks of each package manager, or `None` for one the config doesn't enable.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wanted {
    pub(super) scoop: Option<scoop::Desired>,
    pub(super) winget: Option<winget::Desired>,
    pub(super) npm: Option<npm::Desired>,
    pub(super) private_hosts: Vec<PrivateHost>,
    /// The global folders of npm in which nix-win installed what a rollback removes.
    pub(super) npm_folders: BTreeMap<String, BTreeSet<String>>,
    /// The same for Scoop, by its root.
    pub(super) scoop_roots: BTreeMap<String, BTreeSet<String>>,
    /// What a rollback can't bring back, since the older generation doesn't declare it.
    pub(super) gone: Vec<(Manager, String)>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScoopSettings {
    cleanup: scoop::Cleanup,
    buckets: Vec<ScoopBucket>,
    keep_data: Vec<String>,
    token_files: BTreeMap<String, String>,
}

/// Without `url` and `rev` when the Nix modules refused it, which is an error of its own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScoopBucket {
    name: String,
    url: Option<String>,
    rev: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScoopApp {
    name: String,
    hold: Option<bool>,
}

/// A package of `home.packages`, with the Scoop app it stands for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HomePackage {
    name: String,
    app: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WingetSettings {
    cleanup: winget::Cleanup,
    absent: Vec<String>,
    versions_file: Option<String>,
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WingetApp {
    id: String,
    source: String,
    self_updating: bool,
    version: Option<String>,
}

impl WingetApp {
    /// The Microsoft Store installs only the newest version, so its source is how a config says that there
    /// is none to lock.
    fn has_versions(&self) -> bool {
        !self.source.eq_ignore_ascii_case("msstore")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NpmSettings {
    cleanup: npm::Cleanup,
    versions_file: Option<String>,
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct NpmApp {
    name: String,
    version: Option<String>,
}

/// A manager's settings, or one of its apps.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
enum Declaration<S, A> {
    Settings(S),
    App(A),
}

fn read<T: for<'a> Deserialize<'a>>(entry: &Entry) -> Result<T, String> {
    T::deserialize(&entry.value).map_err(|e| format!("{}: {e}", entry.option))
}

struct Collected<S, A> {
    settings: Option<S>,
    /// Each with the option that has it.
    apps: Vec<(A, String)>,
}

fn collect<S, A>(entries: &[Entry], kind: &str, errors: &mut Vec<String>) -> Collected<S, A>
where
    S: for<'a> Deserialize<'a>,
    A: for<'a> Deserialize<'a>,
{
    let mut found = Collected {
        settings: None,
        apps: Vec::new(),
    };
    for entry in entries.iter().filter(|entry| entry.kind == kind) {
        match read(entry) {
            Ok(Declaration::Settings(settings)) => found.settings = Some(settings),
            Ok(Declaration::App(app)) => found.apps.push((app, entry.option.clone())),
            Err(error) => errors.push(error),
        }
    }
    found
}

impl Wanted {
    pub fn of_plan(plan: &Plan) -> Result<Self> {
        let (wanted, errors) = Self::of_entries(&plan.entries);
        if !errors.is_empty() {
            bail!("the plan's packages can't be used: {}", errors.join("; "));
        }
        Ok(wanted)
    }

    /// Bring every way to declare an app together. Gives everything wrong with them at once.
    pub(crate) fn of_entries(entries: &[Entry]) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let mut wanted = Self::default();
        let has_refused_bucket = wanted.add_scoop(entries, &mut errors);
        wanted.add_winget(entries, &mut errors);
        wanted.add_npm(entries, &mut errors);
        if errors.is_empty() {
            let scoop = wanted.scoop.as_ref().filter(|_| !has_refused_bucket);
            let checks = [
                scoop.map(scoop::Desired::validate),
                wanted.winget.as_ref().map(winget::Desired::validate),
                wanted.npm.as_ref().map(npm::Desired::validate),
            ];
            let failed = checks.into_iter().flatten().filter_map(Result::err);
            errors.extend(failed.map(|e| format!("{e:#}")));
        }
        (wanted, errors)
    }

    /// Whether the modules refused a bucket, which they report themselves.
    fn add_scoop(&mut self, entries: &[Entry], errors: &mut Vec<String>) -> bool {
        let found = collect::<ScoopSettings, ScoopApp>(entries, "scoop", errors);
        let mut apps = found.apps;
        for entry in entries.iter().filter(|entry| entry.kind == "package") {
            match read::<HomePackage>(entry) {
                Ok(package) => {
                    let app = ScoopApp {
                        name: package.app,
                        hold: None,
                    };
                    apps.push((app, format!("{} ({})", entry.option, package.name)));
                }
                Err(error) => errors.push(error),
            }
        }
        let Some(settings) = found.settings else {
            return false;
        };
        let has_refused = settings.buckets.iter().any(|bucket| bucket.url.is_none());
        let mut desired = scoop::Desired {
            cleanup: settings.cleanup,
            keep_data: settings.keep_data,
            ..scoop::Desired::default()
        };
        let buckets: BTreeSet<_> = settings
            .buckets
            .iter()
            .map(|bucket| bucket.name.to_lowercase())
            .collect();
        for bucket in settings.buckets {
            if let (Some(url), Some(rev)) = (bucket.url, bucket.rev) {
                let name = bucket.name;
                desired.buckets.push(scoop::Bucket { name, url, rev });
            }
        }
        for (host, file) in settings.token_files {
            match private_host(&host, &file) {
                Ok(host) => self.private_hosts.push(host),
                Err(e) => errors.push(format!("scoop.tokenFiles: {e}")),
            }
        }

        let mut options: Vec<String> = Vec::new();
        let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (app, option) in apps {
            let Some((bucket, name)) = app.name.split_once('/') else {
                errors.push(format!(
                    "{option}: '{0}' names no bucket; write it like main/{0}",
                    app.name
                ));
                continue;
            };
            if !buckets.contains(&bucket.to_lowercase()) {
                let apps = missing.entry(bucket.to_string()).or_default();
                apps.push(app.name.clone());
                continue;
            }
            let same = |other: &scoop::App| other.name.eq_ignore_ascii_case(name);
            let Some(at) = desired.apps.iter().position(same) else {
                desired.apps.push(scoop::App {
                    bucket: bucket.into(),
                    name: name.into(),
                    hold: app.hold,
                });
                options.push(option);
                continue;
            };
            let (first, first_option) = (&mut desired.apps[at], &options[at]);
            if !first.bucket.eq_ignore_ascii_case(bucket) {
                errors.push(format!(
                    "{first_option} has {}/{}, and {option} has {}; Scoop can hold only one of them",
                    first.bucket, first.name, app.name
                ));
            }
            match (first.hold, app.hold) {
                (Some(a), Some(b)) if a != b => errors.push(format!(
                    "{option} has {} both with `hold = true` and with `hold = false`",
                    app.name
                )),
                (hold, other) => first.hold = hold.or(other),
            }
        }
        for (bucket, apps) in missing {
            errors.push(format!(
                "scoop.buckets has no {bucket}, for {}; add it as an input of your flake with \
                 `flake = false`",
                apps.join(", ")
            ));
        }
        self.scoop = Some(desired);
        has_refused
    }

    fn add_winget(&mut self, entries: &[Entry], errors: &mut Vec<String>) {
        let found = collect::<WingetSettings, WingetApp>(entries, "winget", errors);
        let Some(settings) = found.settings else {
            return;
        };
        let mut apps: Vec<WingetApp> = Vec::new();
        for (app, option) in found.apps {
            match apps.iter().find(|a| a.id.eq_ignore_ascii_case(&app.id)) {
                Some(first) if *first == app => {}
                Some(_) => errors.push(format!("{option} has {} twice, not the same way", app.id)),
                None => apps.push(app),
            }
        }
        let needs_version = |app: &&WingetApp| app.version.is_none() && app.has_versions();
        let missing = apps.iter().filter(needs_version).map(|app| app.id.as_str());
        errors.extend(no_version("winget", missing, &settings.versions_file));
        let packages = apps.into_iter().map(|app| winget::Package {
            version: app.version.clone().filter(|_| app.has_versions()),
            allow_downgrade: !app.self_updating,
            id: app.id,
            source: app.source,
        });
        self.winget = Some(winget::Desired {
            packages: packages.collect(),
            absent: settings.absent,
            cleanup: settings.cleanup,
            ..winget::Desired::default()
        });
    }

    fn add_npm(&mut self, entries: &[Entry], errors: &mut Vec<String>) {
        let found = collect::<NpmSettings, NpmApp>(entries, "npm", errors);
        let Some(settings) = found.settings else {
            return;
        };
        let mut apps: Vec<NpmApp> = Vec::new();
        for (app, _) in found.apps {
            if !apps.contains(&app) {
                apps.push(app);
            }
        }
        let missing = apps.iter().filter(|app| app.version.is_none());
        let missing = missing.map(|app| app.name.as_str());
        errors.extend(no_version("npm", missing, &settings.versions_file));
        let packages = apps.into_iter().filter_map(|app| {
            let version = app.version?;
            Some(npm::Package {
                name: app.name,
                version,
            })
        });
        self.npm = Some(npm::Desired {
            packages: packages.collect(),
            cleanup: settings.cleanup,
            ..npm::Desired::default()
        });
    }

    /// The number of apps declared for each manager.
    pub fn counts(&self) -> Vec<(&'static str, usize)> {
        let scoop = self.scoop.as_ref().map(|d| ("scoop", d.apps.len()));
        let winget = self.winget.as_ref().map(|d| ("winget", d.packages.len()));
        let npm = self.npm.as_ref().map(|d| ("npm", d.packages.len()));
        [scoop, winget, npm].into_iter().flatten().collect()
    }

    /// The same for a rollback: the only apps to remove are those that nix-win surely installed `since`.
    pub(super) fn going_back(mut self, since: &[AppRecord]) -> Self {
        let mut gone = Vec::new();
        let mut undeclared = |manager, declared: Vec<&str>| {
            let mut since = AppRecord::since(since, manager);
            let is_not =
                |name: &String| !declared.iter().any(|kept| kept.eq_ignore_ascii_case(name));
            since.ours.retain(is_not);
            since.left.retain(|name, _| is_not(name));
            let lost = std::mem::take(&mut since.gone).into_iter();
            gone.extend(lost.filter(is_not).map(|name| (manager, name)));
            since
        };
        let is_any = |since: &Since| *since != Since::default();
        let apps = self.scoop.iter().flat_map(|desired| &desired.apps);
        let since = undeclared(Manager::Scoop, apps.map(|app| app.name.as_str()).collect());
        if self.scoop.is_some() || is_any(&since) {
            let desired = self.scoop.get_or_insert_default();
            desired.cleanup = scoop::Cleanup::None;
            (desired.retired, desired.left) = (since.ours, since.left);
            self.scoop_roots = since.folders;
        }
        let packages = self.winget.iter().flat_map(|desired| &desired.packages);
        let since = undeclared(Manager::Winget, packages.map(|p| p.id.as_str()).collect());
        if self.winget.is_some() || is_any(&since) {
            let desired = self.winget.get_or_insert_default();
            desired.cleanup = winget::Cleanup::None;
            (desired.absent, desired.left) = (since.ours, since.left);
        }
        let packages = self.npm.iter().flat_map(|desired| &desired.packages);
        let since = undeclared(Manager::Npm, packages.map(|p| p.name.as_str()).collect());
        if self.npm.is_some() || is_any(&since) {
            let desired = self.npm.get_or_insert_default();
            desired.cleanup = npm::Cleanup::None;
            (desired.retired, desired.left) = (since.ours, since.left);
            self.npm_folders = since.folders;
        }
        if gone.iter().any(|(manager, _)| *manager == Manager::Winget) {
            // They are only told if winget doesn't have them again.
            self.winget.get_or_insert_default();
        }
        self.gone = gone;
        self
    }
}

fn no_version<'a>(
    manager: &str,
    names: impl Iterator<Item = &'a str>,
    file: &Option<String>,
) -> Option<String> {
    let names: Vec<_> = names.collect();
    let names = (!names.is_empty()).then(|| names.join(", "))?;
    Some(match file {
        Some(file) => format!(
            "{manager}.packages: no version of {names} in {file}; `win-rebuild update-versions` adds it"
        ),
        None => format!(
            "{manager}.packages: {names} needs a locked version; set nix-win.versionsFile to a file in \
             your flake, such as ./versions.json, and run `win-rebuild update-versions`"
        ),
    })
}

fn private_host(host: &str, file: &str) -> Result<PrivateHost> {
    let is_host = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b));
    if !is_host {
        bail!("a name has to be a host, such as forge.example.org");
    }
    let is_full = file.as_bytes().get(1) == Some(&b':') && std::path::Path::new(file).is_absolute();
    if !is_full {
        bail!("the file for {host} has to be a full path, such as C:/Users/me/token");
    }
    Ok(PrivateHost {
        url_prefix: format!("https://{host}/"),
        token_file: file.into(),
    })
}

/// What `update-versions` looks up.
pub(super) struct Declared {
    pub winget: winget::Desired,
    pub npm: npm::Desired,
    pub versions_file: Option<String>,
}

impl Declared {
    /// From the evaluated config and not from a plan, which can't be made while a version is missing.
    pub fn of_evaluation(evaluated: &Value) -> Result<Self> {
        let entries = evaluated["entries"].as_array().into_iter().flatten();
        let entries: Vec<Entry> = entries
            .filter(|entry| entry["kind"] == "winget" || entry["kind"] == "npm")
            .map(Entry::deserialize)
            .collect::<Result<_, _>>()?;
        let mut errors = Vec::new();
        let winget = collect::<WingetSettings, WingetApp>(&entries, "winget", &mut errors);
        let npm = collect::<NpmSettings, NpmApp>(&entries, "npm", &mut errors);
        if !errors.is_empty() {
            bail!(errors.join("; "));
        }
        if winget.settings.is_none() && npm.settings.is_none() {
            bail!("the config enables neither winget nor npm, so it has no versions to update");
        }
        // The version is what `latest` replaces, and only packages with one are looked up.
        const ANY: &str = "0.0.0";
        let mut packages = Vec::new();
        for (app, _) in winget.apps {
            let is_seen = |p: &winget::Package| p.id.eq_ignore_ascii_case(&app.id);
            if app.has_versions() && !packages.iter().any(is_seen) {
                packages.push(winget::Package {
                    id: app.id,
                    version: Some(ANY.into()),
                    source: app.source,
                    allow_downgrade: false,
                });
            }
        }
        let names: BTreeSet<_> = npm.apps.into_iter().map(|(app, _)| app.name).collect();
        let npm_packages = names.into_iter().map(|name| npm::Package {
            name,
            version: ANY.into(),
        });
        let declared = Self {
            winget: winget::Desired {
                packages,
                ..winget::Desired::default()
            },
            npm: npm::Desired {
                packages: npm_packages.collect(),
                ..npm::Desired::default()
            },
            versions_file: (winget.settings.and_then(|settings| settings.versions_file))
                .or(npm.settings.and_then(|settings| settings.versions_file)),
        };
        declared.winget.validate()?;
        declared.npm.validate()?;
        Ok(declared)
    }
}

//! Scoop apps, each at the version its locked bucket holds.
//!
//! # How a bucket is pinned
//!
//! Every declared bucket is put at its locked commit, and Scoop then installs whatever version the bucket
//! holds. The checkout stays on its branch, behind its remote, so a later `scoop update` typed by hand
//! fast-forwards it as usual and the next switch puts it back.
//!
//! Scoop refreshes its buckets by itself when `last_update` in its config is over 3 hours old.
//! `install -u` and `download -u` skip that, but `update <app>` can't, so `last_update` is moved forward
//! while Scoop runs and put back after. Uninstalling and installing again was rejected: manifests
//! undo things only on uninstall, such as context menus the user added.
//!
//! # What an app needs
//!
//! `compare` plans every need as a change of its own, before the app, and Scoop is told `--independent`,
//! so that it never picks one itself. It would take a need from any bucket, and only after it has taken
//! the old version of the app apart.
//!
//! # After a run that was killed
//!
//! [`Scoop::read`] and [`Scoop::apply`] first delete the temporary config with the token that a killed run
//! left, and `apply` puts Scoop's own config back. So only one of them may run at a time.

mod bucket;
mod cache;
mod compare;
mod config;
mod read;
mod run;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::redact::{clean, redact};
use crate::{Action, AppRecord, Cmd, Manager, Runner};

pub use cache::Architecture;
pub use compare::compare;

/// What the config asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Desired {
    pub apps: Vec<App>,
    pub buckets: Vec<Bucket>,
    #[serde(default)]
    pub cleanup: Cleanup,
    /// Apps whose saved data is never deleted.
    #[serde(default)]
    pub keep_data: Vec<String>,
    /// Apps to uninstall whatever `cleanup` is, unless something that stays needs them. For a rollback,
    /// the ones that were added since.
    #[serde(default)]
    pub retired: Vec<String>,
    /// Undeclared apps to leave and name, by name in lower case, each with the reason.
    #[serde(default)]
    pub left: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub bucket: String,
    pub name: String,
    /// `true` keeps the installed version, whatever the bucket holds, and `false` releases a hold. When
    /// it is not set, an app held by hand in Scoop stays held.
    #[serde(default)]
    pub hold: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bucket {
    pub name: String,
    pub url: String,
    /// The full commit hash.
    pub rev: String,
}

/// What happens to installed apps that are not declared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Cleanup {
    #[default]
    None,
    /// Uninstall them and keep their saved data.
    Uninstall,
    /// Uninstall them and delete their saved data.
    Zap,
}

impl Desired {
    /// Refuse names, addresses and commits that are malformed or contradict each other.
    pub fn validate(&self) -> Result<()> {
        clean(self.check())
    }

    fn check(&self) -> Result<()> {
        let mut buckets = BTreeSet::new();
        for bucket in &self.buckets {
            let name = &bucket.name;
            if !valid_name(name) {
                bail!("scoop: invalid bucket name {name:?}");
            }
            if !buckets.insert(name.to_ascii_lowercase()) {
                bail!("scoop: bucket {name} is declared twice");
            }
            let hex = bucket.rev.bytes().all(|b| b.is_ascii_hexdigit());
            if !hex || ![40, 64].contains(&bucket.rev.len()) {
                bail!("scoop: bucket {name} needs a full commit hash");
            }
            if bucket.url.is_empty() || bucket.url.starts_with('-') {
                bail!("scoop: bucket {name} has no usable address");
            }
        }
        let mut apps = BTreeSet::new();
        for App { bucket, name, .. } in &self.apps {
            if !valid_name(name) {
                bail!("scoop: invalid app name {name:?}");
            }
            if !apps.insert(name.to_ascii_lowercase()) {
                bail!("scoop: {name} is declared twice");
            }
            if !buckets.contains(&bucket.to_ascii_lowercase()) {
                bail!("scoop: {name}: bucket {bucket} is not declared");
            }
        }
        for name in &self.keep_data {
            app_key(name).context("scoop: keepData")?;
        }
        for name in &self.retired {
            app_key(name).context("scoop: retired")?;
        }
        Ok(())
    }
}

/// What is on the PC, and what the declared buckets hold at their locked commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub apps: Vec<Installed>,
    /// Folders of apps that Scoop doesn't list, or lists by a name that can't be used. Nothing is
    /// removed while there are any.
    pub unlisted: Vec<String>,
    /// In the order Scoop searches them.
    pub buckets: Vec<ObservedBucket>,
    /// The programs running from each app's folder, by app name in lower case.
    pub running: BTreeMap<String, BTreeSet<String>>,
    /// What Scoop installs apps for.
    pub architecture: Architecture,
    /// The private hosts whose token file isn't there.
    pub without_token: Vec<PrivateHost>,
    /// A killed run left Scoop's config changed, which the next `apply` undoes.
    pub config_left_changed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub version: Option<String>,
    /// The bucket it came from; `None` for an app installed from a file or an address.
    pub bucket: Option<String>,
    pub held: bool,
    /// It has an install record that can't be read, so it may be held.
    pub unreadable: bool,
    /// Installed for all users.
    pub global: bool,
    /// Scoop started to install it and didn't finish.
    pub failed: bool,
    /// An update stopped half way: `version` is still there, but its programs are not linked.
    pub broken: bool,
    /// `None` when its installed manifest can't be read.
    pub depends: Option<Vec<String>>,
    /// What it was installed for, when that is not what Scoop installs for now. An update keeps to it.
    pub architecture: Option<Architecture>,
}

impl Installed {
    /// An install that never got as far as a version, so it can't be needing anything.
    fn never_came(&self) -> bool {
        self.version.is_none() && !self.unreadable
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedBucket {
    pub name: String,
    pub checkout: Checkout,
    /// False when the apps of the locked commit are unknown.
    pub readable: bool,
    /// Manifests of the apps that matter here at the locked commit, by app name in lower case.
    pub manifests: BTreeMap<String, Manifest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    Missing,
    /// The checkout or its locked commit can't be read.
    Unknown {
        why: String,
    },
    Present {
        url: String,
        head: String,
        /// Why nix-win must not move it, such as local commits.
        refusal: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    pub depends: Vec<String>,
    /// The apps Scoop unpacks this one with, such as `7zip`.
    pub helpers: Vec<String>,
    /// Empty for an architecture the app doesn't support.
    pub downloads: BTreeMap<Architecture, Vec<Download>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub url: String,
    /// As in the manifest, such as `sha1:…`. A nightly has none, since Scoop never checks one.
    pub hash: Option<String>,
}

/// What to change, as decided by [`compare`], with the state it was decided for. Nothing else makes one,
/// so [`Scoop::apply`] never gets another manager's changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    plan: crate::Plan,
    needs: Needs,
    buckets: Vec<Bucket>,
    observed: Observed,
}

impl Deref for Plan {
    type Target = crate::Plan;

    fn deref(&self) -> &crate::Plan {
        &self.plan
    }
}

impl Plan {
    /// Don't remove an app after all, and nothing that it needs.
    pub fn keep(&mut self, app: &str, why: &str) {
        let needed = self
            .observed
            .needed_by([app.to_ascii_lowercase()], |_| false);
        let stays = |name: &str| match &needed {
            Ok(needed) => needed.contains(&name.to_ascii_lowercase()),
            Err(_) => true,
        };
        let changes = std::mem::take(&mut self.plan.changes);
        for change in changes {
            let removes = matches!(change.action, Action::Uninstall | Action::Purge);
            if !removes || !stays(&change.name) {
                self.plan.changes.push(change);
            } else if change.action == Action::Uninstall && !change.name.eq_ignore_ascii_case(app) {
                let why = format!("{app}, which stays, may need it");
                let leave = Action::Leave { why };
                self.plan.push(Manager::Scoop, &change.name, None, leave);
            }
        }
        self.plan.problem(Manager::Scoop, app, why);
    }

    /// As [`crate::Plan::expected`], without the installs that a user began and nix-win would finish.
    pub fn expected(&self) -> AppRecord {
        let mut record = AppRecord::default();
        for change in &self.plan.changes {
            if !change.is_install() || self.observed.installed(&change.name).is_none() {
                record.expect(change);
            }
        }
        record
    }
}

type Needs = BTreeMap<String, Vec<String>>;

/// A host whose downloads need a token, such as a private forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateHost {
    /// Addresses that get the token, such as `https://forge.example/`.
    pub url_prefix: String,
    pub token_file: PathBuf,
}

impl PrivateHost {
    fn prefix(&self) -> String {
        format!("{}/", self.url_prefix.trim_end_matches('/'))
    }

    fn serves_any(&self, downloads: &[Download]) -> bool {
        let prefix = self.prefix().to_ascii_lowercase();
        let mut downloads = downloads.iter();
        downloads.any(|file| file.url.to_ascii_lowercase().starts_with(&prefix))
    }
}

/// Where Scoop lives and which programs to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub root: PathBuf,
    /// Where apps for all users are, which nix-win leaves alone. It may not exist.
    pub global: PathBuf,
    /// Scoop's `config.json`; it may not exist.
    pub config: PathBuf,
    /// Where Scoop keeps its downloads.
    pub cache: PathBuf,
    pub powershell: PathBuf,
    pub git: PathBuf,
    /// A folder of nix-win's own, kept between runs. Holds bucket commits fetched for a dry run and,
    /// during a private download, the config with the token; before that, everyone but this user loses
    /// their access to it.
    pub scratch: PathBuf,
    pub private_hosts: Vec<PrivateHost>,
    /// Extra environment for every Scoop command.
    pub env: Vec<(String, String)>,
}

impl Setup {
    /// Find Scoop the way Scoop itself does. `var` looks up an environment variable.
    pub fn locate(var: impl Fn(&str) -> Option<String>, scratch: PathBuf) -> Result<Self> {
        let var = |name| var(name).filter(|value| !value.is_empty());
        let home = PathBuf::from(var("USERPROFILE").context("scoop: USERPROFILE is not set")?);
        let user_config = var("XDG_CONFIG_HOME")
            .map_or_else(|| home.join(".config"), PathBuf::from)
            .join("scoop/config.json");
        let root = match var("SCOOP") {
            Some(root) => root.into(),
            None => match config::read(&user_config)?.get("root_path") {
                Some(serde_json::Value::String(root)) => root.into(),
                _ => home.join("scoop"),
            },
        };
        let portable = root.join("config.json");
        let config = if portable.exists() {
            portable
        } else {
            user_config
        };
        let cache = match var("SCOOP_CACHE") {
            Some(cache) => cache.into(),
            None => match config::read(&config)?.get("cache_path") {
                Some(serde_json::Value::String(cache)) => cache.into(),
                _ => root.join("cache"),
            },
        };
        let global = match var("SCOOP_GLOBAL") {
            Some(global) => global.into(),
            None => match config::read(&config)?.get("global_path") {
                Some(serde_json::Value::String(global)) => global.into(),
                _ => PathBuf::from(var("ProgramData").unwrap_or(r"C:\ProgramData".into()))
                    .join("scoop"),
            },
        };
        Ok(Self {
            config,
            cache,
            global,
            root,
            powershell: "pwsh.exe".into(),
            git: "git.exe".into(),
            scratch,
            private_hosts: Vec::new(),
            env: Vec::new(),
        })
    }

    fn core(&self) -> PathBuf {
        self.root.join("apps/scoop/current")
    }

    fn app_dir(&self, app: &str) -> PathBuf {
        self.root.join("apps").join(app)
    }

    fn bucket_dir(&self, bucket: &str) -> PathBuf {
        self.root.join("buckets").join(bucket)
    }
}

/// Reads and changes one Scoop installation.
pub struct Scoop<'a> {
    pub runner: &'a dyn Runner,
    pub setup: Setup,
}

impl Scoop<'_> {
    /// Scoop is started through its own script, not the `scoop` on `PATH`, so the commands always act on
    /// the folder in [`Setup::root`]. That script ends with 0 whatever its command returned, so the
    /// command's own code is passed on.
    fn command<'s>(&self, args: impl IntoIterator<Item = &'s str>) -> Cmd {
        let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
        let script = self.setup.core().join("bin/scoop.ps1");
        let mut line = format!("& {}", quote(&script.to_string_lossy()));
        for arg in args {
            line += &format!(" {}", quote(arg));
        }
        let mut cmd = Cmd::new(&self.setup.powershell)
            .args(["-NoProfile", "-ExecutionPolicy", "Unrestricted", "-Command"])
            .args([format!("{line}; exit $LASTEXITCODE")])
            .env("SCOOP", self.setup.root.to_string_lossy())
            .env("SCOOP_CACHE", self.setup.cache.to_string_lossy());
        for (name, value) in &self.setup.env {
            cmd = cmd.env(name, value.as_str());
        }
        cmd
    }
}

fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
}

fn parse_reference(reference: &str) -> Result<(Option<String>, String)> {
    // Without its login and query first, so that no part of them can be taken for the app.
    let reference = &redact(reference);
    let path = reference.split(['?', '#']).next().unwrap_or_default();
    let address = path.split_once("://");
    let path = address.map_or(path, |(_, rest)| rest.split_once('/').unwrap_or_default().1);
    let mut pieces = path.rsplit(['/', '\\']);
    let name = pieces.next().unwrap_or_default();
    let name = name.split('@').next().unwrap_or_default();
    let name = name.strip_suffix(".json").unwrap_or(name);
    if !valid_name(name) {
        bail!("invalid Scoop app name {reference:?}");
    }
    let bucket = match (pieces.next(), pieces.next()) {
        (Some(bucket), None) if address.is_none() && valid_name(bucket) => Some(bucket.to_string()),
        _ => None,
    };
    Ok((bucket, name.to_ascii_lowercase()))
}

fn app_key(reference: &str) -> Result<String> {
    Ok(parse_reference(reference)?.1)
}

fn closure<'a>(
    roots: impl IntoIterator<Item = String>,
    depends: impl Fn(&str) -> Option<&'a [String]>,
) -> std::result::Result<BTreeSet<String>, String> {
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().collect();
    while let Some(app) = pending.pop() {
        if seen.contains(&app) {
            continue;
        }
        let Some(depends) = depends(&app) else {
            return Err(app);
        };
        for dep in depends {
            pending.push(app_key(dep).map_err(|_| app.clone())?);
        }
        seen.insert(app);
    }
    Ok(seen)
}

impl Observed {
    /// The files that a change of an app downloads, and for which architecture. Both the plan and the
    /// download ask here.
    fn downloads<'m>(
        &self,
        name: &str,
        action: &Action,
        manifest: &'m Manifest,
    ) -> Result<(Architecture, &'m [Download])> {
        // Scoop updates an app for the architecture it was installed for.
        let installed = match action {
            Action::Update { .. } | Action::Downgrade { .. } => self.installed(name),
            _ => None,
        };
        let own = installed.and_then(|app| app.architecture);
        let architecture = own.unwrap_or(self.architecture);
        match manifest.downloads.get(&architecture) {
            Some(files) if !files.is_empty() => Ok((architecture, files)),
            _ => bail!("it has no download for {}", architecture.name()),
        }
    }

    fn installed(&self, app: &str) -> Option<&Installed> {
        let mut apps = self.apps.iter();
        apps.find(|installed| !installed.global && installed.name.eq_ignore_ascii_case(app))
    }

    fn needed_by(
        &self,
        apps: impl IntoIterator<Item = String>,
        settled: impl Fn(&str) -> bool,
    ) -> std::result::Result<BTreeSet<String>, String> {
        closure(apps, |key| match self.installed(key) {
            _ if settled(key) => Some(&[]),
            Some(app) if !app.never_came() => app.depends.as_deref(),
            _ => Some(&[]),
        })
    }
}

/// `https://user@host/a/b.git/` and `https://HOST/a/b` are the same repository.
fn same_repository(a: &str, b: &str) -> bool {
    let normal = |url: &str| {
        let url = url.trim().trim_end_matches('/');
        let url = url.strip_suffix(".git").unwrap_or(url);
        let plain = match url.split_once("://") {
            Some((scheme, rest)) => {
                let end = rest.find('/').unwrap_or(rest.len());
                let host = &rest[..end];
                let host = host.rsplit('@').next().unwrap_or(host);
                format!("{scheme}://{host}{}", &rest[end..])
            }
            None => url.replace('\\', "/"),
        };
        plain.to_ascii_lowercase()
    };
    normal(a) == normal(b)
}

fn is_nightly(version: &str) -> bool {
    version == "nightly" || version.starts_with("nightly-")
}

fn is_under(path: &str, dir: &Path) -> Option<String> {
    let clean = |text: &str| text.replace('/', "\\").to_lowercase();
    let dir = format!("{}\\", clean(&dir.to_string_lossy()).trim_end_matches('\\'));
    clean(path).strip_prefix(&dir).map(str::to_string)
}

#[cfg(test)]
impl From<&str> for Download {
    fn from(url: &str) -> Self {
        Self {
            url: url.into(),
            hash: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desired_state_must_be_complete_and_consistent() {
        let parse = |json: &str| serde_json::from_str::<Desired>(json);
        let desired = parse(
            r#"{"apps":[{"bucket":"main","name":"git"}],
                "buckets":[{"name":"main","url":"https://h/main","rev":"0123456789012345678901234567890123456789"}],
                "cleanup":"zap","keepData":["ember"]}"#,
        )
        .unwrap();
        desired.validate().unwrap();
        assert_eq!(desired.cleanup, Cleanup::Zap);
        assert_eq!(desired.apps[0].hold, None);
        for (text, hold) in [("null", None), ("true", Some(true)), ("false", Some(false))] {
            let app = format!(r#"{{"bucket":"main","name":"git","hold":{text}}}"#);
            assert_eq!(serde_json::from_str::<App>(&app).unwrap().hold, hold);
        }

        assert!(parse(r#"{"buckets":[],"cleanup":"zap"}"#).is_err());
        assert!(parse(r#"{"apps":[],"buckets":[],"keepdata":["ember"]}"#).is_err());

        let broken = |change: fn(&mut Desired)| {
            let mut desired = desired.clone();
            change(&mut desired);
            desired.validate().unwrap_err().to_string()
        };
        assert!(broken(|d| d.apps[0].name = "../x".into()).contains("invalid app name"));
        assert!(broken(|d| d.apps[0].bucket = "extras".into()).contains("git: bucket extras"));
        assert!(broken(|d| d.apps.push(d.apps[0].clone())).contains("declared twice"));
        assert!(broken(|d| d.buckets[0].rev = "HEAD".into()).contains("full commit hash"));
        assert!(broken(|d| d.buckets[0].url = "--upload-pack=x".into()).contains("address"));
        assert!(broken(|d| d.keep_data.push("a b".into())).contains("keepData"));
    }

    #[test]
    fn the_closure_follows_dependencies_with_bucket_and_case_variants() {
        let erlang = ["main/Erlang".to_string()];
        let runtime = ["runtime".to_string()];
        let kept = closure(["gleam".to_string()], |name| match name {
            "gleam" => Some(&erlang[..]),
            "erlang" => Some(&runtime),
            _ => Some(&[]),
        });
        assert_eq!(
            kept.unwrap(),
            BTreeSet::from(["gleam".into(), "erlang".into(), "runtime".into()])
        );
        let unknown = closure(["gleam".to_string()], |name| {
            (name == "gleam").then_some(&erlang[..])
        });
        assert_eq!(unknown, Err("erlang".into()));
    }

    #[test]
    fn repository_addresses_ignore_credentials_case_and_suffix() {
        assert!(same_repository(
            "https://me:pw@Forge.example/a/b.git",
            "https://forge.example/a/b/"
        ));
        assert!(!same_repository("https://h/a/b", "https://h/a/c"));
        assert!(!same_repository("https://h/a@b/c", "https://h/x@b/c"));
    }

    #[test]
    fn references_name_a_bucket_and_an_app() {
        let parse = |text| parse_reference(text).unwrap();
        assert_eq!(parse("main/Git"), (Some("main".into()), "git".into()));
        assert_eq!(parse("git@2.0"), (None, "git".into()));
        assert_eq!(parse("https://h/x/Tool.json?a=1"), (None, "tool".into()));
        for odd in ["a b", "https://tool", "https://me:pw/tool@h"] {
            assert!(parse_reference(odd).is_err(), "{odd}");
        }
    }

    #[test]
    fn scoop_is_found_where_scoop_looks() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().to_string_lossy().into_owned();
        let var = |name: &str| (name == "USERPROFILE").then(|| home.clone());
        let setup = Setup::locate(var, temp.path().join("scratch")).unwrap();
        assert_eq!(setup.root, temp.path().join("scoop"));
        assert_eq!(setup.config, temp.path().join(".config/scoop/config.json"));

        std::fs::create_dir_all(temp.path().join(".config/scoop")).unwrap();
        std::fs::write(&setup.config, r#"{"root_path":"D:\\apps"}"#).unwrap();
        let setup = Setup::locate(var, temp.path().join("scratch")).unwrap();
        assert_eq!(setup.root, PathBuf::from("D:\\apps"));
        assert_eq!(setup.cache, PathBuf::from("D:\\apps/cache"));
        std::fs::write(&setup.config, r#"{"cache_path":"E:\\cache"}"#).unwrap();
        let setup = Setup::locate(var, temp.path().join("scratch")).unwrap();
        assert_eq!(setup.cache, PathBuf::from("E:\\cache"));
    }
}

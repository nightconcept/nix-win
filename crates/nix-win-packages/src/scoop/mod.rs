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
//! while updates run and put back after. Uninstalling and installing again was rejected: manifests
//! undo things only on uninstall, such as context menus the user added.

mod bucket;
mod compare;
mod config;
mod read;
mod run;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{Cmd, Runner};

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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub bucket: String,
    pub name: String,
    /// Keep the installed version, whatever the bucket holds.
    #[serde(default)]
    pub hold: bool,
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
        Ok(())
    }
}

/// What is on the PC, and what the buckets hold at their locked commits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub apps: Vec<Installed>,
    /// In the order Scoop searches them.
    pub buckets: Vec<ObservedBucket>,
    /// The programs running from each app's folder, by app name in lower case.
    pub running: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub version: Option<String>,
    /// The bucket it came from; `None` for an app installed from a file or an address.
    pub bucket: Option<String>,
    pub held: bool,
    /// Installed for all users.
    pub global: bool,
    /// Scoop started to install it and didn't finish.
    pub failed: bool,
    /// An update stopped half way: `version` is still there, but its programs are not linked.
    pub broken: bool,
    /// `None` when its installed manifest can't be read.
    pub depends: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedBucket {
    pub name: String,
    pub checkout: Checkout,
    /// Manifests of the apps that matter here, by app name in lower case: at the locked commit for a
    /// declared bucket, at the current one for any other.
    pub manifests: BTreeMap<String, Manifest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checkout {
    Missing,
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
    pub urls: Vec<String>,
}

/// A host whose downloads need a token, such as a private forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateHost {
    /// Addresses that get the token, such as `https://forge.example/`.
    pub url_prefix: String,
    pub token_file: PathBuf,
}

/// Where Scoop lives and which programs to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub root: PathBuf,
    /// Scoop's `config.json`; it may not exist.
    pub config: PathBuf,
    pub powershell: PathBuf,
    pub git: PathBuf,
    /// A folder only this user can read, kept between runs. Holds bucket commits fetched for a dry run
    /// and, during a private download, the config with the token.
    pub scratch: PathBuf,
    pub private_host: Option<PrivateHost>,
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
        Ok(Self {
            config: if portable.exists() {
                portable
            } else {
                user_config
            },
            root,
            powershell: "pwsh.exe".into(),
            git: "git.exe".into(),
            scratch,
            private_host: None,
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
            .env("SCOOP", self.setup.root.to_string_lossy());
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

/// The bucket and app a reference such as `main/Git`, `git@2.0` or an address names, app in lower case.
fn parse_reference(reference: &str) -> Result<(Option<String>, String)> {
    let path = reference.split(['?', '#']).next().unwrap_or_default();
    let mut pieces = path.rsplit(['/', '\\']);
    let name = pieces.next().unwrap_or_default();
    let name = name.split('@').next().unwrap_or_default();
    let name = name.strip_suffix(".json").unwrap_or(name);
    if !valid_name(name) {
        bail!("invalid Scoop app name {reference:?}");
    }
    let bucket = match (pieces.next(), pieces.next()) {
        (Some(bucket), None) if valid_name(bucket) => Some(bucket.to_string()),
        _ => None,
    };
    Ok((bucket, name.to_ascii_lowercase()))
}

fn app_key(reference: &str) -> Result<String> {
    Ok(parse_reference(reference)?.1)
}

/// Everything `roots` need, themselves included, by what `depends` says of each app.
fn closure<'a>(
    roots: impl IntoIterator<Item = String>,
    depends: impl Fn(&str) -> &'a [String],
) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = roots.into_iter().collect();
    while let Some(app) = pending.pop() {
        if seen.insert(app.clone()) {
            pending.extend(depends(&app).iter().filter_map(|dep| app_key(dep).ok()));
        }
    }
    seen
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
        assert!(!desired.apps[0].hold);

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
            "gleam" => &erlang,
            "erlang" => &runtime,
            _ => &[],
        });
        assert_eq!(
            kept,
            BTreeSet::from(["gleam".into(), "erlang".into(), "runtime".into()])
        );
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
        assert!(parse_reference("a b").is_err());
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
    }
}

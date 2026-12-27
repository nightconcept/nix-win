//! `flake.lock` version 7. Read only: real Nix writes it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::redact::redact;

const LOCK_VERSION: u64 = 7;

#[derive(Debug, Clone, Deserialize)]
pub struct Lock {
    pub root: String,
    pub nodes: BTreeMap<String, LockNode>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LockNode {
    #[serde(default)]
    pub inputs: BTreeMap<String, InputRef>,
    #[serde(default)]
    pub locked: Option<Map<String, Value>>,
    #[serde(default)]
    pub original: Option<Map<String, Value>>,
    #[serde(default)]
    pub flake: Option<bool>,
    /// The input path of the flake that a relative `path:` input is relative to.
    #[serde(default)]
    pub parent: Option<Vec<String>>,
}

/// An input is a node, or `follows`: the names that lead to one from the root.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum InputRef {
    Node(String),
    Follows(Vec<String>),
}

/// Where the locked tree of an input comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Archive {
        url: String,
        /// Tried with the system git when the archive needs a login.
        git_url: Option<String>,
        rev: Option<String>,
    },
    Git {
        url: String,
        rev: String,
        reference: Option<String>,
    },
    Folder(PathBuf),
    /// Inside the tree of another node.
    Relative {
        parent: String,
        path: String,
    },
}

/// A git repository at its locked commit, in a form a plan can hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Repository {
    pub url: String,
    pub rev: String,
    /// The lock's URL has a login, which `url` leaves out.
    pub has_login: bool,
}

/// The URL without its login, and whether it had one. ssh keeps the user, which is no secret there.
fn without_login(url: &str) -> Result<(String, bool)> {
    let (scheme, rest) = url.split_once("://").context("its URL has no scheme")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    let (login, host) = match host.rsplit_once('@') {
        Some((login, host)) => (Some(login), host),
        None => (None, host),
    };
    let plain = format!("{scheme}://{host}{path}");
    if redact(&plain) != plain {
        bail!("its URL has a query or a login that nix-win can't take out");
    }
    let user = login.map(|login| login.split(':').next().unwrap_or(login));
    Ok(match (login, user) {
        (Some(login), Some(user)) if scheme == "ssh" => {
            (format!("ssh://{user}@{host}{path}"), user != login)
        }
        _ => (plain, login.is_some()),
    })
}

impl Lock {
    pub fn read(flake_dir: &Path) -> Result<Self> {
        let path = flake_dir.join("flake.lock");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
                "{} doesn't exist. nix-win never writes it: run `nix flake lock` on a machine with Nix",
                path.display()
            ),
            Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
        };
        Self::parse(&text).with_context(|| format!("failed to read {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text).context("it isn't JSON")?;
        match value["version"].as_u64() {
            Some(LOCK_VERSION) => {}
            Some(other) => {
                bail!("its version is {other}, and this nix-win reads version {LOCK_VERSION}")
            }
            None => bail!("it has no version"),
        }
        let lock: Lock = serde_json::from_value(value).context("it isn't a flake.lock")?;
        for name in lock.nodes.keys() {
            lock.inputs_of(name)?;
        }
        lock.node(&lock.root)?;
        Ok(lock)
    }

    pub fn node(&self, name: &str) -> Result<&LockNode> {
        self.nodes
            .get(name)
            .with_context(|| format!("it has no node '{name}'"))
    }

    /// The node an input leads to, with every `follows` followed.
    pub fn resolve(&self, input: &InputRef) -> Result<&str> {
        self.resolve_within(input, 0)
    }

    fn resolve_within(&self, input: &InputRef, depth: usize) -> Result<&str> {
        match input {
            InputRef::Node(name) => self
                .nodes
                .get_key_value(name)
                .map(|(name, _)| name.as_str())
                .with_context(|| format!("it has no node '{name}'")),
            InputRef::Follows(path) => {
                if depth > 64 {
                    bail!("the input '{}' follows itself", path.join("/"));
                }
                let mut at = self.root.as_str();
                for name in path {
                    let next = self.node(at)?.inputs.get(name).with_context(|| {
                        format!(
                            "an input follows '{}', which isn't an input",
                            path.join("/")
                        )
                    })?;
                    at = self.resolve_within(next, depth + 1)?;
                }
                Ok(at)
            }
        }
    }

    /// The inputs of a node, each with the node it leads to.
    pub fn inputs_of(&self, name: &str) -> Result<BTreeMap<&str, &str>> {
        self.node(name)?
            .inputs
            .iter()
            .map(|(input, target)| Ok((input.as_str(), self.resolve(target)?)))
            .collect()
    }

    /// The repository behind an input, for something that needs git itself and not only the files.
    pub fn repository(&self, name: &str) -> Result<Repository> {
        let (url, rev) = match self.source(name)? {
            Source::Git { url, rev, .. } => (url, rev),
            Source::Archive {
                git_url: Some(url),
                rev: Some(rev),
                ..
            } => (url, rev),
            Source::Archive { .. } => {
                bail!("the input '{name}' is a tarball, and not a git repository")
            }
            Source::Folder(_) | Source::Relative { .. } => {
                bail!("the input '{name}' is a folder, and not a git repository")
            }
        };
        let (url, has_login) =
            without_login(&url).with_context(|| format!("the input '{name}' can't be used"))?;
        Ok(Repository {
            url,
            rev,
            has_login,
        })
    }

    pub fn source(&self, name: &str) -> Result<Source> {
        let node = self.node(name)?;
        let locked = node
            .locked
            .as_ref()
            .with_context(|| format!("the input '{name}' isn't locked"))?;
        let opt = |key: &str| locked.get(key).and_then(Value::as_str);
        let need = |key: &str| {
            opt(key).with_context(|| format!("the locked input '{name}' has no '{key}'"))
        };
        for unsupported in ["submodules", "lfs"] {
            if locked.get(unsupported) == Some(&Value::Bool(true)) {
                bail!("the input '{name}' uses {unsupported}, which nix-win doesn't fetch");
            }
        }
        let kind = need("type")?;
        Ok(match kind {
            "github" => {
                let host = checked(name, "host", opt("host").unwrap_or("github.com"))?;
                let owner = checked(name, "owner", need("owner")?)?;
                let repo = checked(name, "repo", need("repo")?)?;
                let rev = checked_rev(name, need("rev")?)?;
                Source::Archive {
                    url: format!("https://{host}/{owner}/{repo}/archive/{rev}.tar.gz"),
                    git_url: Some(format!("https://{host}/{owner}/{repo}.git")),
                    rev: Some(rev.to_string()),
                }
            }
            "gitlab" => {
                let host = checked(name, "host", opt("host").unwrap_or("gitlab.com"))?;
                // A subgroup's slash is written as %2F in the lock.
                let owner = need("owner")?.replace("%2F", "/").replace("%2f", "/");
                for part in owner.split('/') {
                    checked(name, "owner", part)?;
                }
                let repo = checked(name, "repo", need("repo")?)?;
                let rev = checked_rev(name, need("rev")?)?;
                let project = format!("{owner}/{repo}").replace('/', "%2F");
                Source::Archive {
                    url: format!(
                        "https://{host}/api/v4/projects/{project}/repository/archive.tar.gz?sha={rev}"
                    ),
                    git_url: Some(format!("https://{host}/{owner}/{repo}.git")),
                    rev: Some(rev.to_string()),
                }
            }
            "tarball" => {
                let url = need("url")?;
                if !url.starts_with("https://") && !url.starts_with("http://") {
                    bail!(
                        "the input '{name}' has the tarball URL '{}', and nix-win downloads http and https",
                        redact(url)
                    );
                }
                Source::Archive {
                    url: url.to_string(),
                    git_url: None,
                    rev: None,
                }
            }
            "git" => {
                let url = need("url")?;
                let known = ["https://", "http://", "ssh://", "git://", "file://"];
                if !known.iter().any(|scheme| url.starts_with(scheme)) {
                    bail!(
                        "the input '{name}' has the git URL '{}', which nix-win can't fetch",
                        redact(url)
                    );
                }
                Source::Git {
                    url: url.to_string(),
                    rev: checked_rev(name, need("rev")?)?.to_string(),
                    reference: opt("ref").map(str::to_string),
                }
            }
            "path" => {
                let path = need("path")?;
                if Path::new(path).is_absolute() {
                    Source::Folder(PathBuf::from(path))
                } else if path.starts_with('/') {
                    bail!("the input '{name}' is the folder {path}, which isn't on this PC");
                } else {
                    let parent = InputRef::Follows(node.parent.clone().unwrap_or_default());
                    Source::Relative {
                        parent: self.resolve(&parent)?.to_string(),
                        path: path.to_string(),
                    }
                }
            }
            other => bail!(
                "the input '{name}' is of the type '{other}'; nix-win fetches github, gitlab, git, tarball and path"
            ),
        })
    }

    pub fn nar_hash(&self, name: &str) -> Result<&str> {
        self.node(name)?
            .locked
            .as_ref()
            .and_then(|locked| locked.get("narHash"))
            .and_then(Value::as_str)
            .with_context(|| {
                format!("the locked input '{name}' has no narHash, so it can't be checked")
            })
    }
}

/// These go into a URL, so nothing that means something there.
fn checked<'a>(input: &str, what: &str, text: &'a str) -> Result<&'a str> {
    let fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | ':');
    if text.is_empty() || text.starts_with('.') || !text.chars().all(fine) {
        bail!("the locked input '{input}' has a {what} nix-win can't use");
    }
    Ok(text)
}

fn checked_rev<'a>(input: &str, rev: &'a str) -> Result<&'a str> {
    if !matches!(rev.len(), 40 | 64) || !rev.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("the locked input '{input}' has a rev that isn't a full commit hash");
    }
    Ok(rev)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const REV: &str = "c555305170f8bdcc9d420912c04cdf3d6d61d08c";

    fn lock(nodes: Value) -> Result<Lock> {
        Lock::parse(&json!({ "version": 7, "root": "root", "nodes": nodes }).to_string())
    }

    fn source_of(locked: Value) -> Result<Source> {
        lock(json!({
            "root": { "inputs": { "a": "a" } },
            "a": { "locked": locked, "original": {} },
        }))?
        .source("a")
    }

    #[test]
    fn follows_lead_to_the_node_they_name() {
        let lock = lock(json!({
            "root": { "inputs": { "nixpkgs": "nixpkgs_2", "hm": "hm", "other": ["hm", "nixpkgs"], "self": [] } },
            "hm": { "inputs": { "nixpkgs": ["nixpkgs"] } },
            "nixpkgs_2": {},
        }))
        .unwrap();
        assert_eq!(lock.inputs_of("hm").unwrap()["nixpkgs"], "nixpkgs_2");
        let root = lock.inputs_of("root").unwrap();
        assert_eq!(root["other"], "nixpkgs_2");
        assert_eq!(root["self"], "root");
    }

    #[test]
    fn broken_locks_say_what_is_wrong() {
        let err = |text: &str| format!("{:#}", Lock::parse(text).unwrap_err());
        assert!(err("{").contains("isn't JSON"));
        assert!(err(r#"{"version":5}"#).contains("version is 5"));
        assert!(err(r#"{"nodes":{}}"#).contains("no version"));
        let missing = lock(json!({ "root": { "inputs": { "a": "b" } } })).unwrap_err();
        assert!(format!("{missing:#}").contains("no node 'b'"));
        let looping = lock(json!({ "root": { "inputs": { "a": ["b"], "b": ["a"] } } }));
        assert!(format!("{:#}", looping.unwrap_err()).contains("follows itself"));
    }

    #[test]
    fn a_repository_never_has_a_login() {
        let repository = |locked: Value| {
            lock(json!({
                "root": { "inputs": { "a": "a" } },
                "a": { "locked": locked, "original": {} },
            }))
            .unwrap()
            .repository("a")
        };
        let git = |url: &str| {
            repository(json!({ "type": "git", "url": url, "rev": REV }))
                .map(|found| (found.url, found.has_login))
                .map_err(|e| format!("{e:#}"))
        };
        for (url, plain, has_login) in [
            ("https://h:1/a.git", "https://h:1/a.git", false),
            ("https://me:s3cret@h/a", "https://h/a", true),
            ("https://s3cret@h/a", "https://h/a", true),
            ("ssh://git@h/a", "ssh://git@h/a", false),
            ("ssh://git:s3cret@h/a", "ssh://git@h/a", true),
            ("file:///C:/a/b", "file:///C:/a/b", false),
        ] {
            assert_eq!(git(url), Ok((plain.to_string(), has_login)), "{url}");
        }
        for url in ["https://h/a?token=s3cret", "https://me:s3/cret@h/a"] {
            let error = git(url).unwrap_err();
            assert!(error.contains("query or a login"), "{error}");
            assert!(!error.contains("s3"), "{error}");
        }

        let github = json!({ "type": "github", "owner": "o", "repo": "r", "rev": REV });
        let found = repository(github).unwrap();
        assert_eq!(found.url, "https://github.com/o/r.git");
        assert_eq!(found.rev, REV);
        for (locked, what) in [
            (
                json!({ "type": "tarball", "url": "https://h/a.tar.gz" }),
                "tarball",
            ),
            (json!({ "type": "path", "path": "C:/a" }), "folder"),
        ] {
            let error = repository(locked).unwrap_err().to_string();
            assert!(error.contains(what), "{error}");
        }
    }

    #[test]
    fn every_kind_of_input_has_a_source() {
        assert_eq!(
            source_of(json!({ "type": "github", "owner": "o", "repo": "r", "rev": REV })).unwrap(),
            Source::Archive {
                url: format!("https://github.com/o/r/archive/{REV}.tar.gz"),
                git_url: Some("https://github.com/o/r.git".into()),
                rev: Some(REV.into()),
            }
        );
        assert_eq!(
            source_of(json!({ "type": "gitlab", "host": "gitlab.gnome.org", "owner": "GNOME%2Fsub", "repo": "r", "rev": REV })).unwrap(),
            Source::Archive {
                url: format!("https://gitlab.gnome.org/api/v4/projects/GNOME%2Fsub%2Fr/repository/archive.tar.gz?sha={REV}"),
                git_url: Some("https://gitlab.gnome.org/GNOME/sub/r.git".into()),
                rev: Some(REV.into()),
            }
        );
        assert!(matches!(
            source_of(json!({ "type": "git", "url": "https://h/r.git", "rev": REV, "ref": "refs/heads/main" })).unwrap(),
            Source::Git { reference: Some(r), .. } if r == "refs/heads/main"
        ));
        assert!(matches!(
            source_of(json!({ "type": "tarball", "url": "https://h/a.tar.xz" })).unwrap(),
            Source::Archive { git_url: None, .. }
        ));
        assert_eq!(
            source_of(json!({ "type": "path", "path": ".." })).unwrap(),
            Source::Relative {
                parent: "root".into(),
                path: "..".into()
            }
        );
    }

    #[test]
    fn unsafe_or_unknown_inputs_are_refused() {
        for locked in [
            json!({ "type": "mercurial", "url": "x" }),
            json!({ "type": "github", "owner": "../o", "repo": "r", "rev": REV }),
            json!({ "type": "github", "owner": "o", "repo": "r", "rev": "main" }),
            json!({ "type": "git", "url": "ext::sh -c calc", "rev": REV }),
            json!({ "type": "git", "url": "--upload-pack=x", "rev": REV }),
            json!({ "type": "git", "url": "https://h/r", "rev": REV, "submodules": true }),
            json!({ "type": "tarball", "url": "file:///etc/passwd" }),
        ] {
            assert!(source_of(locked.clone()).is_err(), "{locked}");
        }
        let err = source_of(json!({ "type": "git", "url": "ftp://me:pw@h/r", "rev": REV }));
        assert!(!format!("{:#}", err.unwrap_err()).contains("pw"));
    }

    #[test]
    fn a_missing_lock_names_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let err = Lock::read(dir.path()).unwrap_err().to_string();
        assert!(err.contains("nix flake lock"), "{err}");
    }
}

//! A bucket's git checkout: what it holds, and moving it to the locked commit.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use super::{Architecture, Bucket, Checkout, Download, Manifest, Scoop};
use crate::run::{run, run_ok};
use crate::{Cmd, Output};

/// Marks the commit nix-win checked out, so that it never counts as the user's own even when the remote
/// dropped it.
const LOCKED_REF: &str = "refs/nix-win/locked";

impl Scoop<'_> {
    fn git_command<'s>(&self, folder: &Path, args: impl IntoIterator<Item = &'s str>) -> Cmd {
        let mut cmd = Cmd::new(&self.setup.git)
            .args([
                "--no-optional-locks".to_string(),
                "-C".into(),
                folder.to_string_lossy().into_owned(),
            ])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("LC_ALL", "C");
        // Set inside a git hook, where they would point every command at the hook's repository.
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            cmd = cmd.env_remove(name);
        }
        cmd
    }

    fn git(&self, folder: &Path, args: &[&str]) -> Result<Output> {
        run(
            self.runner,
            &self.git_command(folder, args.iter().copied()),
            "git",
        )
    }

    fn git_ok(&self, folder: &Path, args: &[&str]) -> Result<String> {
        let cmd = self.git_command(folder, args.iter().copied());
        let output = run_ok(self.runner, &cmd, &format!("git {}", args[0]))?;
        Ok(output.text().trim().to_string())
    }

    pub(super) fn has_commit(&self, folder: &Path, rev: &str) -> Result<bool> {
        let commit = format!("{rev}^{{commit}}");
        Ok(self.git(folder, &["cat-file", "-e", &commit])?.success())
    }

    pub(super) fn checkout(&self, name: &str) -> Result<Checkout> {
        let folder = self.setup.bucket_dir(name);
        if !folder.exists() {
            return Ok(Checkout::Missing);
        }
        if !folder.join(".git").exists() {
            return Ok(Checkout::Present {
                url: folder.display().to_string(),
                head: String::new(),
                refusal: Some("it is not a git checkout".into()),
            });
        }
        let url = self.git_ok(&folder, &["config", "--get", "remote.origin.url"])?;
        let head = self.git_ok(&folder, &["rev-parse", "HEAD"])?;
        let changes = self.git_ok(&folder, &["status", "--porcelain"])?;
        let glob = format!("--glob={}*", LOCKED_REF);
        let own = [
            "log",
            "-n",
            "1",
            "--format=%H",
            "HEAD",
            "--branches",
            "--not",
            "--remotes",
            &glob,
        ];
        let refusal = if !changes.is_empty() {
            Some(format!(
                "{} has local changes; commit them elsewhere or undo them",
                folder.display()
            ))
        } else if !self.git_ok(&folder, &own)?.is_empty() {
            Some(format!(
                "{} has commits that are not on its remote",
                folder.display()
            ))
        } else {
            None
        };
        Ok(Checkout::Present { url, head, refusal })
    }

    pub(super) fn index(&self, bucket: &Bucket) -> Result<Index> {
        let folder = self.setup.bucket_dir(&bucket.name);
        let rev = bucket.rev.clone();
        let repository = if folder.exists() && self.has_commit(&folder, &rev)? {
            folder
        } else {
            self.fetch_to_scratch(bucket)?
        };
        let cmd = self.git_command(&repository, ["ls-tree", "-r", "-z", "--name-only", &rev]);
        let listing = run_ok(self.runner, &cmd, "git ls-tree")?.text();
        let manifests: Vec<_> = listing
            .split('\0')
            .filter(|p| p.ends_with(".json"))
            .collect();
        let nested = manifests.iter().any(|path| path.starts_with("bucket/"));
        let mut paths = BTreeMap::new();
        for path in manifests {
            if nested && !path.starts_with("bucket/") {
                continue;
            }
            let file = path.rsplit('/').next().unwrap_or(path);
            let app = file.trim_end_matches(".json").to_ascii_lowercase();
            paths.entry(app).or_insert_with(|| path.to_string());
        }
        Ok(Index {
            repository,
            rev,
            paths,
        })
    }

    /// Get the locked commit into a repository of our own, so that a dry run leaves the bucket alone.
    fn fetch_to_scratch(&self, bucket: &Bucket) -> Result<PathBuf> {
        let folder = self.setup.scratch.join("buckets").join(&bucket.name);
        if !folder.join("HEAD").exists() {
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("couldn't create {}", folder.display()))?;
            self.git_ok(&folder, &["init", "-q", "--bare"])?;
        }
        if self.has_commit(&folder, &bucket.rev)? {
            return Ok(folder);
        }
        let one = [
            "fetch",
            "-q",
            "--depth",
            "1",
            "--",
            &bucket.url,
            &bucket.rev,
        ];
        if self.git(&folder, &one)?.success() {
            return Ok(folder);
        }
        // Not every server hands out a commit by its hash.
        let all = [
            "fetch",
            "-q",
            "--",
            &bucket.url,
            "+refs/heads/*:refs/heads/*",
        ];
        self.git_ok(&folder, &all)?;
        if !self.has_commit(&folder, &bucket.rev)? {
            bail!("its repository has no commit {}", bucket.rev);
        }
        Ok(folder)
    }

    pub(super) fn manifests(
        &self,
        index: &Index,
        apps: &[&str],
    ) -> Result<BTreeMap<String, Manifest>> {
        let mut request = String::new();
        for app in apps {
            request += &format!("{}:{}\n", index.rev, index.paths[*app]);
        }
        let args = ["cat-file", "--batch"];
        let cmd = self.git_command(&index.repository, args).stdin(request);
        let output = run_ok(self.runner, &cmd, "git cat-file")?;
        let mut rest = output.stdout.as_slice();
        let mut manifests = BTreeMap::new();
        for app in apps {
            let (content, tail) = next_object(rest)
                .ok_or_else(|| anyhow!("git cat-file gave no {}", index.paths[*app]))?;
            rest = tail;
            if let Some(manifest) = Manifest::parse(content) {
                manifests.insert(app.to_string(), manifest);
            }
        }
        Ok(manifests)
    }

    pub(super) fn pin(&self, bucket: &Bucket) -> Result<()> {
        let folder = self.setup.bucket_dir(&bucket.name);
        let rev = bucket.rev.as_str();
        if folder.exists() {
            if let Checkout::Present {
                refusal: Some(why), ..
            } = self.checkout(&bucket.name)?
            {
                bail!(why);
            }
        } else {
            let buckets = self.setup.root.join("buckets");
            std::fs::create_dir_all(&buckets)
                .with_context(|| format!("couldn't create {}", buckets.display()))?;
            self.git_ok(&buckets, &["clone", "-q", "--", &bucket.url, &bucket.name])?;
        }
        if !self.has_commit(&folder, rev)? {
            self.git_ok(&folder, &["fetch", "-q", "origin"])?;
        }
        if !self.has_commit(&folder, rev)? {
            self.git_ok(&folder, &["fetch", "-q", "origin", rev])?;
        }
        self.git_ok(&folder, &["update-ref", LOCKED_REF, rev])?;

        let on_remote = |branch: &str| -> Result<bool> {
            let args = ["merge-base", "--is-ancestor", rev, branch];
            Ok(!branch.is_empty() && self.git(&folder, &args)?.success())
        };
        let ask = |args: &[&str]| -> Result<String> {
            let output = self.git(&folder, args)?;
            let text = output.text();
            Ok(if output.success() {
                text.trim().into()
            } else {
                String::new()
            })
        };
        let upstream = ask(&[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ])?;
        if on_remote(&upstream)? {
            // --keep, not --hard: it stops rather than lose a change made since the check above.
            self.git_ok(&folder, &["reset", "-q", "--keep", rev])?;
        } else {
            let main = ask(&["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"])?;
            if on_remote(&main)? {
                let branch = main.trim_start_matches("origin/");
                self.git_ok(
                    &folder,
                    &["checkout", "-q", "--no-track", "-B", branch, rev],
                )?;
                let track = format!("--set-upstream-to={main}");
                self.git_ok(&folder, &["branch", "-q", &track, branch])?;
            } else {
                self.git_ok(&folder, &["checkout", "-q", "--detach", rev])?;
            }
        }
        let head = self.git_ok(&folder, &["rev-parse", "HEAD"])?;
        if !head.eq_ignore_ascii_case(rev) {
            bail!("it is at {head}, not at {rev}");
        }
        Ok(())
    }
}

pub(super) struct Index {
    repository: PathBuf,
    rev: String,
    pub paths: BTreeMap<String, String>,
}

fn next_object(output: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = output.iter().position(|&b| b == b'\n')?;
    let header = std::str::from_utf8(&output[..end]).ok()?;
    let size: usize = header.rsplit(' ').next()?.parse().ok()?;
    let content = output.get(end + 1..end + 1 + size)?;
    Some((content, output.get(end + 2 + size..)?))
}

impl Manifest {
    /// The one Scoop keeps in the folder of an installed version.
    pub(super) fn installed(folder: &Path) -> Option<Self> {
        let read = |file| std::fs::read(folder.join(file));
        // The other name is from an older Scoop, or a file of the app itself. That Scoop wrote its install
        // record beside it, also under the older name.
        let is_there = |file| folder.join(file).try_exists().unwrap_or(true);
        let is_older = || is_there("install.json") && !is_there("scoop-install.json");
        let bytes = match read("scoop-manifest.json") {
            Err(error) if error.kind() == ErrorKind::NotFound && is_older() => {
                read("manifest.json")
            }
            found => found,
        };
        Self::parse(&bytes.ok()?)
    }

    pub(super) fn parse(bytes: &[u8]) -> Option<Self> {
        let text = String::from_utf8_lossy(bytes);
        let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        let version = value["version"].as_str()?;
        let mut scripts = install_scripts(&value)?;
        for (_, architecture) in value["architecture"].as_object().into_iter().flatten() {
            scripts += &install_scripts(architecture)?;
        }
        // Scoop's own rule. It takes 32bit instead on Windows 10, where these downloads count as missing.
        let knows_arm = ["\"arm64\"", "'arm64'"]
            .iter()
            .any(|arm| text.contains(arm));
        let mut by_architecture = BTreeMap::new();
        for architecture in Architecture::ALL {
            let from = match architecture {
                Architecture::Arm64 if !knows_arm => Architecture::X64,
                own => own,
            };
            // Each has the general one behind it on its own, as in Scoop.
            let specific = &value["architecture"][from.name()];
            let field = |name: &str| match &specific[name] {
                Value::Null => &value[name],
                own if *own == "" || own.as_array().is_some_and(Vec::is_empty) => &value[name],
                own => own,
            };
            let hashes = if version == "nightly" {
                Vec::new()
            } else {
                hashes(field("hash"))
            };
            let urls = strings(field("url"))?;
            let hash_of = |url: &String| {
                let at = urls.iter().position(|other| other == url)?;
                hashes.get(at).filter(|hash| !hash.is_empty()).cloned()
            };
            let files = urls.iter().map(|url| Download {
                url: url.clone(),
                hash: hash_of(url),
            });
            by_architecture.insert(architecture, files.collect::<Vec<_>>());
        }
        let urls = by_architecture.values().flatten().map(|file| &file.url);
        let urls: Vec<_> = urls.collect();
        let uses = |function: &str| scripts.contains(&format!("{function} "));
        let innosetup = !matches!(value["innosetup"], Value::Null | Value::Bool(false));
        let helpers = [
            (
                "7zip",
                uses("expand-7ziparchive") || urls.iter().any(|url| needs_7zip(url)),
            ),
            (
                "lessmsi",
                uses("expand-msiarchive") || urls.iter().any(|url| extension(url).1 == "msi"),
            ),
            ("innounp", uses("expand-innoarchive") || innosetup),
            ("dark", uses("expand-darkarchive")),
        ];
        Some(Self {
            version: version.to_string(),
            depends: strings(&value["depends"])?,
            helpers: helpers
                .iter()
                .filter(|(_, needed)| *needed)
                .map(|(helper, _)| helper.to_string())
                .collect(),
            downloads: by_architecture,
        })
    }
}

fn strings(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Null => Some(Vec::new()),
        Value::String(one) => Some(vec![one.clone()]),
        Value::Array(many) => many.iter().map(|v| Some(v.as_str()?.into())).collect(),
        _ => None,
    }
}

/// What isn't a text can't be checked, and stays so.
fn hashes(value: &Value) -> Vec<String> {
    let text = |hash: &Value| hash.as_str().map_or_else(|| hash.to_string(), Into::into);
    match value {
        Value::Null => Vec::new(),
        Value::Array(many) => many
            .iter()
            .filter(|hash| !hash.is_null())
            .map(text)
            .collect(),
        one => vec![text(one)],
    }
}

fn install_scripts(manifest: &Value) -> Option<String> {
    let scripts = [
        &manifest["pre_install"],
        &manifest["installer"]["script"],
        &manifest["post_install"],
    ];
    let mut text = String::new();
    for script in scripts {
        text += &strings(script)?.join("\n").to_ascii_lowercase();
        text.push('\n');
    }
    Some(text)
}

fn extension(url: &str) -> (&str, String) {
    let (start, end) = url.rsplit_once('.').unwrap_or((url, ""));
    (start, end.to_ascii_lowercase())
}

/// Scoop's own rule: a known ending, also with one more without digits after it, as in `.tar.lz`.
fn needs_7zip(url: &str) -> bool {
    const KNOWN: [&str; 27] = [
        "001", "7z", "bz", "bz2", "bzip", "bzip2", "gz", "img", "iso", "lzma", "lzh", "nupkg",
        "rar", "tar", "taz", "taz2", "tbz", "tbz2", "tgz", "tgz2", "tpz", "tpz2", "txz", "txz2",
        "tzst", "zst", "xz",
    ];
    let (start, last) = extension(url);
    let more = !last.is_empty() && !last.contains(|c: char| c.is_ascii_digit());
    KNOWN.contains(&last.as_str()) || more && KNOWN.contains(&extension(start).1.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_give_version_needs_and_addresses() {
        let manifest = Manifest::parse(
            "\u{feff}{\"version\":\"1.0\",\"depends\":\"main/dep\",\"url\":\"https://a\",
              \"architecture\":{\"64bit\":{\"url\":[\"https://b\",\"https://c\"]}}}"
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(manifest.version, "1.0");
        assert_eq!(manifest.depends, ["main/dep"]);
        let urls = |manifest: &Manifest| {
            let urls = |files: &Vec<Download>| files.iter().map(|f| f.url.clone()).collect();
            let all = manifest.downloads.values().map(urls);
            all.collect::<Vec<Vec<_>>>()
        };
        let two = ["https://b", "https://c"];
        assert_eq!(urls(&manifest), [&["https://a"][..], &two, &two]);
        let arm = Manifest::parse(
            br#"{"version":"1.0","architecture":{"arm64":{"url":"https://arm"},
                 "64bit":{"url":"https://b"}}}"#,
        );
        let none: &[&str] = &[];
        assert_eq!(
            urls(&arm.unwrap()),
            [none, &["https://b"], &["https://arm"]]
        );
        assert_eq!(Manifest::parse(b"{}"), None);
        assert_eq!(Manifest::parse(b"nonsense"), None);
        let odd = br#"{"version":"1.0","depends":{"main":"dep"}}"#;
        assert_eq!(Manifest::parse(odd), None);
    }

    #[test]
    fn each_address_has_the_hash_scoop_checks_it_by() {
        for (version, hash, own, wanted) in [
            (
                "1",
                r#"["a","b"]"#,
                "null",
                [Some("a"), Some("b"), Some("a")],
            ),
            (
                "1",
                r#"["a","b"]"#,
                r#"["c"]"#,
                [Some("c"), None, Some("c")],
            ),
            (
                "1",
                r#"[null,"a",5]"#,
                "null",
                [Some("a"), Some("5"), Some("a")],
            ),
            ("1", "null", r#""""#, [None; 3]),
            ("nightly", r#"["a","b"]"#, "null", [None; 3]),
        ] {
            let text = format!(
                r#"{{"version":"{version}","url":["u","v","u"],"hash":{hash},
                     "architecture":{{"64bit":{{"hash":{own}}}}}}}"#
            );
            let manifest = Manifest::parse(text.as_bytes()).unwrap();
            let files = &manifest.downloads[&Architecture::X64];
            let hashes: Vec<_> = files.iter().map(|file| file.hash.as_deref()).collect();
            assert_eq!(hashes, wanted, "{text}");
        }
    }

    #[test]
    fn manifests_name_the_apps_scoop_unpacks_them_with() {
        for (body, helpers) in [
            (r#""url":"https://h/a.7z""#, &["7zip"][..]),
            (r#""url":"https://h/a.exe#/dl.7z""#, &["7zip"]),
            (r#""url":"https://h/a.exe#/dl.7z_""#, &[]),
            (r#""url":"https://h/a.tar.lz""#, &["7zip"]),
            (r#""url":"https://h/a.exe#/a.zip""#, &[]),
            (r#""url":"https://h/v1.7z.5/a.zip""#, &[]),
            (
                r#""architecture":{"64bit":{"url":"https://h/a.MSI"}}"#,
                &["lessmsi"],
            ),
            (r#""innosetup":true"#, &["innounp"]),
            (
                r#""installer":{"script":["x","Expand-DarkArchive \"$dir\""]}"#,
                &["dark"],
            ),
        ] {
            let text = format!(r#"{{"version":"1",{body}}}"#);
            let manifest = Manifest::parse(text.as_bytes()).unwrap();
            assert_eq!(manifest.helpers, helpers, "{body}");
        }
    }

    #[test]
    fn git_objects_are_split_by_size() {
        let (first, rest) = next_object(b"abc blob 3\nx\ny\ndef blob 1\nz\n").unwrap();
        assert_eq!(first, b"x\ny");
        assert_eq!(next_object(rest).unwrap(), (&b"z"[..], &b""[..]));
        assert_eq!(next_object(b"abc missing\n"), None);
        assert_eq!(next_object(b"abc blob 9\nx\n"), None);
    }

    struct Repositories {
        temp: tempfile::TempDir,
    }

    impl Repositories {
        fn new() -> Self {
            let this = Self {
                temp: tempfile::tempdir().unwrap(),
            };
            std::fs::create_dir_all(this.upstream().join("bucket")).unwrap();
            this.git(&this.upstream(), &["init", "-q", "-b", "main"]);
            this
        }

        fn upstream(&self) -> PathBuf {
            self.temp.path().join("upstream")
        }

        fn folder(&self) -> PathBuf {
            self.temp.path().join("scoop/buckets/main")
        }

        fn git(&self, folder: &Path, args: &[&str]) -> String {
            let who = ["-c", "user.name=test", "-c", "user.email=t@example.com"];
            let args = [&who[..], &["-c", "commit.gpgsign=false"], args].concat();
            self.scoop().git_ok(folder, &args).unwrap()
        }

        fn commit(&self, version: &str) -> String {
            let manifest = format!(r#"{{"version":"{version}"}}"#);
            std::fs::write(self.upstream().join("bucket/App.json"), manifest).unwrap();
            self.git(&self.upstream(), &["add", "."]);
            self.git(&self.upstream(), &["commit", "-q", "-m", version]);
            self.git(&self.upstream(), &["rev-parse", "HEAD"])
        }

        fn scoop(&self) -> Scoop<'static> {
            Scoop {
                runner: &crate::SystemRunner,
                setup: crate::scoop::Setup {
                    root: self.temp.path().join("scoop"),
                    global: self.temp.path().join("global"),
                    config: PathBuf::new(),
                    cache: PathBuf::new(),
                    powershell: PathBuf::new(),
                    git: "git".into(),
                    scratch: self.temp.path().join("scratch"),
                    private_hosts: Vec::new(),
                    env: Vec::new(),
                },
            }
        }

        fn bucket(&self, rev: &str) -> Bucket {
            let path = self.upstream().to_string_lossy().replace('\\', "/");
            Bucket {
                name: "main".into(),
                url: format!("file:///{path}"),
                rev: rev.into(),
            }
        }

        fn state(&self) -> (String, String, Option<String>) {
            let branch = self.git(&self.folder(), &["branch", "--show-current"]);
            match self.scoop().checkout("main").unwrap() {
                Checkout::Present { head, refusal, .. } => (branch, head, refusal),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_bucket_returns_to_its_branch_and_leaves_others_alone() {
        let test = Repositories::new();
        let first = test.commit("1");
        test.git(&test.upstream(), &["branch", "dev"]);
        let second = test.commit("2");
        test.scoop().pin(&test.bucket(&second)).unwrap();
        assert_eq!(test.state(), ("main".into(), second.clone(), None));

        test.git(&test.folder(), &["checkout", "-q", "--detach", &first]);
        test.scoop().pin(&test.bucket(&second)).unwrap();
        assert_eq!(test.state(), ("main".into(), second.clone(), None));

        test.git(&test.folder(), &["checkout", "-q", "dev"]);
        let third = test.commit("3");
        test.scoop().pin(&test.bucket(&third)).unwrap();
        assert_eq!(test.state(), ("main".into(), third.clone(), None));
        assert_eq!(test.git(&test.folder(), &["rev-parse", "dev"]), first);

        test.scoop().pin(&test.bucket(&second)).unwrap();
        assert_eq!(test.state(), ("main".into(), second, None));
        test.git(&test.folder(), &["pull", "-q"]);
        assert_eq!(test.state().1, third);
    }

    #[test]
    fn a_commit_its_remote_dropped_is_not_taken_for_local_work() {
        let test = Repositories::new();
        let first = test.commit("1");
        test.git(&test.upstream(), &["checkout", "-q", "-b", "gone"]);
        let dropped = test.commit("2");
        test.git(&test.upstream(), &["checkout", "-q", "main"]);
        test.git(&test.upstream(), &["branch", "-q", "-D", "gone"]);
        test.scoop().pin(&test.bucket(&dropped)).unwrap();
        assert_eq!(test.state(), (String::new(), dropped, None));
        test.scoop().pin(&test.bucket(&first)).unwrap();
        assert_eq!(test.state(), ("main".into(), first, None));
    }

    #[test]
    fn a_checkout_with_local_work_is_still_read_at_a_locked_commit_it_has() {
        let test = Repositories::new();
        let first = test.commit("1");
        test.scoop().pin(&test.bucket(&first)).unwrap();
        let second = test.commit("2");
        std::fs::write(test.folder().join("bucket/mine.json"), "{}").unwrap();
        let read = |rev: &str| {
            let bucket = test.bucket(rev);

            let (checkout, index) = test.scoop().read_bucket(&bucket).unwrap();
            assert!(matches!(
                checkout,
                Checkout::Present {
                    refusal: Some(_),
                    ..
                }
            ));
            index
        };
        let index = read(&first).unwrap();
        assert_eq!(index.paths.keys().collect::<Vec<_>>(), ["app"]);
        assert!(read(&second).is_none());
    }

    #[test]
    fn a_newer_locked_commit_is_read_without_touching_the_checkout() {
        let test = Repositories::new();
        let first = test.commit("1");
        test.scoop().pin(&test.bucket(&first)).unwrap();
        let refs = || test.git(&test.folder(), &["for-each-ref"]);
        let before = refs();
        let second = test.commit("2");
        let scoop = test.scoop();
        let index = scoop.index(&test.bucket(&second)).unwrap();
        let manifests = scoop.manifests(&index, &["app"]).unwrap();
        assert_eq!(manifests["app"].version, "2");
        assert_eq!(refs(), before);
        assert!(!scoop.has_commit(&test.folder(), &second).unwrap());

        let missing = test.bucket(&"0".repeat(40));
        assert!(scoop.index(&missing).is_err());
    }
}

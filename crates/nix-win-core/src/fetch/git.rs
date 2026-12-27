//! Git inputs, fetched with the system git so that the user's own credentials apply.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::nar::{Dir, Node, insert, split_path};
use crate::redact::redact;

/// The tree of a commit. It is read from git's objects, since a checkout or `git archive` would
/// apply line endings and attributes, which the locked hash doesn't have.
pub fn checkout(url: &str, rev: &str, reference: Option<&str>, temp: &Path) -> Result<Node> {
    let repo = tempfile::Builder::new()
        .prefix(".git-")
        .tempdir_in(temp)
        .context("failed to make a folder in the cache")?;
    git(repo.path(), &["init", "--quiet", "--bare"], None)?;

    let shallow = ["fetch", "--quiet", "--depth=1", "--no-tags", url, rev];
    if let Err(first) = git(repo.path(), &shallow, None) {
        // Some servers don't give a commit by its hash alone.
        let refspec = match reference {
            Some(name) if name.starts_with("refs/") => format!("+{name}:refs/nix-win"),
            Some(name) => format!("+refs/heads/{name}:refs/nix-win"),
            None => "+refs/heads/*:refs/nix-win/*".to_string(),
        };
        git(repo.path(), &["fetch", "--quiet", url, &refspec], None).map_err(|_| first)?;
    }
    read_tree(repo.path(), rev)
}

fn read_tree(repo: &Path, rev: &str) -> Result<Node> {
    let listing = git(
        repo,
        &["ls-tree", "-r", "-t", "-z", "--full-tree", rev],
        None,
    )?;
    let mut root = Dir::new();
    let mut blobs = Vec::new();
    for line in listing.split(|b| *b == 0).filter(|line| !line.is_empty()) {
        let tab = line
            .iter()
            .position(|b| *b == b'\t')
            .context("git listed a file nix-win can't read")?;
        let (info, path) = (std::str::from_utf8(&line[..tab])?, &line[tab + 1..]);
        let mut fields = info.split(' ');
        let (mode, _, id) = (fields.next(), fields.next(), fields.next());
        let path = split_path(path)?;
        match mode {
            // Nix leaves the folder of a submodule empty.
            Some("040000" | "160000") => insert(&mut root, &path, Node::Dir(Dir::new()))?,
            Some(mode) => blobs.push((path, mode.to_string(), id.unwrap_or_default().to_string())),
            None => bail!("git listed a file nix-win can't read"),
        }
    }

    let wanted: String = blobs.iter().map(|(_, _, id)| format!("{id}\n")).collect();
    let data = git(repo, &["cat-file", "--batch"], Some(wanted.as_bytes()))?;
    let mut rest = data.as_slice();
    for (path, mode, id) in blobs {
        let end = rest
            .iter()
            .position(|b| *b == b'\n')
            .context("git's answer is cut off")?;
        let header = std::str::from_utf8(&rest[..end])?;
        let size: usize = header
            .strip_prefix(&format!("{id} blob "))
            .and_then(|size| size.parse().ok())
            .with_context(|| format!("git has no contents for {id}"))?;
        let start = end + 1;
        let contents = rest
            .get(start..start + size)
            .context("git's answer is cut off")?
            .to_vec();
        rest = &rest[start + size + 1..];
        let node = match mode.as_str() {
            "120000" => Node::Symlink { target: contents },
            mode => Node::File {
                executable: mode == "100755",
                contents,
            },
        };
        insert(&mut root, &path, node)?;
    }
    Ok(Node::Dir(root))
}

fn git(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut child = Command::new("git")
        .arg("--git-dir")
        .arg(repo)
        .args(args)
        // A prompt would hang a run without a terminal.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start git, which fetches git inputs")?;
    let mut stdin = child.stdin.take().context("git has no input")?;
    let output = std::thread::scope(|scope| {
        // Written on the side: git stops reading while its output is full.
        scope.spawn(move || {
            let _ = stdin.write_all(input.unwrap_or_default());
        });
        child.wait_with_output()
    })
    .context("failed to run git")?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args[0],
            redact(String::from_utf8_lossy(&output.stderr).trim())
        );
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.hooksPath=none",
            ])
            .args(args)
            // The hooks that run these tests set them for this repo.
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn a_commit_is_read_as_stored() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "--quiet"]);
        let attributes = "* text eol=crlf\nskipped export-ignore\n";
        std::fs::write(dir.path().join(".gitattributes"), attributes).unwrap();
        std::fs::write(dir.path().join("skipped"), "a\nb\n").unwrap();
        run(dir.path(), &["add", "."]);
        run(dir.path(), &["update-index", "--chmod=+x", "skipped"]);
        run(dir.path(), &["commit", "--quiet", "-m", "one"]);
        let rev = run(dir.path(), &["rev-parse", "HEAD"]);

        let url = format!("file:///{}", dir.path().display()).replace('\\', "/");
        let Node::Dir(tree) = checkout(&url, &rev, None, dir.path()).unwrap() else {
            panic!("not a folder")
        };
        assert_eq!(
            tree[&b"skipped".to_vec()],
            Node::File {
                executable: true,
                contents: b"a\nb\n".to_vec()
            }
        );
        assert_eq!(tree.len(), 2);
    }

    #[test]
    fn an_error_shows_no_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let url = "https://me:s3cret@localhost:1/x.git";
        let err = checkout(url, &"a".repeat(40), None, dir.path());
        let text = format!("{:#}", err.unwrap_err());
        assert!(text.contains("git fetch failed"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }
}

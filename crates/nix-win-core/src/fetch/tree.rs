use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};

use crate::nar::{Dir, Node};

/// Links become copies, since making one on Windows needs extra rights. The result names what was
/// left out: links that lead nowhere in the tree, and names that no file on Windows can have.
pub fn write(root: &Node, dir: &Path) -> Result<Vec<String>> {
    let Node::Dir(entries) = root else {
        bail!("the tree is a single file");
    };
    let dir = long_path(dir)?;
    let mut copy = Copy {
        root,
        files: Vec::new(),
        left_out: Vec::new(),
    };
    copy.plan(entries, &mut Vec::new(), &dir, 0)?;
    let Copy {
        files, left_out, ..
    } = copy;

    // Creating tens of thousands of small files waits on the disk and the virus scanner.
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| -> Result<()> {
                    while let Some((path, contents)) =
                        files.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        std::fs::write(path, contents)
                            .with_context(|| format!("failed to write {}", path.display()))?;
                    }
                    Ok(())
                })
            })
            .collect();
        for worker in workers {
            worker.join().map_err(|_| anyhow!("a writer stopped"))??;
        }
        Ok(left_out)
    })
}

struct Copy<'a> {
    root: &'a Node,
    files: Vec<(PathBuf, &'a [u8])>,
    left_out: Vec<String>,
}

impl<'a> Copy<'a> {
    fn plan(
        &mut self,
        entries: &'a Dir,
        at: &mut Vec<Vec<u8>>,
        dir: &Path,
        links: usize,
    ) -> Result<()> {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to make {}", dir.display()))?;
        let mut seen = BTreeSet::new();
        for (name, node) in entries {
            at.push(name.clone());
            let shown = String::from_utf8_lossy(&at.join(&b'/')).into_owned();
            let text = windows_name(name);
            let (node, links) = match node {
                Node::Symlink { target } => {
                    let from = &at[..at.len() - 1];
                    (follow(self.root, from, target, 0), links + 1)
                }
                node => (Some(node), links),
            };
            if let Some(text) = text
                && !seen.insert(text.to_lowercase())
            {
                bail!("'{shown}' differs from another file only in case, which Windows can't hold");
            }
            match (text, node) {
                (Some(text), Some(Node::File { contents, .. })) => {
                    self.files.push((dir.join(text), contents));
                }
                // A link to a folder above itself never ends.
                (Some(text), Some(Node::Dir(inner))) if links < 8 => {
                    self.plan(inner, at, &dir.join(text), links)?;
                }
                _ => self.left_out.push(shown),
            }
            at.pop();
        }
        Ok(())
    }
}

fn follow<'a>(root: &'a Node, from: &[Vec<u8>], target: &[u8], depth: usize) -> Option<&'a Node> {
    if depth > 32 || target.starts_with(b"/") {
        return None;
    }
    let mut path = from.to_vec();
    for name in target.split(|b| *b == b'/') {
        match name {
            b"" | b"." => {}
            b".." => {
                path.pop()?;
            }
            _ => path.push(name.to_vec()),
        }
    }
    let mut node = root;
    for (i, name) in path.iter().enumerate() {
        let Node::Dir(entries) = node else {
            return None;
        };
        node = entries.get(name)?;
        if let Node::Symlink { target } = node {
            node = follow(root, &path[..i], target, depth + 1)?;
        }
    }
    Some(node)
}

fn windows_name(name: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(name).ok()?;
    let bad =
        |c: char| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*');
    (!text.contains(bad) && !text.ends_with(['.', ' '])).then_some(text)
}

/// Windows holds a path in any other form to 260 characters.
fn long_path(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let text = path.to_string_lossy();
    if cfg!(windows) && !text.starts_with(r"\\") {
        return Ok(PathBuf::from(format!(r"\\?\{text}")));
    }
    Ok(path)
}

/// Windows has no executable bit, so no file has it.
pub fn read(dir: &Path) -> Result<Node> {
    let mut entries = Dir::new();
    let listing =
        std::fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))?;
    for entry in listing {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .with_context(|| format!("{} has a name that isn't text", path.display()))?;
        let kind = std::fs::symlink_metadata(&path)
            .with_context(|| format!("failed to read {}", path.display()))?
            .file_type();
        let node = if kind.is_dir() {
            read(&path)?
        } else if kind.is_symlink() {
            let target = std::fs::read_link(&path)?;
            Node::Symlink {
                target: target.to_string_lossy().replace('\\', "/").into_bytes(),
            }
        } else {
            Node::File {
                executable: false,
                contents: std::fs::read(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?,
            }
        };
        entries.insert(name.as_bytes().to_vec(), node);
    }
    Ok(Node::Dir(entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> Node {
        Node::File {
            executable: false,
            contents: text.into(),
        }
    }

    fn link(target: &str) -> Node {
        Node::Symlink {
            target: target.into(),
        }
    }

    fn dir<const N: usize>(entries: [(&str, Node); N]) -> Node {
        Node::Dir(
            entries
                .into_iter()
                .map(|(name, node)| (name.as_bytes().to_vec(), node))
                .collect(),
        )
    }

    #[test]
    fn links_become_copies() {
        let tree = dir([
            ("a", dir([("up", link("../b/f")), ("loop", link(".."))])),
            ("b", dir([("f", file("text"))])),
            ("folder", link("b")),
            ("out", link("../../secret")),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("t");
        let left_out = write(&tree, &root).unwrap();
        assert!(left_out.contains(&"out".to_string()), "{left_out:?}");
        assert_eq!(std::fs::read_to_string(root.join("a/up")).unwrap(), "text");
        assert_eq!(
            std::fs::read_to_string(root.join("folder/f")).unwrap(),
            "text"
        );
        assert!(!root.join("out").exists());
    }

    #[test]
    fn names_windows_cannot_hold() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("t");
        let tree = dir([("a:b", file("x")), ("ok", file("y"))]);
        assert_eq!(write(&tree, &root).unwrap(), ["a:b"]);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);

        let clash = dir([("A", file("x")), ("a", file("y"))]);
        let err = write(&clash, &temp.path().join("u")).unwrap_err();
        assert!(err.to_string().contains("only in case"));
    }

    #[test]
    fn a_folder_reads_back_the_same() {
        let tree = dir([("a", file("1\n")), ("d", dir([("b", file("2"))]))]);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("t");
        write(&tree, &root).unwrap();
        assert_eq!(read(&root).unwrap(), tree);
    }
}

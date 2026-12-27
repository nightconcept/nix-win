//! Trees in memory and their NAR hash.
//!
//! The hash is taken from the archive or git objects, not from files on disk, because Windows
//! keeps neither the executable bit nor, without extra rights, symlinks.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    File { executable: bool, contents: Vec<u8> },
    Symlink { target: Vec<u8> },
    Dir(Dir),
}

/// Entries sorted by the bytes of their names, which is the order NAR wants.
pub type Dir = BTreeMap<Vec<u8>, Node>;

/// Split an archive path into names. `.` parts are dropped; `..` and rooted paths are refused.
pub fn split_path(path: &[u8]) -> Result<Vec<Vec<u8>>> {
    let shown = String::from_utf8_lossy(path);
    if path.starts_with(b"/") {
        bail!("the path '{shown}' is absolute");
    }
    let mut names = Vec::new();
    for name in path.split(|b| *b == b'/') {
        match name {
            b"" | b"." => {}
            b".." => bail!("the path '{shown}' leaves the tree"),
            _ => names.push(name.to_vec()),
        }
    }
    Ok(names)
}

/// Put `node` at `path`, making the folders above it.
pub fn insert(root: &mut Dir, path: &[Vec<u8>], node: Node) -> Result<()> {
    let Some((name, above)) = path.split_last() else {
        return Ok(());
    };
    let mut dir = root;
    for part in above {
        let next = dir
            .entry(part.clone())
            .or_insert_with(|| Node::Dir(Dir::new()));
        match next {
            Node::Dir(d) => dir = d,
            _ => bail!(
                "'{}' is both a file and a folder",
                String::from_utf8_lossy(part)
            ),
        }
    }
    // A folder is often listed after files in it.
    if matches!((&node, dir.get(name)), (Node::Dir(new), Some(Node::Dir(_))) if new.is_empty()) {
        return Ok(());
    }
    dir.insert(name.clone(), node);
    Ok(())
}

/// The SRI form (`sha256-…`) of a tree's NAR hash, as `narHash` in `flake.lock` has it.
pub fn nar_hash(node: &Node) -> String {
    let mut hasher = Sha256::new();
    text(&mut hasher, b"nix-archive-1");
    write_node(&mut hasher, node);
    format!("sha256-{}", STANDARD.encode(hasher.finalize()))
}

fn text(out: &mut Sha256, bytes: &[u8]) {
    out.update((bytes.len() as u64).to_le_bytes());
    out.update(bytes);
    out.update(&[0u8; 8][..(8 - bytes.len() % 8) % 8]);
}

fn write_node(out: &mut Sha256, node: &Node) {
    text(out, b"(");
    text(out, b"type");
    match node {
        Node::File {
            executable,
            contents,
        } => {
            text(out, b"regular");
            if *executable {
                text(out, b"executable");
                text(out, b"");
            }
            text(out, b"contents");
            text(out, contents);
        }
        Node::Symlink { target } => {
            text(out, b"symlink");
            text(out, b"target");
            text(out, target);
        }
        Node::Dir(entries) => {
            text(out, b"directory");
            for (name, child) in entries {
                text(out, b"entry");
                text(out, b"(");
                text(out, b"name");
                text(out, name);
                text(out, b"node");
                write_node(out, child);
                text(out, b")");
            }
        }
    }
    text(out, b")");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_folder_has_the_hash_nix_gives() {
        assert_eq!(
            nar_hash(&Node::Dir(Dir::new())),
            "sha256-pQpattmS9VmO3ZIQUFn66az8GSmB4IvYhTTCFn6SUmo="
        );
    }

    // nova-nix takes this hash as the `sha256` of `builtins.path` for the same folder.
    #[test]
    fn nested_files_have_the_hash_nova_nix_gives() {
        let mut root = Dir::new();
        for (path, contents) in [("a.txt", "hello\n"), ("empty", ""), ("sub/b", "12345678")] {
            let node = Node::File {
                executable: false,
                contents: contents.into(),
            };
            insert(&mut root, &split_path(path.as_bytes()).unwrap(), node).unwrap();
        }
        assert_eq!(
            nar_hash(&Node::Dir(root)),
            "sha256-dUrG3xzz+gTHJ2LCZYi3swcjuOvrNW2ej5OCzBFGCvI="
        );
    }

    #[test]
    fn executable_bit_link_and_order_change_the_hash() {
        let file = |executable| Node::File {
            executable,
            contents: b"x".to_vec(),
        };
        let link = Node::Symlink {
            target: b"x".to_vec(),
        };
        assert_ne!(nar_hash(&file(true)), nar_hash(&file(false)));
        assert_ne!(nar_hash(&link), nar_hash(&file(false)));

        let mut one = Dir::new();
        insert(&mut one, &[b"b".to_vec()], file(false)).unwrap();
        insert(&mut one, &[b"a".to_vec()], file(true)).unwrap();
        let mut two = Dir::new();
        insert(&mut two, &[b"a".to_vec()], file(true)).unwrap();
        insert(&mut two, &[b"b".to_vec()], file(false)).unwrap();
        assert_eq!(nar_hash(&Node::Dir(one)), nar_hash(&Node::Dir(two)));
    }

    #[test]
    fn paths_that_leave_the_tree_are_refused() {
        assert!(split_path(b"a/../../b").is_err());
        assert!(split_path(b"/etc/passwd").is_err());
        assert_eq!(split_path(b"./a//b/").unwrap(), [b"a", b"b"]);
    }

    #[test]
    fn a_folder_listed_late_keeps_its_files() {
        let mut root = Dir::new();
        let path = split_path(b"d/f").unwrap();
        let file = Node::Symlink { target: vec![] };
        insert(&mut root, &path, file.clone()).unwrap();
        insert(&mut root, &path[..1], Node::Dir(Dir::new())).unwrap();
        assert_eq!(
            root[&b"d".to_vec()],
            Node::Dir([(b"f".to_vec(), file)].into())
        );
    }
}

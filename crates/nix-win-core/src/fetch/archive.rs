use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::nar::{Dir, Node, insert, split_path};
use crate::redact::redact;

pub enum Download {
    Got(Vec<u8>),
    /// The server wants a login, or hides that the file exists.
    Refused(u16),
}

pub fn download(url: &str) -> Result<Download> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(30))
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("nix-win/", env!("CARGO_PKG_VERSION")))
        .build();
    let response = match agent.get(url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status @ (401 | 403 | 404), _)) => {
            return Ok(Download::Refused(status));
        }
        Err(ureq::Error::Status(status, _)) => bail!("{} answered {status}", redact(url)),
        Err(ureq::Error::Transport(e)) => bail!(
            "failed to download {}: {}",
            redact(url),
            redact(&e.to_string())
        ),
    };
    let length: Option<usize> = response
        .header("Content-Length")
        .and_then(|text| text.parse().ok());
    let mut bytes = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut bytes)
        .with_context(|| format!("the download of {} stopped", redact(url)))?;
    if length.is_some_and(|length| length != bytes.len()) {
        bail!("the download of {} is incomplete", redact(url));
    }
    Ok(Download::Got(bytes))
}

/// Like Nix, this drops a single top folder.
pub fn unpack(bytes: &[u8]) -> Result<Node> {
    let tar = decompress(bytes)?;
    let mut root = Dir::new();
    let mut archive = tar::Archive::new(tar.as_slice());
    for entry in archive.entries().context("it isn't a tar archive")? {
        let mut entry = entry.context("the tar archive is damaged")?;
        let path = split_path(&entry.path_bytes())?;
        let kind = entry.header().entry_type();
        let node = if kind.is_dir() {
            Node::Dir(Dir::new())
        } else if kind.is_symlink() {
            let target = entry.link_name_bytes().context("a link has no target")?;
            Node::Symlink {
                target: target.into_owned(),
            }
        } else if kind.is_hard_link() {
            let target = entry.link_name_bytes().context("a link has no target")?;
            find(&root, &split_path(&target)?)
                .context("a hard link names a file that isn't before it")?
                .clone()
        } else if kind.is_file() {
            let executable = entry.header().mode()? & 0o100 != 0;
            let mut contents = Vec::with_capacity(entry.size() as usize);
            entry
                .read_to_end(&mut contents)
                .context("the tar archive is damaged")?;
            Node::File {
                executable,
                contents,
            }
        } else if kind.is_pax_global_extensions() {
            continue;
        } else {
            bail!(
                "'{}' is neither a file, a folder nor a link",
                String::from_utf8_lossy(&entry.path_bytes())
            );
        };
        insert(&mut root, &path, node)?;
    }
    if root.len() == 1
        && let Some((_, Node::Dir(top))) = root.pop_first()
    {
        return Ok(Node::Dir(top));
    }
    if root.is_empty() {
        bail!("it holds no folder");
    }
    Ok(Node::Dir(root))
}

fn find<'a>(root: &'a Dir, path: &[Vec<u8>]) -> Option<&'a Node> {
    let (first, rest) = path.split_first()?;
    match (root.get(first)?, rest.is_empty()) {
        (node, true) => Some(node),
        (Node::Dir(dir), false) => find(dir, rest),
        _ => None,
    }
}

fn decompress(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::MultiGzDecoder::new(bytes)
            .read_to_end(&mut out)
            .context("the gzip data is damaged")?;
    } else if bytes.starts_with(b"\xfd7zXZ\0") {
        let mut input = bytes;
        lzma_rs::xz_decompress(&mut input, &mut out)
            .map_err(|e| anyhow::anyhow!("the xz data is damaged: {e:?}"))?;
    } else if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        ruzstd::decoding::StreamingDecoder::new(bytes)
            .context("the zstd data is damaged")?
            .read_to_end(&mut out)
            .context("the zstd data is damaged")?;
    } else if bytes.get(257..262) == Some(b"ustar") {
        out = bytes.to_vec();
    } else {
        bail!("it isn't a tar archive in gzip, xz or zstd");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn tar_with(top: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut add = |path: &str, mode, body: &[u8]| {
            let mut header = tar::Header::new_ustar();
            header.set_size(body.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("{top}{path}"), body)
                .unwrap();
        };
        add("run.sh", 0o755, b"#!/bin/sh\n");
        add("sub/data", 0o644, b"x");
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_cksum();
        builder
            .append_link(&mut header, format!("{top}link"), "sub/data")
            .unwrap();
        builder.into_inner().unwrap()
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        out.write_all(bytes).unwrap();
        out.finish().unwrap()
    }

    #[test]
    fn the_top_folder_is_dropped_and_modes_are_kept() {
        let Node::Dir(tree) = unpack(&gzip(&tar_with("repo-abc/"))).unwrap() else {
            panic!("not a folder")
        };
        assert!(matches!(
            &tree[&b"run.sh".to_vec()],
            Node::File {
                executable: true,
                ..
            }
        ));
        assert_eq!(
            tree[&b"link".to_vec()],
            Node::Symlink {
                target: b"sub/data".to_vec()
            }
        );
        assert_eq!(unpack(&tar_with("")).unwrap(), Node::Dir(tree));
    }

    #[test]
    fn xz_and_plain_tar_give_the_same_tree() {
        let tar = tar_with("t/");
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut tar.as_slice(), &mut xz).unwrap();
        assert_eq!(unpack(&xz).unwrap(), unpack(&tar).unwrap());
    }

    #[test]
    fn zstd_gives_the_same_tree() {
        let tar = tar_with("t/");
        let zstd = ruzstd::encoding::compress_to_vec(
            tar.as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        assert_eq!(unpack(&zstd).unwrap(), unpack(&tar).unwrap());
    }

    #[test]
    fn damaged_archives_fail() {
        let whole = gzip(&tar_with("t/"));
        assert!(unpack(&whole[..whole.len() / 2]).is_err());
        assert!(unpack(b"<html>not found</html>").is_err());
    }
}

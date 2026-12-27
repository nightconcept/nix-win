//! What Scoop downloads for an app on this PC, and the names it gives the files in its cache.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use md5::Md5;
use serde_json::Value;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use super::Download;

/// The architectures Scoop knows, by the names in its manifests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Architecture {
    X86,
    #[default]
    X64,
    Arm64,
}

impl Architecture {
    pub(super) const ALL: [Self; 3] = [Self::X86, Self::X64, Self::Arm64];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::X86 => "32bit",
            Self::X64 => "64bit",
            Self::Arm64 => "arm64",
        }
    }

    /// Any spelling that Scoop takes.
    pub(super) fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "64bit" | "64" | "x64" | "amd64" | "x86_64" | "x86-64" => Some(Self::X64),
            "32bit" | "32" | "x86" | "i386" | "386" | "i686" => Some(Self::X86),
            "arm64" | "arm" | "aarch64" => Some(Self::Arm64),
            _ => None,
        }
    }

    /// What Scoop installs for when nothing else is said: the setting in its config, else what Windows is.
    pub(super) fn of_scoop(setting: Option<&Value>, is_arm: bool) -> Self {
        let system = if is_arm { Self::Arm64 } else { Self::X64 };
        let setting = setting.and_then(Value::as_str).and_then(Self::parse);
        setting.unwrap_or(system)
    }
}

/// The two names Scoop looks for: the address with everything unusual replaced, which older versions
/// wrote, and a hash of the address. A Scoop with other names makes every download count as missing.
pub(super) fn file_names(app: &str, version: &str, url: &str) -> [String; 2] {
    let mut readable = String::new();
    let mut in_gap = false;
    for c in url.chars() {
        let is_kept = c.is_alphanumeric() || "_-.".contains(c);
        if is_kept || !in_gap {
            readable.push(if is_kept { c } else { '_' });
        }
        in_gap = !is_kept;
    }
    let mut hash = String::new();
    for byte in &Sha256::digest(url.as_bytes())[..4] {
        hash += &format!("{byte:02x}");
    }
    let file = url.rsplit(['/', '\\']).next().unwrap_or(url);
    let extension = match file.rfind('.') {
        Some(at) if at + 1 < file.len() => &file[at..],
        _ => "",
    };
    [readable, format!("{}{extension}", &hash[..7])]
        .map(|address| format!("{app}#{version}#{address}"))
}

/// Whether the file that Scoop will take for a download is the locked one, and whole.
///
/// Two addresses can have the same readable name, so without a hash to check, only the other name counts.
/// aria2 writes under the final name, and keeps a file beside it until it is done.
pub(super) fn holds(cache: &Path, app: &str, version: &str, file: &Download) -> bool {
    let [readable, hashed] = file_names(app, version, &file.url).map(|name| cache.join(name));
    let is_readable = readable.exists();
    let taken = if is_readable { readable } else { hashed };
    let mut partial = taken.clone().into_os_string();
    partial.push(".aria2");
    if !taken.is_file() || PathBuf::from(partial).exists() {
        return false;
    }
    match &file.hash {
        Some(hash) => has_hash(&taken, hash).unwrap_or(false),
        None => !is_readable,
    }
}

fn has_hash(file: &Path, hash: &str) -> Result<bool> {
    fn digest<D: Digest + Write>(file: &Path) -> std::io::Result<String> {
        let mut digest = D::new();
        std::io::copy(&mut File::open(file)?, &mut digest)?;
        let bytes = digest.finalize();
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }
    let (algorithm, wanted) = hash.split_once(':').unwrap_or(("sha256", hash));
    let found = match algorithm.to_ascii_lowercase().as_str() {
        "md5" => digest::<Md5>(file),
        "sha1" => digest::<Sha1>(file),
        "sha256" => digest::<Sha256>(file),
        "sha512" => digest::<Sha512>(file),
        other => bail!("Scoop knows no hash {other}"),
    };
    Ok(found?.eq_ignore_ascii_case(wanted))
}

/// Scoop adds the date to the version of a nightly, and says so when the download is done.
pub(super) fn nightly_version(output: &str) -> Option<&str> {
    let start = output.rfind("(nightly-")? + 1;
    output[start..].split(')').next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_the_ones_scoop_gives() {
        // Made by Scoop's own cache_path.
        for (url, readable, hashed) in [
            (
                "https://h.example/a/tool-1.0_x64.exe#/tool.7z",
                "https_h.example_a_tool-1.0_x64.exe_tool.7z",
                "7af64de.7z",
            ),
            (
                "https://h/get?file=a%20b.zip&v=2",
                "https_h_get_file_a_20b.zip_v_2",
                "ea7bfcc.zip&v=2",
            ),
            (
                "https://h/v1.0/download",
                "https_h_v1.0_download",
                "11ef921",
            ),
            (
                "https://h/ä b__c.tar.gz",
                "https_h_ä_b__c.tar.gz",
                "9caacf7.gz",
            ),
            ("https://h/ends.", "https_h_ends.", "109e71a"),
        ] {
            let names = [readable, hashed].map(|name| format!("app#1.0#{name}"));
            assert_eq!(file_names("app", "1.0", url), names);
        }
    }

    #[test]
    fn only_a_whole_file_of_the_same_address_counts() {
        let temp = tempfile::tempdir().unwrap();
        let url = "https://h/a.exe#/b.7z";
        let hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let file = Download {
            url: url.into(),
            hash: Some(hash.into()),
        };
        let is_there = || holds(temp.path(), "app", "1.0", &file);
        let write = |name: &str| std::fs::write(temp.path().join(name), "").unwrap();
        let [readable, hashed] = file_names("app", "1.0", url);
        for other in [
            "app#1.0#0000000.7z".to_string(),
            file_names("app", "1.0", "https://h/a.exe")[1].clone(),
            file_names("app", "1.0.1", url)[1].clone(),
            format!("{hashed}.download"),
        ] {
            write(&other);
            assert!(!is_there(), "{other}");
        }
        std::fs::create_dir(temp.path().join(&hashed)).unwrap();
        assert!(!is_there());
        std::fs::remove_dir(temp.path().join(&hashed)).unwrap();
        for name in [readable, hashed] {
            write(&name);
            assert!(is_there(), "{name}");
            write(&format!("{name}.aria2"));
            assert!(!is_there());
            std::fs::remove_file(temp.path().join(name)).unwrap();
        }
    }

    #[test]
    fn a_file_is_checked_by_any_hash_that_scoop_knows() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("file");
        std::fs::write(&file, "abc").unwrap();
        for hash in [
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD",
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "sha1:a9993e364706816aba3e25717850c26c9cd0d89d",
            "md5:900150983cd24fb0d6963f7d28e17f72",
            "sha512:ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ] {
            assert!(has_hash(&file, hash).unwrap(), "{hash}");
            assert!(!has_hash(&file, &hash.replace('1', "2")).unwrap_or(false));
        }
    }

    #[test]
    fn the_architecture_is_the_setting_or_the_systems() {
        let of = |setting: &str, is_arm| Architecture::of_scoop(Some(&setting.into()), is_arm);
        assert_eq!(of("x86", false), Architecture::X86);
        assert_eq!(of("nonsense", true), Architecture::Arm64);
        assert_eq!(Architecture::of_scoop(None, false), Architecture::X64);
    }

    #[test]
    fn a_nightly_is_named_with_its_date() {
        let output = "Downloading 'a' [64bit]\n'a' (nightly-20261226) was downloaded successfully!";
        assert_eq!(nightly_version(output), Some("nightly-20261226"));
        assert_eq!(nightly_version("ERROR 404"), None);
    }
}

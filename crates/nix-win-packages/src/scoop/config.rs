//! Scoop's `config.json`: kept from refreshing the buckets, and lent a token for one download.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::{PrivateHost, Setup};

type Config = Map<String, Value>;

const LAST_UPDATE: &str = "last_update";

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("couldn't read {}", path.display())),
    }
}

fn parse(bytes: &[u8], path: &Path) -> Result<Config> {
    let text = String::from_utf8_lossy(bytes);
    // The parse error is dropped: it can quote the file, which may hold a token.
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(config)) => Ok(config),
        _ => bail!("{} is not a JSON object", path.display()),
    }
}

/// The config, empty when there is none.
pub(super) fn read(path: &Path) -> Result<Config> {
    read_bytes(path)?.map_or_else(|| Ok(Config::new()), |bytes| parse(&bytes, path))
}

/// Replace the file whole, so that a crash can't leave half a config.
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let folder = path.parent().context("the config has no folder")?;
    let temp = path.with_extension("json.nix-win");
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(&temp, bytes))
        .and_then(|()| fs::rename(&temp, path))
        .with_context(|| format!("couldn't write {}", path.display()))
}

fn encode(config: &Config) -> Vec<u8> {
    serde_json::to_vec_pretty(config).expect("a JSON object encodes")
}

/// `time` as `2026-12-26T01:02:03Z`.
fn timestamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let is_leap = |y: u64| y.is_multiple_of(4) && !y.is_multiple_of(100) || y.is_multiple_of(400);
    let (mut year, mut day) = (1970, days);
    while day >= 365 + u64::from(is_leap(year)) {
        day -= 365 + u64::from(is_leap(year));
        year += 1;
    }
    let february = 28 + u64::from(is_leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if day < length {
            break;
        }
        day -= length;
        month += 1;
    }
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!(
        "{year:04}-{month:02}-{:02}T{hour:02}:{minute:02}:{second:02}Z",
        day + 1
    )
}

/// While this lives, Scoop believes it was just updated, so `scoop update <app>` leaves the buckets alone.
/// Dropping it puts the old value back.
pub(super) struct UpdatesPaused<'a> {
    path: &'a Path,
    before: Option<Vec<u8>>,
    during: Vec<u8>,
}

impl<'a> UpdatesPaused<'a> {
    pub fn begin(path: &'a Path) -> Result<Self> {
        let before = read_bytes(path)?;
        let mut config = match &before {
            Some(bytes) => parse(bytes, path)?,
            None => Config::new(),
        };
        // A day ahead: Scoop compares it with local time and ignores the zone, and a run can take hours.
        let until = timestamp(SystemTime::now() + Duration::from_secs(86_400));
        config.insert(LAST_UPDATE.into(), until.into());
        let during = encode(&config);
        write(path, &during)?;
        Ok(Self {
            path,
            before,
            during,
        })
    }

    fn restore(&self) -> Result<()> {
        let now = read_bytes(self.path)?;
        if now.as_ref() == Some(&self.during) {
            return match &self.before {
                Some(bytes) => write(self.path, bytes),
                None => fs::remove_file(self.path).context("couldn't remove the config"),
            };
        }
        // Scoop changed another setting meanwhile: keep that, and put back only ours.
        let Some(now) = now else { return Ok(()) };
        let mut config = parse(&now, self.path)?;
        let old = match &self.before {
            Some(bytes) => parse(bytes, self.path)?.remove(LAST_UPDATE),
            None => None,
        };
        match old {
            Some(value) => config.insert(LAST_UPDATE.into(), value),
            None => config.shift_remove(LAST_UPDATE),
        };
        write(self.path, &encode(&config))
    }
}

impl Drop for UpdatesPaused<'_> {
    fn drop(&mut self) {
        // A failure only delays Scoop's next automatic refresh by a day, so it isn't worth an error.
        let _ = self.restore();
    }
}

/// A copy of the config that also holds the token, in a folder of its own that is deleted on drop.
pub(super) struct TokenConfig {
    pub folder: PathBuf,
    pub token: String,
}

impl TokenConfig {
    pub fn create(setup: &Setup, host: &PrivateHost) -> Result<Self> {
        if setup.root.join("config.json").exists() {
            bail!(
                "Scoop's config is in {}, where Scoop ignores the temporary one with the token; \
                 move it to ~/.config/scoop",
                setup.root.display()
            );
        }
        let prefix = format!("{}/", host.url_prefix.trim_end_matches('/'));
        let local = prefix.starts_with("http://127.0.0.1:");
        if !prefix.starts_with("https://") && !local {
            bail!("the token is only sent over https");
        }
        let token = fs::read_to_string(&host.token_file)
            .with_context(|| format!("couldn't read {}", host.token_file.display()))?;
        let token = token.trim().to_string();
        let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b);
        if token.is_empty() || !token.bytes().all(plain) {
            bail!("{} doesn't hold one token", host.token_file.display());
        }

        let mut config = read(&setup.config)?;
        let mut hosts = match config.remove("private_hosts") {
            Some(Value::Array(hosts)) => hosts,
            Some(Value::Null) | None => Vec::new(),
            Some(one) => vec![one],
        };
        hosts.push(json!({
            "match": format!("^{}", escape_regex(&prefix)),
            "headers": format!("Authorization=token {token}"),
        }));
        config.insert("private_hosts".into(), hosts.into());
        // aria2 doesn't know private hosts.
        config.insert("aria2-enabled".into(), false.into());

        let this = Self {
            folder: setup.scratch.join("private-download"),
            token,
        };
        this.delete()?;
        write(&this.folder.join("scoop/config.json"), &encode(&config))?;
        Ok(this)
    }

    /// Delete the folder; an error here means the token is still on disk.
    pub fn delete(&self) -> Result<()> {
        match fs::remove_dir_all(&self.folder) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error).with_context(|| {
                format!(
                    "couldn't delete {}, which holds a token; delete it",
                    self.folder.display()
                )
            }),
            _ => Ok(()),
        }
    }
}

impl Drop for TokenConfig {
    fn drop(&mut self) {
        let _ = self.delete();
    }
}

fn escape_regex(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if r"\.+*?()|[]{}^$#".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_calendar_dates() {
        let at = |seconds| timestamp(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(1_709_210_096), "2024-02-29T12:34:56Z");
        assert_eq!(at(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn the_config_is_put_back_byte_for_byte() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("scoop/config.json");
        let paused = UpdatesPaused::begin(&path).unwrap();
        assert!(read(&path).unwrap().contains_key(LAST_UPDATE));
        drop(paused);
        assert!(!path.exists());

        let original = b"{ \"last_update\":\"2020-01-01\",\r\n \"b\":1 }";
        fs::write(&path, original).unwrap();
        let paused = UpdatesPaused::begin(&path).unwrap();
        assert_ne!(read(&path).unwrap()[LAST_UPDATE], "2020-01-01");
        drop(paused);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn a_setting_changed_meanwhile_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, r#"{"last_update":"2020-01-01"}"#).unwrap();
        let paused = UpdatesPaused::begin(&path).unwrap();
        let mut config = read(&path).unwrap();
        config.insert("scoop_branch".into(), "master".into());
        fs::write(&path, encode(&config)).unwrap();
        drop(paused);
        let config = read(&path).unwrap();
        assert_eq!(config[LAST_UPDATE], "2020-01-01");
        assert_eq!(config["scoop_branch"], "master");
    }

    fn setup(folder: &Path) -> (Setup, PrivateHost) {
        fs::write(folder.join("token"), "fake-token\r\n").unwrap();
        let setup = Setup {
            root: folder.join("scoop"),
            config: folder.join("config.json"),
            powershell: PathBuf::new(),
            git: PathBuf::new(),
            scratch: folder.join("scratch"),
            private_host: None,
            env: Vec::new(),
        };
        let host = PrivateHost {
            url_prefix: "https://forge.example".into(),
            token_file: folder.join("token"),
        };
        (setup, host)
    }

    #[test]
    fn the_token_config_adds_one_host_and_is_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let (setup, host) = setup(temp.path());
        fs::write(
            &setup.config,
            r#"{"private_hosts":{"match":"x"},"proxy":"p"}"#,
        )
        .unwrap();
        let config = TokenConfig::create(&setup, &host).unwrap();
        let written = read(&config.folder.join("scoop/config.json")).unwrap();
        assert_eq!(written["proxy"], "p");
        assert_eq!(written["aria2-enabled"], false);
        assert_eq!(written["private_hosts"][0]["match"], "x");
        assert_eq!(
            written["private_hosts"][1],
            json!({"match": r"^https://forge\.example/", "headers": "Authorization=token fake-token"})
        );
        let folder = config.folder.clone();
        drop(config);
        assert!(!folder.exists());
        assert!(
            !fs::read_to_string(&setup.config)
                .unwrap()
                .contains("fake-token")
        );
    }

    #[test]
    fn a_token_that_could_leak_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (setup, mut host) = setup(temp.path());
        let fail = |setup: &Setup, host: &PrivateHost| {
            let error = TokenConfig::create(setup, host).err().unwrap();
            assert!(!setup.scratch.join("private-download").exists());
            format!("{error:#}")
        };
        fs::write(&host.token_file, "fake token\nsecond").unwrap();
        let message = fail(&setup, &host);
        assert!(message.contains("doesn't hold one token") && !message.contains("second"));
        host.url_prefix = "http://forge.example/".into();
        assert!(fail(&setup, &host).contains("https"));
        host.url_prefix = "https://forge.example/".into();
        fs::write(&host.token_file, "fake-token").unwrap();
        fs::create_dir_all(&setup.root).unwrap();
        fs::write(setup.root.join("config.json"), "{}").unwrap();
        assert!(fail(&setup, &host).contains("ignores"));
    }
}

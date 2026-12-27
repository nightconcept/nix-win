//! Scoop's `config.json`: kept from refreshing the buckets, and lent a token for one download. Both leave
//! something behind when nix-win is killed, which `recover` undoes.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{PrivateHost, Setup};
use crate::run::run_ok;
use crate::{Cmd, Runner};

type Config = Map<String, Value>;

const LAST_UPDATE: &str = "last_update";

/// What `scoop update` writes into a config that has no such setting.
const DEFAULTS: [(&str, &str); 2] = [
    ("scoop_repo", "https://github.com/ScoopInstaller/Scoop"),
    ("scoop_branch", "master"),
];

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

pub(super) fn read(path: &Path) -> Result<Config> {
    read_bytes(path)?.map_or_else(|| Ok(Config::new()), |bytes| parse(&bytes, path))
}

/// Replace the file whole, so that a crash can't leave half a config.
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let folder = path.parent().context("the config has no folder")?;
    let temp = temporary_path(path);
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(&temp, bytes))
        .and_then(|()| fs::rename(&temp, path))
        .with_context(|| format!("couldn't write {}", path.display()))
}

fn encode(config: &Config) -> Vec<u8> {
    serde_json::to_vec_pretty(config).expect("a JSON object encodes")
}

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

pub(super) fn recover(setup: &Setup) -> Result<()> {
    delete_token(setup)?;
    let path = &setup.config;
    let half_written = temporary_path(path);
    if half_written.exists() {
        delete_file(&half_written)?;
    }
    let Some(paused) = left_paused(path)? else {
        let backup = backup_path(path);
        // Scoop was updated by hand since then, or the run was killed before it changed the config.
        return match backup.exists() {
            true => delete_file(&backup),
            false => Ok(()),
        };
    };
    paused.restore(path)
}

/// What a killed run left Scoop's config as, when it is still so.
pub(super) fn left_paused(path: &Path) -> Result<Option<Paused>> {
    let backup = backup_path(path);
    let Some(bytes) = read_bytes(&backup)? else {
        return Ok(None);
    };
    // The parse error is dropped: it can quote the config, which may hold a token.
    let Ok(paused) = serde_json::from_slice::<Paused>(&bytes) else {
        bail!(
            "{} can't be read; compare it with {} and delete it",
            backup.display(),
            path.display()
        );
    };
    let is_paused = read(path)?.get(LAST_UPDATE) == Some(&paused.until.as_str().into());
    Ok(is_paused.then_some(paused))
}

fn temporary_path(config: &Path) -> PathBuf {
    config.with_extension("json.nix-win")
}

fn backup_path(config: &Path) -> PathBuf {
    config.with_extension("json.nix-win-backup")
}

fn delete_file(path: &Path) -> Result<()> {
    fs::remove_file(path).with_context(|| format!("couldn't delete {}", path.display()))
}

/// Scoop's config while Scoop believes it was just updated, so that no command refreshes the buckets.
/// What it was before is kept in a file beside it until `end`, for `recover` to find.
#[derive(Serialize, Deserialize)]
pub(super) struct Paused {
    until: String,
    before: Option<String>,
}

impl Paused {
    pub fn begin(path: &Path) -> Result<Self> {
        let before = read_bytes(path)?;
        let mut config = match &before {
            Some(bytes) => parse(bytes, path)?,
            None => Config::new(),
        };
        let before = before.map(String::from_utf8).transpose();
        let Ok(before) = before else {
            bail!("{} is not UTF-8", path.display());
        };
        // A day ahead: Scoop compares it with local time and ignores the zone, and a run can take hours.
        let until = timestamp(SystemTime::now() + Duration::from_secs(86_400));
        config.insert(LAST_UPDATE.into(), until.as_str().into());
        let this = Self { until, before };
        let backup = serde_json::to_vec(&this).expect("two strings encode");
        write(&backup_path(path), &backup)?;
        write(path, &encode(&config))?;
        Ok(this)
    }

    /// After an error, `recover` tries again in the next run.
    pub fn end(self, path: &Path) -> Result<()> {
        self.restore(path)
    }

    fn restore(&self, path: &Path) -> Result<()> {
        let before = match &self.before {
            Some(text) => parse(text.as_bytes(), path)?,
            None => Config::new(),
        };
        let mut now = match read_bytes(path)? {
            Some(bytes) => parse(&bytes, path)?,
            None => Config::new(),
        };
        now.shift_remove(LAST_UPDATE);
        for (name, default) in DEFAULTS {
            if !before.contains_key(name) && now.get(name).is_some_and(|value| value == default) {
                now.shift_remove(name);
            }
        }
        let mut others = before.clone();
        others.shift_remove(LAST_UPDATE);
        if now == others || now.is_empty() {
            match &self.before {
                Some(text) => write(path, text.as_bytes())?,
                None if path.exists() => delete_file(path)?,
                None => {}
            }
        } else {
            // Another setting was changed meanwhile, and that change is kept.
            if let Some(value) = before.get(LAST_UPDATE) {
                now.insert(LAST_UPDATE.into(), value.clone());
            }
            write(path, &encode(&now))?;
        }
        delete_file(&backup_path(path))
    }
}

fn token_folder(setup: &Setup) -> PathBuf {
    setup.scratch.join("private-download")
}

pub(super) fn delete_token(setup: &Setup) -> Result<()> {
    let folder = token_folder(setup);
    match fs::remove_dir_all(&folder) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error).with_context(|| {
            format!(
                "couldn't delete {}, which may hold a token; delete it",
                folder.display()
            )
        }),
        _ => Ok(()),
    }
}

fn make_private(runner: &dyn Runner, setup: &Setup, folder: &Path) -> Result<()> {
    fs::create_dir_all(folder).with_context(|| format!("couldn't create {}", folder.display()))?;
    let path = folder.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'Stop'
        $me = [Security.Principal.WindowsIdentity]::GetCurrent().User
        $acl = New-Object Security.AccessControl.DirectorySecurity
        $acl.SetAccessRuleProtection($true, $false)
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule(\
            $me, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow')))
        Set-Acl -LiteralPath '{path}' -AclObject $acl
        $now = Get-Acl -LiteralPath '{path}'
        $users = $now.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
        if (@($users | Where-Object IdentityReference -NE $me).Count) {{ throw 'others have access' }}"
    );
    let args = ["-NoProfile", "-NonInteractive", "-Command", &script];
    let cmd = Cmd::new(&setup.powershell).args(args);
    let what = format!("making {} private", folder.display());
    run_ok(runner, &cmd, &what).map(drop)
}

pub(super) struct TokenConfig<'a> {
    pub folder: PathBuf,
    pub tokens: Vec<String>,
    setup: &'a Setup,
}

fn read_token(host: &PrivateHost) -> Result<(String, String)> {
    let prefix = host.prefix();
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
    Ok((prefix, token))
}

impl<'a> TokenConfig<'a> {
    pub fn create(runner: &dyn Runner, setup: &'a Setup, private: &[&PrivateHost]) -> Result<Self> {
        if setup.root.join("config.json").exists() {
            bail!(
                "Scoop's config is in {}, where Scoop ignores the temporary one with the token; \
                 move it to ~/.config/scoop",
                setup.root.display()
            );
        }
        let private: Vec<_> = private
            .iter()
            .map(|host| read_token(host))
            .collect::<Result<_>>()?;
        let mut config = read(&setup.config)?;
        let mut hosts = match config.remove("private_hosts") {
            Some(Value::Array(hosts)) => hosts,
            Some(Value::Null) | None => Vec::new(),
            Some(one) => vec![one],
        };
        for (prefix, token) in &private {
            hosts.push(json!({
                "match": format!("^{}", escape_regex(prefix)),
                "headers": format!("Authorization=token {token}"),
            }));
        }
        config.insert("private_hosts".into(), hosts.into());
        // aria2 doesn't know private hosts.
        config.insert("aria2-enabled".into(), false.into());

        delete_token(setup)?;
        make_private(runner, setup, &setup.scratch)?;
        let this = Self {
            folder: token_folder(setup),
            tokens: private.into_iter().map(|(_, token)| token).collect(),
            setup,
        };
        write(&this.folder.join("scoop/config.json"), &encode(&config))?;
        Ok(this)
    }

    /// Delete the folder; an error here means the token is still on disk.
    pub fn delete(&self) -> Result<()> {
        delete_token(self.setup)
    }
}

impl Drop for TokenConfig<'_> {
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
    use crate::SystemRunner;
    use crate::testing::{Fake, exit, ok};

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
        let paused = Paused::begin(&path).unwrap();
        assert!(read(&path).unwrap().contains_key(LAST_UPDATE));
        paused.end(&path).unwrap();
        assert!(!path.exists());

        for original in [
            "{ \"last_update\":\"2020-01-01\",\r\n \"b\":1 }",
            "\u{feff}{\"b\":1}",
            "{}",
        ] {
            fs::write(&path, original).unwrap();
            let paused = Paused::begin(&path).unwrap();
            assert_ne!(read(&path).unwrap()[LAST_UPDATE], "2020-01-01");
            // As Scoop writes it when it changes a setting and changes it back.
            fs::write(&path, encode(&read(&path).unwrap())).unwrap();
            paused.end(&path).unwrap();
            assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
            assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_config_that_was_not_put_back_is_named_and_repaired_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let (setup, _) = setup(temp.path());
        let original = b"{\"last_update\":\"2020-01-01\"}";
        fs::write(&setup.config, original).unwrap();
        let paused = Paused::begin(&setup.config).unwrap();
        const READ_AND_WRITE_BUT_NOT_DELETE: u32 = 3;
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(READ_AND_WRITE_BUT_NOT_DELETE)
            .open(&setup.config)
            .unwrap();
        let error = format!("{:#}", paused.end(&setup.config).unwrap_err());
        assert!(
            error.contains(&setup.config.display().to_string()),
            "{error}"
        );
        drop(handle);
        assert_ne!(fs::read(&setup.config).unwrap(), original);
        assert!(left_paused(&setup.config).unwrap().is_some());
        recover(&setup).unwrap();
        assert!(left_paused(&setup.config).unwrap().is_none());
        assert_eq!(fs::read(&setup.config).unwrap(), original);
        assert!(!backup_path(&setup.config).exists());

        drop(Paused::begin(&setup.config).unwrap());
        fs::write(&setup.config, r#"{"last_update":"2026-01-01"}"#).unwrap();
        assert!(left_paused(&setup.config).unwrap().is_none());
        recover(&setup).unwrap();
        assert_eq!(read(&setup.config).unwrap()[LAST_UPDATE], "2026-01-01");
        assert!(!backup_path(&setup.config).exists());

        fs::write(backup_path(&setup.config), "{").unwrap();
        let error = recover(&setup).unwrap_err().to_string();
        assert!(error.contains("nix-win-backup"), "{error}");
    }

    #[test]
    fn the_scratch_folder_is_only_for_this_user_before_it_holds_a_token() {
        let temp = tempfile::tempdir().unwrap();
        let (setup, host) = setup(temp.path());
        fs::create_dir_all(&setup.scratch).unwrap();
        let icacls = |args: &[&str]| {
            let cmd = Cmd::new(Path::new("icacls.exe"))
                .args([setup.scratch.to_string_lossy()])
                .args(args.iter().copied());
            SystemRunner.run(&cmd).unwrap().text()
        };
        icacls(&["/grant", "*S-1-1-0:(OI)(CI)R"]);
        let entries = |text: &str| text.matches(":(").count();
        assert!(entries(&icacls(&[])) > 1);
        let config = TokenConfig::create(&SystemRunner, &setup, &[&host]).unwrap();
        assert_eq!(entries(&icacls(&[])), 1);
        assert!(config.folder.exists());
        drop(config);

        let refuses = Fake::new(|_| exit(1, "Exception: others have access"));
        assert!(TokenConfig::create(&refuses, &setup, &[&host]).is_err());
        assert!(!token_folder(&setup).exists());
    }

    #[test]
    fn a_setting_changed_meanwhile_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        fs::write(&path, r#"{"last_update":"2020-01-01"}"#).unwrap();
        let paused = Paused::begin(&path).unwrap();
        let mut config = read(&path).unwrap();
        config.insert("scoop_branch".into(), "develop".into());
        fs::write(&path, encode(&config)).unwrap();
        paused.end(&path).unwrap();
        let config = read(&path).unwrap();
        assert_eq!(config[LAST_UPDATE], "2020-01-01");
        assert_eq!(config["scoop_branch"], "develop");
    }

    #[test]
    fn the_defaults_scoop_writes_into_a_config_are_taken_out_again() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        for original in [
            None,
            Some("{ \"b\":1 }"),
            Some("{ \"scoop_branch\":\"master\" }"),
        ] {
            if let Some(text) = original {
                fs::write(&path, text).unwrap();
            }
            let paused = Paused::begin(&path).unwrap();
            let mut config = read(&path).unwrap();
            let repository = "https://github.com/ScoopInstaller/Scoop";
            config.insert("scoop_repo".into(), repository.into());
            config.insert("scoop_branch".into(), "master".into());
            fs::write(&path, encode(&config)).unwrap();
            paused.end(&path).unwrap();
            assert_eq!(fs::read_to_string(&path).ok().as_deref(), original);
        }
    }

    fn setup(folder: &Path) -> (Setup, PrivateHost) {
        fs::write(folder.join("token"), "fake-token\r\n").unwrap();
        let setup = Setup {
            root: folder.join("scoop"),
            global: folder.join("global"),
            config: folder.join("config.json"),
            cache: folder.join("cache"),
            powershell: "pwsh.exe".into(),
            git: PathBuf::new(),
            scratch: folder.join("scratch"),
            private_hosts: Vec::new(),
            env: Vec::new(),
        };
        let host = PrivateHost {
            url_prefix: "https://forge.example".into(),
            token_file: folder.join("token"),
        };
        (setup, host)
    }

    #[test]
    fn the_token_config_adds_its_hosts_and_is_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let (setup, host) = setup(temp.path());
        fs::write(
            &setup.config,
            r#"{"private_hosts":{"match":"x"},"proxy":"p"}"#,
        )
        .unwrap();
        let runner = Fake::new(|_| ok(""));
        let other = PrivateHost {
            url_prefix: "https://other.example/x/".into(),
            token_file: temp.path().join("token"),
        };
        let config = TokenConfig::create(&runner, &setup, &[&host, &other]).unwrap();
        let written = read(&config.folder.join("scoop/config.json")).unwrap();
        assert_eq!(written["proxy"], "p");
        assert_eq!(written["aria2-enabled"], false);
        assert_eq!(written["private_hosts"][0]["match"], "x");
        assert_eq!(
            written["private_hosts"][1],
            json!({"match": r"^https://forge\.example/", "headers": "Authorization=token fake-token"})
        );
        assert_eq!(
            written["private_hosts"][2]["match"],
            r"^https://other\.example/x/"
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
            let runner = Fake::new(|_| ok(""));
            let error = TokenConfig::create(&runner, setup, &[host]).err().unwrap();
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

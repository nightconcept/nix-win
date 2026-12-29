use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use nix_win_packages::scoop::{PrivateHost, Scoop, Setup};
use nix_win_packages::{Cmd, SystemRunner};
use serde_json::{Value, json};

pub const TOKEN: &str = "fake-token-7f3a91c2";

pub fn real_scoop() -> PathBuf {
    match std::env::var("SCOOP") {
        Ok(root) if !root.is_empty() => root.into(),
        _ => Path::new(&std::env::var("USERPROFILE").unwrap()).join("scoop"),
    }
}

fn real_core() -> Option<PathBuf> {
    let core = real_scoop().join("apps/scoop/current");
    core.join("bin/scoop.ps1").exists().then_some(core)
}

/// Names the sandbox's folder to the contained copy of this program.
const FOLDER: &str = "NIX_WIN_TEST_SANDBOX";

fn system32(program: &str) -> PathBuf {
    let windows = PathBuf::from(std::env::var("SystemRoot").unwrap());
    windows.join("System32").join(program)
}

/// Run one test of this program again, contained: Windows gives a program whose file has the low
/// integrity label a low token, which its children inherit and can't raise. Such a process can't write
/// anything with a higher label, as the user's Environment key, profile, Start menu and real Scoop have.
/// It is not confined to the sandbox: other places with the low label stay writable.
fn run_contained(test: &str) -> Result<(), String> {
    let fail = |what: &str, error: std::io::Error| format!("couldn't {what}: {error}");
    let temp = tempfile::Builder::new().prefix("nix-win-scoop-").tempdir();
    let temp = temp.map_err(|error| fail("create the sandbox", error))?;
    let labelled = Command::new(system32("icacls.exe"))
        .arg(temp.path())
        .args(["/setintegritylevel", "(OI)(CI)low"])
        .output()
        .map_err(|error| fail("label the sandbox", error))?;
    if !labelled.status.success() {
        return Err("couldn't label the sandbox".into());
    }
    let program = temp.path().join("contained.exe");
    let scratch = temp.path().join("temp");
    let output = std::env::current_exe()
        .and_then(|this| fs::copy(this, &program))
        .and_then(|_| fs::create_dir(&scratch))
        .and_then(|()| {
            Command::new(&program)
                .args(["--exact", test, "--nocapture", "--include-ignored"])
                .env(FOLDER, temp.path())
                .env("TEMP", &scratch)
                .env("TMP", &scratch)
                .output()
        })
        .map_err(|error| fail("start the contained test", error))?;
    let text = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&text);
    // A name that matches no test exits with 0 too.
    if !output.status.success() || !text.contains("1 passed") {
        return Err(format!("{}\n{text}", output.status));
    }
    // This removes Scoop's read-only links without following them.
    temp.close()
        .map_err(|error| fail("delete the sandbox", error))
}

/// Run `test` in a sandbox and a low integrity process, then check that the real PC is as it was. `test`
/// must be a closure of the calling test, whose name is read from its type.
pub fn isolated<Test: FnOnce(&Sandbox)>(test: Test) {
    let Some(core) = real_core() else {
        eprintln!("skipped: Scoop is not installed on this PC");
        return;
    };
    if let Some(folder) = contained_folder() {
        return test(&Sandbox::new(&core, folder));
    }
    let name = std::any::type_name::<Test>().split("::").nth(1).unwrap();
    let result = watched(real_pc, || run_contained(name));
    if let Err(error) = result {
        panic!("{error}");
    }
}

fn contained_folder() -> Option<PathBuf> {
    let folder = std::env::var_os(FOLDER)?;
    let groups = Command::new(system32("whoami.exe"))
        .arg("/groups")
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&groups.stdout).contains("S-1-16-4096"),
        "this process is not contained, so it runs nothing"
    );
    Some(folder.into())
}

/// Whether this process may add files to `folder`. Only opens it.
pub fn can_write(folder: &Path) -> bool {
    const FILE_ADD_FILE: u32 = 2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let opened = fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder);
    match opened {
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::PermissionDenied => false,
        Err(error) => panic!("{}: {error}", folder.display()),
    }
}

pub type State = BTreeMap<String, String>;

pub fn start_menu() -> PathBuf {
    PathBuf::from(std::env::var("APPDATA").unwrap()).join("Microsoft/Windows/Start Menu")
}

/// What a run must leave as it found it.
fn real_pc() -> Result<State, String> {
    let mut state = State::new();
    let query = Command::new("reg")
        .args(["query", r"HKCU\Environment"])
        .output()
        .unwrap();
    if !query.status.success() {
        return Err("couldn't read the user's variables".into());
    }
    for line in String::from_utf8_lossy(&query.stdout).lines() {
        let line = line.trim();
        let name = line.split("    ").next().unwrap_or_default();
        state.insert(format!("variable {name}"), line.to_string());
    }
    list(&start_menu(), 9, &mut state)?;
    for folder in ["shims", "apps", "buckets", "persist"] {
        list(&real_scoop().join(folder), 1, &mut state)?;
    }
    let home = PathBuf::from(std::env::var("USERPROFILE").unwrap());
    for file in [
        home.join(".config/scoop/config.json"),
        real_scoop().join("config.json"),
    ] {
        let hash = match fs::read(&file) {
            Ok(bytes) => sha256(&bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("couldn't read {}: {error}", file.display())),
        };
        state.insert(file.display().to_string(), hash);
    }
    Ok(state)
}

/// Call `run` and fail if what `look` sees changed, however `run` ended. Only the names of what changed
/// are given; the values may be private.
pub fn watched(
    look: impl Fn() -> Result<State, String>,
    run: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let before = look()?;
    let result = run();
    let ended = || {
        let error = result.as_ref().err().map(String::as_str);
        error.unwrap_or("the test itself passed")
    };
    let after = look().map_err(|error| format!("{error}\n{}", ended()))?;
    let names = before.keys().chain(after.keys());
    let mut changed: Vec<_> = names
        .filter(|name| before.get(*name) != after.get(*name))
        .collect();
    changed.sort();
    changed.dedup();
    if changed.is_empty() {
        return result;
    }
    Err(format!("the real PC changed: {changed:#?}\n{}", ended()))
}

/// A folder that isn't there is an empty one; one that can't be listed is an error.
pub fn list(folder: &Path, depth: usize, state: &mut State) -> Result<(), String> {
    let fail = |error: std::io::Error| format!("couldn't list {}: {error}", folder.display());
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries.map_err(fail)?,
    };
    for entry in entries {
        let entry = entry.map_err(fail)?;
        let path = entry.path();
        let meta = entry.metadata().map_err(fail)?;
        let value = if meta.is_file() {
            format!("{} {:?}", meta.len(), meta.modified().unwrap())
        } else {
            String::new()
        };
        state.insert(path.display().to_string(), value);
        if depth > 1 && meta.is_dir() {
            list(&path, depth - 1, state)?;
        }
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> String {
    let file = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    fs::write(&file, bytes).unwrap();
    let output = Command::new("certutil")
        .arg("-hashfile")
        .arg(&file)
        .arg("SHA256")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let hash = text.lines().map(|line| line.replace(' ', ""));
    let mut hash = hash.filter(|line| line.len() == 64);
    hash.next().expect("certutil prints the hash")
}

type Files = Arc<Mutex<BTreeMap<String, bool>>>;

struct Server {
    address: SocketAddr,
    files: Files,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn start(program: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let files = Files::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (offered, stopping) = (files.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                // A client that hangs up is its own test's failure, not the server's.
                let _ = answer(stream.unwrap(), &offered, &program);
            }
        });
        Self {
            address,
            files,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.address);
        let _ = self.thread.take().unwrap().join();
    }
}

fn answer(mut stream: TcpStream, files: &Files, program: &[u8]) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().unwrap_or(Ok(String::new()))?;
    let mut allowed = false;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        allowed |= line == format!("Authorization: token {TOKEN}");
    }
    let name = request.split(' ').nth(1).unwrap_or_default();
    let name = name.trim_start_matches('/');
    let offered = files.lock().unwrap().get(name) == Some(&true);
    let (status, body) = if name.starts_with("secret") && !allowed {
        ("401 Unauthorized", &[][..])
    } else if offered {
        ("200 OK", program)
    } else {
        ("404 Not Found", &[][..])
    };
    let length = body.len();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    )?;
    stream.write_all(body)
}

#[derive(Clone, Copy)]
pub struct Manifest<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub depends: Option<&'a str>,
    /// The install script that fails.
    pub fails: Option<&'a str>,
}

impl<'a> Manifest<'a> {
    pub fn new(name: &'a str, version: &'a str) -> Self {
        Self {
            name,
            version,
            depends: None,
            fails: None,
        }
    }
}

pub struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Serves the repositories in the sandbox. Git reads a `file://` address through its own `sh`, which
/// doesn't start in a contained process while any other Git Bash runs.
struct GitDaemon {
    port: u16,
    _process: Running,
}

impl GitDaemon {
    fn start(folder: &Path) -> Self {
        let exec_path = Command::new("git").arg("--exec-path").output().unwrap();
        let exec_path = String::from_utf8(exec_path.stdout).unwrap();
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let base = folder.to_string_lossy().replace('\\', "/");
        let process = Command::new(Path::new(exec_path.trim()).join("git-daemon.exe"))
            .args(["--listen=127.0.0.1", "--export-all"])
            .args([format!("--port={port}"), format!("--base-path={base}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let this = Self {
            port,
            _process: Running(process),
        };
        let answers = || TcpStream::connect(("127.0.0.1", port)).is_ok();
        let started = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            answers()
        });
        assert!(started, "git daemon doesn't answer");
        this
    }
}

pub struct Sandbox {
    server: Server,
    repositories: GitDaemon,
    hash: String,
    folder: PathBuf,
}

/// Scoop writes the user's Path through the registry and shortcuts through a known folder; neither
/// follows an environment variable, so the copy gets its own versions of those functions.
const SYSTEM: &str = r#"
function Read-TestEnv { if (Test-Path $env:SCOOP_TEST_ENV) { Get-Content $env:SCOOP_TEST_ENV -Raw | ConvertFrom-Json -AsHashtable } else { @{} } }
function Get-EnvVar { param([string]$Name, [switch]$Global) (Read-TestEnv)["$Global $Name"] }
function Set-EnvVar {
    param([string]$Name, [string]$Value, [switch]$Global)
    $all = Read-TestEnv
    if ($Value) { $all["$Global $Name"] = $Value } else { $all.Remove("$Global $Name") }
    ConvertTo-Json $all | Set-Content $env:SCOOP_TEST_ENV
}
function Publish-EnvVar {}
"#;
const SHORTCUTS: &str = r#"
function shortcut_folder($global) { (New-Item -ItemType Directory -Force (Join-Path $env:SCOOP_TEST_STARTMENU 'Scoop Apps')).FullName }
"#;

fn copy_tree(from: &Path, to: &Path) {
    if from.is_dir() {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            copy_tree(&entry.path(), &to.join(entry.file_name()));
        }
    } else {
        fs::copy(from, to).unwrap();
    }
}

fn append(file: &Path, functions: &[&str], text: &str) {
    let old = fs::read_to_string(file).unwrap();
    for name in functions {
        assert!(
            old.contains(&format!("function {name}")),
            "Scoop has no {name} to replace"
        );
    }
    fs::write(file, old + text).unwrap();
}

impl Sandbox {
    pub fn new(real_core: &Path, folder: PathBuf) -> Self {
        let program = fs::read(system32("PING.EXE")).unwrap();
        let this = Self {
            hash: sha256(&program),
            server: Server::start(program),
            repositories: GitDaemon::start(&folder),
            folder,
        };
        let core = this.path("core");
        for item in [
            "bin",
            "lib",
            "libexec",
            "supporting",
            "buckets.json",
            "schema.json",
        ] {
            fs::create_dir_all(&core).unwrap();
            copy_tree(&real_core.join(item), &core.join(item));
        }
        let system = ["Get-EnvVar", "Set-EnvVar", "Publish-EnvVar"];
        append(&core.join("lib/system.ps1"), &system, SYSTEM);
        append(
            &core.join("lib/shortcuts.ps1"),
            &["shortcut_folder"],
            SHORTCUTS,
        );
        // Scoop updates itself from here, so an update brings the same replaced functions.
        this.git(&core, &["init", "-q", "-b", "master"]);
        this.commit_in("core", "the copy");
        let apps = this.root().join("apps/scoop");
        fs::create_dir_all(&apps).unwrap();
        this.git(&apps, &["clone", "-q", &this.url("core"), "current"]);
        fs::create_dir_all(this.root().join("buckets")).unwrap();
        fs::create_dir_all(this.root().join("shims")).unwrap();
        fs::create_dir_all(this.path("config/scoop")).unwrap();
        // Long out of date, so that any command that may refresh the buckets will.
        let config = json!({
            "last_update": "2020-01-01T00:00:00",
            "aria2-enabled": false,
            "scoop_repo": this.url("core"),
            "scoop_branch": "master",
        });
        fs::write(this.path("config/scoop/config.json"), config.to_string()).unwrap();
        fs::write(this.path("token"), format!("{TOKEN}\n")).unwrap();
        for name in ["upstream", "other"] {
            let folder = this.path(name);
            fs::create_dir_all(folder.join("bucket")).unwrap();
            this.git(&folder, &["init", "-q", "-b", "main"]);
        }
        this
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    pub fn root(&self) -> PathBuf {
        self.path("scoop")
    }

    fn setup(&self) -> Setup {
        let text = |name: &str| self.path(name).to_string_lossy().into_owned();
        Setup {
            root: self.root(),
            global: self.path("global"),
            config: self.path("config/scoop/config.json"),
            cache: self.path("cache"),
            powershell: "pwsh.exe".into(),
            git: "git.exe".into(),
            scratch: self.path("scratch"),
            private_hosts: vec![PrivateHost {
                url_prefix: format!("http://{}/secret", self.server.address),
                token_file: self.path("token"),
            }],
            env: [
                ("SCOOP_GLOBAL", "global"),
                ("XDG_CONFIG_HOME", "config"),
                ("SCOOP_TEST_ENV", "userenv.json"),
                ("SCOOP_TEST_STARTMENU", "startmenu"),
            ]
            .map(|(name, path)| (name.to_string(), text(path)))
            .to_vec(),
        }
    }

    pub fn scoop(&self) -> Scoop<'static> {
        Scoop {
            runner: &SystemRunner,
            setup: self.setup(),
        }
    }

    pub fn command(&self, args: &[&str]) -> Cmd {
        let setup = self.setup();
        let script = setup.root.join("apps/scoop/current/bin/scoop.ps1");
        let cmd = Cmd::new(&setup.powershell)
            .args(["-NoProfile", "-File", &script.to_string_lossy()])
            .args(args.iter().copied());
        let env = self.env().into_iter();
        env.fold(cmd, |cmd, (name, value)| cmd.env(&name, value))
    }

    /// What leads a program to this Scoop.
    pub fn env(&self) -> Vec<(String, String)> {
        let setup = self.setup();
        let mut env = setup.env;
        for (name, path) in [("SCOOP", setup.root), ("SCOOP_CACHE", setup.cache)] {
            env.push((name.into(), path.to_string_lossy().into_owned()));
        }
        env
    }

    pub fn git(&self, folder: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "git {args:?}: {error}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write_manifest(&self, repository: &str, manifest: &Manifest) {
        let Manifest {
            name,
            version,
            depends,
            fails,
        } = manifest;
        let file = format!("{name}-{version}.exe");
        let mut json = json!({
            "version": version,
            "url": format!("http://{}/{}{file}#/{name}.exe", self.server.address,
                if *name == "secret" { "secret/" } else { "" }),
            "hash": self.hash,
            "bin": [format!("{name}.exe"), "tool.cmd"],
            "pre_install": "Set-Content \"$dir\\tool.cmd\" '@exit /b 0'",
            "shortcuts": [[format!("{name}.exe"), name]],
            "env_set": {"NIX_WIN_TEST": "$dir"},
            "env_add_path": ".",
            "persist": "data",
        });
        if *name != "tool" {
            json["bin"] = Value::String(format!("{name}.exe"));
        }
        if let Some(script) = fails {
            json[*script] = "throw 'this version is broken'".into();
        }
        if let Some(depends) = depends {
            json["depends"] = Value::String(depends.to_string());
        }
        let path = self.path(repository).join(format!("bucket/{name}.json"));
        fs::write(path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
        self.offer(&file);
    }

    pub fn publish(&self, manifest: &Manifest) {
        self.write_manifest("upstream", manifest);
    }

    fn served_name(file: &str) -> String {
        let secret = file.starts_with("secret-");
        format!("{}{file}", if secret { "secret/" } else { "" })
    }

    pub fn offer(&self, file: &str) {
        let mut files = self.server.files.lock().unwrap();
        files.insert(Self::served_name(file), true);
    }

    pub fn withdraw(&self, file: &str) {
        let mut files = self.server.files.lock().unwrap();
        files.insert(Self::served_name(file), false);
    }

    pub fn commit(&self, message: &str) -> String {
        self.commit_in("upstream", message)
    }

    fn commit_in(&self, repository: &str, message: &str) -> String {
        let folder = self.path(repository);
        self.git(&folder, &["add", "-f", "."]);
        self.git(&folder, &["commit", "-q", "-m", message]);
        self.git(&folder, &["rev-parse", "HEAD"])
    }

    fn url(&self, repository: &str) -> String {
        format!("git://127.0.0.1:{}/{repository}", self.repositories.port)
    }

    pub fn bucket_url(&self) -> String {
        self.url("upstream")
    }

    pub fn other_url(&self) -> String {
        self.url("other")
    }

    pub fn add_other_bucket(&self, app: &str) {
        self.write_manifest("other", &Manifest::new(app, "1.0"));
        self.commit_in("other", "one");
        let buckets = self.root().join("buckets");
        self.git(&buckets, &["clone", "-q", &self.other_url(), "other"]);
    }

    pub fn publish_core(&self, name: &str) {
        fs::write(self.path("core").join(name), "").unwrap();
        self.commit_in("core", name);
    }

    /// Whether the installed Scoop still has the functions that keep it off the user's settings.
    pub fn has_replaced_functions(&self) -> bool {
        let lib = self.root().join("apps/scoop/current/lib");
        let has =
            |file: &str, mark: &str| fs::read_to_string(lib.join(file)).unwrap().contains(mark);
        has("system.ps1", "SCOOP_TEST_ENV") && has("shortcuts.ps1", "SCOOP_TEST_STARTMENU")
    }

    fn record(&self, app: &str, file: &str) -> Option<Value> {
        let path = self
            .root()
            .join("apps")
            .join(app)
            .join("current")
            .join(file);
        serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
    }

    pub fn version(&self, app: &str) -> Option<String> {
        let manifest = self.record(app, "scoop-manifest.json")?;
        Some(manifest["version"].as_str()?.to_string())
    }

    pub fn source(&self, app: &str) -> Option<String> {
        let info = self.record(app, "scoop-install.json")?;
        Some(info["bucket"].as_str()?.to_string())
    }

    pub fn start(&self, app: &str) -> Running {
        let folder = self.root().join("apps").join(app).join("current");
        let program = folder.join(format!("{app}.exe"));
        let child = Command::new(program)
            .args(["-n", "600", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        Running(child)
    }
}

//! The one step that runs as administrator.
//!
//! [`run`] writes the operations to a plan file and starts this program again as administrator,
//! once. That process, in [`serve`], trusts only its command line, which no other process can
//! change:
//!
//! 1. It makes a folder that only administrators can write, below Program Files, and copies the
//!    plan there. The copy has to have the SHA-256 of the command line.
//! 2. It reads the copy. One operation it doesn't know, or one that `guard` refuses, refuses the
//!    whole plan before anything has changed.
//! 3. It refuses a plan that writes the user's own registry when it runs as someone else.
//! 4. It runs each operation, goes on after one that fails, and writes each result at once to a
//!    file in that folder. The program that started it takes only a file that an administrator made.

mod guard;
mod store;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, w};

use crate::Pc;
use crate::registry::Hive;
use crate::setting::{Outcome, Setting};
use crate::tools::system32;
use crate::win::{Com, Handle, is_elevated, own_sid};
use store::Store;

pub use guard::check;

const VERSION: u32 = 1;
const LARGEST_PLAN: u64 = 64 << 20;

/// Something for the administrator process to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "camelCase", deny_unknown_fields)]
pub enum Operation {
    Apply {
        setting: Setting,
    },
    /// Put back the state that `read` gave before the setting was first applied, if the PC still
    /// has the one it gave after the last time.
    Undo {
        setting: Setting,
        original: Value,
        applied: Value,
    },
}

impl Operation {
    pub fn setting(&self) -> &Setting {
        match self {
            Self::Apply { setting } | Self::Undo { setting, .. } => setting,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u32,
    operations: Vec<Operation>,
}

/// How one operation ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "camelCase", deny_unknown_fields)]
pub enum OperationResult {
    Done {
        outcome: Outcome,
        after: After,
    },
    /// It may have changed a part before it failed, which `after` then shows.
    Failed {
        error: String,
        after: After,
    },
    /// The administrator process ended before it reported on this one. It may have begun it, so
    /// read the setting again.
    Unknown,
}

/// The state after an operation, to record as the applied one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum After {
    State(Value),
    /// It couldn't be read, for this reason.
    Unreadable(String),
}

impl After {
    fn read(setting: &Setting, pc: &Pc) -> Self {
        match setting.read(pc) {
            Ok(state) => Self::State(state),
            Err(error) => Self::Unreadable(format!("{error:#}")),
        }
    }
}

/// How the elevated step ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Elevated {
    /// One result for each operation, in their order. Some may have failed.
    Ran(Vec<OperationResult>),
    /// The user said no to the prompt. Nothing changed.
    Declined,
}

/// A line of the result file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "camelCase", deny_unknown_fields)]
enum Line {
    /// The plan was refused, and nothing changed.
    Refused { reason: String },
    /// The plan with this SHA-256 was accepted.
    Accepted { sha256: String },
    Operation {
        index: usize,
        result: OperationResult,
    },
}

/// Starts the administrator process and waits for it.
trait Launcher {
    /// The exit code, or `None` when the user declined.
    fn launch(&self, args: &[String]) -> Result<Option<u32>>;
}

/// Run operations as administrator, with at most one prompt. There is none when the PC already is
/// as the operations want it.
///
/// `arguments` make this program call [`serve`] with the arguments that follow them:
/// `win-rebuild elevated-step ...` for `["elevated-step"]`.
pub fn run(pc: &Pc, operations: Vec<Operation>, arguments: &[&str]) -> Result<Elevated> {
    let launcher = SelfAsAdministrator {
        program: std::env::current_exe().context("find this program")?,
        arguments: arguments.iter().map(|a| a.to_string()).collect(),
    };
    run_with(pc, operations, &launcher, &Store::of_administrators()?)
}

/// The result of an operation for which nothing has to change. It is worked out from one read:
/// applying or undoing here would write without administrator rights if the PC changed since.
fn settled(pc: &Pc, operation: &Operation) -> Option<OperationResult> {
    let live = operation.setting().read(pc).ok()?;
    let outcome = match operation {
        Operation::Apply { setting } => setting.nothing_to_apply(&live).ok()??,
        Operation::Undo {
            setting,
            original,
            applied,
        } => {
            let undo = setting.plan_undo(&live, original, applied).ok()?;
            setting.nothing_to_undo(&undo)?
        }
    };
    Some(OperationResult::Done {
        outcome,
        after: After::State(live),
    })
}

fn run_with(
    pc: &Pc,
    operations: Vec<Operation>,
    launcher: &dyn Launcher,
    store: &Store,
) -> Result<Elevated> {
    for operation in &operations {
        check(operation)?;
    }
    let mut results: Vec<Option<OperationResult>> = operations
        .iter()
        .map(|operation| settled(pc, operation))
        .collect();
    let operations: Vec<Operation> = operations
        .into_iter()
        .zip(&results)
        .filter_map(|(operation, settled)| settled.is_none().then_some(operation))
        .collect();
    if !operations.is_empty() {
        let count = operations.len();
        let bytes = serde_json::to_vec(&Plan {
            version: VERSION,
            operations,
        })?;
        let folder = tempfile::Builder::new().prefix("nix-win-plan-").tempdir()?;
        let plan = folder.path().join("plan.json");
        std::fs::write(&plan, &bytes)?;
        let job = Job {
            plan,
            sha256: sha256(&bytes),
            run: store::new_run_name()?,
            user: pc.user_sid.clone(),
        };
        let Some(code) = launcher.launch(&job.to_args())? else {
            return Ok(Elevated::Declined);
        };
        let text = store.read_results(&job.run, &job.user).with_context(|| {
            format!("the administrator process (exit code {code}) left no result to trust")
        })?;
        let mut ran = parse_results(&text, &job.sha256, count)?.into_iter();
        for result in results.iter_mut().filter(|result| result.is_none()) {
            *result = ran.next();
        }
    }
    Ok(Elevated::Ran(results.into_iter().flatten().collect()))
}

fn parse_results(text: &str, sha256: &str, count: usize) -> Result<Vec<OperationResult>> {
    let mut results = vec![OperationResult::Unknown; count];
    // A process that is ended while it writes leaves half a line.
    let mut lines = text
        .lines()
        .map_while(|line| serde_json::from_str::<Line>(line).ok());
    match lines.next() {
        Some(Line::Accepted { sha256: found }) if found == sha256 => {}
        Some(Line::Refused { reason }) => {
            bail!("the administrator process refused the plan: {reason}")
        }
        _ => bail!("the administrator process gave no result for this plan"),
    }
    for line in lines {
        if let Line::Operation { index, result } = line
            && let Some(slot) = results.get_mut(index)
        {
            *slot = result;
        }
    }
    Ok(results)
}

fn sha256(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What the administrator process is told on its command line.
#[derive(Debug, Clone, PartialEq)]
struct Job {
    plan: PathBuf,
    sha256: String,
    /// The name of the folder for this run.
    run: String,
    /// The SID of the user who started it.
    user: String,
}

impl Job {
    fn to_args(&self) -> Vec<String> {
        [
            ("--plan", self.plan.display().to_string()),
            ("--sha256", self.sha256.clone()),
            ("--run", self.run.clone()),
            ("--user", self.user.clone()),
        ]
        .into_iter()
        .flat_map(|(name, value)| [name.to_string(), value])
        .collect()
    }

    fn parse(args: &[String]) -> Result<Self> {
        let [n1, plan, n2, sha256, n3, run, n4, user] = args else {
            bail!("wrong arguments for the elevated step");
        };
        if [n1, n2, n3, n4] != ["--plan", "--sha256", "--run", "--user"] {
            bail!("wrong arguments for the elevated step");
        }
        let hex = |text: &str, length| {
            text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit())
        };
        let sid = user
            .strip_prefix("S-1-")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
        if !hex(sha256, 64) || !hex(run, 32) || !sid {
            bail!("wrong arguments for the elevated step");
        }
        Ok(Self {
            plan: plan.into(),
            sha256: sha256.to_lowercase(),
            run: run.clone(),
            user: user.clone(),
        })
    }
}

/// The administrator process: carries out the plan its arguments name and gives its exit code.
pub fn serve(args: &[String]) -> i32 {
    // SAFETY: it only makes later loads look in System32 and not beside this program.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    let served = (|| {
        let job = Job::parse(args)?;
        if !is_elevated()? {
            bail!("the elevated step was started without administrator rights");
        }
        let store = Store::of_administrators()?;
        serve_with(&job, &store, &own_sid()?, |folder| {
            Pc::administrator(&job.user, folder)
        })
    })();
    match served {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            eprintln!("{error:#}");
            2
        }
    }
}

/// Gives whether every operation worked.
fn serve_with(
    job: &Job,
    store: &Store,
    me: &str,
    pc: impl FnOnce(&Path) -> Result<Pc>,
) -> Result<bool> {
    let run = store.create_run(&job.run)?;
    let mut results = run.create_results(&job.user)?;
    let mut report = |line: Line| -> Result<()> {
        writeln!(results, "{}", serde_json::to_string(&line)?)?;
        Ok(results.sync_data()?)
    };
    let accepted = (|| {
        let plan = accept(job, &run, me)?;
        Ok((plan, pc(run.folder())?))
    })();
    let (plan, pc) = match accepted {
        Ok(accepted) => accepted,
        Err(error) => {
            let error: anyhow::Error = error;
            report(Line::Refused {
                reason: format!("{error:#}"),
            })?;
            return Ok(false);
        }
    };
    report(Line::Accepted {
        sha256: job.sha256.clone(),
    })?;
    let (mut all_worked, mut environment_changed) = (true, false);
    for (index, operation) in plan.operations.iter().enumerate() {
        let (setting, done) = match operation {
            Operation::Apply { setting } => (setting, setting.apply(&pc)),
            Operation::Undo {
                setting,
                original,
                applied,
            } => (setting, setting.undo(&pc, original, applied)),
        };
        let after = After::read(setting, &pc);
        let result = match done {
            Ok(outcome) => {
                environment_changed |= outcome.environment_changed;
                OperationResult::Done { outcome, after }
            }
            Err(error) => {
                all_worked = false;
                OperationResult::Failed {
                    error: format!("{error:#}"),
                    after,
                }
            }
        };
        report(Line::Operation { index, result })?;
    }
    if environment_changed {
        pc.announcer.environment_changed();
    }
    Ok(all_worked)
}

/// Whether an operation writes the registry of the user the process runs as. A script may.
fn writes_own_user(operation: &Operation) -> bool {
    match operation.setting() {
        Setting::Registry(value) => value.key.hive == Hive::CurrentUser,
        Setting::ActivationScript(_) => true,
        _ => false,
    }
}

fn accept(job: &Job, run: &store::Run, me: &str) -> Result<Plan> {
    let mut bytes = Vec::new();
    std::fs::File::open(&job.plan)
        .context("open the plan")?
        .take(LARGEST_PLAN)
        .read_to_end(&mut bytes)
        .context("read the plan")?;
    let copy = run.keep_plan(&bytes)?;
    if sha256(&copy) != job.sha256 {
        bail!("the plan was changed on its way here");
    }
    let plan: Plan = serde_json::from_slice(&copy).context("read the plan")?;
    if plan.version != VERSION {
        bail!("the plan has version {}, not {VERSION}", plan.version);
    }
    for operation in &plan.operations {
        check(operation)?;
    }
    if job.user != me && plan.operations.iter().any(writes_own_user) {
        bail!(
            "it changes the registry of the user, but the administrator who agreed is another one; \
             run this as a user who is an administrator"
        );
    }
    Ok(plan)
}

struct SelfAsAdministrator {
    program: PathBuf,
    arguments: Vec<String>,
}

fn command_line(args: impl Iterator<Item = String>) -> Result<String> {
    let mut quoted = Vec::new();
    for arg in args {
        // Neither a path nor the other arguments can hold these.
        if arg.contains('"') || arg.ends_with('\\') {
            bail!("can't pass {arg:?} to the elevated step");
        }
        quoted.push(format!("\"{arg}\""));
    }
    Ok(quoted.join(" "))
}

impl Launcher for SelfAsAdministrator {
    fn launch(&self, args: &[String]) -> Result<Option<u32>> {
        if cfg!(test) {
            bail!("a unit test never starts an administrator process");
        }
        let _com = Com::start()?;
        let program = HSTRING::from(self.program.as_path());
        let line = command_line(self.arguments.iter().chain(args).cloned())?;
        let line = HSTRING::from(line);
        let folder = HSTRING::from(system32()?.as_path());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(program.as_ptr()),
            lpParameters: PCWSTR(line.as_ptr()),
            lpDirectory: PCWSTR(folder.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: the strings outlive the call, and the process handle is closed once.
        unsafe {
            match ShellExecuteExW(&mut info) {
                Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
                started => started.context("start the elevated step")?,
            }
            let process = Handle(info.hProcess);
            if WaitForSingleObject(process.0, INFINITE) != WAIT_OBJECT_0 {
                bail!("lost sight of the elevated step");
            }
            let mut code = 0;
            GetExitCodeProcess(process.0, &mut code)?;
            Ok(Some(code))
        }
    }
}

#[cfg(test)]
mod tests;

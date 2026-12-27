//! The one step that runs as administrator.
//!
//! [`run`] writes the operations to a plan file and starts this program again as administrator,
//! once. That process, in [`serve`], trusts only its command line, which no other process can
//! change:
//!
//! 1. It makes a folder that only administrators can write, below Program Files, and copies the
//!    plan there. The copy has to have the SHA-256 of the command line.
//! 2. It reads the copy. One operation it doesn't know, one that `guard` refuses, or one that this
//!    PC is known to refuse, refuses the whole plan before anything has changed.
//! 3. It refuses a plan that writes the user's own registry when it runs as someone else.
//! 4. It runs each operation, goes on after one that fails, and writes each result at once to a
//!    file in that folder. The program that started it takes only a file that an administrator made.
//!
//! It holds a lock from before step 1 to its end, and stops before the next operation once the
//! [`Turn`] of the program that started it is over. A program that takes the turn after that calls
//! [`wait_for_earlier`] before it reads what it knows about the PC. The order of the two on each side
//! makes this safe: here the lock and then the turn, there the turn and then the lock.

mod guard;
#[cfg(any(test, feature = "testing"))]
pub mod outlived;
mod store;
mod turn;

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
use crate::record::Record;
use crate::registry::Hive;
use crate::setting::{Outcome, Setting};
use crate::tools::system32;
use crate::win::{Com, Handle, is_elevated, own_sid};
use store::Store;

pub use guard::check;
pub use turn::{Turn, is_taken};

const VERSION: u32 = 1;
const LARGEST_PLAN: u64 = 64 << 20;

const WAITING: &str = "The administrator's step of a win-rebuild that was ended is still at work. \
    Waiting until it is done with the change or script that it is at; it begins no other. If that \
    never ends, end win-rebuild.exe on the Details page of Task Manager";

/// Something for the administrator process to do, with the record of the setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "camelCase", deny_unknown_fields)]
pub enum Operation {
    Apply {
        setting: Setting,
        record: Record,
        /// What `read` gave when the user was told of the change. What someone else wrote since
        /// then isn't replaced.
        found: Value,
    },
    Undo {
        setting: Setting,
        record: Record,
    },
}

impl Operation {
    pub fn setting(&self) -> &Setting {
        match self {
            Self::Apply { setting, .. } | Self::Undo { setting, .. } => setting,
        }
    }

    pub fn record(&self) -> &Record {
        match self {
            Self::Apply { record, .. } | Self::Undo { record, .. } => record,
        }
    }

    fn carry_out(&self, pc: &Pc) -> OperationResult {
        let mut record = self.record().clone();
        let done = match self {
            Self::Apply { setting, found, .. } => setting.apply_since(pc, &mut record, found),
            Self::Undo { setting, .. } => setting.undo(pc, &mut record),
        };
        match done {
            Ok(outcome) => OperationResult::Done { outcome, record },
            Err(error) => OperationResult::Failed {
                error: format!("{error:#}"),
                record,
            },
        }
    }

    // What `guard` can't tell without looking at the PC.
    fn check_on(&self, pc: &Pc) -> Result<()> {
        match self {
            Self::Apply { setting, .. } => setting.check_write(pc),
            Self::Undo { setting, record } => setting.check_put_back(pc, record),
        }
        .with_context(|| format!("{} can't be done on this PC", self.setting().target()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u32,
    operations: Vec<Operation>,
}

/// How one operation ended, with the record to save.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "camelCase", deny_unknown_fields)]
pub enum OperationResult {
    Done {
        outcome: Outcome,
        record: Record,
    },
    /// It may have changed a part before it failed, which the record then tells.
    Failed {
        error: String,
        record: Record,
    },
    /// The administrator process ended before it reported on this one. It may have begun it. Keep
    /// the record that the operation had: it copes with that.
    Unknown,
}

/// How the elevated step ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Elevated {
    /// One result for each operation, in their order. Some may have failed.
    Ran(Vec<OperationResult>),
    /// The user said no to the prompt. Nothing changed. Save these records, one for each operation.
    Declined(Vec<Record>),
    /// One of the operations isn't allowed, so none was done. Save these records likewise.
    Refused {
        reason: String,
        records: Vec<Record>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "line", rename_all = "camelCase", deny_unknown_fields)]
enum Line {
    Refused {
        reason: String,
    },
    Accepted {
        sha256: String,
    },
    Operation {
        index: usize,
        result: Box<OperationResult>,
    },
}

trait Launcher {
    fn launch(&self, args: &[String]) -> Result<Option<u32>>;
}

/// Run operations as administrator, with at most one prompt. There is none when the PC already is
/// as the operations want it.
///
/// `arguments` make this program call [`serve`] with the arguments that follow them:
/// `win-rebuild elevated-step ...` for `["elevated-step"]`.
///
/// After an error it isn't known what was done. Keep the records that the operations had.
pub fn run(
    pc: &Pc,
    operations: Vec<Operation>,
    turn: &Turn,
    arguments: &[&str],
) -> Result<Elevated> {
    let launcher = SelfAsAdministrator {
        program: std::env::current_exe().context("find this program")?,
        arguments: arguments.iter().map(|a| a.to_string()).collect(),
    };
    run_with(
        pc,
        operations,
        turn,
        &launcher,
        &Store::of_administrators()?,
    )
}

/// Wait until no administrator process that an earlier [`run`] of the user left behind can write any
/// more, and say so. Call it with the turn and before reading what the last run saved.
pub fn wait_for_earlier(user_sid: &str, say: &dyn Fn(&str)) -> Result<()> {
    Store::of_administrators()?.writer_is_at_work(user_sid, Some(say))?;
    Ok(())
}

/// Whether an administrator process may be writing for the user now.
pub fn is_at_work(user_sid: &str) -> Result<bool> {
    Store::of_administrators()?.writer_is_at_work(user_sid, None)
}

struct Nobody;

impl Launcher for Nobody {
    fn launch(&self, _: &[String]) -> Result<Option<u32>> {
        Ok(None)
    }
}

/// What [`run`] does when the user says no, without asking.
pub fn decline(pc: &Pc, operations: Vec<Operation>, turn: &Turn) -> Result<Elevated> {
    run_with(pc, operations, turn, &Nobody, &Store::of_administrators()?)
}

/// How the administrator's step of [`pretend`] goes.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pretend {
    Agree,
    Decline,
    /// It ends after this many operations.
    EndAfter(usize),
    /// It does everything, and its results get lost.
    LoseResults,
}

/// What [`run`] does, but in this process and to `pc`, without a prompt.
#[cfg(any(test, feature = "testing"))]
pub fn pretend(pc: &Pc, operations: Vec<Operation>, how: Pretend) -> Result<Elevated> {
    let untouched: Vec<Record> = operations.iter().map(nothing_written).collect();
    let refused = |error: anyhow::Error| Elevated::Refused {
        reason: format!("{error:#}"),
        records: untouched.clone(),
    };
    if let Err(error) = operations.iter().try_for_each(check) {
        return Ok(refused(error));
    }
    let settled: Vec<_> = operations.iter().map(|o| settled(pc, o)).collect();
    if settled.iter().all(Option::is_some) {
        return Ok(Elevated::Ran(settled.into_iter().flatten().collect()));
    }
    if how == Pretend::Decline {
        return Ok(Elevated::Declined(untouched));
    }
    let left = || operations.iter().zip(&settled).filter(|(_, s)| s.is_none());
    if let Err(error) = left().try_for_each(|(operation, _)| operation.check_on(pc)) {
        return Ok(refused(error));
    }
    let mut count = 0;
    let results = operations.iter().zip(&settled).map(|(operation, settled)| {
        if let Some(result) = settled {
            return result.clone();
        }
        count += 1;
        match how {
            Pretend::EndAfter(most) if count > most => OperationResult::Unknown,
            _ => operation.carry_out(pc),
        }
    });
    let results = results.collect();
    if how == Pretend::LoseResults {
        bail!("the administrator process left no result to trust");
    }
    Ok(Elevated::Ran(results))
}

// This works from one read. Applying or undoing here would read again, and would write without
// administrator rights if the PC changed in between.
fn settled(pc: &Pc, operation: &Operation) -> Option<OperationResult> {
    let live = operation.setting().read(pc).ok()?;
    let mut record = operation.record().clone();
    let outcome = match operation {
        Operation::Apply { setting, .. } => setting.keep(&live, &mut record).ok()??,
        Operation::Undo { setting, .. } => {
            let undo = setting.plan_undo(&live, &record).ok()?;
            setting.nothing_to_undo(&undo)?
        }
    };
    Some(OperationResult::Done { outcome, record })
}

// An undo may have the record of an apply that ended without a word, long before this.
fn nothing_written(operation: &Operation) -> Record {
    let mut record = operation.record().clone();
    if let Operation::Apply { .. } = operation {
        record.close();
    }
    record
}

fn run_with(
    pc: &Pc,
    operations: Vec<Operation>,
    turn: &Turn,
    launcher: &dyn Launcher,
    store: &Store,
) -> Result<Elevated> {
    let untouched: Vec<Record> = operations.iter().map(nothing_written).collect();
    if let Err(error) = operations.iter().try_for_each(check) {
        return Ok(Elevated::Refused {
            reason: format!("{error:#}"),
            records: untouched,
        });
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
            state: std::path::absolute(&turn.folder)?,
            turn: turn.name.clone(),
        };
        let Some(code) = launcher.launch(&job.to_args())? else {
            return Ok(Elevated::Declined(untouched));
        };
        let text = store.read_results(&job.run, &job.user).with_context(|| {
            format!("the administrator process (exit code {code}) left no result to trust")
        })?;
        let mut ran = match parse_results(&text, &job.sha256, count)? {
            Answer::Ran(ran) => ran.into_iter(),
            Answer::Refused(reason) => {
                return Ok(Elevated::Refused {
                    reason,
                    records: untouched,
                });
            }
        };
        for result in results.iter_mut().filter(|result| result.is_none()) {
            *result = ran.next();
        }
    }
    Ok(Elevated::Ran(results.into_iter().flatten().collect()))
}

#[derive(Debug)]
enum Answer {
    Ran(Vec<OperationResult>),
    Refused(String),
}

fn parse_results(text: &str, sha256: &str, count: usize) -> Result<Answer> {
    let mut results = vec![OperationResult::Unknown; count];
    // A process that is ended while it writes leaves half a line.
    let mut lines = text
        .lines()
        .map_while(|line| serde_json::from_str::<Line>(line).ok());
    match lines.next() {
        Some(Line::Accepted { sha256: found }) if found == sha256 => {}
        Some(Line::Refused { reason }) => return Ok(Answer::Refused(reason)),
        _ => bail!("the administrator process gave no result for this plan"),
    }
    for line in lines {
        if let Line::Operation { index, result } = line
            && let Some(slot) = results.get_mut(index)
        {
            *slot = *result;
        }
    }
    Ok(Answer::Ran(results))
}

fn sha256(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone, PartialEq)]
struct Job {
    plan: PathBuf,
    sha256: String,
    run: String,
    user: String,
    /// The folder and the name of the [`Turn`].
    state: PathBuf,
    turn: String,
}

impl Job {
    fn to_args(&self) -> Vec<String> {
        [
            ("--plan", self.plan.display().to_string()),
            ("--sha256", self.sha256.clone()),
            ("--run", self.run.clone()),
            ("--user", self.user.clone()),
            ("--state", self.state.display().to_string()),
            ("--turn", self.turn.clone()),
        ]
        .into_iter()
        .flat_map(|(name, value)| [name.to_string(), value])
        .collect()
    }

    fn parse(args: &[String]) -> Result<Self> {
        let [n1, plan, n2, sha256, n3, run, n4, user, n5, state, n6, turn] = args else {
            bail!("wrong arguments for the elevated step");
        };
        let names = ["--plan", "--sha256", "--run", "--user", "--state", "--turn"];
        if [n1, n2, n3, n4, n5, n6] != names {
            bail!("wrong arguments for the elevated step");
        }
        let hex = |text: &str, length| {
            text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit())
        };
        let sid = user
            .strip_prefix("S-1-")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'-'));
        if !hex(sha256, 64) || !hex(run, 32) || !hex(turn, 32) || !sid {
            bail!("wrong arguments for the elevated step");
        }
        Ok(Self {
            plan: plan.into(),
            sha256: sha256.to_lowercase(),
            run: run.clone(),
            user: user.clone(),
            state: state.into(),
            turn: turn.clone(),
        })
    }
}

/// The administrator process: carries out the plan its arguments name and gives its exit code.
pub fn serve(args: &[String]) -> i32 {
    // SAFETY: the call takes no pointer. It changes where this process looks for the DLLs it loads
    // from now on, and all of those are Windows' own. What loaded before isn't covered.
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

fn serve_with(
    job: &Job,
    store: &Store,
    me: &str,
    pc: impl FnOnce(&Path) -> Result<Pc>,
) -> Result<bool> {
    let _writer = store.lock_writer(&job.user)?;
    let is_waited_for = || turn::check(&job.state, &job.turn);
    let run = store.create_run(&job.run)?;
    let mut results = run.create_results(&job.user)?;
    let mut report = |line: Line| -> Result<()> {
        writeln!(results, "{}", serde_json::to_string(&line)?)?;
        Ok(results.sync_data()?)
    };
    let accepted = (|| {
        is_waited_for()?;
        let plan = accept(job, &run, me)?;
        let pc = pc(run.folder())?;
        for operation in &plan.operations {
            operation.check_on(&pc)?;
        }
        Ok((plan, pc))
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
        if is_waited_for().is_err() {
            all_worked = false;
            break;
        }
        let result = operation.carry_out(&pc);
        match &result {
            OperationResult::Done { outcome, .. } => {
                environment_changed |= outcome.environment_changed;
            }
            _ => all_worked = false,
        }
        let result = Box::new(result);
        report(Line::Operation { index, result })?;
    }
    if environment_changed {
        pc.announcer.environment_changed();
    }
    Ok(all_worked)
}

// A script can write anything, so it counts as well.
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

//! winget packages by id, at exact versions.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::redact::clean;
use crate::run::{check, run};
use crate::{
    Action, AppRecord, Change, Cmd, Latest, Manager, Output, Problem, Report, Runner, version,
};

mod origin;
mod windows;
pub use origin::Origin;
pub use windows::{Entry, SystemApps, WindowsApps, entry_id};

const WINGET: Manager = Manager::Winget;

/// `APPINSTALLER_CLI_ERROR_NO_APPLICATIONS_FOUND`
const NOT_FOUND: i32 = 0x8A15_0014_u32 as i32;
/// `APPINSTALLER_CLI_ERROR_INSTALL_REBOOT_REQUIRED_TO_FINISH`: installed, and done after a restart.
const NEEDS_RESTART: i32 = 0x8A15_0109_u32 as i32;
const AFTER_RESTART: &str = "; Windows must restart to finish it";

/// `APPINSTALLER_CLI_ERROR_SOURCE_AGREEMENTS_NOT_ACCEPTED`, and `APPINSTALLER_CLI_ERROR_PROMPT_INPUT_ERROR`
/// from a winget that asks and gets no answer.
const TERMS_NOT_ACCEPTED: [i32; 2] = [0x8A15_0046_u32 as i32, 0x8A15_0042_u32 as i32];

/// Starts of ids that cleanup never removes: winget lists them although other programs or Windows
/// installed them, and those stop working without them.
const SHARED: [&str; 11] = [
    "Microsoft.AppInstaller",
    "Microsoft.DirectX",
    "Microsoft.DotNet.",
    "Microsoft.Edge",
    "Microsoft.GameInput",
    "Microsoft.PowerShell",
    "Microsoft.UI.Xaml.",
    "Microsoft.VCLibs.",
    "Microsoft.VCRedist.",
    "Microsoft.WindowsAppRuntime",
    "Microsoft.WindowsTerminal",
];

/// What the config asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desired {
    pub packages: Vec<Package>,
    /// Packages to uninstall when present, also when `packages` is empty.
    #[serde(default)]
    pub absent: Vec<String>,
    /// Undeclared packages to leave and name, each with the reason.
    #[serde(default)]
    pub left: BTreeMap<String, String>,
    #[serde(default)]
    pub cleanup: Cleanup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Package {
    pub id: String,
    /// `None` when any version will do.
    pub version: Option<String>,
    #[serde(default = "default_source")]
    pub source: String,
    /// Go back to `version` when a newer one is installed. Off by default, because many of these apps
    /// update themselves.
    #[serde(default)]
    pub allow_downgrade: bool,
}

fn default_source() -> String {
    "winget".into()
}

/// What happens to installed packages that are not declared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Cleanup {
    #[default]
    None,
    /// Uninstall every package winget can match to a source, except shared runtimes and what Scoop
    /// installed.
    Uninstall,
}

/// The installed packages winget can match to a source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub packages: Vec<Installed>,
    /// winget lists nothing until the terms of its sources are accepted.
    pub needs_terms: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub id: String,
    /// `None` when winget can't tell, or knows only a limit such as `< 2.0`.
    pub version: Option<String>,
    pub source: String,
    /// Looked up only for a package that may be removed.
    pub origin: Origin,
}

/// What to change, as decided by [`compare`]. Nothing else makes one, so [`Winget::apply`] never gets
/// another manager's changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    plan: crate::Plan,
    desired: Desired,
    /// What is expected of the packages that need the terms of a source to be accepted first. Then
    /// everything is compared again.
    after_terms: Option<AppRecord>,
}

impl Deref for Plan {
    type Target = crate::Plan;

    fn deref(&self) -> &crate::Plan {
        &self.plan
    }
}

impl Plan {
    /// Whether [`Winget::apply`] has to accept the terms of a source before it knows what to change.
    pub fn needs_terms(&self) -> bool {
        self.after_terms.is_some()
    }

    /// As [`crate::Plan::expected`], with what the terms keep out of the plan.
    pub fn expected(&self) -> AppRecord {
        let mut record = self.plan.expected();
        record.merge(self.after_terms.clone().unwrap_or_default());
        record
    }
}

/// The terms of a source aren't accepted yet, so winget answers nothing.
#[derive(Debug)]
struct NeedsTerms;

impl std::error::Error for NeedsTerms {}

impl fmt::Display for NeedsTerms {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "the terms of winget's sources aren't accepted yet; a switch accepts them, and so can you \
             with `winget list`",
        )
    }
}

fn is_shared(id: &str) -> bool {
    let id = id.to_lowercase();
    let mut starts = SHARED.iter();
    starts.any(|start| id.starts_with(&start.to_lowercase()))
}

fn valid_text(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !text.contains(|c: char| c.is_whitespace() || c.is_control() || c == '"')
        && !text.contains("://")
}

impl Desired {
    /// Whether cleanup is about this package. With none declared, it is about no package.
    fn cleans_up(&self, id: &str) -> bool {
        let mut packages = self.packages.iter();
        self.cleanup == Cleanup::Uninstall
            && !self.packages.is_empty()
            && !packages.any(|package| package.id.eq_ignore_ascii_case(id))
    }

    fn is_absent(&self, id: &str) -> bool {
        let mut absent = self.absent.iter();
        absent.any(|absent| absent.eq_ignore_ascii_case(id))
    }

    fn why_left(&self, id: &str) -> Option<&String> {
        let mut left = self.left.iter();
        let (_, why) = left.find(|(left, _)| left.eq_ignore_ascii_case(id))?;
        Some(why)
    }

    fn may_remove(&self, id: &str) -> bool {
        self.is_absent(id) || self.cleans_up(id)
    }

    /// Refuse ids and versions that are malformed or contradict each other.
    pub fn validate(&self) -> Result<()> {
        clean(self.check())
    }

    fn check(&self) -> Result<()> {
        let mut ids = BTreeSet::new();
        for package in &self.packages {
            let id = &package.id;
            if !valid_text(id) || !valid_text(&package.source) {
                bail!("winget: invalid package {id:?}");
            }
            if !ids.insert(id.to_lowercase()) {
                bail!("winget: {id} is declared twice");
            }
            let version = package.version.as_deref();
            if version.is_some_and(|v| v.trim().is_empty() || v.starts_with('-') || v.contains('"'))
            {
                bail!("winget: {id}: invalid version");
            }
        }
        for id in &self.absent {
            if !valid_text(id) {
                bail!("winget: invalid package {id:?}");
            }
            if ids.contains(&id.to_lowercase()) {
                bail!("winget: {id} is both declared and absent");
            }
        }
        Ok(())
    }
}

/// What to change so that `observed` becomes `desired`. No package is removed whose own version or origin is
/// unknown. Cleanup removes nothing when no package is declared, or while winget can't tell the version of a
/// declared one. An `absent` package goes all the same.
pub fn compare(desired: &Desired, observed: &Observed) -> Result<Plan> {
    desired.validate()?;
    let mut plan = crate::Plan::default();
    if observed.needs_terms {
        let mut why = format!("{NeedsTerms}. Until then its apps can't be listed");
        if !desired.packages.is_empty() {
            let packages = desired.packages.iter();
            let packages = packages.map(|package| match &package.version {
                Some(version) => format!("{} {version}", package.id),
                None => package.id.clone(),
            });
            let packages: Vec<_> = packages.collect();
            why += &format!(
                "; after that, the same switch installs or updates {}",
                packages.join(", ")
            );
        }
        if desired.cleanup == Cleanup::Uninstall || !desired.absent.is_empty() {
            why += "; what has to go stays until the next one, which lists it";
        }
        plan.push(WINGET, "all packages", None, Action::Leave { why });
        let ids = desired.packages.iter().map(|package| &package.id);
        return Ok(Plan {
            plan,
            desired: desired.clone(),
            after_terms: Some(AppRecord::unread(WINGET, ids)),
        });
    }
    let mut unknown = None;
    for package in &desired.packages {
        let mut installed = observed.packages.iter();
        let installed = installed.find(|i| i.id.eq_ignore_ascii_case(&package.id));
        if installed.is_some_and(|installed| installed.version.is_none()) {
            unknown = unknown.or(Some(package.id.as_str()));
        }
        let action = match installed {
            None => Some(Action::Install {
                version: package.version.clone(),
                needed_by: None,
            }),
            Some(installed) => compare_version(package, installed.version.as_deref()),
        };
        if let Some(action) = action {
            plan.push(WINGET, &package.id, Some(&package.source), action);
        }
    }
    const UNDECLARED: &str = "undeclared packages";
    let cleans_up = desired.cleanup == Cleanup::Uninstall;
    let mut unversioned = Vec::new();
    let mut unplaced = Vec::new();
    for installed in &observed.packages {
        let id = installed.id.as_str();
        let action = if let Some(why) = desired.why_left(id) {
            Action::Leave { why: why.clone() }
        } else if !desired.may_remove(id) || (unknown.is_some() && !desired.is_absent(id)) {
            continue;
        } else {
            let why = match (&installed.version, installed.origin) {
                _ if is_shared(id) && !desired.is_absent(id) => "Windows or other apps need it",
                (_, Origin::Scoop) => "Scoop installed it",
                (_, Origin::MaybeScoop) => "Scoop has an app of that name, which may be this one",
                (None, _) => {
                    unversioned.push(id);
                    continue;
                }
                (_, Origin::Unknown) => {
                    unplaced.push(id);
                    continue;
                }
                (Some(_), Origin::Other) => "",
            };
            match why {
                "" => Action::Uninstall,
                why => Action::Leave { why: why.into() },
            }
        };
        plan.push(WINGET, id, Some(&installed.source), action);
    }
    for (ids, why) in [
        (unversioned, "winget can't tell their versions"),
        (unplaced, "it is unknown if Scoop installed them"),
    ] {
        if !ids.is_empty() {
            let message = format!("{} stay, because {why}", ids.join(", "));
            plan.problem(WINGET, UNDECLARED, message);
        }
    }
    if cleans_up && desired.packages.is_empty() {
        let why = "no packages are declared, so none are removed".into();
        plan.push(WINGET, UNDECLARED, None, Action::Leave { why });
    } else if let (true, Some(id)) = (cleans_up, unknown) {
        let message =
            format!("cleanup removes none, because winget can't tell the version of {id}");
        plan.problem(WINGET, UNDECLARED, message);
    }
    Ok(Plan {
        plan,
        desired: desired.clone(),
        after_terms: None,
    })
}

fn compare_version(package: &Package, installed: Option<&str>) -> Option<Action> {
    let wanted = package.version.clone()?;
    let Some(installed) = installed else {
        return Some(Action::Leave {
            why: format!("winget can't tell its version, so it may not be {wanted}"),
        });
    };
    let from = installed.to_string();
    match version::compare(installed, &wanted) {
        Ordering::Equal => None,
        Ordering::Less => Some(Action::Update { from, to: wanted }),
        Ordering::Greater if package.allow_downgrade => {
            Some(Action::Downgrade { from, to: wanted })
        }
        Ordering::Greater => Some(Action::Leave {
            why: format!("it is at {from}, newer than the locked {wanted}"),
        }),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Export {
    sources: Vec<ExportSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportSource {
    packages: Vec<ExportPackage>,
    source_details: SourceDetails,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SourceDetails {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportPackage {
    package_identifier: String,
    version: Option<String>,
}

fn known_version(version: &str) -> Option<String> {
    let version = version.trim();
    let known = version.starts_with(|c: char| c.is_alphanumeric())
        && !version.eq_ignore_ascii_case("unknown")
        && !version.ends_with('…');
    known.then(|| version.to_string())
}

/// One id can be installed more than once, and the newest is the one that counts.
fn is_newer(found: Option<&str>, seen: Option<&str>) -> bool {
    match (found, seen) {
        (Some(found), Some(seen)) => version::compare(found, seen).is_gt(),
        (found, _) => found.is_some(),
    }
}

fn parse_export(text: &str) -> Result<Vec<Installed>> {
    let export: Export = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .context("winget export gave no list of packages")?;
    let mut packages: Vec<Installed> = Vec::new();
    for source in export.sources {
        for package in source.packages {
            let found = Installed {
                id: package.package_identifier,
                version: package.version.as_deref().and_then(known_version),
                source: source.source_details.name.clone(),
                origin: Origin::Unknown,
            };
            match packages.iter_mut().find(|p| p.id == found.id) {
                Some(seen) if is_newer(found.version.as_deref(), seen.version.as_deref()) => {
                    *seen = found;
                }
                Some(_) => {}
                None => packages.push(found),
            }
        }
    }
    Ok(packages)
}

/// `Some(None)` is an installed package of unknown version.
///
/// Finds the id's own column instead of the headers, which are translated and padded by width.
fn parse_list(output: &str, id: &str) -> Option<Option<String>> {
    let mut seen: Option<Option<String>> = None;
    for line in output.split(['\n', '\r']) {
        let words: Vec<_> = line.split_whitespace().skip(1).collect();
        let is_start = |word: &&str| {
            let start = word.strip_suffix('…').unwrap_or_default().to_lowercase();
            !start.is_empty() && id.to_lowercase().starts_with(&start)
        };
        // The name before the id can be shortened too, to something the id starts with.
        let whole = words.iter().position(|word| word.eq_ignore_ascii_case(id));
        if let Some(at) = whole.or_else(|| words.iter().rposition(is_start)) {
            let found = words.get(at + 1).copied().and_then(known_version);
            if seen
                .as_ref()
                .is_none_or(|seen| is_newer(found.as_deref(), seen.as_deref()))
            {
                seen = Some(found);
            }
        }
    }
    seen
}

/// winget lists the newest version first.
fn parse_versions(output: &str) -> Vec<String> {
    let mut lines = output.split(['\n', '\r']).map(str::trim);
    lines.find(|line| line.len() > 2 && line.bytes().all(|b| b == b'-'));
    lines
        .filter(|line| !line.is_empty())
        .map(Into::into)
        .collect()
}

fn wanted_version(change: &Change) -> Result<Option<&str>> {
    match &change.action {
        Action::Install { version, .. } => Ok(version.as_deref()),
        Action::Update { to, .. } | Action::Downgrade { to, .. } => Ok(Some(to)),
        other => bail!("winget can't do {other:?}"),
    }
}

fn confirm(change: &Change, found: Option<Found>, restart: &str) -> Result<()> {
    let now = found.map(|(_, version)| version);
    if change.action == Action::Uninstall {
        if now.is_some() {
            bail!("winget said it worked, but it is still installed{restart}");
        }
        return Ok(());
    }
    match (now, wanted_version(change)?) {
        (None, _) => bail!("winget said it worked, but it is not installed{restart}"),
        (Some(None), Some(wanted)) => bail!(
            "winget said it worked, but can't tell its version, so it may not be \
             {wanted}{restart}"
        ),
        (Some(Some(now)), Some(wanted)) if version::compare(&now, wanted).is_ne() => {
            bail!("winget said it worked, but it is at {now}, not at {wanted}{restart}")
        }
        _ => Ok(()),
    }
}

type Found = (String, Option<String>);

/// Reads and changes winget packages.
pub struct Winget<'a> {
    pub runner: &'a dyn Runner,
    /// Tells which apps are new, and which ones Scoop installed.
    pub windows: &'a dyn WindowsApps,
    pub program: PathBuf,
    /// A folder for the file `winget export` writes.
    pub scratch: PathBuf,
    /// The folders of apps that Scoop has. Without any, cleanup removes nothing.
    pub scoop_apps: Vec<PathBuf>,
}

/// Accepts the terms of winget's sources with every winget command. Only [`Winget::apply`] does that.
struct Accepting<'a> {
    runner: &'a dyn Runner,
    winget: &'a Path,
}

impl Runner for Accepting<'_> {
    fn run(&self, cmd: &Cmd) -> std::io::Result<Output> {
        if cmd.program != self.winget {
            return self.runner.run(cmd);
        }
        let cmd = cmd.clone().args(["--accept-source-agreements"]);
        self.runner.run(&cmd)
    }
}

impl Winget<'_> {
    /// Run winget, which then fails where it would ask something.
    fn ask<'s>(&self, args: impl IntoIterator<Item = &'s str>, what: &str) -> Result<Output> {
        let cmd = Cmd::new(&self.program).args(args);
        let output = run(self.runner, &cmd.args(["--disable-interactivity"]), what)?;
        if TERMS_NOT_ACCEPTED.contains(&output.code) {
            return Err(NeedsTerms.into());
        }
        Ok(output)
    }

    fn export(&self) -> Result<Vec<Installed>> {
        std::fs::create_dir_all(&self.scratch)
            .with_context(|| format!("couldn't create {}", self.scratch.display()))?;
        let file = self.scratch.join("winget-export.json");
        // A file from an earlier run must not pass for this one's.
        if file.exists() {
            std::fs::remove_file(&file)
                .with_context(|| format!("couldn't delete {}", file.display()))?;
        }
        let path = file.to_string_lossy();
        const WHAT: &str = "winget export";
        let args = ["export", "--output", &path, "--include-versions"];
        check(self.ask(args, WHAT)?, WHAT)?;
        let text = std::fs::read_to_string(&file).context("winget export wrote no file")?;
        parse_export(&text)
    }

    /// The id and version of a package that is there. winget exports some packages that it can't find by
    /// id, and finds some by id that it doesn't export, so only both together tell that one is missing.
    fn find(&self, exported: &Result<Vec<Installed>>, id: &str) -> Result<Option<Found>> {
        let mut packages = exported.iter().flatten();
        if let Some(package) = packages.find(|package| package.id.eq_ignore_ascii_case(id)) {
            return Ok(Some((package.id.clone(), package.version.clone())));
        }
        match (self.listed_version(id)?, exported) {
            (Some(version), _) => Ok(Some((id.into(), version))),
            (None, Ok(_)) => Ok(None),
            (None, Err(error)) => bail!("can't tell if it is installed: {error:#}"),
        }
    }

    fn listed_version(&self, id: &str) -> Result<Option<Option<String>>> {
        let output = self.ask(["list", "--id", id, "--exact"], "winget list")?;
        if output.code == NOT_FOUND {
            return Ok(None);
        }
        if !output.success() {
            bail!("winget: {id}: winget list failed: {}", output.reason());
        }
        match parse_list(&output.text(), id) {
            Some(version) => Ok(Some(version)),
            None => bail!("winget: {id}: winget list gave a table without it"),
        }
    }

    /// Look at the installed packages. Changes nothing, and accepts no terms.
    ///
    /// Declared and absent packages missing from winget's export are asked for one by one, because the
    /// export leaves out some that winget only recognises when searched by id.
    pub fn read(&self, desired: &Desired) -> Result<Observed> {
        match self.look(desired) {
            Err(error) if error.is::<NeedsTerms>() => Ok(Observed {
                needs_terms: true,
                ..Observed::default()
            }),
            found => clean(found),
        }
    }

    fn look(&self, desired: &Desired) -> Result<Observed> {
        desired.validate()?;
        let mut packages = self.export().context("winget")?;
        let declared = desired.packages.iter();
        let declared = declared.map(|p| (p.id.as_str(), p.source.as_str()));
        let others = desired.absent.iter().chain(desired.left.keys());
        let others = others.map(|id| (id.as_str(), "winget"));
        for (id, source) in declared.chain(others) {
            if packages.iter().any(|p| p.id.eq_ignore_ascii_case(id)) {
                continue;
            }
            if let Some(version) = self.listed_version(id)? {
                packages.push(Installed {
                    id: id.into(),
                    version,
                    source: source.into(),
                    origin: Origin::Unknown,
                });
            }
        }
        let may_go = |p: &&mut Installed| {
            desired.may_remove(&p.id) && (desired.is_absent(&p.id) || !is_shared(&p.id))
        };
        let mut going: Vec<_> = packages.iter_mut().filter(may_go).collect();
        if !going.is_empty() {
            let ids: Vec<_> = going.iter().map(|package| package.id.clone()).collect();
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            // `compare` keeps the packages whose origin is unknown, and says so.
            let origins = match self.origins(&ids) {
                Err(error) if error.is::<NeedsTerms>() => return Err(error),
                origins => origins.unwrap_or_default(),
            };
            for (package, origin) in going.iter_mut().zip(origins) {
                package.origin = origin;
            }
        }
        Ok(Observed {
            packages,
            needs_terms: false,
        })
    }

    /// Take out the changes to a version that winget doesn't offer, and make each a problem. Asks winget
    /// about each package that would change. One whose source wants its terms accepted first is left for
    /// [`apply`](Self::apply) to ask about again.
    pub fn without_unavailable(&self, plan: Plan) -> Plan {
        self.only_offered(plan, false)
    }

    /// Once the terms are accepted, a source that asks for them still is a problem of its own packages.
    fn only_offered(&self, plan: Plan, is_accepted: bool) -> Plan {
        let Plan {
            mut plan,
            desired,
            mut after_terms,
        } = plan;
        for change in std::mem::take(&mut plan.changes) {
            let wanted = match &change.action {
                Action::Install {
                    version: Some(version),
                    ..
                } => version,
                Action::Update { to, .. } | Action::Downgrade { to, .. } => to,
                _ => {
                    plan.changes.push(change);
                    continue;
                }
            };
            let source = change.source.as_deref().unwrap_or("winget");
            let is_wanted = |version: &String| version::compare(version, wanted).is_eq();
            let why = match self.versions(&change.name, source) {
                Ok(versions) if versions.iter().any(is_wanted) => None,
                Ok(_) => Some(format!("winget no longer offers version {wanted}")),
                Err(error) if is_accepted && error.is::<NeedsTerms>() => Some(format!(
                    "can't tell if {wanted} is offered: source {source} still asks for its terms, though \
                     they were accepted"
                )),
                Err(error) => {
                    let why = format!("can't tell if {wanted} is offered: {error:#}");
                    if error.is::<NeedsTerms>() {
                        after_terms.get_or_insert_default().expect(&change);
                        plan.push(WINGET, &change.name, Some(source), Action::Leave { why });
                        continue;
                    }
                    Some(why)
                }
            };
            match why {
                Some(why) => plan.problem(WINGET, &change.name, why),
                None => plan.changes.push(change),
            }
        }
        Plan {
            plan,
            desired,
            after_terms,
        }
    }

    fn versions(&self, id: &str, source: &str) -> Result<Vec<String>> {
        let args = [
            "show",
            "--id",
            id,
            "--exact",
            "--source",
            source,
            "--versions",
        ];
        let output = check(self.ask(args, "winget show")?, "winget show")?;
        let versions = parse_versions(&output.text());
        if versions.is_empty() {
            bail!("winget lists no version");
        }
        Ok(versions)
    }

    /// Carry out a plan, and `say` each change before it starts. One package that fails doesn't stop the
    /// others. winget is asked for the version after each change, and one that is missing, unknown or not
    /// the wanted one is a problem.
    ///
    /// An install makes an app nix-win's own when Windows' lists, read right before and right after it,
    /// show that the app is new, and winget calls it a success. What came beside an app, such as a dependency, is in the record too.
    ///
    /// Accepts the terms of winget's sources. When they kept the plan from being made, it is made now, and
    /// a package that only this one would remove stays.
    pub fn apply(&self, plan: &Plan, say: &dyn Fn(&str)) -> Report {
        let winget = Winget {
            runner: &Accepting {
                runner: self.runner,
                winget: &self.program,
            },
            windows: self.windows,
            program: self.program.clone(),
            scratch: self.scratch.clone(),
            scoop_apps: self.scoop_apps.clone(),
        };
        if !plan.needs_terms() {
            return winget.change_all(plan, say);
        }
        let (desired, listed) = (&plan.desired, &plan.changes);
        say("winget: accept the terms of its sources, and look at the installed apps");
        let plan = winget.read(desired).and_then(|observed| {
            if observed.needs_terms {
                return Err(NeedsTerms.into());
            }
            let mut plan = compare(desired, &observed)?;
            plan.plan.leave_unlisted(listed);
            Ok(plan)
        });
        match plan {
            Ok(plan) => winget.change_all(&winget.only_offered(plan, true), say),
            Err(error) => {
                let mut report = Report::default();
                report.problem(WINGET, "nothing was changed", &error);
                report
            }
        }
    }

    fn change_all(&self, plan: &Plan, say: &dyn Fn(&str)) -> Report {
        // Until Windows' lists are read, nothing is known of an app that winget misses.
        let mut report = Report::begin(plan, |_| false);
        let mut arrivals = BTreeSet::new();
        let mut unread = None;
        for change in plan.changes.iter().filter(|change| change.is_change()) {
            say(&change.to_string());
            let removes = change.action == Action::Uninstall;
            let before = (!removes).then(|| self.windows.read());
            let ran = self.change(change);
            let after = (!removes).then(|| self.windows.read());
            let found = self.find(&self.export(), &change.name);
            let id = match &found {
                Ok(Some((id, _))) => id.as_str(),
                _ => change.name.as_str(),
            };
            let lists = match before.zip(after) {
                Some((Ok(before), Ok(after))) => Some((before, after)),
                Some((Err(error), _) | (_, Err(error))) => {
                    unread = unread.or(Some(error));
                    None
                }
                None => None,
            };
            if let Some((before, after)) = &lists {
                let (old, now) = (windows::ids(before), windows::ids(after));
                arrivals.extend(now.difference(&old).map(|id| id.to_string()));
            }
            // What Windows does when it restarts isn't seen.
            let is_done = !matches!(ran, Ok(AFTER_RESTART));
            if change.is_install() {
                let is_new = lists.filter(|_| is_done).and_then(|(before, after)| {
                    windows::is_new(&before, &after, &self.entries_of(id).ok()?)
                });
                // What a failed install leaves isn't known to be the app.
                let is_new = is_new.filter(|is_new| !is_new || ran.is_ok());
                report.apps.note_new(WINGET, id, is_new);
            } else {
                let is_there = match &found {
                    Ok(Some(_)) if removes && !is_done => None,
                    // winget can miss an app that is there.
                    Ok(None) if !removes => None,
                    Ok(found) => Some(found.is_some()),
                    Err(_) => None,
                };
                report.apps.note_changed(WINGET, id, is_there);
            }
            let result = ran.and_then(|restart| confirm(change, found?, restart));
            report.record(change, result);
        }
        let named = self.note_beside(plan, &arrivals, &mut report.apps);
        if let Some(error) = unread.or(named.err()) {
            let error = error.context("can't tell what winget installed beside them");
            report.problem(WINGET, "installed packages", &error);
        }
        report
    }

    /// Record the packages among the `arrivals` in Windows' lists that the plan didn't install.
    fn note_beside(
        &self,
        plan: &Plan,
        arrivals: &BTreeSet<String>,
        apps: &mut AppRecord,
    ) -> Result<()> {
        if arrivals.is_empty() {
            return Ok(());
        }
        let is_own = |id: &str| {
            let mut changes = plan.changes.iter();
            changes.any(|change| {
                let brings = change.is_change() && change.action != Action::Uninstall;
                brings && change.name.eq_ignore_ascii_case(id)
            })
        };
        for package in self.details()? {
            let has_come = package
                .entry()
                .is_some_and(|entry| arrivals.contains(&entry));
            if has_come && !is_own(&package.id) {
                apps.add_beside(WINGET, &package.id);
            }
        }
        Ok(())
    }

    /// The entries in Windows' lists that winget has under this id.
    fn entries_of(&self, id: &str) -> Result<Vec<String>> {
        let mut packages = self.details_of(id)?;
        if packages.is_empty() {
            packages = self.details()?;
            packages.retain(|package| package.id.eq_ignore_ascii_case(id));
        }
        let entries = packages.iter().map(origin::Listed::entry);
        let entries = entries.collect::<Option<_>>();
        entries.with_context(|| format!("winget doesn't say which installed app {id} is"))
    }

    /// Gives what to add to a message when Windows has to restart first.
    fn change(&self, change: &Change) -> Result<&'static str> {
        let id = change.name.as_str();
        let mut args = Vec::new();
        if change.action == Action::Uninstall {
            args.extend(["uninstall", "--id", id, "--exact", "--silent"]);
            return self.finish(&args, "winget uninstall");
        }
        let wanted = wanted_version(change)?;
        args.extend(["install", "--id", id, "--exact", "--silent"]);
        args.push("--accept-package-agreements");
        args.extend(change.source.iter().flat_map(|source| ["--source", source]));
        args.extend(wanted.iter().flat_map(|version| ["--version", *version]));
        if matches!(change.action, Action::Downgrade { .. }) {
            args.push("--force");
        }
        self.finish(&args, "winget install")
    }

    fn finish(&self, args: &[&str], what: &str) -> Result<&'static str> {
        let output = self.ask(args.iter().copied(), what)?;
        match output.code {
            0 => Ok(""),
            NEEDS_RESTART => Ok(AFTER_RESTART),
            code => bail!("{what} failed ({code:#x}): {}", output.reason()),
        }
    }

    /// The newest version of every declared package that has a fixed one.
    pub fn latest(&self, desired: &Desired) -> Latest {
        let mut latest = Latest {
            versions: BTreeMap::new(),
            problems: Vec::new(),
        };
        for package in desired.packages.iter().filter(|p| p.version.is_some()) {
            let id = &package.id;
            match self.versions(id, &package.source) {
                Ok(mut versions) => {
                    latest.versions.insert(id.clone(), versions.swap_remove(0));
                }
                Err(error) => {
                    let problem = Problem::new(WINGET, id, &format!("{error:#}"));
                    latest.problems.push(problem);
                }
            }
        }
        latest
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;
    use crate::testing::{Fake, Lists, Unchanging, exit, listed, ok};

    fn package(id: &str, version: Option<&str>) -> Package {
        Package {
            id: id.into(),
            version: version.map(Into::into),
            source: "winget".into(),
            allow_downgrade: false,
        }
    }

    fn installed(id: &str, version: Option<&str>) -> Installed {
        Installed {
            id: id.into(),
            version: version.map(Into::into),
            source: "winget".into(),
            origin: Origin::Unknown,
        }
    }

    /// Not from Scoop.
    fn known(id: &str, version: Option<&str>) -> Installed {
        Installed {
            origin: Origin::Other,
            ..installed(id, version)
        }
    }

    fn lines(desired: &Desired, observed: &[Installed]) -> Vec<String> {
        let observed = Observed {
            packages: observed.to_vec(),
            ..Observed::default()
        };
        let plan = compare(desired, &observed).unwrap();
        let changes = plan.changes.iter().map(ToString::to_string);
        changes
            .chain(plan.problems.iter().map(ToString::to_string))
            .collect()
    }

    #[test]
    fn versions_are_exact_and_newer_ones_are_only_reported() {
        let mut desired = Desired {
            packages: vec![
                package("A.New", Some("1.0")),
                package("A.Old", Some("2.0")),
                package("A.Same", Some("3.0")),
                package("A.Newer", Some("4.0")),
                package("A.Any", None),
                package("A.Unknown", Some("6.0")),
            ],
            ..Desired::default()
        };
        let observed = [
            installed("A.Old", Some("1.9")),
            installed("a.same", Some("3.0.0")),
            installed("A.Newer", Some("4.1")),
            installed("A.Any", Some("0.1")),
            installed("A.Unknown", None),
            installed("Not.Declared", Some("1")),
        ];
        assert_eq!(
            lines(&desired, &observed),
            [
                "winget: install A.New 1.0 from winget",
                "winget: update A.Old 1.9 -> 2.0",
                "winget: leave A.Newer: it is at 4.1, newer than the locked 4.0",
                "winget: leave A.Unknown: winget can't tell its version, so it may not be 6.0",
            ]
        );
        desired.packages[3].allow_downgrade = true;
        assert!(
            lines(&desired, &observed).contains(&"winget: downgrade A.Newer 4.1 -> 4.0".into())
        );
    }

    #[test]
    fn cleanup_spares_shared_runtimes_and_an_empty_list() {
        let mut desired = Desired {
            packages: vec![package("A.Kept", None)],
            absent: vec!["Microsoft.OneDrive".into()],
            cleanup: Cleanup::Uninstall,
            ..Desired::default()
        };
        let observed = [
            installed("A.Kept", Some("1")),
            known("A.Extra", Some("1")),
            installed("Microsoft.VCRedist.2015+.x64", Some("14")),
            known("Microsoft.OneDrive", Some("26")),
            Installed {
                origin: Origin::Scoop,
                ..installed("A.Scoops", Some("1"))
            },
            Installed {
                origin: Origin::MaybeScoop,
                ..installed("A.Named", Some("1"))
            },
            installed("A.Lost", Some("1")),
        ];
        assert_eq!(
            lines(&desired, &observed),
            [
                "winget: uninstall A.Extra",
                "winget: leave Microsoft.VCRedist.2015+.x64: Windows or other apps need it",
                "winget: uninstall Microsoft.OneDrive",
                "winget: leave A.Scoops: Scoop installed it",
                "winget: leave A.Named: Scoop has an app of that name, which may be this one",
                "winget: undeclared packages: A.Lost stay, because it is unknown if Scoop installed them",
            ]
        );
        desired.packages.clear();
        assert_eq!(
            lines(&desired, &observed),
            [
                "winget: uninstall Microsoft.OneDrive",
                "winget: leave undeclared packages: no packages are declared, so none are removed",
            ]
        );
        let mut unknown = observed.clone();
        unknown[0].version = None;
        for version in [Some("1"), None] {
            desired.packages = vec![package("A.Kept", version)];
            let lines = lines(&desired, &unknown);
            assert!(!lines.concat().contains("uninstall A.Extra"), "{lines:?}");
            assert_eq!(
                lines.last().unwrap(),
                "winget: undeclared packages: cleanup removes none, because winget can't tell the \
                 version of A.Kept"
            );
        }
        desired.absent = vec!["a.kept".into()];
        desired.packages = vec![package("A.Kept", None)];
        let error = compare(&desired, &Observed::default()).unwrap_err();
        assert!(error.to_string().contains("both declared and absent"));
    }

    const EXPORT: &str = r#"{"Sources":[
        {"Packages":[{"PackageIdentifier":"Valve.Steam","Version":"2.10"},
                     {"PackageIdentifier":"Twice.App","Version":"1.10"},
                     {"PackageIdentifier":"Twice.App","Version":"1.9"},
                     {"PackageIdentifier":"Ubisoft.Connect","Version":"< 175.4"},
                     {"PackageIdentifier":"Blizzard.BattleNet","Version":"Unknown"}],
         "SourceDetails":{"Name":"winget"}},
        {"Packages":[{"PackageIdentifier":"XPDDT99J9GKB5C","Version":"9.1"}],
         "SourceDetails":{"Name":"msstore"}}]}"#;

    #[test]
    fn an_export_gives_ids_versions_and_sources() {
        let packages = parse_export(EXPORT).unwrap();
        assert_eq!(packages.len(), 5);
        assert_eq!(packages[0], installed("Valve.Steam", Some("2.10")));
        assert_eq!(packages[1].version.as_deref(), Some("1.10"));
        assert_eq!(packages[2], installed("Ubisoft.Connect", None));
        assert_eq!(packages[3], installed("Blizzard.BattleNet", None));
        assert_eq!(packages[4].source, "msstore");
        for text in ["", "{}", "[]", r#"{"Sources":null}"#] {
            assert!(parse_export(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_table_is_read_whatever_its_language_widths_and_progress() {
        let german = "\r   - \r   \\ \r\u{2588}\u{2588}\u{2592} 50%\r\
            Name                        ID              Version Verfügbar Quelle\r\n\
            --------------------------------------------------------------------\r\n\
            Mozilla Firefox (x64 en-US) Mozilla.Firefox 162.0.1 162.0.2   winget\r\n";
        assert_eq!(
            parse_list(german, "Mozilla.Firefox"),
            Some(Some("162.0.1".into()))
        );
        assert_eq!(parse_list(german, "Mozilla.Thunderbird"), None);

        let wide = "名称       ID              バージョン ソース\n---\nスチーム 版 valve.steam     2.10       winget\n";
        assert_eq!(parse_list(wide, "Valve.Steam"), Some(Some("2.10".into())));

        let cut = "Name Id Version\n---\nLong Microsoft.VisualStud… 1.88.0\n";
        let id = "Microsoft.VisualStudioCode";
        assert_eq!(parse_list(cut, id), Some(Some("1.88.0".into())));
        let cut = "Name Id Version\n---\nTool For M… Microsoft.VisualStudioCode 1.88.0\n";
        assert_eq!(parse_list(cut, id), Some(Some("1.88.0".into())));
        let cut = "Name Id Version\n---\nLong Microsoft.VisualStudioCode 1.88…\n";
        assert_eq!(parse_list(cut, id), Some(None));
        let limit = "Name Id Version\n---\nUbisoft Connect Ubisoft.Connect < 175.4 175.4 winget\n";
        assert_eq!(parse_list(limit, "Ubisoft.Connect"), Some(None));
        let twice = "Name Id Version\n---\nOne Twice.App 1.9\nTwo Twice.App 1.10\n";
        assert_eq!(parse_list(twice, "Twice.App"), Some(Some("1.10".into())));
    }

    fn winget<'a>(runner: &'a Fake, scratch: &std::path::Path) -> Winget<'a> {
        Winget {
            runner,
            windows: &Unchanging,
            program: "winget".into(),
            scratch: scratch.into(),
            scoop_apps: vec![scratch.join("scoop/apps")],
        }
    }

    fn is_details(cmd: &Cmd) -> bool {
        cmd.args.contains(&"--details".into())
    }

    /// `winget list --details` for apps whose keys in Windows' lists are their ids.
    fn details(ids: &[&str]) -> Output {
        let app = |id: &&str| {
            format!("(1/9) App [{id}]\nVersion: 1\nLocal Identifier: ARP\\User\\X64\\{id}\n")
        };
        ok(&ids.iter().map(app).collect::<String>())
    }

    fn entries(ids: &[&str]) -> Vec<Entry> {
        let entry = |id: &&str| listed(&format!(r"ARP\User\X64\{id}"), id, "");
        ids.iter().map(entry).collect()
    }

    fn exporting(cmd: &Cmd) -> Option<Output> {
        (cmd.args[0] == "export").then(|| {
            std::fs::write(&cmd.args[2], EXPORT).unwrap();
            ok("")
        })
    }

    fn exporting_nothing(cmd: &Cmd) -> Output {
        if cmd.args[0] == "export" {
            std::fs::write(&cmd.args[2], r#"{"Sources":[]}"#).unwrap();
        }
        ok("")
    }

    #[test]
    fn packages_the_export_leaves_out_are_asked_for() {
        let temp = tempfile::tempdir().unwrap();
        let runner = Fake::new(|cmd| {
            exporting(cmd).unwrap_or_else(|| match cmd.args[2].as_str() {
                "Mozilla.Firefox" => ok("Name Id Version\n---\nFirefox Mozilla.Firefox 162.0.1\n"),
                _ => exit(NOT_FOUND, ""),
            })
        });
        let desired = Desired {
            packages: vec![
                package("Mozilla.Firefox", Some("162.0")),
                package("Valve.Steam", None),
            ],
            absent: vec!["Microsoft.OneDrive".into()],
            ..Desired::default()
        };
        let observed = winget(&runner, temp.path()).read(&desired).unwrap();
        assert!(
            observed
                .packages
                .contains(&installed("Mozilla.Firefox", Some("162.0.1")))
        );
        assert!(
            !observed
                .packages
                .iter()
                .any(|p| p.id == "Microsoft.OneDrive")
        );
        assert_eq!(runner.lines().len(), 3);
    }

    /// Answers only when the terms are accepted, or never.
    fn asking_for_terms(code: i32, can_accept: bool) -> Fake {
        Fake::new(move |cmd| {
            let accepts = cmd.args.contains(&"--accept-source-agreements".into());

            assert!(cmd.stdin.is_none() && cmd.args.contains(&"--disable-interactivity".into()));
            if !(accepts && can_accept) {
                return exit(code, "[Y] Yes  [N] No:");
            }
            match cmd.args[0].as_str() {
                "show" => ok("Version\n---\n3.0\n"),
                "list" if cmd.args[1] == "--details" => ok("(1/1) T [Twice.App]\nVersion: 1\n"),
                "list" => exit(NOT_FOUND, ""),
                _ => exporting(cmd).unwrap_or_else(|| ok("")),
            }
        })
    }

    #[test]
    fn only_apply_accepts_the_terms_of_a_source() {
        let temp = tempfile::tempdir().unwrap();
        let desired = Desired {
            packages: vec![package("Valve.Steam", None), package("A.New", Some("3.0"))],
            absent: vec!["Twice.App".into()],
            ..Desired::default()
        };
        for code in TERMS_NOT_ACCEPTED {
            let runner = asking_for_terms(code, true);
            let winget = winget(&runner, temp.path());
            let observed = winget.read(&desired).unwrap();
            let plan = winget.without_unavailable(compare(&desired, &observed).unwrap());
            assert!(plan.needs_terms());
            assert_eq!(plan.problems, []);
            let lines: Vec<_> = plan.changes.iter().map(ToString::to_string).collect();
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains("a switch accepts them"), "{lines:?}");
            let latest = winget.latest(&desired);
            assert!(latest.problems[0].message.contains("aren't accepted yet"));
            assert!(!runner.lines().concat().contains("agreements"));

            let said = RefCell::new(Vec::new());
            let report = winget.apply(&plan, &|step| said.borrow_mut().push(step.to_string()));
            assert_eq!(
                said.borrow()[1..],
                ["winget: install A.New 3.0 from winget"]
            );
            // It wasn't on the list that was shown.
            assert!(!runner.lines().concat().contains("winget uninstall"));
            let left = report.problems.iter().find(|p| p.name == "Twice.App");
            assert!(left.unwrap().message.contains("next run"), "{report:?}");
            assert!(
                !format!("{report:?}").contains("accepted yet"),
                "{report:?}"
            );

            let runner = asking_for_terms(code, false);
            let report = self::winget(&runner, temp.path()).apply(&plan, &|_| {});
            assert_eq!(report.problems.len(), 1);
            assert!(report.problems[0].message.contains("aren't accepted yet"));
        }
    }

    #[test]
    fn nothing_is_removed_from_an_unknown_state() {
        let mut desired = Desired {
            packages: vec![package("A.Kept", None)],
            absent: vec!["A.Absent".into()],
            cleanup: Cleanup::Uninstall,
            ..Desired::default()
        };
        let removed = |desired: &Desired, observed: &[Installed]| {
            let lines = lines(desired, observed);
            let (gone, told): (Vec<_>, Vec<_>) = lines
                .into_iter()
                .partition(|line| line.contains("uninstall"));
            (gone.len(), told.join("\n"))
        };
        let all = [
            known("A.Kept", Some("1")),
            known("A.Absent", Some("1")),
            known("A.Extra", Some("1")),
        ];
        assert_eq!(removed(&desired, &all).0, 2);
        for at in [1, 2] {
            let mut observed = all.clone();
            observed[at].version = None;
            let (gone, told) = removed(&desired, &observed);
            assert_eq!(gone, 1, "{told}");
            assert!(
                told.contains(&all[at].id) && told.contains("version"),
                "{told}"
            );
            let mut observed = all.clone();
            observed[at].origin = Origin::Unknown;
            let (gone, told) = removed(&desired, &observed);
            assert_eq!(gone, 1, "{told}");
            assert!(
                told.contains(&all[at].id) && told.contains("Scoop"),
                "{told}"
            );
        }
        let mut observed = all.clone();
        observed[1].origin = Origin::Scoop;
        assert_eq!(removed(&desired, &observed).0, 1);
        desired.absent.clear();
        let mut observed = all.clone();
        observed[0].version = None;
        let (gone, told) = removed(&desired, &observed);
        assert_eq!(gone, 0, "{told}");
        assert!(told.contains("version of A.Kept"), "{told}");
    }

    #[test]
    fn terms_that_only_show_asks_for_are_accepted_by_apply() {
        let temp = tempfile::tempdir().unwrap();
        let has_app = std::rc::Rc::new(std::cell::Cell::new(false));
        let runner = Fake::new(move |cmd| {
            let accepts = cmd.args.contains(&"--accept-source-agreements".into());
            match cmd.args[0].as_str() {
                "show" if !accepts => exit(TERMS_NOT_ACCEPTED[0], ""),
                "show" => ok("Version\n---\n2.0\n"),
                "install" => {
                    has_app.set(true);
                    ok("")
                }
                "list" if has_app.get() => ok("Name Id Version\n---\nNew A.New 2.0\n"),
                "list" => exit(NOT_FOUND, ""),
                _ => exporting_nothing(cmd),
            }
        });
        let desired = Desired {
            packages: vec![package("A.New", Some("2.0"))],
            ..Desired::default()
        };
        let winget = winget(&runner, temp.path());
        let observed = winget.read(&desired).unwrap();
        let plan = winget.without_unavailable(compare(&desired, &observed).unwrap());
        assert_eq!(plan.problems, []);
        assert!(plan.needs_terms());
        let line = plan.changes[0].to_string();
        assert!(
            line.contains("A.New") && line.contains("a switch accepts them"),
            "{line}"
        );
        assert!(!runner.lines().concat().contains("agreements"));
        let expected = serde_json::to_string(&plan.expected()).unwrap();
        assert_eq!(expected, r#"{"winget":{"A.New":"unread"}}"#);
        let report = winget.apply(&plan, &|_| {});
        assert_eq!(report.problems, []);
        assert_eq!(report.done.len(), 1);
    }

    #[test]
    fn what_winget_installs_beside_an_app_is_recorded() {
        const ALL: [&str; 3] = ["Valve.Steam", "Gyan.FFmpeg", "A.New"];
        for (code, fate) in [(0, "new"), (1, "unread")] {
            let temp = tempfile::tempdir().unwrap();
            let ran = Rc::new(Cell::new(false));
            let has_run = ran.clone();
            let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
                "install" => {
                    ran.set(true);
                    exit(code, "")
                }
                "list" if cmd.args[1] == "--details" => details(&ALL),
                "list" if is_details(cmd) => details(&["A.New"]),
                "list" => exit(NOT_FOUND, ""),
                _ => exporting(cmd).unwrap(),
            });
            let windows = Lists::new(move || {
                let last = if has_run.get() { 3 } else { 1 };
                Ok(entries(&ALL[..last]))
            });
            let desired = Desired {
                packages: vec![package("A.New", Some("1.0"))],
                ..Desired::default()
            };
            let plan = compare(&desired, &Observed::default()).unwrap();
            let winget = Winget {
                windows: &windows,
                ..winget(&runner, temp.path())
            };
            let record = winget.apply(&plan, &|_| {}).apps;
            assert_eq!(
                serde_json::to_value(&record).unwrap(),
                serde_json::json!({ "winget": { "A.New": fate, "Gyan.FFmpeg": "addedBeside" } })
            );
        }
    }

    #[test]
    fn a_copy_that_winget_knows_only_after_its_own_install_is_not_ours() {
        const OLD: &str = r"ARP\User\X64\{477a5ff2}";
        for (now, new) in [
            (vec![OLD], OLD),
            (vec![r"ARP\User\X64\{1}"], r"ARP\User\X64\{1}"),
            (vec![OLD, r"ARP\User\X64\{1}"], r"ARP\User\X64\{1}"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let ran = Rc::new(Cell::new(false));
            let has_run = ran.clone();
            let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
                "install" => {
                    ran.set(true);
                    ok("")
                }
                "list" if !ran.get() => exit(NOT_FOUND, ""),
                "list" if is_details(cmd) => {
                    ok(&format!("MSYS2 [MSYS2.MSYS2]\nLocal Identifier: {new}\n"))
                }
                "list" => ok("Name Id Version\n---\nMSYS2 MSYS2.MSYS2 2\n"),
                _ => exporting_nothing(cmd),
            });
            let windows = Lists::new(move || {
                let keys = if has_run.get() { &now[..] } else { &[OLD] };
                let entry = |key: &&str| listed(key, "MSYS2", r"C:\msys64");
                Ok(keys.iter().map(entry).collect())
            });
            let desired = Desired {
                packages: vec![package("MSYS2.MSYS2", Some("2"))],
                ..Desired::default()
            };
            let winget = Winget {
                windows: &windows,
                ..winget(&runner, temp.path())
            };
            let plan = compare(&desired, &winget.read(&desired).unwrap()).unwrap();
            let report = winget.apply(&plan, &|_| {});
            assert_eq!(report.problems, []);
            let since = AppRecord::since(&[report.apps], WINGET);
            assert_eq!(since.ours, [""; 0]);
            assert!(since.left.contains_key("MSYS2.MSYS2"), "{since:?}");
        }
    }

    #[test]
    fn without_windows_lists_an_app_is_not_ours() {
        for fails_at in [1, 2] {
            let temp = tempfile::tempdir().unwrap();
            let runner = Fake::new(|cmd| match cmd.args[0].as_str() {
                "list" if is_details(cmd) => details(&["A.New"]),
                "list" => ok("Name Id Version\n---\nNew A.New 1.0\n"),
                _ => exporting_nothing(cmd),
            });
            let reads = Cell::new(0);
            let windows = Lists::new(move || {
                reads.set(reads.get() + 1);
                anyhow::ensure!(reads.get() != fails_at, "access denied");
                Ok(entries(&["A.Old", "A.New"][..reads.get()]))
            });
            let desired = Desired {
                packages: vec![package("A.New", Some("1.0"))],
                ..Desired::default()
            };
            let plan = compare(&desired, &Observed::default()).unwrap();
            let winget = Winget {
                windows: &windows,
                ..winget(&runner, temp.path())
            };
            let report = winget.apply(&plan, &|_| {});
            assert_eq!(report.done.len(), 1);
            assert_eq!(report.problems.len(), 1);
            assert!(report.problems[0].message.contains("access denied"));
            let since = AppRecord::since(&[report.apps], WINGET);
            assert_eq!(since.ours, [""; 0]);
            assert!(since.left.contains_key("A.New"), "{since:?}");
        }
    }

    #[test]
    fn a_rollback_finds_an_app_that_only_its_exact_id_finds() {
        let temp = tempfile::tempdir().unwrap();
        let has_app = Rc::new(Cell::new(false));
        let has = has_app.clone();
        let has_now = has_app.clone();
        let windows = Lists::new(move || {
            let last = if has_now.get() { 2 } else { 1 };
            Ok(entries(&["A.Other", "Mozilla.Firefox"][..last]))
        });
        let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
            "install" => {
                has.set(true);
                ok("")
            }
            "list" if cmd.args[1] == "--details" => details(&["A.Other"]),
            "list" if !has.get() || cmd.args[2] != "Mozilla.Firefox" => exit(NOT_FOUND, ""),
            "list" if is_details(cmd) => details(&["Mozilla.Firefox"]),
            "list" => ok("Name Id Version\n---\nFirefox Mozilla.Firefox 2.0\n"),
            _ => exporting_nothing(cmd),
        });
        let desired = Desired {
            packages: vec![package("Mozilla.Firefox", Some("2.0"))],
            ..Desired::default()
        };
        let winget = Winget {
            windows: &windows,
            ..winget(&runner, temp.path())
        };
        let plan = compare(&desired, &winget.read(&desired).unwrap()).unwrap();
        let done = winget.apply(&plan, &|_| {}).apps;
        for (record, line) in [
            (done, "winget: uninstall Mozilla.Firefox"),
            (plan.expected(), "winget: leave Mozilla.Firefox: "),
        ] {
            let since = AppRecord::since(&[record], WINGET);
            let older = Desired {
                absent: since.ours,
                left: since.left,
                ..Desired::default()
            };
            let lines = lines(&older, &winget.read(&older).unwrap().packages);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].starts_with(line), "{lines:?}");
        }
    }

    #[test]
    fn cleanup_leaves_what_scoop_installed() {
        let temp = tempfile::tempdir().unwrap();
        let steam = temp.path().join("scoop/apps/steam/1").display().to_string();
        let runner = |knows_details: bool| {
            let steam = steam.clone();
            Fake::new(move |cmd| {
                let details = "(1/2) S [Valve.Steam]\n(2/2) T [Twice.App]\nVersion: 1\n";
                let answer = match cmd.args[0].as_str() {
                    "list" if !knows_details => return exit(1, "unknown option"),
                    _ => details.replace("(2/2)", &format!("Folder: {steam}\n(2/2)")),
                };
                exporting(cmd).unwrap_or_else(|| ok(&answer))
            })
        };
        let mut desired = Desired {
            packages: vec![package("XPDDT99J9GKB5C", None)],
            absent: vec!["Twice.App".into(), "Blizzard.BattleNet".into()],
            cleanup: Cleanup::Uninstall,
            ..Desired::default()
        };
        let plan = |runner: &Fake, desired: &Desired| {
            let observed = winget(runner, temp.path()).read(desired).unwrap();
            lines(desired, &observed.packages)
        };
        let unversioned = |ids: &str| {
            format!(
                "winget: undeclared packages: {ids} stay, because winget can't tell their versions"
            )
        };
        assert_eq!(
            plan(&runner(true), &desired),
            [
                "winget: leave Valve.Steam: Scoop installed it",
                "winget: uninstall Twice.App",
                &unversioned("Ubisoft.Connect, Blizzard.BattleNet"),
            ]
        );
        assert_eq!(
            plan(&runner(false), &desired),
            [
                &unversioned("Ubisoft.Connect, Blizzard.BattleNet"),
                "winget: undeclared packages: Valve.Steam, Twice.App stay, because it is unknown if \
                 Scoop installed them",
            ]
        );
        desired.cleanup = Cleanup::None;
        assert_eq!(
            plan(&runner(true), &desired),
            [
                "winget: uninstall Twice.App",
                &unversioned("Blizzard.BattleNet")
            ]
        );
        desired.absent.clear();
        let runner = runner(true);
        assert_eq!(plan(&runner, &desired), [""; 0]);
        assert_eq!(runner.lines().len(), 1);
    }

    #[test]
    fn a_failed_read_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("winget-export.json"), EXPORT).unwrap();
        let desired = Desired::default();
        for code in [0, 1] {
            let runner = Fake::new(move |_| exit(code, ""));
            assert!(winget(&runner, temp.path()).read(&desired).is_err());
        }
        let runner = Fake::new(|cmd| exporting(cmd).unwrap_or_else(|| exit(5, "ERROR offline")));
        let desired = Desired {
            packages: vec![package("Mozilla.Firefox", None)],
            ..Desired::default()
        };
        let error = winget(&runner, temp.path()).read(&desired).unwrap_err();
        assert!(error.to_string().contains("Mozilla.Firefox"), "{error}");
    }

    #[test]
    fn commands_are_exact_and_a_failure_names_the_package() {
        let temp = tempfile::tempdir().unwrap();
        let runner = Fake::new(|cmd| match (cmd.args[0].as_str(), cmd.args[2].as_str()) {
            ("install", "A.Gone") => exit(NOT_FOUND, "No version found matching: 1.0"),
            ("install", "A.Restart") => exit(NEEDS_RESTART, ""),
            ("list", "A.Stuck") => ok("Name Id Version\n---\nStuck A.Stuck 0.9\n"),
            ("list", "A.Down") => ok("Name Id Version\n---\nDown A.Down 1.0\n"),
            ("list", _) => exit(NOT_FOUND, ""),
            _ => exporting_nothing(cmd),
        });
        let plan = compare(
            &Desired {
                packages: ["A.Gone", "A.Restart", "A.Stuck", "A.Down"]
                    .map(|id| Package {
                        allow_downgrade: true,
                        ..package(id, Some("1.0"))
                    })
                    .to_vec(),
                absent: vec!["A.Bad".into()],
                ..Desired::default()
            },
            &Observed {
                packages: vec![installed("A.Down", Some("2.0")), known("A.Bad", Some("1"))],
                ..Observed::default()
            },
        )
        .unwrap();
        let report = winget(&runner, temp.path()).apply(&plan, &|_| {});
        let end = "--disable-interactivity --accept-source-agreements";
        let install = |id: &str| {
            format!(
                "winget install --id {id} --exact --silent --accept-package-agreements \
                 --source winget --version 1.0"
            )
        };
        let lines = runner.lines();
        assert!(lines.contains(&format!("{} {end}", install("A.Gone"))));
        assert!(lines.contains(&format!("{} --force {end}", install("A.Down"))));
        assert!(lines.contains(&format!(
            "winget uninstall --id A.Bad --exact --silent {end}"
        )));
        assert_eq!(report.done.len(), 2);
        let error = report.outcome().unwrap_err().to_string();
        assert_eq!(
            error,
            "winget: A.Gone: winget install failed (0x8a150014): No version found matching: 1.0\n\
             winget: A.Restart: winget said it worked, but it is not installed; Windows must \
             restart to finish it\n\
             winget: A.Stuck: winget said it worked, but it is at 0.9, not at 1.0"
        );
    }

    #[test]
    fn the_record_has_every_package_that_came_or_went() {
        let temp = tempfile::tempdir().unwrap();
        let installed_now = Rc::new(RefCell::new(BTreeSet::new()));
        let has_now = installed_now.clone();
        let windows = Lists::new(move || {
            let has_now = has_now.borrow();
            let came = ["A.Came", "A.Broken"].map(|id| has_now.contains(id).then_some(id));
            let ids: Vec<_> = came.into_iter().flatten().chain(["A.Old"]).collect();
            Ok(entries(&ids))
        });
        let runner = Fake::new(move |cmd| {
            if cmd.args[0] == "install" {
                installed_now.borrow_mut().insert(cmd.args[2].clone());
            }
            let ran = |id: &str| installed_now.borrow().contains(id);
            match (cmd.args[0].as_str(), cmd.args[2].as_str()) {
                ("install", "A.Restart") => exit(NEEDS_RESTART, ""),
                ("list", _) if cmd.args[1] == "--details" => details(&["A.Old"]),
                ("install", "A.Failed" | "A.Broken" | "A.Lost") => exit(1, "error"),
                ("list", id @ ("A.Came" | "A.Broken")) if ran(id) && is_details(cmd) => {
                    details(&[id])
                }
                ("list", "A.Came") if ran("A.Came") => {
                    ok("Name Id Version\n---\nCame A.Came 1.0\n")
                }
                ("list", "A.Broken") if ran("A.Broken") => {
                    ok("Name Id Version\n---\nBroken A.Broken 0.9\n")
                }
                ("list", _) => exit(NOT_FOUND, ""),
                _ => exporting_nothing(cmd),
            }
        });
        let ids = [
            "A.Came",
            "A.Restart",
            "A.Failed",
            "A.Broken",
            "A.Lost",
            "A.Lied",
        ];
        let desired = Desired {
            packages: ids.map(|id| package(id, Some("1.0"))).into(),
            absent: vec!["a.bad".into()],
            ..Desired::default()
        };
        let packages = vec![known("A.Bad", Some("1")), installed("A.Lost", Some("0.1"))];
        let plan = compare(
            &desired,
            &Observed {
                packages,
                ..Observed::default()
            },
        )
        .unwrap();
        let winget = Winget {
            windows: &windows,
            ..winget(&runner, temp.path())
        };
        let report = winget.apply(&plan, &|_| {});
        assert!(report.outcome().is_err());
        assert_eq!(
            serde_json::to_value(&report.apps).unwrap(),
            serde_json::json!({ "winget": {
                "A.Broken": "unread", "A.Came": "new", "A.Restart": "unread",
                "A.Bad": "removed", "A.Lost": "maybeRemoved",
                "A.Failed": "unchanged", "A.Lied": "unchanged",
            } })
        );
    }

    #[test]
    fn success_is_what_winget_lists_afterwards() {
        let temp = tempfile::tempdir().unwrap();
        let wanted = |version: Option<&str>| Desired {
            packages: vec![Package {
                allow_downgrade: true,
                ..package("A.App", version)
            }],
            ..Desired::default()
        };
        let removed = Desired {
            absent: vec!["A.App".into()],
            ..Desired::default()
        };
        let after = |desired: &Desired, before: &[Installed], list: Option<&'static str>| {
            let runner = Fake::new(move |cmd| match (cmd.args[0].as_str(), list) {
                ("list", None) => exit(NOT_FOUND, ""),
                ("list", Some(now)) => ok(&format!("Name Id Version\n---\nApp A.App {now}\n")),
                _ => exporting_nothing(cmd),
            });
            let packages = before.to_vec();
            let plan = compare(
                desired,
                &Observed {
                    packages,
                    ..Observed::default()
                },
            )
            .unwrap();
            let report = winget(&runner, temp.path()).apply(&plan, &|_| {});
            assert_eq!(report.done.len() + report.problems.len(), 1);
            let error = report.outcome().err();
            error.map_or(String::new(), |error| error.to_string())
        };
        let newer = [known("A.App", Some("3.0"))];
        for (desired, before, list, reason) in [
            (&wanted(Some("1.0")), &newer[..], Some("1.0"), ""),
            (&wanted(Some("1.0")), &newer, None, "not installed"),
            (&wanted(Some("1.0")), &newer, Some("Unknown"), "can't tell"),
            (&wanted(Some("1.0")), &newer, Some("3.0"), "it is at 3.0"),
            (&wanted(Some("1.0")), &[], Some("1.1"), "it is at 1.1"),
            (&wanted(None), &[], None, "not installed"),
            (&wanted(None), &[], Some("Unknown"), ""),
            (&removed, &newer, None, ""),
            (&removed, &newer, Some("3.0"), "still installed"),
        ] {
            let error = after(desired, before, list);
            assert_eq!(error.is_empty(), reason.is_empty(), "{error}");
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_package_only_the_export_knows_is_read_back_from_it() {
        let temp = tempfile::tempdir().unwrap();
        let after = |desired: &Desired, exported: &'static str| {
            let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
                "export" => {
                    let export = EXPORT.replace("2.10", exported);
                    std::fs::write(&cmd.args[2], export).unwrap();
                    ok("")
                }
                "list" => exit(NOT_FOUND, ""),
                _ => ok(""),
            });
            let packages = vec![known("Valve.Steam", Some("2.9"))];
            let plan = compare(
                desired,
                &Observed {
                    packages,
                    ..Observed::default()
                },
            )
            .unwrap();
            winget(&runner, temp.path()).apply(&plan, &|_| {})
        };
        let update = Desired {
            packages: vec![package("valve.steam", Some("2.10"))],
            ..Desired::default()
        };
        assert_eq!(after(&update, "2.10").problems, []);
        let stale = after(&update, "2.9").problems;
        assert!(stale[0].message.contains("it is at 2.9, not at 2.10"));
        let remove = Desired {
            absent: vec!["Valve.Steam".into()],
            ..Desired::default()
        };
        let there = after(&remove, "2.9").problems;
        assert!(there[0].message.contains("still installed"));
    }

    #[test]
    fn a_version_that_is_not_offered_is_a_problem_and_no_change() {
        let temp = tempfile::tempdir().unwrap();
        let runner = Fake::new(|cmd| match cmd.args[2].as_str() {
            "A.Unknown" => exit(1, "ERROR offline"),
            _ => ok("Version\n-------\n3.0.0\n2.0\n"),
        });
        let desired = Desired {
            packages: vec![
                package("A.Here", Some("3.0")),
                package("A.Gone", Some("1.5")),
                package("A.Unknown", Some("3.0")),
                package("A.Any", None),
                package("A.Newer", Some("0.1")),
            ],
            absent: vec!["A.Bad".into()],
            ..Desired::default()
        };
        let packages = vec![
            installed("A.Gone", Some("1.0")),
            installed("A.Newer", Some("1.0")),
            known("A.Bad", Some("1")),
        ];
        let plan = compare(
            &desired,
            &Observed {
                packages,
                ..Observed::default()
            },
        )
        .unwrap();
        let plan = winget(&runner, temp.path()).without_unavailable(plan);
        let changes: Vec<_> = plan.changes.iter().map(ToString::to_string).collect();
        assert_eq!(
            changes,
            [
                "winget: install A.Here 3.0 from winget",
                "winget: install A.Any from winget",
                "winget: leave A.Newer: it is at 1.0, newer than the locked 0.1",
                "winget: uninstall A.Bad",
            ]
        );
        let problems: Vec<_> = plan.problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            problems[0],
            "winget: A.Gone: winget no longer offers version 1.5"
        );
        assert!(problems[1].contains("A.Unknown: can't tell if 3.0 is offered"));
        assert_eq!(problems.len(), 2);
        assert_eq!(runner.lines().len(), 3);
    }

    #[test]
    fn the_newest_version_comes_from_the_version_table() {
        let temp = tempfile::tempdir().unwrap();
        let runner = Fake::new(|cmd| match cmd.args[2].as_str() {
            "Mozilla.Firefox" => ok(
                "Gefunden Firefox [Mozilla.Firefox]\r\nVersion\r\n-------\r\n162.0.2\r\n162.0\r\n",
            ),
            _ => exit(NOT_FOUND, "nothing"),
        });
        let desired = Desired {
            packages: vec![
                package("Mozilla.Firefox", Some("1")),
                package("A.Gone", Some("1")),
                package("A.Any", None),
            ],
            ..Desired::default()
        };
        let latest = winget(&runner, temp.path()).latest(&desired);
        assert_eq!(latest.versions["Mozilla.Firefox"], "162.0.2");
        assert_eq!(latest.versions.len(), 1);
        assert_eq!(latest.problems.len(), 1);
        assert_eq!(latest.problems[0].name, "A.Gone");
    }

    #[test]
    fn an_absent_app_goes_whatever_the_version_of_another() {
        let mut desired = Desired {
            packages: vec![package("Ubisoft.Connect", Some("1"))],
            absent: vec!["Microsoft.OneDrive".into()],
            ..Desired::default()
        };
        let observed = [
            installed("Ubisoft.Connect", None),
            known("Microsoft.OneDrive", Some("26")),
            known("A.Extra", Some("1")),
        ];
        let gone = "winget: uninstall Microsoft.OneDrive".to_string();
        let told = lines(&desired, &observed);
        assert!(told.contains(&gone), "{told:?}");
        assert_eq!(told.len(), 2, "{told:?}");
        desired.cleanup = Cleanup::Uninstall;
        let told = lines(&desired, &observed);
        assert!(told.contains(&gone), "{told:?}");
        assert!(!told.concat().contains("uninstall A.Extra"), "{told:?}");
        assert!(
            told[2].contains("the version of Ubisoft.Connect"),
            "{told:?}"
        );
    }

    #[test]
    fn a_source_that_keeps_asking_for_terms_stops_only_its_own_apps() {
        let temp = tempfile::tempdir().unwrap();
        let has_app = std::cell::Cell::new(false);
        let runner = Fake::new(
            move |cmd| match (cmd.args[0].as_str(), cmd.args[2].as_str()) {
                ("show", "A.Terms") => exit(TERMS_NOT_ACCEPTED[0], ""),
                ("show", _) => ok("Version\n---\n2.0\n"),
                ("install", "A.Ready") => {
                    has_app.set(true);
                    ok("")
                }
                ("list", "A.Ready") if has_app.get() => ok("Name Id Version\n---\nR A.Ready 2.0\n"),
                ("list", _) => exit(NOT_FOUND, ""),
                _ => exporting_nothing(cmd),
            },
        );
        let terms = Package {
            source: "custom".into(),
            ..package("A.Terms", Some("2.0"))
        };
        let desired = Desired {
            packages: vec![terms, package("A.Ready", Some("2.0"))],
            ..Desired::default()
        };
        let winget = winget(&runner, temp.path());
        let plan = compare(&desired, &winget.read(&desired).unwrap()).unwrap();
        let report = winget.apply(&winget.without_unavailable(plan), &|_| {});
        let done: Vec<_> = report.done.iter().map(ToString::to_string).collect();
        assert_eq!(done, ["winget: install A.Ready 2.0 from winget"]);
        assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
        let problem = report.problems[0].to_string();
        assert!(
            problem.starts_with("winget: A.Terms: ") && problem.contains("custom"),
            "{problem}"
        );
        assert!(!problem.contains("a switch accepts them"), "{problem}");
    }

    #[test]
    fn an_app_that_came_beside_an_earlier_one_is_not_ours_when_its_own_turn_comes() {
        for is_exported in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let has_updated = Rc::new(Cell::new(false));
            let has_it = has_updated.clone();
            let windows = Lists::new(move || {
                let last = if has_it.get() { 2 } else { 1 };
                Ok(entries(&["A.Kept", "Gyan.FFmpeg"][..last]))
            });
            let runner = Fake::new(
                move |cmd| match (cmd.args[0].as_str(), cmd.args[2].as_str()) {
                    ("install", "A.Kept") => {
                        has_updated.set(true);
                        ok("")
                    }
                    ("install", _) => exit(1, "already installed"),
                    ("export", _) => {
                        let (kept, new) = match (has_updated.get(), is_exported) {
                            (false, _) => ("1.0", ""),
                            (true, false) => ("2.0", ""),
                            (true, true) => (
                                "2.0",
                                r#",{"PackageIdentifier":"Gyan.FFmpeg","Version":"9.0"}"#,
                            ),
                        };
                        let kept =
                            format!(r#"{{"PackageIdentifier":"A.Kept","Version":"{kept}"}}"#);
                        let export = format!(
                            r#"{{"Sources":[{{"Packages":[{kept}{new}],"SourceDetails":{{"Name":"winget"}}}}]}}"#
                        );
                        std::fs::write(&cmd.args[2], export).unwrap();
                        ok("")
                    }
                    ("list", _) if cmd.args[1] == "--details" => {
                        details(&["A.Kept", "Gyan.FFmpeg"])
                    }
                    ("list", "Gyan.FFmpeg") if has_updated.get() && is_details(cmd) => {
                        details(&["Gyan.FFmpeg"])
                    }
                    ("list", "Gyan.FFmpeg") if has_updated.get() => {
                        ok("Name Id Version\n---\nF Gyan.FFmpeg 9.0\n")
                    }
                    _ => exit(NOT_FOUND, ""),
                },
            );
            let desired = Desired {
                packages: vec![
                    package("A.Kept", Some("2.0")),
                    package("Gyan.FFmpeg", Some("9.0")),
                ],
                ..Desired::default()
            };
            let winget = Winget {
                windows: &windows,
                ..winget(&runner, temp.path())
            };
            let plan = compare(&desired, &winget.read(&desired).unwrap()).unwrap();
            assert_eq!(plan.changes.len(), 2);
            let report = winget.apply(&plan, &|_| {});
            let since = AppRecord::since(&[report.apps], WINGET);
            assert_eq!(since.ours, [""; 0]);
            assert_eq!(since.left.len(), 1, "{since:?}");
        }
    }
}

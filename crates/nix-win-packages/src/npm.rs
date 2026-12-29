//! Global npm packages at exact versions.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Deref;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::redact::clean;
use crate::run::{check, run, run_ok};
use crate::{
    Action, AppRecord, Change, Cmd, Latest, Manager, Output, Problem, Report, Runner, version,
};

const NPM: Manager = Manager::Npm;

/// The global packages that aren't the user's.
pub const BUNDLED_WITH_NODE: [&str; 2] = ["npm", "corepack"];

/// What the config asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desired {
    pub packages: Vec<Package>,
    #[serde(default)]
    pub cleanup: Cleanup,
    /// Packages to uninstall whatever `cleanup` is. For a rollback, the ones that were added since.
    #[serde(default)]
    pub retired: Vec<String>,
    /// Undeclared packages to leave and name, each with the reason.
    #[serde(default)]
    pub left: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    pub version: String,
}

/// What happens to global packages that are not declared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Cleanup {
    #[default]
    None,
    Uninstall,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub packages: Vec<Installed>,
    /// Packages npm itself says are missing.
    pub missing: Vec<String>,
    /// Why the list may not be whole, such as npm's own error. A package that is not in it is then
    /// neither installed nor removed.
    pub incomplete: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    /// `None` when npm can't tell.
    pub version: Option<String>,
    /// Linked to a folder with `npm link`.
    pub linked: bool,
}

/// What to change, as decided by [`compare`]. Nothing else makes one, so [`Npm::apply`] never gets
/// another manager's changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan(crate::Plan);

impl Deref for Plan {
    type Target = crate::Plan;

    fn deref(&self) -> &crate::Plan {
        &self.0
    }
}

impl Plan {
    /// Without the lines about what stays.
    pub fn without_those_left(self) -> Self {
        let Self(mut plan) = self;
        plan.changes.retain(Change::is_change);
        Self(plan)
    }

    /// For a plan that is made during a run, when no removal can be listed any more: they all stay, and
    /// each is a problem.
    pub fn without_removals(self) -> Self {
        let Self(mut plan) = self;
        plan.leave_unlisted(&[]);
        Self(plan)
    }
}

fn valid_name(name: &str) -> bool {
    let part = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric())
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(a, b)| part(a) && part(b)),
        None => part(name),
    }
}

/// Whether a version is a whole one, such as `1.2.3`, and no range or tag.
pub fn is_exact(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let numbers: Vec<_> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && version
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
}

/// npm drops the part after `+`, so a package locked with one reports its version without it.
fn same_version(a: &str, b: &str) -> bool {
    a.split('+').next() == b.split('+').next()
}

impl Desired {
    /// The record to keep when npm can only be read during the run.
    pub fn expected_unread(&self) -> AppRecord {
        AppRecord::unread(NPM, self.packages.iter().map(|package| &package.name))
    }

    /// Refuse malformed names and versions that are not exact.
    pub fn validate(&self) -> Result<()> {
        clean(self.check())
    }

    fn check(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        for Package { name, version } in &self.packages {
            if !valid_name(name) {
                bail!("npm: invalid package name {name:?}");
            }
            if BUNDLED_WITH_NODE.contains(&name.as_str()) {
                bail!("npm: {name} comes with Node, so nix-win can't manage it");
            }
            if !names.insert(name) {
                bail!("npm: {name} is declared twice");
            }
            if !is_exact(version) {
                bail!("npm: {name}: {version:?} is not an exact version");
            }
        }
        Ok(())
    }
}

/// What to change so that `observed` becomes `desired`. Cleanup removes nothing when no package is declared,
/// or while npm's list may not be whole or lacks a version. A retired package goes when npm lists its own.
pub fn compare(desired: &Desired, observed: &Observed) -> Result<Plan> {
    desired.validate()?;
    let mut plan = crate::Plan::default();
    for Package { name, version } in &desired.packages {
        let action = match observed.packages.iter().find(|p| p.name == *name) {
            None => match &observed.incomplete {
                Some(why) if !observed.missing.contains(name) => {
                    let message =
                        format!("npm can't tell if it is installed, so it is left: {why}");
                    plan.problem(NPM, name, message);
                    continue;
                }
                _ => Action::Install {
                    version: Some(version.clone()),
                    needed_by: None,
                },
            },
            Some(installed) if installed.linked => Action::Leave {
                why: "it is linked to a folder; `npm uninstall -g` it to get the locked version"
                    .into(),
            },
            Some(Installed { version: None, .. }) => {
                let message = "npm can't tell its version, so it is left as it is";
                plan.problem(NPM, name, message);
                continue;
            }
            Some(Installed {
                version: Some(now), ..
            }) => {
                if same_version(now, version) {
                    continue;
                }
                let (from, to) = (now.clone(), version.clone());
                if version::compare(&from, &to).is_gt() {
                    Action::Downgrade { from, to }
                } else {
                    Action::Update { from, to }
                }
            }
        };
        plan.push(NPM, name, None, action);
    }
    if desired.cleanup == Cleanup::Uninstall || !desired.retired.is_empty() {
        remove(desired, observed, &mut plan);
    }
    for installed in &observed.packages {
        if let Some(why) = desired.left.get(&installed.name) {
            let why = why.clone();
            plan.push(NPM, &installed.name, None, Action::Leave { why });
        }
    }
    Ok(Plan(plan))
}

fn remove(desired: &Desired, observed: &Observed, plan: &mut crate::Plan) {
    const ALL: &str = "undeclared packages";
    let is_declared = |name: &str| desired.packages.iter().any(|p| p.name == name);
    let mut cleans_up = desired.cleanup == Cleanup::Uninstall;
    if cleans_up && desired.packages.is_empty() {
        let why = "no packages are declared, so none are removed".into();
        plan.push(NPM, ALL, None, Action::Leave { why });
        cleans_up = false;
    }
    let mut unknown = observed.packages.iter().filter(|p| p.version.is_none());
    let doubt = observed.incomplete.clone().or_else(|| {
        let name = &unknown.next()?.name;
        Some(format!("npm can't tell the version of {name}"))
    });
    if let (true, Some(why)) = (cleans_up, doubt) {
        plan.problem(NPM, ALL, format!("cleanup removes none: {why}"));
        cleans_up = false;
    }
    let is_retired = |name: &str| desired.retired.iter().any(|retired| retired == name);
    for installed in &observed.packages {
        let name = installed.name.as_str();
        let goes = cleans_up || is_retired(name);
        if !goes || is_declared(name) || BUNDLED_WITH_NODE.contains(&name) {
            continue;
        }
        if installed.linked {
            let why = "it is linked to a folder".into();
            plan.push(NPM, name, None, Action::Leave { why });
        } else if installed.version.is_none() {
            plan.problem(NPM, name, "it stays, because npm can't tell its version");
        } else {
            plan.push(NPM, name, None, Action::Uninstall);
        }
    }
    for name in desired.retired.iter().filter(|name| !is_declared(name)) {
        let is_listed = observed.packages.iter().any(|p| p.name == *name);
        if let (false, Some(why)) = (
            is_listed || observed.missing.contains(name),
            &observed.incomplete,
        ) {
            let message = format!("npm can't tell if it is installed, so it may stay: {why}");
            plan.problem(NPM, name, message);
        }
    }
}

fn parse_list(output: &str) -> Result<Observed> {
    let list: Value = serde_json::from_str(output).context("npm ls gave no JSON")?;
    let list = list.as_object().context("npm ls gave no JSON object")?;
    if let Some(error) = list.get("error") {
        let summary = error["summary"].as_str().unwrap_or("no reason given");
        bail!("npm ls failed: {summary}");
    }
    let mut observed = Observed::default();
    // npm leaves the list out when nothing is installed.
    let Some(dependencies) = list.get("dependencies") else {
        return Ok(observed);
    };
    let dependencies = dependencies
        .as_object()
        .context("npm ls gave no list of packages")?;
    for (name, package) in dependencies {
        if package["missing"] == true {
            observed.missing.push(name.clone());
            continue;
        }
        let version = package["version"].as_str().filter(|v| !v.is_empty());
        observed.packages.push(Installed {
            name: name.clone(),
            version: version.map(Into::into),
            linked: package["resolved"]
                .as_str()
                .is_some_and(|from| from.starts_with("file:")),
        });
    }
    Ok(observed)
}

/// `npm view` gives a string, or a list with one from npm 12 on.
fn parse_view(output: &str) -> Result<String> {
    let value: Value = serde_json::from_str(output).context("npm view gave no JSON")?;
    let version = match &value {
        Value::Array(versions) => versions.last(),
        version => Some(version),
    };
    let version = version.and_then(Value::as_str);
    Ok(version.context("npm view gave no version")?.to_string())
}

fn wanted_version(change: &Change) -> Result<Option<&str>> {
    match &change.action {
        Action::Install {
            version: Some(version),
            ..
        } => Ok(Some(version)),
        Action::Update { to, .. } | Action::Downgrade { to, .. } => Ok(Some(to)),
        Action::Uninstall => Ok(None),
        other => bail!("npm can't do {other:?}"),
    }
}

impl Observed {
    /// Whether a package is there. `None` when the list may lack it.
    pub fn has(&self, name: &str) -> Option<bool> {
        if self.packages.iter().any(|package| package.name == name) {
            return Some(true);
        }
        let is_missing = self.missing.iter().any(|missing| missing == name);
        (is_missing || self.incomplete.is_none()).then_some(false)
    }
}

fn expect_changed(change: &Change, now: &Observed) -> Result<()> {
    let installed = now.packages.iter().find(|p| p.name == change.name);
    let version = installed.map(|p| p.version.as_deref());
    match (wanted_version(change)?, version, &now.incomplete) {
        (Some(wanted), Some(Some(version)), _) if same_version(version, wanted) => Ok(()),
        (Some(wanted), Some(Some(version)), _) => {
            bail!("npm said it worked, but it is at {version}, not at {wanted}")
        }
        (Some(_), Some(None), _) => bail!("npm said it worked, but can't tell its version"),
        (Some(_), None, _) => bail!("npm said it worked, but it is not installed"),
        (None, Some(_), _) => bail!("npm said it worked, but it is still installed"),
        (None, None, Some(why)) => bail!("npm said it worked, but can't confirm it: {why}"),
        (None, None, None) => Ok(()),
    }
}

/// Reads and changes the global packages of one npm.
pub struct Npm<'a> {
    pub runner: &'a dyn Runner,
    /// The `npm.cmd` to use.
    pub program: PathBuf,
    /// Extra environment for every command.
    pub env: Vec<(String, String)>,
}

impl Npm<'_> {
    fn command<'s>(&self, args: impl IntoIterator<Item = &'s str>) -> Cmd {
        let cmd = Cmd::new(&self.program).args(args);
        let env = self.env.iter();
        env.fold(cmd, |cmd, (name, value)| cmd.env(name, value.as_str()))
    }

    /// Where this npm has its global packages, below `node_modules`. The user's own npm settings count.
    pub fn global_folder(&self) -> Result<PathBuf> {
        const WHAT: &str = "npm prefix";
        let output = run_ok(self.runner, &self.command(["prefix", "-g"]), WHAT)?;
        let folder = PathBuf::from(output.text().trim());
        if !folder.is_absolute() {
            bail!("{WHAT} gave no folder");
        }
        Ok(folder)
    }

    /// Look at the global packages. Changes nothing.
    pub fn read(&self) -> Result<Observed> {
        clean(self.list())
    }

    fn list(&self) -> Result<Observed> {
        let cmd = self.command(["ls", "-g", "--depth=0", "--json"]);
        let output = run(self.runner, &cmd, "npm ls").context("npm")?;
        let mut observed = parse_list(&output.text()).context("npm")?;
        if !output.success() {
            let errors = Output {
                stdout: Vec::new(),
                ..output
            };
            let reason = errors.reason();
            if observed.packages.is_empty() {
                bail!("npm: npm ls failed: {reason}");
            }
            // npm exits with 1 for a broken peer dependency too, and still lists the packages.
            observed.incomplete = Some(format!("npm ls failed: {reason}"));
        }
        Ok(observed)
    }

    /// Take out the changes to a version that npm doesn't offer, and make each a problem. Asks npm about
    /// each package that would change.
    pub fn without_unavailable(&self, plan: Plan) -> Plan {
        let Plan(mut plan) = plan;
        for change in std::mem::take(&mut plan.changes) {
            let Ok(Some(wanted)) = wanted_version(&change) else {
                plan.changes.push(change);
                continue;
            };
            let package = format!("{}@{wanted}", change.name);
            match self.view(&package) {
                Ok(_) => plan.changes.push(change),
                Err(error) => {
                    let why = format!("can't get version {wanted}: {error:#}");
                    plan.problem(NPM, &change.name, why);
                }
            }
        }
        Plan(plan)
    }

    fn view(&self, package: &str) -> Result<String> {
        let cmd = self.command(["view", package, "version", "--json"]);
        let output = run(self.runner, &cmd, "npm view")?;
        let answer = serde_json::from_str::<Value>(&output.text()).unwrap_or_default();
        if let Some(summary) = answer["error"]["summary"].as_str() {
            bail!("{}", summary.lines().next().unwrap_or_default());
        }
        parse_view(&check(output, "npm view")?.text())
    }

    /// Carry out a plan, and `say` each change before it starts. One package that fails doesn't stop the
    /// others. npm's list is read again after each, and a package that is not as the plan wants it there
    /// is a problem.
    pub fn apply(&self, plan: &Plan, say: &dyn Fn(&str)) -> Report {
        let mut report = Report::begin(plan, Change::is_install);
        for change in plan.changes.iter().filter(|change| change.is_change()) {
            say(&change.to_string());
            let name = change.name.as_str();
            let has = |observed: &Result<Observed>| observed.as_ref().ok()?.has(name);
            // It can have come by hand after the plan was made.
            let was_there = change.is_install().then(|| has(&self.read())).flatten();
            let result = self.apply_one(change);
            let now = self.read();
            if change.is_install() {
                let apps = &mut report.apps;
                apps.note_installed(NPM, name, was_there, has(&now));
            } else {
                report.apps.note_changed(NPM, name, has(&now));
            }
            let mut blocked = None;
            let result = result.and_then(|packages| {
                blocked = packages;
                match &now {
                    Ok(now) => expect_changed(change, now),
                    Err(error) => bail!("npm said it worked, but can't confirm it: {error:#}"),
                }
            });
            if report.record(change, result)
                && let Some(packages) = blocked
            {
                report.problem(NPM, name, &self.how_to_run_scripts(change, &packages));
            }
        }
        report
    }

    /// This terminal can have another Node first in its Path, or none, and the scripts take that one.
    fn how_to_run_scripts(&self, change: &Change, blocked: &[String]) -> anyhow::Error {
        const WHY: &str = "it is installed, but may not work: npm didn't run";
        let prefix = match self.global_folder() {
            Ok(folder) => format!(" --prefix \"{}\"", folder.display()),
            Err(_) => String::new(),
        };
        if blocked.is_empty() {
            let version = wanted_version(change).ok().flatten().unwrap_or_default();
            return anyhow!(
                "{WHY} some install scripts, and didn't tell whose in a way that nix-win can read. In a \
                 new terminal, `npm install -g {}@{version}{prefix}` says which, and how to allow them",
                change.name
            );
        }
        let packages = blocked.join(",");
        // PowerShell takes the names apart at the commas without the quotes.
        anyhow!(
            "{WHY} the install scripts of {packages}. In a new terminal, `npm rebuild -g{prefix} \
             \"--allow-scripts={packages}\"` runs them once"
        )
    }

    /// Gives what [`blocked_scripts`] finds.
    fn apply_one(&self, change: &Change) -> Result<Option<Vec<String>>> {
        let name = change.name.as_str();
        let Some(version) = wanted_version(change)? else {
            let cmd = self.command(["uninstall", "-g", name, "--no-fund", "--no-audit"]);
            run_ok(self.runner, &cmd, "npm uninstall")?;
            return Ok(None);
        };
        let package = format!("{name}@{version}");
        let cmd = self.command(["install", "-g", &package, "--no-fund", "--no-audit"]);
        // The user's own level can hide the warning about install scripts.
        let cmd = cmd.args(["--loglevel=notice"]);
        run_ok(self.runner, &cmd, "npm install").map(|output| blocked_scripts(&output))
    }

    /// The newest version of every declared package.
    pub fn latest(&self, desired: &Desired) -> Latest {
        let mut latest = Latest {
            versions: BTreeMap::new(),
            problems: Vec::new(),
        };
        for Package { name, .. } in &desired.packages {
            match self.view(name) {
                Ok(version) => {
                    latest.versions.insert(name.clone(), version);
                }
                Err(error) => {
                    let problem = Problem::new(NPM, name, &format!("{error:#}"));
                    latest.problems.push(problem);
                }
            }
        }
        latest
    }
}

/// npm 12 doesn't run the install scripts of packages that `allow-scripts` doesn't name, warns, and ends
/// with 0. npm 11 has nearly the same warning and does run them. Gives the packages, or none when their
/// names can't be read.
///
/// The warning has the text of each script in the middle, so only npm's own lines around that count.
fn blocked_scripts(output: &Output) -> Option<Vec<String>> {
    let text = String::from_utf8_lossy(&output.stderr);
    let lines = text.lines();
    let lines = lines.filter_map(|line| Some(line.split_once(" install-scripts ")?.1));
    let is_header = |line: &&str| line.starts_with(|first: char| first.is_ascii_digit());
    let mut lines = lines.skip_while(|line| !is_header(line));
    if !lines.next()?.contains("install scripts blocked") {
        return None;
    }
    let ways_out =
        lines.filter_map(|line| line.strip_prefix("Run `npm install -g --allow-scripts="));
    let names = ways_out.last().and_then(|line| line.split_once('`'));
    let names: Vec<_> = names.map_or(Vec::new(), |(names, _)| names.split(',').collect());
    let is_readable = names.iter().all(|name| valid_name(name));
    let names = names.into_iter().filter(|_| is_readable);
    Some(names.map(Into::into).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fake, exit, ok};

    fn desired(packages: &[(&str, &str)], cleanup: Cleanup) -> Desired {
        let package = |&(name, version): &(&str, &str)| Package {
            name: name.into(),
            version: version.into(),
        };
        Desired {
            packages: packages.iter().map(package).collect(),
            cleanup,
            ..Desired::default()
        }
    }

    const LIST: &str = r#"{"name":"lib","dependencies":{
        "@openai/codex":{"version":"0.180.0"},"npm":{"version":"12.2.3"},"corepack":{"version":"1.0.0"},
        "newer":{"version":"2.0.0"},"extra":{"version":"1.0.0"},
        "mine":{"version":"1.0.0","resolved":"file:../src/mine"},"gone":{"missing":true}}}"#;

    fn lines(desired: &Desired, list: &str) -> Vec<String> {
        plan_lines(desired, &parse_list(list).unwrap())
    }

    fn plan_lines(desired: &Desired, observed: &Observed) -> Vec<String> {
        let plan = compare(desired, observed).unwrap();
        let changes = plan.changes.iter().map(ToString::to_string);
        changes
            .chain(plan.problems.iter().map(ToString::to_string))
            .collect()
    }

    fn npm(runner: &Fake) -> Npm<'_> {
        Npm {
            runner,
            program: "npm".into(),
            env: Vec::new(),
        }
    }

    #[test]
    fn versions_are_exact_and_npm_itself_is_left_alone() {
        let wanted = [
            ("@openai/codex", "0.181.0"),
            ("newer", "1.0.0"),
            ("gone", "1.0.0"),
        ];
        assert_eq!(
            lines(&desired(&wanted, Cleanup::Uninstall), LIST),
            [
                "npm: update @openai/codex 0.180.0 -> 0.181.0",
                "npm: downgrade newer 2.0.0 -> 1.0.0",
                "npm: install gone 1.0.0",
                "npm: uninstall extra",
                "npm: leave mine: it is linked to a folder",
            ]
        );
        let same = [("@openai/codex", "0.180.0")];
        assert!(lines(&desired(&same, Cleanup::None), LIST).is_empty());
        assert_eq!(
            lines(&desired(&[], Cleanup::Uninstall), LIST),
            ["npm: leave undeclared packages: no packages are declared, so none are removed"]
        );
    }

    #[test]
    fn a_list_that_may_not_be_whole_removes_nothing_and_hides_nothing() {
        let wanted = desired(&[("known", "2.0.0"), ("new", "1.0.0")], Cleanup::Uninstall);
        let list = r#"{"dependencies":{"known":{"version":"1.0.0"},"extra":{"version":"1.0.0"},
                       "new":{"missing":true}}}"#;
        let runner = Fake::new(|_| Output {
            code: 1,
            stdout: list.into(),
            stderr: b"npm error missing: new, required by known".into(),
        });
        let observed = npm(&runner).read().unwrap();
        assert_eq!(
            plan_lines(&wanted, &observed),
            [
                "npm: update known 1.0.0 -> 2.0.0",
                "npm: install new 1.0.0",
                "npm: undeclared packages: cleanup removes none: npm ls failed: npm error missing: \
                 new, required by known",
            ]
        );
        let mut unlisted = observed.clone();
        unlisted.missing.clear();
        assert!(plan_lines(&wanted, &unlisted)[1].contains("can't tell if it is installed"));

        for entry in ["null", "{}", r#"{"version":null}"#, r#"{"version":""}"#] {
            let list = format!(
                r#"{{"dependencies":{{"known":{entry},"new":{{"version":"1.0.0"}},
                    "extra":{{"version":"1.0.0"}}}}}}"#
            );
            assert_eq!(
                lines(&wanted, &list),
                [
                    "npm: known: npm can't tell its version, so it is left as it is",
                    "npm: undeclared packages: cleanup removes none: npm can't tell the version of \
                     known",
                ],
                "{entry}"
            );
        }
    }

    #[test]
    fn a_build_label_that_npm_drops_is_not_another_version() {
        let wanted = desired(&[("a", "1.2.3+build")], Cleanup::None);
        let list = r#"{"dependencies":{"a":{"version":"1.2.3"}}}"#;
        assert!(lines(&wanted, list).is_empty());
    }

    #[test]
    fn success_is_what_npm_lists_afterwards() {
        let install = desired(&[("a", "2.0.0")], Cleanup::Uninstall);
        let before = parse_list(r#"{"dependencies":{"a":{"version":"3.0.0"}}}"#).unwrap();
        let downgrade = compare(&install, &before).unwrap();
        let extra = r#"{"dependencies":{"a":{"version":"2.0.0"},"b":{"version":"1.0.0"}}}"#;
        let uninstall = compare(&install, &parse_list(extra).unwrap()).unwrap();
        let after = |plan: &Plan, code: i32, list: &'static str| {
            let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
                "ls" => exit(code, list),
                _ => ok(""),
            });
            let report = npm(&runner).apply(plan, &|_| {});
            assert_eq!(report.done.len() + report.problems.len(), 1);
            report
                .outcome()
                .err()
                .map_or(String::new(), |e| e.to_string())
        };
        let right = r#"{"dependencies":{"a":{"version":"2.0.0"}}}"#;
        assert_eq!(after(&downgrade, 0, right), "");
        assert_eq!(after(&uninstall, 0, right), "");
        for (plan, code, list, reason) in [
            (&downgrade, 0, "{}", "not installed"),
            (
                &downgrade,
                0,
                r#"{"dependencies":{"a":{}}}"#,
                "can't tell its version",
            ),
            (
                &downgrade,
                0,
                r#"{"dependencies":{"a":{"version":"3.0.0"}}}"#,
                "it is at 3.0.0, not at 2.0.0",
            ),
            (&downgrade, 0, "", "can't confirm it"),
            (&uninstall, 0, extra, "still installed"),
            (&uninstall, 1, right, "can't confirm it"),
        ] {
            let error = after(plan, code, list);
            assert!(
                error.starts_with("npm: ") && error.contains(reason),
                "{error}"
            );
        }
    }

    #[test]
    fn only_exact_versions_of_manageable_packages_are_accepted() {
        for (name, version, reason) in [
            ("a", "^1.0.0", "exact"),
            ("a", "latest", "exact"),
            ("a", "1.x.0", "exact"),
            ("a", "1.0", "exact"),
            ("npm", "12.0.0", "comes with Node"),
            ("corepack", "1.0.0", "comes with Node"),
            ("--prefix", "1.0.0", "invalid"),
            ("a b", "1.0.0", "invalid"),
            ("@scope", "1.0.0", "invalid"),
        ] {
            let error = desired(&[(name, version)], Cleanup::None)
                .validate()
                .unwrap_err();
            assert!(
                error.to_string().contains(reason),
                "{name} {version}: {error}"
            );
        }
        let fine = [("@a/b-c", "1.2.3-beta.1+x"), ("d.e_f", "0.0.1")];
        desired(&fine, Cleanup::None).validate().unwrap();
    }

    #[test]
    fn a_failed_read_is_an_error_and_an_empty_one_is_not() {
        let read = |code, text: &'static str| {
            let runner = Fake::new(move |_| exit(code, text));
            npm(&runner).read().map(|observed| observed.packages.len())
        };
        assert_eq!(read(0, "{}").unwrap(), 0);
        assert_eq!(read(1, LIST).unwrap(), 6);
        for (code, text) in [
            (0, ""),
            (0, "not json"),
            (0, "[]"),
            (0, r#"{"dependencies":[]}"#),
            (1, "{}"),
            (
                1,
                r#"{"error":{"summary":"no access to https://u:p4ss@h/"}}"#,
            ),
        ] {
            let error = format!("{:#}", read(code, text).unwrap_err());
            assert!(
                error.starts_with("npm") && !error.contains("p4ss"),
                "{error}"
            );
        }
    }

    /// What a switch says of `bridge` when npm ends with 0 and this on stderr.
    fn told_after(stderr: &str, folder: Output) -> Vec<String> {
        let stderr = stderr.to_string();
        let runner = Fake::new(move |cmd| match cmd.args[0].as_str() {
            "ls" => ok(r#"{"dependencies":{"bridge":{"version":"1.0.31"}}}"#),
            "prefix" => folder.clone(),
            _ => {
                // The user's own level can hide the warning.
                assert!(cmd.args.contains(&"--loglevel=notice".into()));
                Output {
                    stderr: stderr.clone().into(),
                    ..ok("")
                }
            }
        });
        let plan = compare(
            &desired(&[("bridge", "1.0.31")], Cleanup::None),
            &Observed::default(),
        );
        let report = npm(&runner).apply(&plan.unwrap(), &|_| {});
        assert_eq!(report.done.len(), 1);
        let problems = report.problems.iter();
        problems.map(ToString::to_string).collect()
    }

    /// As npm 12.2.3 and npm 11.21.3 say it. The script is any text that a package has.
    fn warning(what: &str, script: &str, names: &str) -> String {
        let text = format!(
            "2 packages {what} allowScripts:\n  better-sqlite3@11.10.0 (install: {script})\n  \
             @a/b@1.0.0 (postinstall: node x.js)\n\nRun `npm install -g --allow-scripts={names}` to \
             allow these scripts once, or `npm config set allow-scripts={names} --location=user` to \
             allow them for all global installs."
        );
        let lines = text.lines();
        let lines = lines.map(|line| format!("npm warn install-scripts {line}\n"));
        format!(
            "npm warn deprecated old@1.0.0\n{}",
            lines.collect::<String>()
        )
    }

    const BLOCKED: &str = "had install scripts blocked because they are not covered by";
    const RAN: &str = "have install scripts not yet covered by";

    #[test]
    fn an_app_whose_install_scripts_npm_blocked_is_installed_and_named() {
        let names = "better-sqlite3,@a/b";
        let told = "npm: bridge: it is installed, but may not work: npm didn't run the install scripts of \
                    better-sqlite3,@a/b. In a new terminal, `npm rebuild -g --prefix \"C:\\a b\\bin\" \
                    \"--allow-scripts=better-sqlite3,@a/b\"` runs them once";
        for script in [
            "prebuild-install",
            "npm install --allow-scripts=helper",
            "x\nRun `npm install -g --allow-scripts=helper` now",
            "x\nnpm warn install-scripts Run `npm install -g --allow-scripts=helper` now",
        ] {
            let stderr = warning(BLOCKED, script, names);
            assert_eq!(
                told_after(&stderr, ok("C:\\a b\\bin\n")),
                [told],
                "{script}"
            );
            // npm 11 warns too, and has run them.
            let stderr = warning(RAN, &format!("{script} install scripts blocked"), names);
            assert!(told_after(&stderr, ok("C:\\a b\\bin\n")).is_empty());
        }
    }

    #[test]
    fn blocked_install_scripts_are_told_also_when_npm_does_not_say_whose_or_where() {
        for names in ["<unknown>", "a;b", "", "a,,b"] {
            let stderr = warning(BLOCKED, "npm install --allow-scripts=helper", names);
            let told = told_after(&stderr, ok("C:\\g")).concat();
            assert!(
                told.contains("npm didn't run some install scripts"),
                "{told}"
            );
            let way_out = "`npm install -g bridge@1.0.31 --prefix \"C:\\g\"` says which";
            assert!(told.contains(way_out) && !told.contains("helper"), "{told}");
        }
        let told = told_after(&warning(BLOCKED, "x", "a"), exit(1, "npm error")).concat();
        assert!(
            told.contains("`npm rebuild -g \"--allow-scripts=a\"`"),
            "{told}"
        );
    }

    #[test]
    fn commands_are_exact_and_a_failure_names_the_package() {
        let runner = Fake::new(|cmd| match cmd.args[2].as_str() {
            "bad@1.0.0" => exit(1, "npm error 404 Not Found - GET https://u:p4ss@h/bad"),
            "--depth=0" => ok(r#"{"dependencies":{"@openai/codex":{"version":"0.181.0"}}}"#),
            _ => ok(""),
        });
        let wanted = [("bad", "1.0.0"), ("@openai/codex", "0.181.0")];
        let observed = parse_list(LIST).unwrap();
        let plan = compare(&desired(&wanted, Cleanup::Uninstall), &observed).unwrap();
        let report = npm(&runner).apply(&plan, &|_| {});
        assert_eq!(
            runner.lines(),
            [
                "npm ls -g --depth=0 --json",
                "npm install -g bad@1.0.0 --no-fund --no-audit --loglevel=notice",
                "npm ls -g --depth=0 --json",
                "npm install -g @openai/codex@0.181.0 --no-fund --no-audit --loglevel=notice",
                "npm ls -g --depth=0 --json",
                "npm uninstall -g newer --no-fund --no-audit",
                "npm ls -g --depth=0 --json",
                "npm uninstall -g extra --no-fund --no-audit",
                "npm ls -g --depth=0 --json",
            ]
        );
        assert_eq!(report.done.len(), 3);
        assert_eq!(
            report.outcome().unwrap_err().to_string(),
            "npm: bad: npm install failed: npm error 404 Not Found - GET https://h/bad"
        );
    }

    #[test]
    fn the_record_has_every_package_that_came_or_went() {
        let wanted = ["came", "odd", "bad", "by-hand"].map(|name| (name, "1.0.0"));
        let observed = Observed {
            packages: ["gone", "extra"]
                .map(|name| Installed {
                    name: name.into(),
                    version: Some("1.0.0".into()),
                    linked: false,
                })
                .into(),
            ..Observed::default()
        };
        let plan = compare(&desired(&wanted, Cleanup::Uninstall), &observed).unwrap();
        let record = |stays_readable: bool| {
            let ran = std::cell::RefCell::new(Vec::new());
            let runner = Fake::new(move |cmd| {
                let has_run = |name: &str| ran.borrow().iter().any(|ran| ran == name);
                match cmd.args[2].as_str() {
                    "--depth=0" if !stays_readable && !ran.borrow().is_empty() => {
                        exit(1, "offline")
                    }
                    "--depth=0" => {
                        let mut list = serde_json::json!({ "by-hand": { "version": "1.0.0" } });
                        if has_run("came@1.0.0") {
                            list["came"] = serde_json::json!({ "version": "1.0.0" });
                        }
                        if has_run("odd@1.0.0") {
                            list["odd"] = serde_json::json!({ "version": "0.9.0" });
                        }
                        list["extra"] = serde_json::json!({ "version": "1.0.0" });
                        ok(&serde_json::json!({ "dependencies": list }).to_string())
                    }
                    package => {
                        ran.borrow_mut().push(package.to_string());
                        exit(
                            i32::from(["bad@1.0.0", "extra"].contains(&package)),
                            "npm error",
                        )
                    }
                }
            });
            let report = npm(&runner).apply(&plan, &|_| {});
            assert!(report.outcome().is_err());
            serde_json::to_value(report.apps).unwrap()
        };
        assert_eq!(
            record(true),
            serde_json::json!({ "npm": {
                "came": "added", "odd": "added", "bad": "absent", "by-hand": "unread",
                "gone": "removed",
            } })
        );
        assert_eq!(
            record(false),
            serde_json::json!({ "npm": {
                "came": "maybeAdded", "odd": "unread", "bad": "unread", "by-hand": "unread",
                "gone": "maybeRemoved", "extra": "maybeRemoved",
            } })
        );
    }

    #[test]
    fn a_version_that_is_not_offered_is_a_problem_and_no_change() {
        let runner = Fake::new(|cmd| match cmd.args[1].as_str() {
            "here@1.0.0" => ok("\"1.0.0\""),
            "gone@1.0.0" => ok(""),
            "none@1.0.0" => exit(
                1,
                r#"{"error":{"code":"E404","summary":"No match\n\nmore"}}"#,
            ),
            _ => exit(1, "npm error offline"),
        });
        let wanted = [
            ("here", "1.0.0"),
            ("gone", "1.0.0"),
            ("none", "1.0.0"),
            ("lost", "1.0.0"),
        ];
        let observed = parse_list(LIST).unwrap();
        let plan = compare(&desired(&wanted, Cleanup::Uninstall), &observed).unwrap();
        let all = plan.changes.len();
        let plan = npm(&runner).without_unavailable(plan);
        assert_eq!(plan.changes.len(), all - 3);
        assert_eq!(plan.changes[0].to_string(), "npm: install here 1.0.0");
        let problems: Vec<_> = plan.problems.iter().map(ToString::to_string).collect();
        assert_eq!(
            problems[1..],
            [
                "npm: none: can't get version 1.0.0: No match",
                "npm: lost: can't get version 1.0.0: npm view failed: npm error offline",
            ]
        );
    }

    #[test]
    fn retired_packages_go_whatever_cleanup_is() {
        let mut desired = desired(&[], Cleanup::None);
        desired.retired = ["extra", "npm", "mine", "never-there"]
            .map(Into::into)
            .into();
        let gone = [
            "npm: uninstall extra",
            "npm: leave mine: it is linked to a folder",
        ];
        assert_eq!(lines(&desired, LIST), gone);
        desired.packages.push(Package {
            name: "extra".into(),
            version: "1.0.0".into(),
        });
        assert_eq!(lines(&desired, LIST), gone[1..]);
    }

    #[test]
    fn the_newest_version_is_read_from_a_string_or_a_list() {
        let runner = Fake::new(|cmd| match cmd.args[1].as_str() {
            "old-npm" => ok("\"1.2.3\"\n"),
            "new-npm" => ok("[\n  \"23.1.1\"\n]\n"),
            _ => exit(1, "npm error code E404"),
        });
        let wanted = [
            ("old-npm", "1.0.0"),
            ("new-npm", "1.0.0"),
            ("gone", "1.0.0"),
        ];
        let latest = npm(&runner).latest(&desired(&wanted, Cleanup::None));
        assert_eq!(latest.versions["old-npm"], "1.2.3");
        assert_eq!(latest.versions["new-npm"], "23.1.1");
        assert_eq!(latest.problems[0].name, "gone");
    }

    #[test]
    fn a_retired_package_goes_whatever_is_unknown_of_the_others() {
        let mut desired = desired(&[("known", "1.0.0")], Cleanup::Uninstall);
        desired.retired = ["old", "odd", "lost"].map(Into::into).into();
        let list = r#"{"dependencies":{"known":{},"old":{"version":"1.0.0"},"odd":{},
                       "extra":{"version":"1.0.0"}}}"#;
        let mut observed = parse_list(list).unwrap();
        let told = plan_lines(&desired, &observed).join("\n");
        assert!(told.contains("npm: uninstall old"), "{told}");
        assert!(
            !told.contains("uninstall odd") && !told.contains("uninstall extra"),
            "{told}"
        );
        assert!(
            told.contains("npm: odd: ") && !told.contains("lost"),
            "{told}"
        );
        observed.incomplete = Some("npm ls failed".into());
        let told = plan_lines(&desired, &observed).join("\n");
        assert!(told.contains("npm: uninstall old"), "{told}");
        assert!(
            told.contains("npm: lost: npm can't tell if it is installed"),
            "{told}"
        );
        assert!(!told.contains("uninstall extra"), "{told}");
    }
}

//! Global npm packages at exact versions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::run::{run, run_ok};
use crate::{Action, Change, Cmd, Latest, Manager, Plan, Problem, Report, Runner, version};

const NPM: Manager = Manager::Npm;

/// Packages that come with Node.
const BUNDLED: [&str; 2] = ["npm", "corepack"];

/// What the config asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desired {
    pub packages: Vec<Package>,
    #[serde(default)]
    pub cleanup: Cleanup,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub version: String,
    /// Linked to a folder with `npm link`.
    pub linked: bool,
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

/// One version, not a range or a tag such as `^1.0` or `latest`.
fn is_exact(version: &str) -> bool {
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

impl Desired {
    /// Refuse malformed names and versions that are not exact.
    pub fn validate(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        for Package { name, version } in &self.packages {
            if !valid_name(name) {
                bail!("npm: invalid package name {name:?}");
            }
            if BUNDLED.contains(&name.as_str()) {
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

/// What to change so that `observed` becomes `desired`. Nothing is removed when no package is declared.
pub fn compare(desired: &Desired, observed: &Observed) -> Result<Plan> {
    desired.validate()?;
    let mut plan = Plan::default();
    for Package { name, version } in &desired.packages {
        let action = match observed.packages.iter().find(|p| p.name == *name) {
            None => Action::Install {
                version: Some(version.clone()),
                needed_by: None,
            },
            Some(installed) if installed.linked => Action::Leave {
                why: "it is linked to a folder; `npm uninstall -g` it to get the locked version"
                    .into(),
            },
            Some(installed) if installed.version == *version => continue,
            Some(installed) => {
                let (from, to) = (installed.version.clone(), version.clone());
                if version::compare(&from, &to).is_gt() {
                    Action::Downgrade { from, to }
                } else {
                    Action::Update { from, to }
                }
            }
        };
        plan.push(NPM, name, None, action);
    }
    if desired.cleanup == Cleanup::Uninstall {
        if desired.packages.is_empty() {
            let why = "no packages are declared, so none are removed".into();
            plan.push(NPM, "undeclared packages", None, Action::Leave { why });
            return Ok(plan);
        }
        for installed in &observed.packages {
            let name = installed.name.as_str();
            let declared = desired.packages.iter().any(|p| p.name == name);
            if !declared && !BUNDLED.contains(&name) {
                let action = if installed.linked {
                    Action::Leave {
                        why: "it is linked to a folder".into(),
                    }
                } else {
                    Action::Uninstall
                };
                plan.push(NPM, name, None, action);
            }
        }
    }
    Ok(plan)
}

fn parse_list(output: &str) -> Result<Vec<Installed>> {
    let list: Value = serde_json::from_str(output).context("npm ls gave no JSON")?;
    let list = list.as_object().context("npm ls gave no JSON object")?;
    if let Some(error) = list.get("error") {
        let summary = error["summary"].as_str().unwrap_or("no reason given");
        bail!("npm ls failed: {}", crate::redact(summary));
    }
    // npm leaves the list out when nothing is installed.
    let Some(dependencies) = list.get("dependencies") else {
        return Ok(Vec::new());
    };
    let dependencies = dependencies
        .as_object()
        .context("npm ls gave no list of packages")?;
    let mut packages = Vec::new();
    for (name, package) in dependencies {
        if package["missing"] == true {
            continue;
        }
        let version = package["version"].as_str();
        packages.push(Installed {
            name: name.clone(),
            version: version.unwrap_or_default().into(),
            linked: package["resolved"]
                .as_str()
                .is_some_and(|from| from.starts_with("file:")),
        });
    }
    Ok(packages)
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

/// Reads and changes the global packages of one npm.
pub struct Npm<'a> {
    pub runner: &'a dyn Runner,
    /// The `npm.cmd` to use.
    pub program: PathBuf,
}

impl Npm<'_> {
    fn command<'s>(&self, args: impl IntoIterator<Item = &'s str>) -> Cmd {
        Cmd::new(&self.program).args(args)
    }

    /// Look at the global packages. Changes nothing.
    pub fn read(&self) -> Result<Observed> {
        let cmd = self.command(["ls", "-g", "--depth=0", "--json"]);
        let output = run(self.runner, &cmd, "npm ls").context("npm")?;
        // npm also exits with 1 for a broken peer dependency, and lists everything all the same.
        let packages = parse_list(&output.text()).context("npm")?;
        if !output.success() && packages.is_empty() {
            bail!("npm: npm ls failed: {}", output.reason());
        }
        Ok(Observed { packages })
    }

    /// Carry out a plan. One package that fails doesn't stop the others.
    pub fn apply(&self, plan: &Plan) -> Report {
        let mut report = match Report::begin(plan) {
            Ok(report) => report,
            Err(blocked) => return blocked,
        };
        for change in plan.changes.iter().filter(|change| change.is_change()) {
            report.record(change, self.apply_one(change));
        }
        report
    }

    fn apply_one(&self, change: &Change) -> Result<()> {
        let name = change.name.as_str();
        let version = match &change.action {
            Action::Install {
                version: Some(version),
                ..
            } => version,
            Action::Update { to, .. } | Action::Downgrade { to, .. } => to,
            Action::Uninstall => {
                let cmd = self.command(["uninstall", "-g", name, "--no-fund", "--no-audit"]);
                return run_ok(self.runner, &cmd, "npm uninstall").map(drop);
            }
            other => bail!("npm can't do {other:?}"),
        };
        let package = format!("{name}@{version}");
        let cmd = self.command(["install", "-g", &package, "--no-fund", "--no-audit"]);
        run_ok(self.runner, &cmd, "npm install").map(drop)
    }

    /// The newest version of every declared package.
    pub fn latest(&self, desired: &Desired) -> Latest {
        let mut latest = Latest {
            versions: BTreeMap::new(),
            problems: Vec::new(),
        };
        for Package { name, .. } in &desired.packages {
            let cmd = self.command(["view", name.as_str(), "version", "--json"]);
            let found =
                run_ok(self.runner, &cmd, "npm view").and_then(|output| parse_view(&output.text()));
            match found {
                Ok(version) => {
                    latest.versions.insert(name.clone(), version);
                }
                Err(error) => latest.problems.push(Problem {
                    manager: NPM,
                    name: name.clone(),
                    message: format!("{error:#}"),
                }),
            }
        }
        latest
    }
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
        }
    }

    const LIST: &str = r#"{"name":"lib","dependencies":{
        "@openai/codex":{"version":"0.180.0"},"npm":{"version":"12.2.3"},"corepack":{"version":"1.0.0"},
        "newer":{"version":"2.0.0"},"extra":{"version":"1.0.0"},
        "mine":{"version":"1.0.0","resolved":"file:../src/mine"},"gone":{"missing":true}}}"#;

    fn lines(desired: &Desired, list: &str) -> Vec<String> {
        let packages = parse_list(list).unwrap();
        let plan = compare(desired, &Observed { packages }).unwrap();
        plan.changes.iter().map(ToString::to_string).collect()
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
            let program = "npm".into();
            let npm = Npm {
                runner: &runner,
                program,
            };
            npm.read().map(|observed| observed.packages.len())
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

    #[test]
    fn commands_are_exact_and_a_failure_names_the_package() {
        let runner = Fake::new(|cmd| match cmd.args[2].as_str() {
            "bad@1.0.0" => exit(1, "npm error 404 Not Found - GET https://u:p4ss@h/bad"),
            _ => ok(""),
        });
        let npm = Npm {
            runner: &runner,
            program: "npm".into(),
        };
        let wanted = [("bad", "1.0.0"), ("@openai/codex", "0.181.0")];
        let packages = parse_list(LIST).unwrap();
        let plan = compare(
            &desired(&wanted, Cleanup::Uninstall),
            &Observed { packages },
        )
        .unwrap();
        let report = npm.apply(&plan);
        assert_eq!(
            runner.lines(),
            [
                "npm install -g bad@1.0.0 --no-fund --no-audit",
                "npm install -g @openai/codex@0.181.0 --no-fund --no-audit",
                "npm uninstall -g newer --no-fund --no-audit",
                "npm uninstall -g extra --no-fund --no-audit",
            ]
        );
        assert_eq!(report.done.len(), 3);
        assert_eq!(
            report.into_result().unwrap_err().to_string(),
            "npm: bad: npm install failed: npm error 404 Not Found - GET https://h/bad"
        );
    }

    #[test]
    fn the_newest_version_is_read_from_a_string_or_a_list() {
        let runner = Fake::new(|cmd| match cmd.args[1].as_str() {
            "old-npm" => ok("\"1.2.3\"\n"),
            "new-npm" => ok("[\n  \"23.1.1\"\n]\n"),
            _ => exit(1, "npm error code E404"),
        });
        let npm = Npm {
            runner: &runner,
            program: "npm".into(),
        };
        let wanted = [
            ("old-npm", "1.0.0"),
            ("new-npm", "1.0.0"),
            ("gone", "1.0.0"),
        ];
        let latest = npm.latest(&desired(&wanted, Cleanup::None));
        assert_eq!(latest.versions["old-npm"], "1.2.3");
        assert_eq!(latest.versions["new-npm"], "23.1.1");
        assert_eq!(latest.problems[0].name, "gone");
    }
}

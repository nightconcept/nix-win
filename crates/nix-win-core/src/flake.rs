//! Evaluates `windowsConfigurations.<host>` of a flake with the inputs its lock names.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::fetch::{Fetcher, check_folder};
use crate::lock::{InputRef, Lock, Source};
use crate::nova::NovaNix;
use crate::redact::redact;

const CALL_FLAKE: &str = include_str!("nix/call-flake.nix");
const DECLARED_INPUTS: &str = include_str!("nix/declared-inputs.nix");

/// `call-flake.nix` ends an evaluation with this, the node's name and a colon.
const FETCH_MARKER: &str = "nix-win:fetch:";

pub struct FlakeRef {
    pub dir: PathBuf,
    pub host: Option<String>,
}

impl FlakeRef {
    /// Read `<path>#<host>`; either part may be left out.
    pub fn parse(text: &str) -> Result<Self> {
        let (path, host) = match text.split_once('#') {
            Some((path, host)) => (path, Some(host).filter(|host| !host.is_empty())),
            None => (text, None),
        };
        let path = path.strip_prefix("path:").unwrap_or(path);
        // A drive is one letter. The URL isn't repeated, since it may hold a login.
        let scheme = path.split(':').next().unwrap_or("");
        if scheme.len() > 1 && scheme.len() < path.len() {
            bail!("--flake takes a folder on this PC, such as .#host, and not a URL");
        }
        let path = Path::new(if path.is_empty() { "." } else { path });
        if !path.join("flake.nix").is_file() {
            bail!(
                "{} has no flake.nix. --flake takes a folder on this PC, such as .#{}",
                path.display(),
                host.unwrap_or("host")
            );
        }
        Ok(Self {
            dir: std::path::absolute(path)?,
            host: host.map(str::to_string),
        })
    }
}

/// Evaluate a host to the plan its Nix modules make. `host` is what the PC is called when the
/// flake reference names none.
pub fn evaluate(
    flake: &FlakeRef,
    computer: &str,
    nova: &NovaNix,
    cache: &Path,
    say: &dyn Fn(&str),
) -> Result<Value> {
    let work = work_folder(cache)?;
    let lock = Lock::read(&flake.dir)?;
    check_lock(&flake.dir, &lock, nova, work.path())?;

    let host = match &flake.host {
        Some(host) => host.clone(),
        None => computer.to_string(),
    };
    let result = run(flake, &lock, &host, nova, cache, work.path(), say)?;
    if let Some(plan) = result.get("plan") {
        return Ok(plan.clone());
    }

    let hosts: Vec<String> = serde_json::from_value(result["hosts"].clone())
        .context("nova-nix gave an answer nix-win can't read")?;
    // Windows shows its name in capitals.
    let same = hosts.iter().find(|name| name.eq_ignore_ascii_case(&host));
    if let (None, Some(name)) = (&flake.host, same) {
        let result = run(flake, &lock, name, nova, cache, work.path(), say)?;
        return Ok(result["plan"].clone());
    }
    let known = match hosts.as_slice() {
        [] => "it has none".to_string(),
        names => format!("it has {}", names.join(", ")),
    };
    bail!(
        "{} has no windowsConfigurations.{host}; {known}",
        flake.dir.join("flake.nix").display()
    )
}

fn work_folder(cache: &Path) -> Result<tempfile::TempDir> {
    let dir = cache.join("tmp");
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to make {}", dir.display()))?;
    tempfile::tempdir_in(&dir).with_context(|| format!("failed to write to {}", dir.display()))
}

fn run(
    flake: &FlakeRef,
    lock: &Lock,
    host: &str,
    nova: &NovaNix,
    cache: &Path,
    work: &Path,
    say: &dyn Fn(&str),
) -> Result<Value> {
    let fetcher = Fetcher::new(cache);
    let mut trees = BTreeMap::new();
    for name in lock.nodes.keys().filter(|name| **name != lock.root) {
        // A node nix-win can't fetch matters only if the evaluation wants it.
        if matches!(
            lock.source(name),
            Ok(Source::Archive { .. } | Source::Git { .. })
        ) && let Some(dir) = fetcher.cached(lock, name)?
        {
            trees.insert(name.clone(), dir);
        }
    }
    trees.insert(lock.root.clone(), flake.dir.clone());

    std::fs::write(work.join("call-flake.nix"), CALL_FLAKE)?;
    let entry = work.join("entry.nix");
    std::fs::write(
        &entry,
        "import ./call-flake.nix (builtins.fromJSON (builtins.readFile ./args.json))\n",
    )?;
    loop {
        let args = arguments(lock, &trees, host)?;
        std::fs::write(work.join("args.json"), serde_json::to_vec(&args)?)?;
        let output = nova.eval(&entry)?;
        let errors = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            for line in errors.lines().filter(|line| !line.trim().is_empty()) {
                say(line);
            }
            check_inner_follows(&flake.dir, lock, &trees, nova, work)?;
            return serde_json::from_slice(&output.stdout)
                .context("nova-nix gave an answer that isn't JSON");
        }
        match wanted_input(&errors, lock).filter(|name| !trees.contains_key(*name)) {
            Some(name) => {
                if let (Some(dir), _) = folder(lock, &trees, name, 0)? {
                    check_folder(name, &dir, lock.nar_hash(name)?)?;
                    trees.insert(name.to_string(), dir);
                    continue;
                }
                say(&format!("Fetching the input {name}"));
                let fetched = fetcher.fetch(lock, name)?;
                if !fetched.left_out.is_empty() {
                    say(&format!(
                        "note: {name} has files that Windows can't hold, so they are left out: {}",
                        fetched.left_out.join(", ")
                    ));
                }
                trees.insert(name.to_string(), fetched.dir);
            }
            None => {
                bail!(
                    "nova-nix can't evaluate {}\n{}",
                    flake.dir.display(),
                    explained(&errors, nova.show_trace)
                )
            }
        }
    }
}

/// nova-nix writes the steps that led to an error first, often hundreds of them.
fn explained(errors: &str, show_trace: bool) -> String {
    let lines: Vec<&str> = errors.trim().lines().collect();
    let last = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with("error:"))
        .unwrap_or(0);
    if show_trace || last == 0 {
        return lines.join("\n");
    }
    // Some messages name nothing, such as "infinite recursion encountered".
    let option = lines[..last]
        .iter()
        .rfind(|line| line.contains("while evaluating the option"));
    let message: Vec<&str> = lines[last..]
        .iter()
        .chain(option)
        .map(|line| line.trim())
        .collect();
    format!(
        "{}\n(--show-trace shows what led to it)",
        message.join("\n")
    )
}

fn wanted_input<'a>(errors: &str, lock: &'a Lock) -> Option<&'a str> {
    let (_, rest) = errors.split_once(FETCH_MARKER)?;
    let (name, _) = rest.split_once(':')?;
    lock.nodes
        .get_key_value(name)
        .map(|(name, _)| name.as_str())
}

#[derive(Serialize)]
struct NodeArgs<'a> {
    path: Option<String>,
    fetch: &'a str,
    flake: bool,
    inputs: BTreeMap<&'a str, &'a str>,
    info: Map<String, Value>,
    bucket: Value,
}

fn arguments(lock: &Lock, trees: &BTreeMap<String, PathBuf>, host: &str) -> Result<Value> {
    let mut nodes = BTreeMap::new();
    for (name, node) in &lock.nodes {
        let empty = Map::new();
        let locked = node.locked.as_ref().unwrap_or(&empty);
        let (path, fetch) = locate(lock, trees, name, 0)?;
        nodes.insert(
            name,
            NodeArgs {
                path: path.map(|dir| with_slashes(&dir)),
                fetch,
                flake: node.flake.unwrap_or(true),
                inputs: lock.inputs_of(name)?,
                info: source_info(locked),
                bucket: match lock.repository(name) {
                    Ok(repository) => serde_json::to_value(repository)?,
                    Err(e) => json!({ "error": redact(&format!("{e:#}")) }),
                },
            },
        );
    }
    Ok(json!({ "root": lock.root, "host": host, "nodes": nodes }))
}

/// Where the flake of an input is, or the input that has to be fetched or checked first.
fn locate<'a>(
    lock: &'a Lock,
    trees: &BTreeMap<String, PathBuf>,
    name: &'a str,
    depth: usize,
) -> Result<(Option<PathBuf>, &'a str)> {
    let (tree, fetch) = folder(lock, trees, name, depth)?;
    let locked = lock.node(name)?.locked.as_ref();
    let has = |key| locked.and_then(|locked| locked.get(key));
    if tree.is_some() && !trees.contains_key(name) && has("narHash").is_some() {
        return Ok((None, name));
    }
    let dir = has("dir").and_then(Value::as_str).unwrap_or("");
    Ok((tree.map(|tree| below(tree, dir)), fetch))
}

/// Like `locate`, for an input's tree, and without asking for its own `narHash` to be checked.
/// A relative input is inside its parent's tree, so what has to be fetched for it is the parent.
fn folder<'a>(
    lock: &'a Lock,
    trees: &BTreeMap<String, PathBuf>,
    name: &'a str,
    depth: usize,
) -> Result<(Option<PathBuf>, &'a str)> {
    if depth > lock.nodes.len() {
        bail!("the input '{name}' in flake.lock is inside itself");
    }
    if let Some(tree) = trees.get(name) {
        return Ok((Some(tree.clone()), name));
    }
    let Ok(Source::Relative { parent, path }) = lock.source(name) else {
        return Ok((None, name));
    };
    let (parent, _) = lock.nodes.get_key_value(&parent).context("no such input")?;
    let (base, fetch) = locate(lock, trees, parent, depth + 1)?;
    Ok((base.map(|base| below(base, &path)), fetch))
}

fn below(mut folder: PathBuf, path: &str) -> PathBuf {
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                folder.pop();
            }
            part => folder.push(part),
        }
    }
    folder
}

fn with_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn source_info(locked: &Map<String, Value>) -> Map<String, Value> {
    let mut info = Map::new();
    for key in ["narHash", "rev", "revCount", "lastModified"] {
        if let Some(value) = locked.get(key) {
            info.insert(key.into(), value.clone());
        }
    }
    if let Some(rev) = locked.get("rev").and_then(Value::as_str) {
        info.insert(
            "shortRev".into(),
            rev.chars().take(7).collect::<String>().into(),
        );
    }
    if let Some(seconds) = locked.get("lastModified").and_then(Value::as_i64) {
        info.insert("lastModifiedDate".into(), utc_stamp(seconds).into());
    }
    info
}

pub(crate) fn utc_stamp(seconds: i64) -> String {
    let (days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Counting years from 1 March puts the leap day at their end.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

#[derive(Debug, Deserialize)]
struct Declared {
    inputs: BTreeMap<String, DeclaredInput>,
    arguments: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct DeclaredInput {
    follows: Option<Vec<String>>,
    original: Option<Map<String, Value>>,
    flake: bool,
    inputs: BTreeMap<String, DeclaredInput>,
}

/// Which input follows which, both as the names that lead to them from the root.
type Follows = BTreeMap<Vec<String>, Vec<String>>;

/// The `follows` that a flake declares, where the flake itself is the input `at`.
fn declared_follows(declared: &Declared, at: &[String]) -> Follows {
    fn add(
        inputs: &BTreeMap<String, DeclaredInput>,
        path: &[String],
        at: &[String],
        out: &mut Follows,
    ) {
        for (name, input) in inputs {
            let path = [path, std::slice::from_ref(name)].concat();
            add(&input.inputs, &path, at, out);
            if let Some(target) = &input.follows {
                out.insert(path, [at, target].concat());
            }
        }
    }
    let mut out = Follows::new();
    add(&declared.inputs, at, at, &mut out);
    out
}

/// Every `follows` in the lock, and the node of every input that is one.
fn locked_follows(lock: &Lock) -> Result<(Follows, BTreeMap<Vec<String>, &str>)> {
    let mut follows = Follows::new();
    let mut nodes = BTreeMap::new();
    let mut open = vec![(Vec::new(), lock.root.as_str())];
    while let Some((path, name)) = open.pop() {
        if path.len() > lock.nodes.len() {
            bail!(
                "the input '{}' in flake.lock is inside itself",
                path.join("/")
            );
        }
        for (input, target) in &lock.node(name)?.inputs {
            let path = [path.as_slice(), std::slice::from_ref(input)].concat();
            match target {
                InputRef::Node(node) => open.push((path, node)),
                InputRef::Follows(target) => {
                    follows.insert(path, target.clone());
                }
            }
        }
        nodes.insert(path, name);
    }
    Ok((follows, nodes))
}

/// The inputs whose own flake may be what declares a `follows`: a flake can only name its own inputs.
fn possible_declarers<'a>(
    path: &'a [String],
    target: &'a [String],
) -> impl Iterator<Item = &'a [String]> {
    (1..path.len())
        .map(|length| &path[..length])
        .filter(|declarer| target.starts_with(declarer))
}

fn no_longer_follows(path: &[String], target: &[String]) -> String {
    let (path, target) = (path.join("/"), target.join("/"));
    format!("flake.nix no longer has the input '{path}' follow '{target}'")
}

/// Check each `follows` that an input's own flake may declare with that flake, if it is here. An
/// input that isn't here wasn't used.
fn check_inner_follows(
    dir: &Path,
    lock: &Lock,
    trees: &BTreeMap<String, PathBuf>,
    nova: &NovaNix,
    work: &Path,
) -> Result<()> {
    let (follows, nodes) = locked_follows(lock)?;
    let unsettled: Vec<_> = follows
        .iter()
        .filter(|(path, target)| possible_declarers(path, target).next().is_some())
        .collect();
    if unsettled.is_empty() {
        return Ok(());
    }
    let read = |flake: &Path, at: &[String]| {
        let declared = declared_inputs(&flake.join("flake.nix"), nova, work)?;
        Ok::<_, anyhow::Error>(declared_follows(&declared, at))
    };
    let of_root = read(dir, &[])?;
    let mut of_inputs: BTreeMap<&[String], Option<Follows>> = BTreeMap::new();
    let mut found = Vec::new();
    for (path, target) in unsettled {
        if of_root.contains_key(path) {
            continue;
        }
        let mut is_stale = true;
        for declarer in possible_declarers(path, target) {
            if !of_inputs.contains_key(declarer) {
                let flake = locate(lock, trees, nodes[declarer], 0)?.0;
                let declared = flake.and_then(|flake| read(&flake, declarer).ok());
                of_inputs.insert(declarer, declared);
            }
            is_stale &= of_inputs[declarer]
                .as_ref()
                .is_some_and(|declared| declared.get(path) != Some(target));
        }
        if is_stale {
            found.push(no_longer_follows(path, target));
        }
    }
    refuse_stale(dir, &found)
}

fn check_lock(dir: &Path, lock: &Lock, nova: &NovaNix, work: &Path) -> Result<()> {
    let declared = declared_inputs(&dir.join("flake.nix"), nova, work)?;
    refuse_stale(dir, &stale_inputs(&declared, lock)?)
}

fn declared_inputs(flake_file: &Path, nova: &NovaNix, work: &Path) -> Result<Declared> {
    let entry = work.join("declared.nix");
    std::fs::write(work.join("declared-inputs.nix"), DECLARED_INPUTS)?;
    std::fs::write(
        work.join("flake-file.json"),
        json!(with_slashes(flake_file)).to_string(),
    )?;
    std::fs::write(
        &entry,
        "import ./declared-inputs.nix (builtins.fromJSON (builtins.readFile ./flake-file.json))\n",
    )?;
    let output = nova.eval(&entry)?;
    if !output.status.success() {
        bail!(
            "nova-nix can't read the inputs of {}\n{}",
            flake_file.display(),
            explained(&String::from_utf8_lossy(&output.stderr), nova.show_trace)
        );
    }
    serde_json::from_slice(&output.stdout).context("nova-nix gave an answer nix-win can't read")
}

fn refuse_stale(dir: &Path, found: &[String]) -> Result<()> {
    if !found.is_empty() {
        return Err(anyhow!(
            "{} doesn't match flake.nix:\n  - {}\nnix-win never writes it: run `nix flake lock` on a machine with Nix",
            dir.join("flake.lock").display(),
            found.join("\n  - ")
        ));
    }
    Ok(())
}

fn stale_inputs(declared: &Declared, lock: &Lock) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let root = lock.node(&lock.root)?;
    let mut names: BTreeSet<&str> = declared.inputs.keys().map(String::as_str).collect();
    // `outputs` may take an input that `inputs` doesn't have; Nix looks it up in its registry.
    names.extend(declared.arguments.iter().map(String::as_str));
    names.remove("self");
    for name in &names {
        match (declared.inputs.get(*name), root.inputs.get(*name)) {
            (_, None) => found.push(format!("the input '{name}' isn't locked")),
            (Some(input), Some(locked)) => compare_input(name, input, locked, lock, &mut found),
            (None, Some(_)) => {}
        }
    }
    for name in root.inputs.keys() {
        if !names.contains(name.as_str()) {
            found.push(format!("flake.nix no longer has the input '{name}'"));
        }
    }
    let of_root = declared_follows(declared, &[]);
    for (path, target) in &locked_follows(lock)?.0 {
        if names.contains(path[0].as_str())
            && !of_root.contains_key(path)
            && possible_declarers(path, target).next().is_none()
        {
            found.push(no_longer_follows(path, target));
        }
    }
    Ok(found)
}

/// Whether two sources in the form `original` has are the same.
fn is_same_source(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    // Some locks have the slash of a GitLab subgroup as %2F.
    let plain = |source: &Map<String, Value>| {
        let mut source = source.clone();
        if source.get("type").is_some_and(|kind| kind == "gitlab")
            && let Some(Value::String(owner)) = source.get_mut("owner")
        {
            *owner = owner.replace("%2F", "/").replace("%2f", "/");
        }
        source
    };
    plain(a) == plain(b)
}

fn compare_input(
    path: &str,
    declared: &DeclaredInput,
    locked: &InputRef,
    lock: &Lock,
    found: &mut Vec<String>,
) {
    if let Some(follows) = &declared.follows {
        if *locked != InputRef::Follows(follows.clone()) {
            found.push(format!(
                "the input '{path}' now follows '{}'",
                follows.join("/")
            ));
        }
        return;
    }
    let InputRef::Node(name) = locked else {
        return;
    };
    let Some(node) = lock.nodes.get(name) else {
        return;
    };
    if let Some(original) = &declared.original
        && !node
            .original
            .as_ref()
            .is_some_and(|locked| is_same_source(original, locked))
    {
        found.push(format!("the input '{path}' has another URL"));
        return;
    }
    if declared.original.is_some() && declared.flake != node.flake.unwrap_or(true) {
        found.push(format!("the input '{path}' has another `flake` setting"));
    }
    for (inner, input) in &declared.inputs {
        // Nix only warns about an override for an input the other flake doesn't have.
        if let Some(target) = node.inputs.get(inner) {
            compare_input(&format!("{path}/{inner}"), input, target, lock, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_lock() -> Lock {
        let text = json!({
            "version": 7, "root": "root",
            "nodes": {
                "root": { "inputs": { "nixpkgs": "nixpkgs", "hm": "hm", "raw": "raw" } },
                "nixpkgs": { "original": { "type": "github", "owner": "nixos", "repo": "nixpkgs" } },
                "hm": {
                    "inputs": { "nixpkgs": ["nixpkgs"] },
                    "original": { "type": "github", "owner": "x", "repo": "hm" }
                },
                "raw": { "flake": false, "original": { "type": "path", "path": "C:/x" } },
            }
        });
        Lock::parse(&text.to_string()).unwrap()
    }

    fn declared(change: impl Fn(&mut Value)) -> Vec<String> {
        let input = |original: Value| json!({ "follows": null, "original": original, "flake": true, "inputs": {} });
        let mut value = json!({
            "inputs": {
                "nixpkgs": input(json!({ "type": "github", "repo": "nixpkgs", "owner": "nixos" })),
                "hm": input(json!({ "type": "github", "owner": "x", "repo": "hm" })),
                "raw": input(json!({ "type": "path", "path": "C:/x" })),
            },
            "arguments": ["self", "nixpkgs"],
        });
        value["inputs"]["raw"]["flake"] = false.into();
        value["inputs"]["hm"]["inputs"]["nixpkgs"] =
            json!({ "follows": ["nixpkgs"], "original": null, "flake": true, "inputs": {} });
        change(&mut value);
        stale_inputs(&serde_json::from_value(value).unwrap(), &sample_lock()).unwrap()
    }

    #[test]
    fn a_lock_that_matches_is_not_stale() {
        assert_eq!(declared(|_| ()), Vec::<String>::new());
    }

    #[test]
    fn each_change_to_the_inputs_is_named() {
        let one = |change: &dyn Fn(&mut Value), wanted: &str| {
            let found = declared(change);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains(wanted), "{found:?}");
        };
        one(
            &|v| v["inputs"]["nixpkgs"]["original"]["ref"] = "x".into(),
            "'nixpkgs' has another URL",
        );
        one(
            &|v| v["inputs"]["new"] = v["inputs"]["hm"].clone(),
            "'new' isn't locked",
        );
        one(
            &|v| v["arguments"] = json!(["self", "implicit"]),
            "'implicit' isn't locked",
        );
        one(
            &|v| {
                v["inputs"].as_object_mut().unwrap().shift_remove("raw");
            },
            "no longer has the input 'raw'",
        );
        one(
            &|v| v["inputs"]["raw"]["flake"] = true.into(),
            "'raw' has another `flake`",
        );
        one(
            &|v| v["inputs"]["hm"]["inputs"]["nixpkgs"]["follows"] = json!(["other"]),
            "'hm/nixpkgs' now follows 'other'",
        );
        one(
            &|v| v["inputs"]["hm"]["inputs"] = json!({}),
            "'hm/nixpkgs' follow 'nixpkgs'",
        );
    }

    fn names(path: &str) -> Vec<String> {
        path.split('/').map(str::to_string).collect()
    }

    #[test]
    fn a_follows_of_an_inputs_own_flake_is_left_to_that_flake() {
        let declarers = |path: &str, target: &str| {
            let (path, target) = (names(path), names(target));
            possible_declarers(&path, &target)
                .map(|declarer| declarer.join("/"))
                .collect::<Vec<_>>()
        };
        assert_eq!(declarers("a/b/x", "a/b/c"), ["a", "a/b"]);
        assert_eq!(declarers("a/b/x", "a/c"), ["a"]);
        assert_eq!(declarers("a/b/x", "c"), Vec::<String>::new());

        let declared = json!({
            "inputs": { "b": {
                "follows": null, "original": null, "flake": true,
                "inputs": { "x": { "follows": ["c"], "original": null, "flake": true, "inputs": {} } }
            } },
            "arguments": [],
        });
        let declared: Declared = serde_json::from_value(declared).unwrap();
        let follows = declared_follows(&declared, &names("a"));
        assert_eq!(follows, Follows::from([(names("a/b/x"), names("a/c"))]));
    }

    #[test]
    fn a_gitlab_subgroup_is_the_same_in_both_forms() {
        let source = |owner: &str| {
            let value = json!({ "type": "gitlab", "owner": owner, "repo": "r" });
            serde_json::from_value(value).unwrap()
        };
        assert!(is_same_source(&source("a/b"), &source("a%2Fb")));
        assert!(!is_same_source(&source("a/b"), &source("a%2Fc")));
    }

    #[test]
    fn the_marker_names_the_input_to_fetch() {
        let lock = sample_lock();
        let text =
            "error: evaluation aborted with the following error message: 'nix-win:fetch:hm:'";
        assert_eq!(wanted_input(text, &lock), Some("hm"));
        assert_eq!(wanted_input("nix-win:fetch:nobody:", &lock), None);
        assert_eq!(wanted_input("error: other", &lock), None);
    }

    #[test]
    fn a_relative_input_is_inside_its_parent() {
        let text = json!({
            "version": 7, "root": "root",
            "nodes": {
                "root": { "inputs": { "up": "up", "far": "far", "in": "in" } },
                "up": { "locked": { "type": "path", "path": ".." }, "parent": [] },
                "far": { "locked": { "type": "tarball", "url": "https://h/x", "dir": "sub" } },
                "in": { "locked": { "type": "path", "path": "./a" }, "parent": ["far"] },
            }
        });
        let lock = Lock::parse(&text.to_string()).unwrap();
        let mut trees = BTreeMap::from([("root".to_string(), PathBuf::from("C:/r/example"))]);
        let at = |trees: &_, name: &'static str| {
            let (path, fetch) = locate(&lock, trees, name, 0).unwrap();
            (path.map(|p| with_slashes(&p)), fetch.to_string())
        };
        assert_eq!(at(&trees, "up"), (Some("C:/r".into()), "root".into()));
        assert_eq!(at(&trees, "in"), (None, "far".into()));
        trees.insert("far".into(), "C:/t".into());
        assert_eq!(at(&trees, "in"), (Some("C:/t/sub/a".into()), "far".into()));
    }

    #[test]
    fn a_relative_input_with_a_hash_waits_for_its_check() {
        let text = json!({
            "version": 7, "root": "root",
            "nodes": {
                "root": { "inputs": { "a": "a", "b": "b" } },
                "a": { "locked": { "type": "path", "path": "./a", "narHash": "h", "dir": "d" }, "parent": [] },
                "b": { "locked": { "type": "path", "path": "./b" }, "parent": ["a"] },
            }
        });
        let lock = Lock::parse(&text.to_string()).unwrap();
        let mut trees = BTreeMap::from([("root".to_string(), PathBuf::from("C:/r"))]);
        assert_eq!(locate(&lock, &trees, "a", 0).unwrap(), (None, "a"));
        assert_eq!(locate(&lock, &trees, "b", 0).unwrap(), (None, "a"));
        let (tree, _) = folder(&lock, &trees, "a", 0).unwrap();
        assert_eq!(tree.as_deref().map(with_slashes).unwrap(), "C:/r/a");
        trees.insert("a".into(), tree.unwrap());
        let (path, _) = locate(&lock, &trees, "b", 0).unwrap();
        assert_eq!(with_slashes(&path.unwrap()), "C:/r/a/d/b");
    }

    #[test]
    fn errors_are_cut_to_the_message() {
        let errors = "error:\n   … while calling\n\n   error: The option `x' does not exist.\n   Definition: 1\n";
        let short = explained(errors, false);
        assert!(short.starts_with("error: The option `x' does not exist.\nDefinition: 1\n"));
        assert!(explained(errors, true).contains("while calling"));
        let nameless = "error:\n  … while evaluating the option `a':\n  … while evaluating the option `b':\n  … x\n  error: infinite recursion\n";
        let short = explained(nameless, false);
        assert!(short.contains("infinite recursion\n… while evaluating the option `b':"));
        assert!(!short.contains("`a'"));
        assert_eq!(explained("error: one", false), "error: one");
    }

    #[test]
    fn stamps_are_utc() {
        assert_eq!(utc_stamp(0), "19700101000000");
        assert_eq!(utc_stamp(951_782_400), "20000229000000");
        assert_eq!(utc_stamp(1_796_087_880), "20261201011800");
    }

    #[test]
    fn flake_references() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().display();
        assert!(FlakeRef::parse(&format!("{path}#a")).is_err());
        std::fs::write(dir.path().join("flake.nix"), "{}").unwrap();
        let flake = FlakeRef::parse(&format!("{path}#celes")).unwrap();
        assert_eq!(flake.host.as_deref(), Some("celes"));
        assert_eq!(flake.dir, dir.path());
        assert_eq!(FlakeRef::parse(&format!("{path}#")).unwrap().host, None);
    }

    #[test]
    fn a_url_is_refused_without_repeating_it() {
        for url in [
            "git+https://me:s3cret@forge.example/a.git#pc",
            "https://s3cret@h/x",
            "https://me:x#s3cret@h/x",
            "github:o/r?token=s3cret",
        ] {
            let err = FlakeRef::parse(url).err().unwrap().to_string();
            assert!(
                err.contains("not a URL") && !err.contains("s3cret"),
                "{err}"
            );
        }
    }
}

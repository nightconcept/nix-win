use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::{
    App, Bucket, Checkout, Cleanup, Desired, Installed, Manifest, Needs, Observed, Plan, app_key,
    closure, is_nightly, parse_reference, same_repository,
};
use crate::{Action, Activation, Manager, redact};

const SCOOP: Manager = Manager::Scoop;

/// Programs Scoop itself uses to unpack apps and move buckets, so cleanup never removes them.
const HELPERS: [&str; 7] = [
    "scoop",
    "git",
    "7zip",
    "innounp",
    "innounp-unicode",
    "lessmsi",
    "dark",
];

/// What to change so that `observed` becomes `desired`. Apps come after what they need, removals last.
///
/// An installed app is left as it is, and reported, when it is held, or when anything the new version
/// needs is missing, from a bucket that is not declared or can't be put at its locked commit, or not
/// known. A need that is held at another version counts as there, unless its install is unfinished.
/// Nothing is removed when no app is declared, when a bucket can't be put at its locked commit, or when
/// it is unknown what an app that stays needs.
pub fn compare(desired: &Desired, observed: &Observed, activation: Activation) -> Result<Plan> {
    desired.validate()?;
    let mut buckets = crate::Plan::default();
    if observed.config_left_changed {
        let why = "an earlier run was stopped, and its `last_update` is still set ahead; the next \
                   switch puts it back";
        leave(&mut buckets, "Scoop's config", why);
    }
    let mut blocked = BTreeSet::new();
    for bucket in &desired.buckets {
        if !plan_pin_or_block(bucket, observed, &mut buckets) {
            blocked.insert(bucket.name.to_ascii_lowercase());
        }
    }
    // An app that has to wait keeps its old needs instead of getting new ones, which can change what
    // happens to other apps, so the walk starts again with it.
    let mut waiting = BTreeMap::new();
    let mut moves = Moves::default();
    let walk = loop {
        let mut walk = Walk::new(desired, observed, &blocked, waiting, moves, buckets.clone());
        walk.run(desired);
        if walk.move_needs(desired) {
            (waiting, moves) = (walk.waiting, walk.moves);
            continue;
        }
        if walk.found.is_empty() {
            break walk;
        }
        waiting = walk.waiting;
        waiting.extend(walk.found);
        moves = Moves::default();
    };
    let is_left = |app: &&Installed| {
        let key = app.name.to_ascii_lowercase();
        !app.global && !walk.kept.contains(&key) && desired.left.contains_key(&key)
    };
    let left: Vec<_> = observed.apps.iter().filter(is_left).collect();
    let Walk {
        kept,
        unknown,
        needs,
        mut plan,
        ..
    } = walk;
    if desired.cleanup != Cleanup::None || !desired.retired.is_empty() {
        let protected = Protected {
            kept,
            unknown,
            blocked,
        };
        remove(desired, observed, activation, &protected, &mut plan)?;
    }
    for app in left {
        leave(
            &mut plan,
            &app.name,
            &desired.left[&app.name.to_ascii_lowercase()],
        );
    }
    Ok(Plan {
        plan,
        needs,
        buckets: desired.buckets.clone(),
        observed: observed.clone(),
    })
}

fn plan_pin_or_block(bucket: &Bucket, observed: &Observed, plan: &mut crate::Plan) -> bool {
    let present = observed
        .buckets
        .iter()
        .find(|b| b.name.eq_ignore_ascii_case(&bucket.name));
    let mut from = None;
    let refusal = match present.map(|b| &b.checkout) {
        None | Some(Checkout::Missing) => None,
        Some(Checkout::Unknown { why }) => Some(why.clone()),
        Some(Checkout::Present { url, .. }) if !same_repository(url, &bucket.url) => Some(format!(
            "this bucket is already added from {}, but the config wants {}; remove it with \
             `scoop bucket rm {}` or rename yours",
            redact(url),
            redact(&bucket.url),
            bucket.name
        )),
        Some(Checkout::Present { head, refusal, .. }) => {
            from = Some(head.clone());
            refusal.clone()
        }
    };
    if let Some(why) = refusal {
        plan.problem(SCOOP, &format!("bucket {}", bucket.name), why);
        return false;
    }
    if !from
        .as_ref()
        .is_some_and(|head| head.eq_ignore_ascii_case(&bucket.rev))
    {
        let to = bucket.rev.clone();
        plan.push(SCOOP, &bucket.name, None, Action::Pin { from, to });
    }
    true
}

/// Which undeclared needs come from the bucket that an app names, by name in lower case.
#[derive(Default)]
struct Moves {
    to: BTreeMap<String, String>,
    /// Two apps want them from two buckets.
    refused: BTreeSet<String>,
}

struct Walk<'a> {
    observed: &'a Observed,
    declared: BTreeMap<String, &'a App>,
    locked: BTreeMap<String, &'a str>,
    blocked: &'a BTreeSet<String>,
    waiting: BTreeMap<String, String>,
    found: BTreeMap<String, String>,
    moves: Moves,
    /// The needs that locked manifests name with a bucket, each with the app and that bucket.
    named: BTreeMap<String, BTreeSet<(String, String)>>,
    visited: BTreeSet<String>,
    kept: BTreeSet<String>,
    unknown: Vec<String>,
    /// The apps that can't be put as declared, each with the reason.
    behind: BTreeMap<String, String>,
    source: BTreeMap<String, Option<String>>,
    needs: Needs,
    plan: crate::Plan,
}

impl<'a> Walk<'a> {
    fn new(
        desired: &'a Desired,
        observed: &'a Observed,
        blocked: &'a BTreeSet<String>,
        waiting: BTreeMap<String, String>,
        moves: Moves,
        plan: crate::Plan,
    ) -> Self {
        Self {
            observed,
            declared: desired
                .apps
                .iter()
                .map(|app| (app.name.to_ascii_lowercase(), app))
                .collect(),
            locked: desired
                .buckets
                .iter()
                .map(|bucket| (bucket.name.to_ascii_lowercase(), bucket.rev.as_str()))
                .collect(),
            blocked,
            waiting,
            found: BTreeMap::new(),
            moves,
            named: BTreeMap::new(),
            visited: BTreeSet::new(),
            kept: BTreeSet::new(),
            unknown: Vec::new(),
            behind: BTreeMap::new(),
            source: BTreeMap::new(),
            needs: Needs::new(),
            plan,
        }
    }

    fn run(&mut self, desired: &Desired) {
        for app in &desired.apps {
            self.visit(&app.name.to_ascii_lowercase(), &app.name, None, &app.name);
        }
        for app in &self.observed.apps {
            let key = app.name.to_ascii_lowercase();
            if app.held && !app.global && !self.declared.contains_key(&key) {
                self.visit(&key, &app.name, None, &app.name);
            }
        }
        self.keep_unpackers();
        for (app, needs) in &self.needs {
            if let Some(need) = needs.iter().find(|need| self.behind.contains_key(*need)) {
                // Once this app waits, an undeclared need may not be reported on its own.
                let is_declared = self.declared.contains_key(need);
                let reason = self.behind.get(need).filter(|_| !is_declared);
                let reason = reason.map_or(String::new(), |why| format!(": {why}"));
                let why = format!("it needs {need}, which can't be put as declared{reason}");
                self.found.entry(app.clone()).or_insert(why);
            }
        }
    }

    /// Decide which needs to take from another bucket than this walk did. True when the walk has to start
    /// again with that.
    fn move_needs(&mut self, desired: &Desired) -> bool {
        // What the apps that stay as they are name counts too.
        let mut staying = Vec::new();
        for app in self.observed.apps.iter().filter(|app| !app.global) {
            let key = app.name.to_ascii_lowercase();
            let stays = self.kept.contains(&key) || desired.cleanup == Cleanup::None;
            if stays && !self.needs.contains_key(&key) {
                for reference in app.depends.iter().flatten() {
                    if let Ok((Some(bucket), need)) = parse_reference(reference) {
                        staying.push((need, key.clone(), bucket.to_ascii_lowercase()));
                    }
                }
            }
        }
        let mut has_changed = false;
        for (need, named) in &self.named {
            let by = |app: &String| named.iter().any(|(by, _)| by == app);
            let others = staying.iter().filter(|(of, app, _)| of == need && !by(app));
            let buckets = named.iter().map(|(_, bucket)| bucket);
            let buckets: BTreeSet<_> = buckets.chain(others.map(|(_, _, bucket)| bucket)).collect();
            let is_open = !self.declared.contains_key(need) && !self.moves.refused.contains(need);
            if !is_open {
                continue;
            }
            if buckets.len() > 1 {
                if self.moves.to.remove(need).is_some() {
                    self.moves.refused.insert(need.clone());
                    has_changed = true;
                }
                continue;
            }
            let source = self.source.get(need).and_then(Option::as_deref);
            for bucket in buckets {
                let is_there = source.is_some_and(|source| source.eq_ignore_ascii_case(bucket));
                if !is_there
                    && !self.moves.to.contains_key(need)
                    && self.manifest(bucket, need).is_some()
                {
                    self.moves.to.insert(need.clone(), bucket.clone());
                    has_changed = true;
                }
            }
        }
        has_changed
    }

    fn is_declared_bucket(&self, bucket: &str) -> bool {
        self.locked.contains_key(&bucket.to_ascii_lowercase())
    }

    fn is_blocked(&self, bucket: &str) -> bool {
        self.blocked.contains(&bucket.to_ascii_lowercase())
    }

    fn manifest(&self, bucket: &str, key: &str) -> Option<&'a Manifest> {
        if !self.is_declared_bucket(bucket) {
            return None;
        }
        let mut buckets = self.observed.buckets.iter();
        let bucket = buckets.find(|b| b.name.eq_ignore_ascii_case(bucket))?;
        bucket.manifests.get(key)
    }

    /// Scoop takes the first bucket that has the app. One that can't be read may have it, so the search
    /// ends there.
    fn find_bucket(&self, key: &str) -> Option<&'a str> {
        let mut buckets = self.observed.buckets.iter();
        let found = buckets.find(|bucket| {
            let unknown = !bucket.readable && self.is_declared_bucket(&bucket.name);
            unknown || self.manifest(&bucket.name, key).is_some()
        })?;
        Some(&found.name)
    }

    fn is_global_only(&self, key: &str) -> bool {
        let mut apps = self.observed.apps.iter();
        self.observed.installed(key).is_none()
            && apps.any(|app| app.global && app.name.eq_ignore_ascii_case(key))
    }

    /// The installed app that Scoop unpacks with, looked for in Scoop's order.
    fn unpacker(&self, helper: &str) -> Option<&'a Installed> {
        let names: &[&str] = match helper {
            "innounp" => &["innounp-unicode", "innounp"],
            "dark" => &["dark", "wixtoolset"],
            helper => &[helper],
        };
        let find = |name: &&str, global: bool| {
            let mut apps = self.observed.apps.iter();
            apps.find(|app| {
                let works = !app.failed && !app.broken;
                works && app.global == global && app.name.eq_ignore_ascii_case(name)
            })
        };
        let mut names = names.iter();
        names.find_map(|name| find(name, false).or_else(|| find(name, true)))
    }

    /// Also for apps that wait or are held: their next version is unpacked with it.
    fn keep_unpackers(&mut self) {
        for key in self.kept.clone() {
            let declared = self.declared.get(&key).map(|app| app.bucket.clone());
            let source = declared.or_else(|| self.source.get(&key).cloned().flatten());
            let manifest = source.and_then(|bucket| self.manifest(&bucket, &key));
            for helper in manifest.iter().flat_map(|manifest| &manifest.helpers) {
                if let Some(app) = self.unpacker(helper).filter(|app| !app.global) {
                    self.kept.insert(app.name.to_ascii_lowercase());
                    self.stay(app);
                }
            }
        }
    }

    /// `action` is how the app itself changes, if it does.
    fn visit_needs(&mut self, key: &str, name: &str, manifest: &Manifest, action: Option<&Action>) {
        let mut references = manifest.depends.clone();
        if action.is_some() {
            let helpers = manifest.helpers.iter();
            let missing =
                helpers.filter(|helper| *helper != key && self.unpacker(helper).is_none());
            references.extend(missing.cloned());
        }
        let mut needs = Vec::new();
        for reference in &references {
            let problem = match parse_reference(reference) {
                Ok((bucket, need)) => {
                    self.visit(&need, &need, bucket.as_deref(), name);
                    let problem = self.wrong_need(reference, bucket.as_deref(), &need);
                    if let Some(bucket) = bucket {
                        let named = self.named.entry(need.clone()).or_default();
                        named.insert((key.to_string(), bucket.to_ascii_lowercase()));
                    }
                    needs.push(need);
                    problem
                }
                Err(error) => Some(format!("it needs an {error}")),
            };
            if let Some(problem) = problem {
                self.found.entry(key.to_string()).or_insert(problem);
            }
        }
        if let Some(action) = action {
            self.needs.insert(key.to_string(), needs);
            if let Some(why) = self.why_no_download(key, action, manifest) {
                self.found.entry(key.to_string()).or_insert(why);
            }
        }
    }

    fn why_no_download(&self, key: &str, action: &Action, manifest: &Manifest) -> Option<String> {
        let files = match self.observed.downloads(key, action, manifest) {
            Ok((_, files)) => files,
            Err(error) => return Some(error.to_string()),
        };
        let mut hosts = self.observed.without_token.iter();
        let host = hosts.find(|host| host.serves_any(files))?;
        let file = host.token_file.display();
        Some(format!(
            "its download needs the token in {file}, which doesn't exist"
        ))
    }

    fn wrong_need(&self, reference: &str, wanted: Option<&str>, need: &str) -> Option<String> {
        if self.is_global_only(need) {
            let mut apps = self.observed.apps.iter();
            let app = apps.find(|app| app.global && app.name.eq_ignore_ascii_case(need))?;
            let why = match (wanted?, app.bucket.as_deref()) {
                (wanted, Some(source)) if wanted.eq_ignore_ascii_case(source) => return None,
                (_, Some(source)) => format!("comes from bucket {source}"),
                (_, None) => "did not come from a bucket".into(),
            };
            return Some(format!(
                "it needs {reference}, but the {need} that is installed for all users {why}"
            ));
        }
        let source = self.source.get(need).and_then(Option::as_deref);
        let installed = self.observed.installed(need).is_some();
        let why = match (wanted, source) {
            (Some(wanted), _) if !self.is_declared_bucket(wanted) => {
                format!("but bucket {wanted} is not declared")
            }
            (Some(wanted), Some(source)) if !wanted.eq_ignore_ascii_case(source) => {
                format!("but {need} comes from bucket {source}")
            }
            (None, Some(source)) if !self.is_declared_bucket(source) => {
                format!("which comes from bucket {source}, and that is not declared")
            }
            (_, None) if installed => "which was not installed from a bucket".into(),
            (_, None) => "which no declared bucket has".into(),
            (_, Some(source))
                if !installed
                    && !self.is_blocked(source)
                    && self.manifest(source, need).is_none() =>
            {
                format!("which bucket {source} doesn't have")
            }
            _ => return None,
        };
        Some(format!("it needs {reference}, {why}"))
    }

    fn visit(&mut self, key: &str, name: &str, wanted_bucket: Option<&str>, needed_by: &str) {
        if !self.visited.insert(key.to_string()) {
            return;
        }
        self.kept.insert(key.to_string());
        let declared = self.declared.get(key).copied();
        let name = declared.map_or(name, |app| &app.name);
        if self.is_global_only(key) {
            self.leave(
                name,
                "it is installed for all users, which nix-win doesn't manage",
            );
            return;
        }
        let installed = self.observed.installed(key);
        if let Some(app) = installed {
            self.source.insert(key.to_string(), app.bucket.clone());
            if app.unreadable {
                let why =
                    "its install record can't be read, so it may be held and is left as it is";
                self.behind.insert(key.to_string(), why.into());
                self.plan.problem(SCOOP, name, why);
                self.stay(app);
                return;
            }
            let hold = declared.and_then(|app| app.hold);
            if hold.unwrap_or(app.held) || app.held && app.failed {
                self.keep_held(app, declared);
                return;
            }
        }
        let working = installed.filter(|app| !app.failed);
        let moved = self.moves.to.get(key).cloned();
        let bucket = match (declared, &moved, working) {
            (Some(app), _, _) => Some(app.bucket.as_str()),
            (None, Some(bucket), _) => Some(bucket.as_str()),
            (None, None, Some(app)) => app.bucket.as_deref(),
            (None, None, None) => wanted_bucket.or_else(|| self.find_bucket(key)),
        };
        if let Some(why) = self.waiting.get(key).cloned() {
            self.plan.problem(SCOOP, name, &why);
            self.behind.insert(key.to_string(), why);
            if let Some(app) = installed {
                self.stay(app);
            }
            if working.is_none() {
                self.source.insert(key.to_string(), bucket.map(Into::into));
                self.keep_future_needs(key);
            }
            return;
        }
        if let (Some(app), None, false) = (
            working,
            declared,
            bucket.is_some_and(|bucket| self.is_declared_bucket(bucket)),
        ) {
            self.stay(app);
            self.repair(app);
            return;
        }
        self.source.insert(key.to_string(), bucket.map(Into::into));
        if let Some(bucket) = bucket.filter(|bucket| self.is_blocked(bucket)) {
            let why = format!("bucket {bucket} can't be put at its locked commit");
            self.behind.insert(key.to_string(), why.clone());
            match working {
                Some(app) => {
                    self.leave(name, &why);
                    self.stay(app);
                }
                None => self.plan.problem(SCOOP, name, why),
            }
            return;
        }
        let Some((bucket, manifest)) = bucket.and_then(|b| Some((b, self.manifest(b, key)?)))
        else {
            self.missing(key, name, bucket, needed_by);
            return;
        };
        let Some(app) = working else {
            let install = Action::Install {
                version: Some(manifest.version.clone()),
                needed_by: declared.is_none().then(|| needed_by.to_string()),
            };
            self.visit_needs(key, name, manifest, Some(&install));
            self.plan.push(SCOOP, name, Some(bucket), install);
            if declared.is_some_and(|app| app.hold == Some(true)) {
                self.plan.push(SCOOP, name, None, Action::Hold);
            }
            return;
        };
        self.move_to_locked(app, bucket, manifest);
    }

    fn stay(&mut self, app: &Installed) {
        let Some(depends) = &app.depends else {
            if app.version.is_some() || app.unreadable {
                self.unknown.push(app.name.clone());
            }
            return;
        };
        for reference in depends {
            match app_key(reference) {
                Ok(need) if self.observed.installed(&need).is_some() => {
                    self.visit(&need, &need, None, &app.name);
                }
                Ok(_) => {}
                Err(_) => self.unknown.push(app.name.clone()),
            }
        }
    }

    fn keep_future_needs(&mut self, key: &str) {
        let needs = closure([key.to_string()], |key| {
            let source = self.source.get(key).cloned().flatten();
            let bucket = source.or_else(|| self.find_bucket(key).map(Into::into))?;
            Some(self.manifest(&bucket, key)?.depends.as_slice())
        });
        match needs.and_then(|needs| self.observed.needed_by(needs, |_| false)) {
            Ok(needs) => self.kept.extend(needs),
            Err(app) => self.unknown.push(app),
        }
    }

    fn repair(&mut self, app: &Installed) {
        if app.broken {
            let version = app.version.clone().unwrap_or_default();
            let repair = Action::Repair { version };
            self.plan.push(SCOOP, &app.name, None, repair);
        }
    }

    fn keep_held(&mut self, app: &Installed, declared: Option<&App>) {
        self.stay(app);
        let key = app.name.to_ascii_lowercase();
        let version = app.version.as_deref().unwrap_or("an unknown version");
        if app.failed || app.broken {
            let why =
                format!("it is held at {version}, so its unfinished install is left as it is");
            self.behind.insert(key, why.clone());
            match declared {
                Some(_) => self.plan.problem(SCOOP, &app.name, why),
                None => self.leave(&app.name, &why),
            }
            return;
        }
        let Some(declared) = declared else {
            let why = format!("it is held at {version} in Scoop, though not declared");
            return self.leave(&app.name, &why);
        };
        if !app.held {
            self.plan.push(SCOOP, &app.name, None, Action::Hold);
        }
        let manifest = self.manifest(&declared.bucket, &key);
        let other = manifest.filter(|manifest| Some(&manifest.version) != app.version.as_ref());
        let by_hand = if declared.hold.is_none() {
            " in Scoop"
        } else {
            ""
        };
        if let Some(manifest) = other {
            let has = &manifest.version;
            let why = format!("it is held at {version}{by_hand}; the bucket has {has}");
            self.leave(&app.name, &why);
        } else if declared.hold.is_none() {
            let why = format!("it is held at {version}{by_hand}; `hold = false` releases it");
            self.leave(&app.name, &why);
        }
    }

    fn move_to_locked(&mut self, app: &Installed, bucket: &str, manifest: &Manifest) {
        let name = &app.name;
        let key = name.to_ascii_lowercase();
        let from = app.version.clone().unwrap_or_default();
        let to = manifest.version.clone();
        let same_source = app
            .bucket
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case(bucket));
        let same_version = from == to || is_nightly(&from) && is_nightly(&to);
        let action = if !same_source {
            Some(Action::Reinstall { from, to })
        } else if same_version {
            None
        } else if crate::version::compare(&from, &to).is_gt() {
            Some(Action::Downgrade { from, to })
        } else {
            Some(Action::Update { from, to })
        };
        if let (Some(_), Some(programs)) = (&action, self.observed.running.get(&key)) {
            let message = format!(
                "can't change to {} while it runs; close {} and run this again",
                manifest.version,
                list(programs)
            );
            self.plan.problem(SCOOP, name, &message);
            self.behind.insert(key, message);
            self.stay(app);
            return;
        }
        self.visit_needs(&key, name, manifest, action.as_ref());
        if action.is_none() {
            // The bucket can change what a version needs without a new version.
            self.stay(app);
        }
        if app.held {
            // Scoop finds the hold only in the linked version.
            self.repair(app);
            self.plan.push(SCOOP, name, None, Action::Unhold);
        }
        match action {
            Some(action) => self.plan.push(SCOOP, name, Some(bucket), action),
            None if !app.held => self.repair(app),
            None => {}
        }
    }

    fn missing(&mut self, key: &str, name: &str, bucket: Option<&str>, needed_by: &str) {
        let installed = self.observed.installed(key);
        let place = match bucket.map(|b| (b, self.locked.get(&b.to_ascii_lowercase()))) {
            Some((bucket, Some(rev))) => format!("bucket {bucket} at {}", &rev[..8]),
            Some((bucket, None)) => format!("bucket {bucket}"),
            None => "any declared bucket".to_string(),
        };
        let mut message = format!("there is no such app in {place}");
        self.behind.insert(key.to_string(), message.clone());
        // An app that is only a need and not installed is reported by the app that needs it.
        if installed.is_some() || self.declared.contains_key(key) {
            if needed_by != name {
                message += &format!(" (needed by {needed_by})");
            }
            self.plan.problem(SCOOP, name, message);
        }
        match installed.filter(|app| !app.failed) {
            Some(app) => self.stay(app),
            None => self.unknown.push(name.to_string()),
        }
    }

    fn leave(&mut self, name: &str, why: &str) {
        leave(&mut self.plan, name, why);
    }
}

fn leave(plan: &mut crate::Plan, name: &str, why: &str) {
    let why = why.to_string();
    plan.push(SCOOP, name, None, Action::Leave { why });
}

struct Protected {
    kept: BTreeSet<String>,
    unknown: Vec<String>,
    blocked: BTreeSet<String>,
}

const UNDECLARED: &str = "undeclared apps";

fn remove(
    desired: &Desired,
    observed: &Observed,
    activation: Activation,
    protected: &Protected,
    plan: &mut crate::Plan,
) -> Result<()> {
    let mut cleanup = desired.cleanup;
    if cleanup != Cleanup::None && desired.apps.is_empty() {
        leave(
            plan,
            UNDECLARED,
            "no apps are declared, so none are removed",
        );
        cleanup = Cleanup::None;
    }
    let keys = |names: &[String]| {
        let keys = names.iter().map(|name| app_key(name));
        keys.collect::<Result<BTreeSet<_>>>()
    };
    let retired = keys(&desired.retired)?;
    if cleanup == Cleanup::None && retired.is_empty() {
        return Ok(());
    }
    let doubt = if !protected.blocked.is_empty() {
        let buckets = list(&protected.blocked);
        Some(format!("bucket {buckets} is not at its locked commit"))
    } else if !observed.unlisted.is_empty() {
        let names = list(&observed.unlisted);
        Some(format!("Scoop doesn't say what {names} is"))
    } else if !protected.unknown.is_empty() {
        Some(unknown_needs(observed, &protected.unknown))
    } else {
        None
    };
    if let Some(doubt) = doubt {
        plan.problem(
            SCOOP,
            UNDECLARED,
            format!("none are removed, because {doubt}"),
        );
        return Ok(());
    }
    let keep_data = keys(&desired.keep_data)?;
    let mut apps: Vec<_> = observed.apps.iter().collect();
    apps.sort_by_key(|app| app.name.to_ascii_lowercase());
    let mut going = Vec::new();
    let mut staying = Vec::new();
    for app in apps {
        let key = app.name.to_ascii_lowercase();
        if cleanup == Cleanup::None && !retired.contains(&key) {
            if !app.global {
                staying.push(key);
            }
            continue;
        }
        if app.global {
            let mut declared = desired.apps.iter();
            if !declared.any(|declared| declared.name.eq_ignore_ascii_case(&key)) {
                leave(
                    plan,
                    &app.name,
                    "it is installed for all users, which nix-win doesn't manage",
                );
            }
            continue;
        }
        if protected.kept.contains(&key) {
            continue;
        }
        if HELPERS.contains(&key.as_str()) {
            leave(plan, &app.name, "Scoop itself uses it");
        } else if let Some(why) = why_not_removed(app, observed.running.get(&key)) {
            plan.problem(SCOOP, &app.name, why);
        } else {
            going.push(app);
            continue;
        }
        staying.push(key);
    }
    // What a kept app needs is kept already, by the version it will have.
    match observed.needed_by(staying, |app| protected.kept.contains(app)) {
        Ok(needed) => going.retain(|app| {
            let stays = needed.contains(&app.name.to_ascii_lowercase());
            if stays {
                leave(plan, &app.name, "an app that stays needs it");
            }
            !stays
        }),
        Err(app) => {
            let why = unknown_needs(observed, &[app]);
            let message = format!("none are removed, because {why}");
            plan.problem(SCOOP, UNDECLARED, message);
            return Ok(());
        }
    }
    for app in needing_apps_first(going) {
        plan.push(SCOOP, &app.name, None, Action::Uninstall);
        let zap = cleanup == Cleanup::Zap && activation == Activation::Switch;
        if zap && !keep_data.contains(&app.name.to_ascii_lowercase()) {
            plan.push(SCOOP, &app.name, None, Action::Purge);
        }
    }
    Ok(())
}

pub(super) fn unknown_needs(observed: &Observed, apps: &[String]) -> String {
    let what = format!("it is unknown what {} needs", list(apps));
    let mut installed = apps.iter().filter_map(|app| observed.installed(app));
    match installed.find(|app| app.depends.is_none() && !app.never_came()) {
        Some(app) => format!("{what}: {}", way_out(app)),
        None => what,
    }
}

/// Of an app whose installed manifest can't be read. `scoop uninstall` fails for one with saved data.
pub(super) fn way_out(app: &Installed) -> String {
    let name = &app.name;
    let manifest = match &app.bucket {
        Some(bucket) => format!("copy `buckets\\{bucket}\\bucket\\{name}.json`"),
        None => "copy its manifest".into(),
    };
    format!(
        "the installed manifest of {name} is missing or damaged. In Scoop's folder, {manifest} to \
         `apps\\{name}\\current\\scoop-manifest.json`, and run this again. It must be the one of the \
         installed version: a newer one may not name all that this version needs. The bucket's git history has \
         the older ones"
    )
}

fn why_not_removed(app: &Installed, running: Option<&BTreeSet<String>>) -> Option<String> {
    let name = &app.name;
    if app.unreadable {
        return Some(
            "it is not declared, but its install record can't be read, so it may be held and is left \
             as it is"
                .into(),
        );
    }
    if app.failed {
        return Some(format!(
            "it is not declared, but its install never finished, so it is left as it is; \
             `scoop uninstall {name}` removes it. If its folder stays, delete `apps\\{name}` in \
             Scoop's folder"
        ));
    }
    if app.depends.is_none() {
        return Some(
            "it is not declared, but its installed manifest can't be read, so it is left as it is"
                .into(),
        );
    }
    running.map(|programs| {
        format!(
            "can't uninstall it while it runs; close {} and run this again",
            list(programs)
        )
    })
}

/// So that an app that can't be uninstalled still has what it needs.
fn needing_apps_first(mut apps: Vec<&Installed>) -> Vec<&Installed> {
    let needs = |app: &Installed, need: &Installed| {
        let mut depends = app.depends.iter().flatten();
        depends.any(|dep| app_key(dep).is_ok_and(|key| need.name.eq_ignore_ascii_case(&key)))
    };
    let mut ordered = Vec::new();
    while !apps.is_empty() {
        let is_free = |app: &&Installed| {
            let mut others = apps.iter().filter(|other| other.name != app.name);
            !others.any(|other| needs(other, app))
        };
        let next = apps.iter().position(is_free).unwrap_or(0);
        ordered.push(apps.remove(next));
    }
    ordered
}

pub(super) fn list<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let names: Vec<_> = names.into_iter().map(String::as_str).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Change;
    use crate::scoop::{Architecture, ObservedBucket};
    use crate::testing::Random;

    const REV: &str = "0123456789012345678901234567890123456789";

    fn manifest(version: &str, depends: &[&str]) -> Manifest {
        Manifest {
            version: version.into(),
            depends: depends.iter().map(ToString::to_string).collect(),
            downloads: Architecture::ALL
                .map(|architecture| (architecture, vec!["https://h/x".into()]))
                .into(),
            ..Manifest::default()
        }
    }

    fn bucket(name: &str, head: &str, manifests: &[(&str, Manifest)]) -> ObservedBucket {
        ObservedBucket {
            name: name.into(),
            checkout: Checkout::Present {
                url: format!("https://h/{name}"),
                head: head.into(),
                refusal: None,
            },
            readable: true,
            manifests: manifests
                .iter()
                .map(|(name, manifest)| (name.to_string(), manifest.clone()))
                .collect(),
        }
    }

    fn installed(name: &str, version: &str, bucket: &str) -> Installed {
        Installed {
            name: name.into(),
            version: Some(version.into()),
            bucket: Some(bucket.into()),
            depends: Some(Vec::new()),
            ..Installed::default()
        }
    }

    fn desired(apps: &[&str], cleanup: Cleanup) -> Desired {
        let app = |name: &&str| App {
            bucket: "main".into(),
            name: name.to_string(),
            hold: None,
        };
        Desired {
            apps: apps.iter().map(app).collect(),
            buckets: vec![Bucket {
                name: "main".into(),
                url: "https://h/main".into(),
                rev: REV.into(),
            }],
            cleanup,
            ..Desired::default()
        }
    }

    fn lines(plan: &crate::Plan) -> Vec<String> {
        let changes = plan.changes.iter().map(ToString::to_string);
        changes
            .chain(plan.problems.iter().map(ToString::to_string))
            .map(|line| line.replacen("scoop: ", "", 1))
            .collect()
    }

    fn switch(desired: &Desired, observed: &Observed) -> Vec<String> {
        lines(&compare(desired, observed, Activation::Switch).unwrap())
    }

    #[test]
    fn apps_move_to_the_version_in_the_locked_bucket() {
        let observed = Observed {
            apps: vec![
                installed("old", "1.9", "main"),
                installed("new", "3.0", "main"),
                installed("Same", "1.0", "main"),
                installed("moved", "1.0", "extras"),
                installed("night", "nightly-20250622", "main"),
                Installed {
                    failed: true,
                    ..installed("broken", "1.0", "main")
                },
                installed("stranger", "1.0", "main"),
            ],
            buckets: vec![bucket(
                "main",
                "fedcba98765",
                &[
                    ("old", manifest("1.10", &[])),
                    ("new", manifest("2.0", &[])),
                    ("same", manifest("1.0", &[])),
                    ("moved", manifest("1.0", &[])),
                    ("night", manifest("nightly", &[])),
                    ("broken", manifest("1.0", &[])),
                    ("app", manifest("5", &["Runtime"])),
                    ("runtime", manifest("6", &[])),
                ],
            )],
            ..Observed::default()
        };
        let names = [
            "app", "old", "new", "same", "moved", "night", "broken", "nowhere",
        ];
        assert_eq!(
            switch(&desired(&names, Cleanup::None), &observed),
            [
                "move bucket main fedcba98 -> 01234567",
                "install runtime 6 from main (needed by app)",
                "install app 5 from main",
                "update old 1.9 -> 1.10",
                "downgrade new 3.0 -> 2.0",
                "reinstall moved 1.0 -> 1.0 from main",
                "install broken 1.0 from main",
                "nowhere: there is no such app in bucket main at 01234567",
            ]
        );
    }

    #[test]
    fn zap_spares_what_is_needed_held_global_running_or_kept() {
        let mut observed = Observed {
            apps: vec![
                Installed {
                    depends: Some(vec!["main/Runtime".into()]),
                    ..installed("app", "1.0", "main")
                },
                installed("runtime", "1.0", "main"),
                installed("7zip", "1.0", "main"),
                installed("ember", "1.0", "gone-bucket"),
                Installed {
                    bucket: None,
                    ..installed("extra", "1.0", "main")
                },
                Installed {
                    held: true,
                    depends: Some(vec!["lib".into()]),
                    ..installed("heldapp", "1.0", "main")
                },
                installed("lib", "1.0", "main"),
                Installed {
                    global: true,
                    ..installed("shared", "1.0", "main")
                },
                installed("busy", "1.0", "main"),
            ],
            buckets: vec![bucket(
                "main",
                REV,
                &[
                    ("app", manifest("1.0", &["runtime"])),
                    ("runtime", manifest("1.0", &[])),
                    ("lib", manifest("1.0", &[])),
                ],
            )],
            ..Observed::default()
        };
        let programs = BTreeSet::from(["busy.exe".to_string()]);
        observed.running.insert("busy".into(), programs);
        let mut desired = desired(&["app"], Cleanup::Zap);
        desired.keep_data = vec!["Ember".into()];
        assert_eq!(
            switch(&desired, &observed),
            [
                "leave heldapp: it is held at 1.0 in Scoop, though not declared",
                "leave 7zip: Scoop itself uses it",
                "leave shared: it is installed for all users, which nix-win doesn't manage",
                "uninstall ember",
                "uninstall extra",
                "delete the saved data of extra",
                "busy: can't uninstall it while it runs; close busy.exe and run this again",
            ]
        );

        observed.apps[0].held = true;
        observed.apps[0].depends = None;
        desired.apps[0].hold = Some(true);
        let lines = switch(&desired, &observed);
        assert!(!lines.iter().any(|line| line.starts_with("uninstall")));
        assert!(
            lines
                .last()
                .unwrap()
                .contains("unknown what app needs: the")
        );

        // It never came, and the bucket has no manifest that could be copied.
        let app = &mut observed.apps[0];
        (app.held, app.failed, app.version) = (false, true, None);
        observed.buckets[0].manifests.remove("app");
        desired.apps[0].hold = None;
        let lines = switch(&desired, &observed);
        assert!(lines.last().unwrap().ends_with("unknown what app needs"));
    }

    #[test]
    fn a_running_app_waits_and_keeps_what_it_needs() {
        let mut observed = Observed {
            apps: vec![
                Installed {
                    depends: Some(vec!["old-lib".into()]),
                    ..installed("app", "1.0", "main")
                },
                installed("old-lib", "1.0", "main"),
            ],
            buckets: vec![bucket(
                "main",
                REV,
                &[
                    ("app", manifest("2.0", &[])),
                    ("old-lib", manifest("1.0", &[])),
                ],
            )],
            ..Observed::default()
        };
        let desired = desired(&["app"], Cleanup::Uninstall);
        assert_eq!(
            switch(&desired, &observed),
            ["update app 1.0 -> 2.0", "uninstall old-lib"]
        );
        let programs = BTreeSet::from(["app.exe".to_string()]);
        observed.running.insert("app".into(), programs);
        assert_eq!(
            switch(&desired, &observed),
            ["app: can't change to 2.0 while it runs; close app.exe and run this again"]
        );
    }

    #[test]
    fn holds_follow_the_config() {
        let mut observed = Observed {
            apps: vec![installed("app", "1.0", "main")],
            buckets: vec![bucket("main", REV, &[("app", manifest("2.0", &[]))])],
            ..Observed::default()
        };
        let mut desired = desired(&["app"], Cleanup::None);
        desired.apps[0].hold = Some(true);
        assert_eq!(
            switch(&desired, &observed),
            [
                "hold app",
                "leave app: it is held at 1.0; the bucket has 2.0"
            ]
        );
        assert_eq!(
            switch(
                &desired,
                &Observed {
                    apps: Vec::new(),
                    ..observed.clone()
                }
            ),
            ["install app 2.0 from main", "hold app"]
        );
        observed.apps[0].held = true;
        desired.apps[0].hold = Some(false);
        assert_eq!(
            switch(&desired, &observed),
            ["unhold app", "update app 1.0 -> 2.0"]
        );
        desired.apps[0].hold = None;
        assert_eq!(
            switch(&desired, &observed),
            ["leave app: it is held at 1.0 in Scoop; the bucket has 2.0"]
        );
        observed.apps[0].version = Some("2.0".into());
        assert_eq!(
            switch(&desired, &observed),
            ["leave app: it is held at 2.0 in Scoop; `hold = false` releases it"]
        );
    }

    #[test]
    fn a_held_app_that_is_failed_or_broken_is_only_reported() {
        let left = "app: it is held at 1.0, so its unfinished install is left as it is";
        for (failed, broken) in [(true, false), (false, true)] {
            for (hold, held) in [(Some(true), false), (Some(true), true), (None, true)] {
                let app = Installed {
                    held,
                    failed,
                    broken,
                    ..installed("app", "1.0", "extras")
                };
                let observed = Observed {
                    apps: vec![app],
                    buckets: vec![bucket("main", REV, &[("app", manifest("2.0", &[]))])],
                    ..Observed::default()
                };
                let mut desired = desired(&["app"], Cleanup::Zap);
                desired.apps[0].hold = hold;
                assert_eq!(switch(&desired, &observed), [left]);
            }
        }
        let broken = Installed {
            held: true,
            broken: true,
            ..installed("app", "1.0", "main")
        };
        let observed = Observed {
            apps: vec![broken],
            buckets: vec![bucket("main", REV, &[("app", manifest("2.0", &[]))])],
            ..Observed::default()
        };
        let mut desired = desired(&["app"], Cleanup::Zap);
        desired.apps[0].hold = Some(false);
        assert_eq!(
            switch(&desired, &observed),
            ["repair app 1.0", "unhold app", "update app 1.0 -> 2.0"]
        );
    }

    #[test]
    fn a_failed_or_unreadable_app_is_reported_and_never_removed() {
        let wanted = installed("app", "1.0", "main");
        for (failed, unreadable, depends, reason) in [
            (
                true,
                false,
                Some(vec![]),
                r"its install never finished, so it is left as it is; `scoop uninstall odd` removes it. If its folder stays, delete `apps\odd` in Scoop's folder",
            ),
            (true, true, Some(vec![]), "record can't be read"),
            (false, true, Some(vec![]), "record can't be read"),
            (false, false, None, "manifest can't be read"),
        ] {
            let odd = Installed {
                failed,
                unreadable,
                depends,
                ..installed("odd", "1.0", "main")
            };
            let observed = Observed {
                apps: vec![wanted.clone(), odd.clone()],
                buckets: vec![bucket(
                    "main",
                    REV,
                    &[("app", manifest("1.0", &[])), ("odd", manifest("2.0", &[]))],
                )],
                ..Observed::default()
            };
            let lines = switch(&desired(&["app"], Cleanup::Zap), &observed);
            assert!(lines[0].starts_with("odd: ") && lines[0].contains(reason));
            assert!(!lines.iter().any(|line| line.contains("uninstall odd")
                && !line.contains("`scoop uninstall odd`")
                || line.contains("saved data")));
            if unreadable {
                let lines = switch(&desired(&["app", "odd"], Cleanup::Zap), &observed);
                assert_eq!(lines.len(), 1);
                assert!(lines[0].starts_with("odd: its install record can't be read"));
            }
        }
    }

    #[test]
    fn a_need_comes_only_from_a_declared_bucket_and_the_one_it_names() {
        let main = |depends: &[&str]| {
            bucket(
                "main",
                REV,
                &[
                    ("app", manifest("2.0", depends)),
                    ("top", manifest("2.0", &["app"])),
                    ("helper", manifest("2.0", &[])),
                    ("fine", manifest("2.0", &[])),
                ],
            )
        };
        let extra = || {
            let manifests = [("helper", manifest("9", &[])), ("only", manifest("9", &[]))];
            bucket("extra", "x", &manifests)
        };
        for (need, helper_from, why) in [
            ("extra/helper", None, "but bucket extra is not declared"),
            (
                "extra/helper",
                Some("main"),
                "but bucket extra is not declared",
            ),
            ("only", None, "which no declared bucket has"),
            ("main/only", None, "which bucket main doesn't have"),
            (
                "helper",
                Some("extra"),
                "which comes from bucket extra, and that is not declared",
            ),
        ] {
            let mut apps = vec![
                Installed {
                    depends: Some(vec!["old".into()]),
                    ..installed("app", "1.0", "main")
                },
                installed("top", "1.0", "main"),
                installed("old", "1.0", "gone"),
            ];
            apps.extend(helper_from.map(|from| installed("helper", "2.0", from)));
            let observed = Observed {
                apps,
                buckets: vec![extra(), main(&[need])],
                ..Observed::default()
            };
            assert_eq!(
                switch(&desired(&["top", "app", "fine"], Cleanup::None), &observed),
                [
                    "install fine 2.0 from main".to_string(),
                    "top: it needs app, which can't be put as declared".into(),
                    format!("app: it needs {need}, {why}"),
                ],
                "{need}"
            );
        }
        let observed = Observed {
            buckets: vec![extra(), main(&["Helper"])],
            ..Observed::default()
        };
        assert_eq!(
            switch(&desired(&["app"], Cleanup::None), &observed),
            [
                "install helper 2.0 from main (needed by app)",
                "install app 2.0 from main"
            ]
        );
        let mut both = desired(&["app"], Cleanup::None);
        both.buckets.push(Bucket {
            name: "extra".into(),
            url: "https://h/extra".into(),
            rev: REV.into(),
        });
        both.apps.push(App {
            bucket: "extra".into(),
            name: "helper".into(),
            hold: None,
        });
        let observed = Observed {
            buckets: vec![main(&["main/helper"]), extra()],
            ..Observed::default()
        };
        assert_eq!(
            switch(&both, &observed),
            [
                "move bucket extra x -> 01234567",
                "install helper 9 from extra",
                "app: it needs main/helper, but helper comes from bucket extra",
            ]
        );
    }

    #[test]
    fn a_need_given_as_an_address_is_reported_without_its_login() {
        for need in [
            "https://me:s3cret@h/lib.json",
            "https://me:pw/s3cret@h",
            "https://s3cret@h",
            "https://h/lib.json?token=s3cret",
            "https://me:s3cret@h/a b.json",
        ] {
            let mut observed = Observed {
                apps: vec![installed("app", "1.0", "main")],
                buckets: vec![bucket("main", REV, &[("app", manifest("2.0", &[need]))])],
                ..Observed::default()
            };
            let wanted = desired(&["app"], Cleanup::Zap);
            let lines = switch(&wanted, &observed);
            assert!(lines[0].starts_with("app: it needs"), "{lines:?}");
            assert!(!format!("{lines:?}").contains("s3cret"), "{lines:?}");

            observed.apps[0].depends = Some(vec![need.into()]);
            observed.apps[0].held = true;
            let lines = switch(&wanted, &observed);
            assert!(!format!("{lines:?}").contains("s3cret"), "{lines:?}");
        }
    }

    #[test]
    fn an_app_to_unpack_with_is_a_need_until_there_is_one() {
        let zipped = Manifest {
            helpers: vec!["dark".into()],
            ..manifest("2.0", &[])
        };
        let mut observed = Observed {
            apps: vec![installed("app", "1.0", "main")],
            buckets: vec![bucket("main", REV, &[("app", zipped)])],
            ..Observed::default()
        };
        let desired = desired(&["app"], Cleanup::Zap);
        let lines = switch(&desired, &observed);
        assert_eq!(lines, ["app: it needs dark, which no declared bucket has"]);
        observed.apps.push(installed("wixtoolset", "1.0", "extras"));
        assert!(switch(&desired, &observed).contains(&"update app 1.0 -> 2.0".into()));
        observed.apps.pop();
        let manifests = &mut observed.buckets[0].manifests;
        manifests.insert("dark".into(), manifest("3", &[]));
        assert_eq!(
            switch(&desired, &observed),
            [
                "install dark 3 from main (needed by app)",
                "update app 1.0 -> 2.0"
            ]
        );
    }

    #[test]
    fn cleanup_keeps_the_app_that_a_declared_app_is_unpacked_with() {
        let zipped = |version| Manifest {
            helpers: vec!["dark".into()],
            ..manifest(version, &[])
        };
        let toolset = Installed {
            depends: Some(vec!["runtime".into()]),
            ..installed("wixtoolset", "1.0", "extras")
        };
        for (hold, installed_app) in [(None, true), (Some(true), true), (None, false)] {
            for version in ["1.0", "2.0"] {
                let mut apps = vec![
                    toolset.clone(),
                    installed("runtime", "1.0", "extras"),
                    installed("extra", "1.0", "main"),
                ];
                apps.extend(installed_app.then(|| installed("app", "1.0", "main")));
                let mut observed = Observed {
                    apps,
                    buckets: vec![bucket("main", REV, &[("app", zipped(version))])],
                    ..Observed::default()
                };
                let mut desired = desired(&["app"], Cleanup::Zap);
                desired.apps[0].hold = hold;
                let removed = |observed: &Observed| {
                    let mut lines = switch(&desired, observed);
                    lines.retain(|line| line.starts_with("uninstall"));
                    lines
                };
                assert_eq!(removed(&observed), ["uninstall extra"]);

                observed.apps.push(installed("dark", "1.0", "main"));
                assert_eq!(
                    removed(&observed),
                    ["extra", "wixtoolset", "runtime"].map(|app| format!("uninstall {app}")),
                    "Scoop takes dark first"
                );
            }
        }
    }

    #[test]
    fn retired_apps_go_whatever_cleanup_is_and_keep_their_data() {
        let needing = |name: &str, need: &str| Installed {
            depends: Some(vec![need.into()]),
            ..installed(name, "1.0", "main")
        };
        let observed = Observed {
            apps: vec![
                installed("added", "1.0", "main"),
                installed("runtime", "1.0", "main"),
                needing("by-hand", "runtime"),
                installed("held", "1.0", "main"),
                installed("git", "1.0", "main"),
            ],
            buckets: vec![bucket("main", REV, &[("git", manifest("1.0", &[]))])],
            ..Observed::default()
        };
        for apps in [&["git"][..], &[]] {
            let mut desired = desired(apps, Cleanup::None);
            assert!(switch(&desired, &observed).is_empty());
            desired.retired = ["Added", "runtime", "never-there"].map(Into::into).into();
            assert_eq!(
                switch(&desired, &observed),
                [
                    "leave runtime: an app that stays needs it",
                    "uninstall added"
                ]
            );
        }
        let mut zap = desired(&["git"], Cleanup::Zap);
        zap.retired = vec!["added".into()];
        let plan = compare(&zap, &observed, Activation::Rollback).unwrap();
        assert!(lines(&plan).iter().any(|line| line == "uninstall added"));
        assert!(!lines(&plan).iter().any(|line| line.contains("data")));
    }

    #[test]
    fn a_missing_token_stops_only_what_it_is_needed_for() {
        let private = |version: &str, host: &str| Manifest {
            downloads: BTreeMap::from([(
                Architecture::X64,
                vec![format!("https://{host}/{version}.zip").as_str().into()],
            )]),
            ..manifest(version, &[])
        };
        let offers = [
            ("new", private("2.0", "Forge.example")),
            ("old", private("2.0", "forge.example")),
            ("same", private("1.0", "forge.example")),
            ("other", private("2.0", "forge.example.org")),
        ];
        let observed = Observed {
            apps: vec![
                installed("old", "1.0", "main"),
                installed("same", "1.0", "main"),
            ],
            buckets: vec![bucket("main", REV, &offers)],
            without_token: vec![crate::scoop::PrivateHost {
                url_prefix: "https://forge.example".into(),
                token_file: "C:/token".into(),
            }],
            ..Observed::default()
        };
        let desired = desired(&["new", "old", "same", "other"], Cleanup::None);
        let why = "its download needs the token in C:/token, which doesn't exist";
        assert_eq!(
            switch(&desired, &observed),
            [
                "install other 2.0 from main".to_string(),
                format!("new: {why}"),
                format!("old: {why}"),
            ]
        );
        let observed = Observed {
            without_token: Vec::new(),
            ..observed
        };
        assert_eq!(switch(&desired, &observed).len(), 3);
    }

    #[test]
    fn a_need_named_with_its_bucket_is_not_met_by_another_buckets_app_for_all_users() {
        for (need, from, problem) in [
            ("main/lib", Some("main"), None),
            ("lib", Some("extras"), None),
            ("Main/lib", Some("extras"), Some("comes from bucket extras")),
            ("main/lib", None, Some("did not come from a bucket")),
        ] {
            let mut lib = installed("lib", "1.0", "main");
            lib.global = true;
            lib.bucket = from.map(Into::into);
            let app = manifest("2.0", &[need]);
            let observed = Observed {
                apps: vec![installed("app", "1.0", "main"), lib],
                buckets: vec![bucket(
                    "main",
                    REV,
                    &[("app", app), ("lib", manifest("1.0", &[]))],
                )],
                ..Observed::default()
            };
            let lines = switch(&desired(&["app"], Cleanup::None), &observed);
            let updates = lines.contains(&"update app 1.0 -> 2.0".into());
            assert_eq!(updates, problem.is_none(), "{lines:?}");
            if let Some(problem) = problem {
                let line = lines.iter().find(|line| line.starts_with("app: ")).unwrap();
                assert!(line.contains(need) && line.contains(problem), "{line}");
            }
        }
    }

    #[test]
    fn a_version_without_a_download_for_this_pc_is_a_problem_and_no_change() {
        let arm_only = |version: &str| Manifest {
            downloads: BTreeMap::from([(Architecture::Arm64, vec!["https://h/x".into()])]),
            ..manifest(version, &[])
        };
        for (version, from) in [
            (None, "main"),
            (Some("1.0"), "main"),
            (Some("3.0"), "main"),
            (Some("2.0"), "extras"),
        ] {
            let app = version.map(|version| installed("app", version, from));
            let mut observed = Observed {
                apps: app.into_iter().collect(),
                buckets: vec![bucket("main", REV, &[("app", arm_only("2.0"))])],
                ..Observed::default()
            };
            let desired = desired(&["app"], Cleanup::None);
            let why = ["app: it has no download for 64bit"];
            assert_eq!(switch(&desired, &observed), why, "{version:?}");

            // An update keeps the architecture, and an app that is installed anew gets the PC's.
            for app in &mut observed.apps {
                app.architecture = Some(Architecture::Arm64);
            }
            let is_update = version.is_some() && from == "main";
            assert_eq!(switch(&desired, &observed) != why, is_update, "{version:?}");
        }
        let need = [("app", manifest("2.0", &["lib"])), ("lib", arm_only("1"))];
        let observed = Observed {
            buckets: vec![bucket("main", REV, &need)],
            ..Observed::default()
        };
        assert_eq!(
            switch(&desired(&["app"], Cleanup::None), &observed),
            ["app: it needs lib, which can't be put as declared: it has no download for 64bit"]
        );
    }

    #[test]
    fn a_need_named_with_its_bucket_moves_there() {
        let both = |apps: &[&str], main: &[(&str, Manifest)], lib: Installed| {
            let mut desired = desired(&[], Cleanup::None);
            desired.buckets.push(Bucket {
                name: "extras".into(),
                url: "https://h/extras".into(),
                rev: REV.into(),
            });
            for app in apps {
                let (bucket, name) = app.split_once('/').unwrap();
                desired.apps.push(App {
                    bucket: bucket.into(),
                    name: name.into(),
                    hold: None,
                });
            }
            let extras = [
                ("app", manifest("2.0", &["Extras/Lib"])),
                ("lib", manifest("2.0", &[])),
            ];
            let observed = Observed {
                apps: vec![lib],
                buckets: vec![bucket("main", REV, main), bucket("extras", REV, &extras)],
                ..Observed::default()
            };
            (desired, observed)
        };
        let main = [
            ("lib", manifest("1.0", &[])),
            ("other", manifest("1.0", &["lib"])),
            ("strict", manifest("1.0", &["main/lib"])),
        ];
        let lib = || installed("lib", "1.0", "main");
        let moves = "reinstall lib 1.0 -> 2.0 from extras";
        let install = "install app 2.0 from extras";

        let (desired, observed) = both(&["extras/app"], &main, lib());
        assert_eq!(switch(&desired, &observed), [moves, install]);
        // Also when an app without a preference is looked at first.
        let (desired, observed) = both(&["main/other", "extras/app"], &main, lib());
        assert_eq!(
            switch(&desired, &observed),
            [moves, "install other 1.0 from main", install]
        );
        // Two apps that each name another bucket.
        let (desired, observed) = both(&["main/strict", "extras/app"], &main, lib());
        assert_eq!(
            switch(&desired, &observed),
            [
                "install strict 1.0 from main",
                "app: it needs Extras/Lib, but lib comes from bucket main",
            ]
        );
        // One that stays as it is names the other bucket.
        let (desired, mut observed) = both(&["main/strict", "extras/app"], &main, lib());
        observed.apps.push(Installed {
            depends: Some(vec!["main/lib".into()]),
            held: true,
            ..installed("strict", "0.9", "main")
        });
        let lines = switch(&desired, &observed);
        assert!(lines.contains(&"app: it needs Extras/Lib, but lib comes from bucket main".into()));

        let held = Installed {
            held: true,
            ..lib()
        };
        let (desired, observed) = both(&["extras/app"], &main, held);
        let lines = switch(&desired, &observed);
        assert!(
            lines
                .last()
                .unwrap()
                .contains("but lib comes from bucket main")
        );
        let (desired, mut observed) = both(&["extras/app"], &main, lib());
        observed
            .running
            .insert("lib".into(), BTreeSet::from(["lib.exe".to_string()]));
        assert_eq!(
            switch(&desired, &observed),
            [
                "app: it needs lib, which can't be put as declared: can't change to 2.0 while it \
                 runs; close lib.exe and run this again"
            ]
        );
    }

    #[test]
    fn a_blocked_bucket_claims_only_the_needs_it_has() {
        let refused = |manifests: &[(&str, Manifest)]| {
            let mut bucket = bucket("extras", "x", manifests);
            if let Checkout::Present { refusal, .. } = &mut bucket.checkout {
                *refusal = Some("it has local changes".into());
            }
            bucket
        };
        let main = bucket(
            "main",
            REV,
            &[
                ("app", manifest("2.0", &["lib"])),
                ("lib", manifest("2.0", &[])),
            ],
        );
        let mut desired = desired(&["app"], Cleanup::Zap);
        desired.buckets.push(Bucket {
            name: "extras".into(),
            url: "https://h/extras".into(),
            rev: REV.into(),
        });
        let first = |extras: ObservedBucket| {
            let observed = Observed {
                apps: vec![installed("extra", "1.0", "main")],
                buckets: vec![extras, main.clone()],
                ..Observed::default()
            };
            let lines = switch(&desired, &observed);
            assert!(lines.last().unwrap().contains("none are removed"));
            lines[0].clone()
        };
        let install = "install lib 2.0 from main (needed by app)";
        assert_eq!(first(refused(&[("other", manifest("1", &[]))])), install);
        let has_it = refused(&[("lib", manifest("9", &[]))]);
        let unread = ObservedBucket {
            readable: false,
            ..refused(&[])
        };
        for extras in [has_it, unread] {
            assert_eq!(first(extras), "bucket extras: it has local changes");
        }
    }

    #[test]
    fn an_app_that_stays_keeps_its_needs_and_unlisted_apps_stop_cleanup() {
        let mut observed = Observed {
            apps: vec![
                installed("app", "1.0", "main"),
                Installed {
                    depends: Some(vec!["lib".into()]),
                    ..installed("busy", "1.0", "main")
                },
                installed("lib", "1.0", "main"),
                Installed {
                    depends: Some(vec!["a-need".into()]),
                    ..installed("user", "1.0", "main")
                },
                installed("a-need", "1.0", "main"),
            ],
            buckets: vec![bucket("main", REV, &[("app", manifest("1.0", &[]))])],
            ..Observed::default()
        };
        let programs = BTreeSet::from(["busy.exe".to_string()]);
        observed.running.insert("busy".into(), programs);
        let desired = desired(&["app"], Cleanup::Uninstall);
        assert_eq!(
            switch(&desired, &observed),
            [
                "leave lib: an app that stays needs it",
                "uninstall user",
                "uninstall a-need",
                "busy: can't uninstall it while it runs; close busy.exe and run this again",
            ]
        );
        observed.unlisted = vec!["my app".into()];
        assert_eq!(
            switch(&desired, &observed),
            ["undeclared apps: none are removed, because Scoop doesn't say what my app is"]
        );
    }

    #[test]
    fn a_blocked_bucket_holds_back_its_apps_and_those_that_need_them() {
        let refused = ObservedBucket {
            checkout: Checkout::Unknown {
                why: "offline".into(),
            },
            readable: false,
            ..bucket("extras", "x", &[])
        };
        let main = bucket(
            "main",
            REV,
            &[
                ("app", manifest("2.0", &["extras/lib"])),
                ("fine", manifest("2.0", &[])),
            ],
        );
        let observed = Observed {
            apps: vec![
                installed("app", "1.0", "main"),
                installed("lib", "1.0", "extras"),
                installed("undeclared", "1.0", "main"),
            ],
            buckets: vec![main, refused],
            ..Observed::default()
        };
        let mut desired = desired(&["app", "fine"], Cleanup::Zap);
        desired.buckets.push(Bucket {
            name: "extras".into(),
            url: "https://h/extras".into(),
            rev: REV.into(),
        });
        for name in ["lib", "new"] {
            desired.apps.push(App {
                bucket: "extras".into(),
                name: name.into(),
                hold: None,
            });
        }
        assert_eq!(
            switch(&desired, &observed),
            [
                "install fine 2.0 from main",
                "leave lib: bucket extras can't be put at its locked commit",
                "bucket extras: offline",
                "app: it needs lib, which can't be put as declared",
                "new: bucket extras can't be put at its locked commit",
                "undeclared apps: none are removed, because bucket extras is not at its locked \
                 commit",
            ]
        );
    }

    #[test]
    fn a_bucket_with_another_address_or_local_work_is_blocked() {
        let mut observed = Observed {
            buckets: vec![bucket("main", "x", &[])],
            ..Observed::default()
        };
        let block = |observed: &Observed| {
            let plan = compare(
                &desired(&["app"], Cleanup::Zap),
                observed,
                Activation::Switch,
            );
            let plan = plan.unwrap();
            assert!(!plan.has_changes());
            plan.problems[0].to_string()
        };
        let set = |observed: &mut Observed, address: &str, why: Option<&str>| {
            observed.buckets[0].checkout = Checkout::Present {
                url: address.into(),
                head: "x".into(),
                refusal: why.map(Into::into),
            };
        };
        set(&mut observed, "https://me:s3cret@h/other", None);
        let message = block(&observed);
        assert!(message.contains("https://h/other") && message.contains("https://h/main"));
        assert!(!message.contains("s3cret"));
        set(
            &mut observed,
            "https://h/main.git",
            Some("it has local changes"),
        );
        assert_eq!(block(&observed), "scoop: bucket main: it has local changes");
    }

    const NAMES: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "7zip"];

    /// Some name the bucket.
    fn needs(random: &mut Random) -> Vec<String> {
        let mut needs = random.some(&NAMES, 12);
        for need in &mut needs {
            if random.chance(30) {
                *need = format!(
                    "{}/{need}",
                    ["main", "extras", "undeclared"][random.below(3)]
                );
            }
        }
        needs
    }

    fn world(random: &mut Random) -> (Desired, Observed) {
        let mut buckets = Vec::new();
        for name in ["main", "extras", "undeclared"] {
            let mut manifests = Vec::new();
            for app in NAMES {
                if random.chance(80) {
                    let version = ["1.0", "2.0", "nightly"][random.below(3)];
                    let depends = needs(random);
                    let depends: Vec<_> = depends.iter().map(String::as_str).collect();
                    manifests.push((app, manifest(version, &depends)));
                }
            }
            let head = if random.chance(50) { REV } else { "old" };
            let mut bucket = bucket(name, head, &manifests);
            if random.chance(5) {
                bucket.checkout = Checkout::Unknown {
                    why: "offline".into(),
                };
                bucket.readable = false;
                bucket.manifests.clear();
            }
            buckets.push(bucket);
        }
        let mut apps = Vec::new();
        for name in random.some(&NAMES, 60) {
            let version = ["1.0", "2.0", "nightly-1"][random.below(3)];
            let from = ["main", "extras", "undeclared"][random.below(3)];
            apps.push(Installed {
                bucket: random.chance(90).then(|| from.to_string()),
                held: random.chance(20),
                broken: random.chance(10),
                unreadable: random.chance(3),
                global: random.chance(10),
                depends: random.chance(97).then(|| needs(random)),
                ..installed(&name, version, from)
            });
            if random.chance(5) {
                let app = apps.last_mut().unwrap();
                *app = Installed {
                    failed: true,
                    version: random.chance(50).then(|| "1.0".into()),
                    broken: false,
                    ..app.clone()
                };
                if app.version.is_none() {
                    app.depends = None;
                }
            }
        }
        let running = random.some(&NAMES, 5);
        let running = running
            .into_iter()
            .map(|name| (name, BTreeSet::from(["x.exe".to_string()])));
        let observed = Observed {
            apps,
            buckets,
            running: running.collect(),
            architecture: Architecture::X64,
            ..Observed::default()
        };
        let wanted = if random.chance(10) {
            Vec::new()
        } else {
            random.some(&NAMES, 40)
        };
        let mut desired = desired(
            &[],
            [Cleanup::None, Cleanup::Uninstall, Cleanup::Zap][random.below(3)],
        );
        desired.buckets.push(Bucket {
            name: "extras".into(),
            url: "https://h/extras".into(),
            rev: REV.into(),
        });
        for name in wanted {
            desired.apps.push(App {
                bucket: ["main", "extras"][random.below(2)].into(),
                name,
                hold: [None, None, None, Some(true), Some(false)][random.below(5)],
            });
        }
        desired.keep_data = random.some(&NAMES, 30);
        (desired, observed)
    }

    fn settle(observed: &Observed, plan: &Plan) -> Observed {
        let mut after = observed.clone();
        for change in &plan.changes {
            let Change {
                name,
                source,
                action,
                ..
            } = change;
            let at = after
                .apps
                .iter()
                .position(|app| !app.global && app.name == *name);
            match action {
                Action::Pin { to, .. } => {
                    let mut buckets = after.buckets.iter_mut();
                    let bucket = buckets.find(|bucket| bucket.name == *name).unwrap();
                    if let Checkout::Present { head, .. } = &mut bucket.checkout {
                        *head = to.clone();
                    }
                }
                Action::Install { .. }
                | Action::Update { .. }
                | Action::Downgrade { .. }
                | Action::Reinstall { .. } => {
                    let source = source.as_deref().unwrap();
                    let bucket = after.buckets.iter().find(|bucket| bucket.name == source);
                    let manifest = bucket.unwrap().manifests[name].clone();
                    let version = manifest.version.replace("nightly", "nightly-2");
                    if let Some(at) = at {
                        after.apps.remove(at);
                    }
                    after.apps.push(Installed {
                        depends: Some(manifest.depends),
                        ..installed(name, &version, source)
                    });
                }
                Action::Repair { .. } => after.apps[at.unwrap()].broken = false,
                Action::Hold => after.apps[at.unwrap()].held = true,
                Action::Unhold => after.apps[at.unwrap()].held = false,
                Action::Uninstall => drop(after.apps.remove(at.unwrap())),
                Action::Purge | Action::Leave { .. } => {}
            }
        }
        after
    }

    fn for_many_worlds(check: impl Fn(&Desired, &Observed, Activation, &Plan)) {
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        for _ in 0..20_000 {
            let (desired, observed) = world(&mut random);
            for activation in [Activation::Switch, Activation::Rollback] {
                let plan = compare(&desired, &observed, activation).unwrap();
                check(&desired, &observed, activation, &plan);
            }
        }
    }

    fn removes(change: &Change) -> bool {
        matches!(change.action, Action::Uninstall | Action::Purge)
    }

    #[test]
    fn kept_data_is_never_deleted_and_a_rollback_deletes_none() {
        for_many_worlds(|desired, _, activation, plan| {
            for change in plan.changes.iter().filter(|c| c.action == Action::Purge) {
                assert_eq!(activation, Activation::Switch);
                assert_eq!(desired.cleanup, Cleanup::Zap);
                assert!(!desired.keep_data.contains(&change.name), "{change}");
            }
        });
    }

    #[test]
    fn an_empty_or_unknown_state_removes_nothing() {
        for_many_worlds(|desired, observed, activation, plan| {
            let removes_any = plan.changes.iter().any(removes);
            assert!(!(desired.apps.is_empty() && removes_any));

            let mut unreadable = observed.clone();
            for app in &mut unreadable.apps {
                app.depends = None;
            }
            let held = |app: &App| {
                let mut apps = unreadable.apps.iter();
                app.hold == Some(true) && apps.any(|i| i.name == app.name && !i.failed && !i.global)
            };
            if desired.apps.iter().any(held) {
                let plan = compare(desired, &unreadable, activation).unwrap();
                assert!(!plan.changes.iter().any(removes), "{:?}", lines(&plan));
            }
        });
    }

    #[test]
    fn a_second_run_after_a_successful_one_changes_nothing() {
        for_many_worlds(|desired, observed, activation, plan| {
            if plan.problems.is_empty() {
                let after = settle(observed, plan);
                let again = compare(desired, &after, activation).unwrap();
                assert!(
                    !again.has_changes(),
                    "{:?} then {:?}",
                    lines(plan),
                    lines(&again)
                );
                assert!(again.problems.is_empty(), "{:?}", lines(&again));
            }
        });
    }

    fn changes<'a>(plan: &'a Plan, app: &'a str) -> impl Iterator<Item = &'a Change> {
        let changes = plan.changes.iter().filter(|change| change.is_change());
        let is_app = |change: &&Change| !matches!(change.action, Action::Pin { .. });
        changes
            .filter(is_app)
            .filter(move |change| change.name == app)
    }

    #[test]
    fn a_held_or_unreadable_app_is_never_changed_and_a_failed_one_never_removed() {
        for_many_worlds(|desired, observed, _, plan| {
            for app in observed.apps.iter().filter(|app| !app.global) {
                let declared = desired.apps.iter().find(|d| d.name == app.name);
                let hold = declared.and_then(|declared| declared.hold);
                if hold.unwrap_or(app.held) || app.unreadable {
                    let mut changes = changes(plan, &app.name);
                    assert_eq!(changes.find(|change| change.action != Action::Hold), None);
                }
                if app.failed {
                    assert!(!changes(plan, &app.name).any(removes));
                }
            }
        });
    }

    #[test]
    fn an_app_changes_only_when_all_it_needs_is_there_or_will_be() {
        for_many_worlds(|desired, observed, _, plan| {
            for (app, needs) in &plan.needs {
                assert!(changes(plan, app).count() > 0);
                assert!(!plan.problems.iter().any(|problem| problem.name == *app));
                for need in needs {
                    let installed = observed.installed(need).is_some_and(|need| !need.failed);
                    let global = observed.apps.iter().any(|a| a.global && a.name == *need);
                    let comes = changes(plan, need).next();
                    assert!(installed || global || comes.is_some(), "{app} {need}");
                    assert!(!plan.problems.iter().any(|problem| problem.name == *need));
                    let source = comes.and_then(|change| change.source.as_deref());
                    let is_declared = |s: &str| desired.buckets.iter().any(|b| b.name == s);
                    assert!(source.is_none_or(is_declared));
                }
            }
        });
    }

    #[test]
    fn nothing_that_an_app_that_stays_needs_is_removed() {
        for_many_worlds(|_, observed, _, plan| {
            let removed = |key: &str| changes(plan, key).any(|c| c.action == Action::Uninstall);
            if !plan.changes.iter().any(removes) {
                return;
            }
            for app in observed.apps.iter().filter(|app| !app.global) {
                if changes(plan, &app.name).count() > 0 {
                    continue;
                }
                for need in app.depends.iter().flatten() {
                    let need = app_key(need).unwrap();
                    assert!(!removed(&need), "{} needs {need}", app.name);
                }
            }
        });
    }
}

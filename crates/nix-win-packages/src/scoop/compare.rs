use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::{
    App, Bucket, Checkout, Cleanup, Desired, Installed, Manifest, Observed, app_key, is_nightly,
    parse_reference, same_repository,
};
use crate::{Action, Activation, Manager, Plan, Problem, redact};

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
/// Nothing is removed when no app is declared, or when it is unknown what a declared app needs.
pub fn compare(desired: &Desired, observed: &Observed, activation: Activation) -> Result<Plan> {
    desired.validate()?;
    let mut plan = Plan::default();
    for bucket in &desired.buckets {
        compare_bucket(bucket, observed, &mut plan);
    }
    let mut walk = Walk {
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
        kept: BTreeSet::new(),
        unknown: Vec::new(),
        plan,
    };
    for app in &desired.apps {
        walk.visit(&app.name.to_ascii_lowercase(), &app.name, None, &app.name);
    }
    for app in observed
        .apps
        .iter()
        .filter(|app| app.held && !app.global && !app.failed)
    {
        let key = app.name.to_ascii_lowercase();
        if !walk.declared.contains_key(&key) {
            walk.visit(&key, &app.name, None, &app.name);
        }
    }
    let Walk {
        kept,
        unknown,
        declared,
        mut plan,
        ..
    } = walk;
    if desired.cleanup != Cleanup::None {
        let protected = Protected {
            kept,
            unknown,
            declared: declared.into_keys().collect(),
        };
        remove(desired, observed, activation, &protected, &mut plan)?;
    }
    Ok(plan)
}

fn compare_bucket(bucket: &Bucket, observed: &Observed, plan: &mut Plan) {
    let present = observed
        .buckets
        .iter()
        .find(|b| b.name.eq_ignore_ascii_case(&bucket.name));
    let mut from = None;
    if let Some(Checkout::Present { url, head, refusal }) = present.map(|b| &b.checkout) {
        let blocker = if same_repository(url, &bucket.url) {
            refusal.clone()
        } else {
            Some(format!(
                "this bucket is already added from {}, but the config wants {}; remove it with \
                 `scoop bucket rm {}` or rename yours",
                redact(url),
                redact(&bucket.url),
                bucket.name
            ))
        };
        if let Some(message) = blocker {
            plan.blockers.push(Problem {
                manager: SCOOP,
                name: format!("bucket {}", bucket.name),
                message,
            });
            return;
        }
        if head.eq_ignore_ascii_case(&bucket.rev) {
            return;
        }
        from = Some(head.clone());
    }
    let to = bucket.rev.clone();
    plan.push(SCOOP, &bucket.name, None, Action::Pin { from, to });
}

struct Walk<'a> {
    observed: &'a Observed,
    declared: BTreeMap<String, &'a App>,
    /// The locked commit of each declared bucket.
    locked: BTreeMap<String, &'a str>,
    kept: BTreeSet<String>,
    /// Apps whose needs can't be told.
    unknown: Vec<String>,
    plan: Plan,
}

impl<'a> Walk<'a> {
    fn manifest(&self, bucket: &str, key: &str) -> Option<&'a Manifest> {
        let mut buckets = self.observed.buckets.iter();
        let bucket = buckets.find(|b| b.name.eq_ignore_ascii_case(bucket))?;
        bucket.manifests.get(key)
    }

    fn installed(&self, key: &str) -> Option<&'a Installed> {
        let mut apps = self.observed.apps.iter();
        apps.find(|app| !app.global && app.name.eq_ignore_ascii_case(key))
    }

    /// The first bucket that has the app, in Scoop's own order.
    fn find_bucket(&self, key: &str) -> Option<&'a str> {
        let mut buckets = self.observed.buckets.iter();
        let found = buckets.find(|bucket| bucket.manifests.contains_key(key))?;
        Some(&found.name)
    }

    fn visit_needs(&mut self, app: &str, depends: Option<&[String]>) {
        let Some(depends) = depends else {
            self.unknown.push(app.to_string());
            return;
        };
        for reference in depends {
            match parse_reference(reference) {
                Ok((bucket, key)) => self.visit(&key, &key, bucket.as_deref(), app),
                Err(error) => {
                    self.unknown.push(app.to_string());
                    self.plan.problem(SCOOP, app, error.to_string());
                }
            }
        }
    }

    /// Plan for one app after everything it needs. `needed_by` is the app itself unless it is only a
    /// dependency.
    fn visit(&mut self, key: &str, name: &str, wanted_bucket: Option<&str>, needed_by: &str) {
        if !self.kept.insert(key.to_string()) {
            return;
        }
        let declared = self.declared.get(key).copied();
        let name = declared.map_or(name, |app| &app.name);
        let installed = self.installed(key);
        let global = self
            .observed
            .apps
            .iter()
            .any(|app| app.global && app.name.eq_ignore_ascii_case(key));
        if installed.is_none() && global {
            self.leave(
                name,
                "it is installed for all users, which nix-win doesn't manage",
            );
            return;
        }
        let working = installed.filter(|app| !app.failed);
        if let Some(app) = working
            && declared.map_or(app.held, |app| app.hold)
        {
            self.visit_needs(name, app.depends.as_deref());
            self.repair(app);
            self.keep_held(app, declared);
            return;
        }

        let bucket = match (declared, working) {
            (Some(app), _) => Some(app.bucket.as_str()),
            (None, Some(app)) => app.bucket.as_deref(),
            (None, None) => wanted_bucket.or_else(|| self.find_bucket(key)),
        };
        let locked = bucket.is_some_and(|b| self.locked.contains_key(&b.to_ascii_lowercase()));
        if let (Some(app), None, false) = (working, declared, locked) {
            self.visit_needs(name, app.depends.as_deref());
            self.repair(app);
            return;
        }
        let Some((bucket, manifest)) = bucket.and_then(|b| Some((b, self.manifest(b, key)?)))
        else {
            self.missing(name, bucket, needed_by, working);
            return;
        };
        let Some(app) = working else {
            self.visit_needs(name, Some(&manifest.depends));
            let install = Action::Install {
                version: Some(manifest.version.clone()),
                needed_by: declared.is_none().then(|| needed_by.to_string()),
            };
            self.plan.push(SCOOP, name, Some(bucket), install);
            if declared.is_some_and(|app| app.hold) {
                self.plan.push(SCOOP, name, None, Action::Hold);
            }
            return;
        };
        self.move_to_locked(app, bucket, manifest);
    }

    fn repair(&mut self, app: &Installed) {
        if app.broken {
            let version = app.version.clone().unwrap_or_default();
            let repair = Action::Repair { version };
            self.plan.push(SCOOP, &app.name, None, repair);
        }
    }

    fn keep_held(&mut self, app: &Installed, declared: Option<&App>) {
        let version = app.version.as_deref().unwrap_or("its version");
        let Some(declared) = declared else {
            let why = format!("it is held at {version} in Scoop, though not declared");
            return self.leave(&app.name, &why);
        };
        if !app.held {
            self.plan.push(SCOOP, &app.name, None, Action::Hold);
        }
        let key = app.name.to_ascii_lowercase();
        if let Some(manifest) = self.manifest(&declared.bucket, &key)
            && Some(&manifest.version) != app.version.as_ref()
        {
            let why = format!("held at {version}; the bucket has {}", manifest.version);
            self.leave(&app.name, &why);
        }
    }

    fn move_to_locked(&mut self, app: &Installed, bucket: &str, manifest: &Manifest) {
        let name = &app.name;
        let from = app.version.clone().unwrap_or_default();
        let to = manifest.version.clone();
        let same_source = app
            .bucket
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case(bucket));
        let same_version = from == to || is_nightly(&from) && is_nightly(&to);
        let running = self.observed.running.get(&name.to_ascii_lowercase());
        let action = if !same_source {
            Some(Action::Reinstall { from, to })
        } else if same_version {
            None
        } else if crate::version::compare(&from, &to).is_gt() {
            Some(Action::Downgrade { from, to })
        } else {
            Some(Action::Update { from, to })
        };
        if let (Some(_), Some(programs)) = (&action, running) {
            self.visit_needs(name, app.depends.as_deref());
            let message = format!(
                "can't change to {} while it runs; close {} and run this again",
                manifest.version,
                list(programs)
            );
            self.plan.problem(SCOOP, name, message);
            return;
        }
        self.visit_needs(name, Some(&manifest.depends));
        if app.held {
            self.plan.push(SCOOP, name, None, Action::Unhold);
        }
        match action {
            Some(action) => self.plan.push(SCOOP, name, Some(bucket), action),
            None => self.repair(app),
        }
    }

    fn missing(
        &mut self,
        name: &str,
        bucket: Option<&str>,
        needed_by: &str,
        working: Option<&Installed>,
    ) {
        let place = match bucket.map(|b| (b, self.locked.get(&b.to_ascii_lowercase()))) {
            Some((bucket, Some(rev))) => format!("bucket {bucket} at {}", &rev[..8]),
            Some((bucket, None)) => format!("bucket {bucket}"),
            None => "any bucket".to_string(),
        };
        let mut message = format!("there is no such app in {place}");
        if needed_by != name {
            message += &format!(" (needed by {needed_by})");
        }
        self.plan.problem(SCOOP, name, message);
        match working {
            Some(app) => self.visit_needs(name, app.depends.as_deref()),
            None => self.unknown.push(name.to_string()),
        }
    }

    fn leave(&mut self, name: &str, why: &str) {
        let why = why.to_string();
        self.plan.push(SCOOP, name, None, Action::Leave { why });
    }
}

struct Protected {
    /// Declared and held apps, and everything they need.
    kept: BTreeSet<String>,
    declared: BTreeSet<String>,
    unknown: Vec<String>,
}

fn remove(
    desired: &Desired,
    observed: &Observed,
    activation: Activation,
    protected: &Protected,
    plan: &mut Plan,
) -> Result<()> {
    let leave = |plan: &mut Plan, name: &str, why: &str| {
        let why = why.to_string();
        plan.push(SCOOP, name, None, Action::Leave { why });
    };
    if desired.apps.is_empty() {
        leave(
            plan,
            "undeclared apps",
            "no apps are declared, so none are removed",
        );
        return Ok(());
    }
    if !protected.unknown.is_empty() {
        let message = format!(
            "none are removed, because it is unknown what {} needs",
            list(&protected.unknown)
        );
        plan.problem(SCOOP, "undeclared apps", message);
        return Ok(());
    }
    let keep_data = desired
        .keep_data
        .iter()
        .map(|name| app_key(name))
        .collect::<Result<BTreeSet<_>>>()?;
    let mut apps: Vec<_> = observed.apps.iter().collect();
    apps.sort_by_key(|app| app.name.to_ascii_lowercase());
    for app in apps {
        let key = app.name.to_ascii_lowercase();
        if !app.global && protected.kept.contains(&key) {
            continue;
        }
        if app.global {
            if !protected.declared.contains(&key) {
                leave(
                    plan,
                    &app.name,
                    "it is installed for all users, which nix-win doesn't manage",
                );
            }
        } else if HELPERS.contains(&key.as_str()) {
            leave(plan, &app.name, "Scoop itself uses it");
        } else if let Some(programs) = observed.running.get(&key) {
            let message = format!(
                "can't uninstall it while it runs; close {} and run this again",
                list(programs)
            );
            plan.problem(SCOOP, &app.name, message);
        } else {
            plan.push(SCOOP, &app.name, None, Action::Uninstall);
            let zap = desired.cleanup == Cleanup::Zap && activation == Activation::Switch;
            if zap && !keep_data.contains(&key) {
                plan.push(SCOOP, &app.name, None, Action::Purge);
            }
        }
    }
    Ok(())
}

pub(super) fn list<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let names: Vec<_> = names.into_iter().map(String::as_str).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Change;
    use crate::scoop::ObservedBucket;

    const REV: &str = "0123456789012345678901234567890123456789";

    fn manifest(version: &str, depends: &[&str]) -> Manifest {
        Manifest {
            version: version.into(),
            depends: depends.iter().map(ToString::to_string).collect(),
            urls: Vec::new(),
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
            hold: false,
        };
        Desired {
            apps: apps.iter().map(app).collect(),
            buckets: vec![Bucket {
                name: "main".into(),
                url: "https://h/main".into(),
                rev: REV.into(),
            }],
            cleanup,
            keep_data: Vec::new(),
        }
    }

    fn lines(plan: &Plan) -> Vec<String> {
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
                "uninstall ember",
                "uninstall extra",
                "delete the saved data of extra",
                "leave shared: it is installed for all users, which nix-win doesn't manage",
                "busy: can't uninstall it while it runs; close busy.exe and run this again",
            ]
        );

        observed.apps[0].held = true;
        observed.apps[0].depends = None;
        desired.apps[0].hold = true;
        let lines = switch(&desired, &observed);
        assert!(!lines.iter().any(|line| line.starts_with("uninstall")));
        assert!(lines.last().unwrap().contains("unknown what app needs"));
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
        desired.apps[0].hold = true;
        assert_eq!(
            switch(&desired, &observed),
            ["hold app", "leave app: held at 1.0; the bucket has 2.0"]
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
        desired.apps[0].hold = false;
        assert_eq!(
            switch(&desired, &observed),
            ["unhold app", "update app 1.0 -> 2.0"]
        );
    }

    #[test]
    fn a_bucket_with_another_address_or_local_work_blocks_everything() {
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
            plan.unwrap().blockers[0].to_string()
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

    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % limit as u64) as usize
        }

        fn chance(&mut self, percent: usize) -> bool {
            self.below(100) < percent
        }

        fn some(&mut self, percent: usize) -> Vec<String> {
            let mut names = Vec::new();
            for name in NAMES {
                if self.chance(percent) {
                    names.push(name.to_string());
                }
            }
            names
        }
    }

    const NAMES: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "7zip"];

    fn world(random: &mut Random) -> (Desired, Observed) {
        let mut buckets = Vec::new();
        for name in ["main", "extras", "undeclared"] {
            let mut manifests = Vec::new();
            for app in NAMES {
                if random.chance(80) {
                    let version = ["1.0", "2.0", "nightly"][random.below(3)];
                    let depends = random.some(12);
                    let depends: Vec<_> = depends.iter().map(String::as_str).collect();
                    manifests.push((app, manifest(version, &depends)));
                }
            }
            let head = if random.chance(50) { REV } else { "old" };
            buckets.push(bucket(name, head, &manifests));
        }
        let mut apps = Vec::new();
        for name in random.some(60) {
            let version = ["1.0", "2.0", "nightly-1"][random.below(3)];
            let from = ["main", "extras", "undeclared"][random.below(3)];
            apps.push(Installed {
                bucket: random.chance(90).then(|| from.to_string()),
                held: random.chance(20),
                broken: random.chance(10),
                global: random.chance(10),
                depends: random.chance(97).then(|| random.some(12)),
                ..installed(&name, version, from)
            });
            if random.chance(5) {
                let app = apps.last_mut().unwrap();
                *app = Installed {
                    name,
                    failed: true,
                    ..Installed::default()
                };
            }
        }
        let running = random.some(5);
        let running = running
            .into_iter()
            .map(|name| (name, BTreeSet::from(["x.exe".to_string()])));
        let observed = Observed {
            apps,
            buckets,
            running: running.collect(),
        };
        let wanted = if random.chance(10) {
            Vec::new()
        } else {
            random.some(40)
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
                hold: random.chance(20),
            });
        }
        desired.keep_data = random.some(30);
        (desired, observed)
    }

    /// The state after every change of the plan worked.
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
                app.hold && apps.any(|i| i.name == app.name && !i.failed && !i.global)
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

    #[test]
    fn a_held_app_is_never_changed() {
        for_many_worlds(|desired, observed, _, plan| {
            for app in observed
                .apps
                .iter()
                .filter(|app| !app.failed && !app.global)
            {
                let declared = desired.apps.iter().find(|d| d.name == app.name);
                if declared.map_or(app.held, |declared| declared.hold) {
                    let mut changes = plan.changes.iter().filter(|c| c.is_change());
                    let changed = changes.find(|change| {
                        let is_app = !matches!(change.action, Action::Pin { .. });
                        let allowed = matches!(change.action, Action::Hold | Action::Repair { .. });
                        is_app && change.name == app.name && !allowed
                    });
                    assert_eq!(changed, None);
                }
            }
        });
    }
}

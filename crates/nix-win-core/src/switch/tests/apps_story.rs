//! What a user can expect of their apps, in a seed of `any_failure`. It works from what npm did and
//! what nix-win said, and never from nix-win's own record.

use super::apps::{Broken, FakeApps, Installed};
use super::*;

const NAMES: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
const VERSIONS: [&str; 2] = ["1.0.0", "2.0.0"];

#[derive(Debug, Clone, Default)]
pub struct Declared {
    cleans_up: bool,
    apps: BTreeMap<&'static str, &'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ran {
    Switch,
    Rollback(u64),
    Restore,
}

impl From<Target> for Ran {
    fn from(target: Target) -> Self {
        match target {
            Target::Config => Self::Switch,
            Target::Generation(number) => Self::Rollback(number),
        }
    }
}

/// An app that came or went.
#[derive(Debug)]
struct Event {
    name: String,
    came: bool,
    by_hand: bool,
    /// The run told how it ended, and nobody else was at the app during it.
    is_sure: bool,
}

/// When a generation was last reached.
#[derive(Debug, Clone)]
struct Reached {
    events: usize,
    there: Installed,
    /// Those that also were after each later try, since one can end after its apps were done.
    still_there: Installed,
    /// What a later run to it already said something about.
    told: BTreeSet<String>,
}

pub struct AppsStory {
    random: Random,
    /// Someone else installs and uninstalls too.
    others: bool,
    is_calm: bool,
    last: Declared,
    plans: BTreeMap<PathBuf, Declared>,
    events: Vec<Event>,
    reached: BTreeMap<u64, Reached>,
    run: Option<(Declared, Ran)>,
    /// A run ended without a word, or someone was at an app during it.
    has_doubts: bool,
    /// The apps that someone else is at during a run.
    meanwhile: BTreeSet<String>,
}

impl AppsStory {
    pub fn new(seed: u64, is_calm: bool, apps: &FakeApps) -> Self {
        let mut random = Random::new(seed.rotate_left(20));
        for name in NAMES {
            if random.below(3) == 0 {
                apps.by_hand(name, random.pick::<&str>(&VERSIONS));
            }
        }
        Self {
            others: random.chance(),
            is_calm,
            random,
            last: Declared::default(),
            plans: BTreeMap::new(),
            events: Vec::new(),
            reached: BTreeMap::new(),
            run: None,
            has_doubts: false,
            meanwhile: BTreeSet::new(),
        }
    }

    /// The apps of a new config.
    pub fn declare(&mut self, bench: &Bench, wanted: &Wanted) {
        let random = &mut self.random;
        self.last.cleans_up = random.chance();
        self.last.apps.retain(|_, _| random.below(3) > 0);
        for _ in 0..random.below(4) {
            let name = *random.pick(&NAMES);
            self.last.apps.insert(name, *random.pick(&VERSIONS));
        }
        let apps = self.last.apps.iter();
        let apps: Vec<String> = apps.map(|(name, at)| format!("{name} {at}")).collect();
        let apps: Vec<&str> = apps.iter().map(String::as_str).collect();
        let cleanup = if self.last.cleans_up {
            "uninstall"
        } else {
            "none"
        };
        bench.with_apps(wanted, cleanup, &apps);
        self.plans.insert(wanted.path.clone(), self.last.clone());
    }

    /// What someone does with an app by hand, as its new version or none.
    fn an_edit(&mut self) -> (&'static str, Option<String>) {
        let version = self.random.pick(&[None, Some("1.0.0"), Some("2.0.0")]);
        (*self.random.pick(&NAMES), version.map(Into::into))
    }

    /// What happens between two runs. Returns what the user did.
    pub fn time_passes(&mut self, apps: &FakeApps) -> Option<String> {
        if !self.others || self.random.chance() {
            return None;
        }
        let (name, app) = self.an_edit();
        let step = format!("by hand, {name} is now {app:?}");
        let mut npm = apps.npm.borrow_mut();
        let came = app.is_some();
        let before = match app {
            Some(app) => npm.apps.insert(name.into(), app),
            None => npm.apps.remove(name),
        };
        if before.is_some() != came {
            self.events.push(Event {
                name: name.into(),
                came,
                by_hand: true,
                is_sure: true,
            });
        }
        Some(step)
    }

    /// What fails in the next run, and what someone does with an app during it.
    pub fn goes_wrong(&mut self, apps: &FakeApps) {
        if self.is_calm {
            return;
        }
        let mut npm = apps.npm.borrow_mut();
        for name in NAMES {
            if self.random.below(4) == 0 {
                let how = [Broken::LeavesNothing, Broken::DoesItAllTheSame];
                npm.broken.insert(name.into(), *self.random.pick(&how));
            }
        }
        if self.others && self.random.below(3) == 0 {
            let (name, app) = self.an_edit();
            self.meanwhile.insert(name.into());
            let npm = apps.npm.clone();
            apps.meanwhile.at(Moment::Apps, move || {
                let apps = &mut npm.borrow_mut().apps;
                match app {
                    Some(app) => apps.insert(name.into(), app),
                    None => apps.remove(name),
                };
            });
        }
    }

    pub fn begin(&mut self, plan: &Path, ran: Ran) {
        self.run = Some((self.plans[plan].clone(), ran));
    }

    /// Checks the run that has ended. `generation` is the one it went to, if it got that far.
    pub fn ran(
        &mut self,
        apps: &FakeApps,
        said: &[String],
        generation: Option<u64>,
        done: &Result<Done>,
        note: impl FnOnce(String),
    ) -> Result<(), String> {
        let (declared, ran) = self.run.take().unwrap();
        let mut npm = apps.npm.borrow_mut();
        npm.broken.clear();
        apps.meanwhile.0.take();
        let changed = std::mem::take(&mut npm.changed);
        let there = &npm.apps;
        note(format!(
            "apps: {ran:?} of {declared:?}: {changed:?}, to {there:?}"
        ));
        let check = |is_true: bool, why: &str| match is_true {
            true => Ok(()),
            false => Err(why.to_string()),
        };
        let meanwhile = std::mem::take(&mut self.meanwhile);
        let lines = || said.iter().filter_map(|line| line.strip_prefix("  npm: "));
        let is_listed = |name: &str| lines().any(|line| line.contains(name));
        let is_left = |name: &str| lines().any(|line| line.starts_with(&format!("leave {name}:")));
        let is_gone = |name: &str| {
            let told = format!("{name} was there, and nix-win uninstalled it since");
            lines().any(|line| line.starts_with(&told))
        };
        let left = NAMES.iter().find(|name| is_left(name));
        check(
            left.is_none() || self.has_doubts,
            &format!("{left:?} is left, and nothing was in doubt"),
        )?;

        let reached = match ran {
            Ran::Rollback(number) => self.reached.get(&number).cloned(),
            _ => None,
        };
        let since = |name: &str| {
            let events = reached.iter().flat_map(|at| &self.events[at.events..]);
            events
                .filter(|event| event.name == name)
                .collect::<Vec<_>>()
        };
        let was_there = |name: &str| reached.as_ref().is_some_and(|r| r.there.contains_key(name));
        let stayed_there = |name: &str| {
            let at_last = |r: &Reached| r.still_there.contains_key(name);
            was_there(name) && reached.as_ref().is_some_and(at_last)
        };
        for (name, _, after) in &changed {
            check(ran != Ran::Restore, "a restore changed an app")?;
            check(
                is_listed(name),
                &format!("{name} changed and wasn't listed"),
            )?;
            match after {
                Some(after) => check(
                    declared.apps.get(name.as_str()) == Some(&after.as_str()),
                    &format!("nobody asked for {name}"),
                )?,
                None => {
                    let is_ours = match ran {
                        Ran::Switch => declared.cleans_up && !declared.apps.is_empty(),
                        _ => {
                            let events = since(name);
                            events.iter().any(|event| event.came && !event.by_hand)
                                && (!stayed_there(name) || events.iter().any(|event| event.by_hand))
                        }
                    };
                    let is_free = !declared.apps.contains_key(name.as_str());
                    check(is_ours && is_free, &format!("{name} was not nix-win's"))?;
                }
            }
        }

        if let Ok(done) = done
            && ran != Ran::Restore
        {
            let is_a_problem = |name: &str| {
                let start = format!("npm: {name}: ");
                done.problems.iter().any(|why| why.starts_with(&start))
            };
            for (name, version) in &declared.apps {
                let is_so = there.get(*name).is_some_and(|now| now == version);
                check(
                    is_so || is_a_problem(name) || meanwhile.contains(*name),
                    &format!("{name} isn't as declared, and nobody was told"),
                )?;
            }
            let is_undeclared = |name: &&str| !declared.apps.contains_key(name);
            for name in NAMES.iter().copied().filter(is_undeclared) {
                let events = since(name);
                let last = events.last();
                let is_told = reached.as_ref().is_some_and(|r| r.told.contains(name));
                let is_named = is_left(name) || is_gone(name) || is_a_problem(name);
                if is_told || is_named || meanwhile.contains(name) {
                    continue;
                }
                // What nix-win took away and put back is as someone else had it.
                let is_theirs = events.iter().any(|event| event.came && event.by_hand);
                let is_ours = last.is_some_and(|last| last.came) && !is_theirs;
                check(
                    !(is_ours && !was_there(name) && there.contains_key(name)),
                    &format!("nix-win forgot that it installed {name}"),
                )?;
                let is_known = events.iter().all(|event| !event.by_hand && event.is_sure);
                let nix_win_took_it = last.is_some() && is_known;
                check(
                    !(nix_win_took_it && stayed_there(name) && !there.contains_key(name)),
                    &format!("nobody was told that {name} is gone"),
                )?;
            }
        }

        self.has_doubts |= done.is_err() || !meanwhile.is_empty();
        for (name, before, after) in changed {
            if before.is_some() == after.is_some() {
                continue;
            }
            if after.is_some() {
                for at in self.reached.values_mut() {
                    at.told.remove(&name);
                }
            }
            let is_sure = done.is_ok() && !meanwhile.contains(&name);
            self.events.push(Event {
                came: after.is_some(),
                by_hand: false,
                is_sure,
                name,
            });
        }
        for name in meanwhile {
            // Only now, since what nix-win did right after it says nothing of whose it is.
            self.events.push(Event {
                came: there.contains_key(&name),
                by_hand: true,
                is_sure: false,
                name,
            });
        }
        if let Some(number) = generation.filter(|_| ran != Ran::Restore) {
            let whole = matches!(done, Ok(done)
                if !done.problems.iter().any(|why| why.starts_with("npm: ")));
            let now = Reached {
                events: self.events.len(),
                there: there.clone(),
                still_there: there.clone(),
                told: BTreeSet::new(),
            };
            let at = self.reached.entry(number).or_insert_with(|| now.clone());
            if whole {
                *at = now;
            } else {
                let told = NAMES.iter().filter(|name| is_left(name) || is_gone(name));
                at.still_there.retain(|name, _| there.contains_key(name));
                at.told.extend(told.map(|name| name.to_string()));
            }
        }
        Ok(())
    }
}

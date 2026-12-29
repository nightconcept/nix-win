//! `win-rebuild status`, which changes nothing, and `win-rebuild restore`.

use anyhow::Result;

use crate::commands::{Session, ended, indented, made};
use crate::state::Ended;

/// How this PC stands to its current generation.
pub struct Status {
    pub text: String,
    /// The PC is as the generation wants it, and nothing waits.
    pub is_clean: bool,
}

// nova-nix's last line: `3 changes; nothing was changed`.
fn changes_nothing(nova_nix: &str) -> bool {
    nova_nix.trim().is_empty() || nova_nix.lines().any(|line| line.starts_with("0 changes;"))
}

impl Session<'_> {
    pub fn status(&self) -> Result<Status> {
        let state = self.look()?;
        let mut text = String::new();
        let mut as_it_is = String::new();
        let mut is_clean = true;
        let go_on = state.command_to_go_on();
        let mut differs = |title: &str, lines: &str| {
            is_clean = false;
            text.push_str(&format!("{title}\n{}", indented(lines)));
        };
        let head = match self.current(&state)? {
            None => {
                let mut left: Vec<String> = state
                    .settings
                    .iter()
                    .map(|kept| format!("{} ({})", kept.setting.target(), kept.option))
                    .collect();
                left.extend(state.nova_nix.then(|| "what nova-nix set".to_string()));
                if !left.is_empty() {
                    let title = format!("Not put back yet; run {go_on} to go on:");
                    differs(&title, &left.join("\n"));
                }
                "No generation is current\n".to_string()
            }
            Some((generation, changes)) => {
                if let Ended::Partial(problems) = &generation.ended {
                    let title =
                        "Failed at the last run; once what stopped it is out of the way, run";
                    differs(&format!("{title} {go_on}:"), &problems.join("\n"));
                }
                if generation.ended == Ended::Unfinished {
                    differs(
                        "The last run was ended before it was done",
                        &format!("run {go_on} to go on"),
                    );
                }
                if !changes_nothing(&changes.user) {
                    differs("Your settings, by nova-nix:", &changes.user);
                }
                if let Some(why) = &changes.refused_by_nova_nix {
                    differs("nova-nix refuses your settings:", why);
                }
                if let Some(apps) = changes.apps() {
                    let problems = apps.problems();
                    let is_as_wanted = problems.is_empty() && !apps.has_changes();
                    let lines = [apps.lines(), problems].concat().join("\n");
                    match is_as_wanted {
                        true if lines.is_empty() => {}
                        true => {
                            as_it_is = format!("Apps that stay as they are:\n{}", indented(&lines))
                        }
                        false => differs("Apps:", &lines),
                    }
                }
                let own = changes.differences();
                if !own.is_empty() {
                    differs("Everything else:", &own.join("\n"));
                }
                format!(
                    "Generation {} of {}, {}\n",
                    generation.number,
                    made(&generation),
                    ended(&generation)
                )
            }
        };
        if state.explorer_waits() {
            differs(
                "Explorer has to restart before all of it shows",
                &format!("close every folder window and run {go_on}"),
            );
        }
        if is_clean && state.current.is_some() {
            text.push_str("This PC is as the config wants it\n");
        }
        Ok(Status {
            text: format!("{head}{text}{as_it_is}"),
            is_clean,
        })
    }

    /// Put back what was there before nix-win. Tells whether all of it worked.
    pub fn restore(&self) -> Result<bool> {
        let mut open = self.open()?;
        let previous = self.plan_of_current(&open.state)?;
        let done = self.engine().restore(&mut open, previous.as_deref())?;
        let worked = self.tell(&done, &open.state);
        let state = &open.state;
        if state.settings.is_empty() && !state.nova_nix {
            let except = match done.left.is_empty() {
                true => "",
                false => ", except what is named above",
            };
            (self.say)(&format!(
                "Everything that nix-win set is put back{except}. The apps stay installed"
            ));
        }
        Ok(worked)
    }
}

use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use nix_win_core::commands::{Environment, Session};
use nix_win_core::flake::FlakeRef;
use nix_win_core::kinds::Appliers;
use nix_win_core::redact::redact;

/// Set up this PC from a Nix flake.
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Evaluate the config and write its plan
    Build(FlakeArgs),
    /// Build, then check the plan against this PC
    Check(FlakeArgs),
    /// List every change a switch would make, and make none
    DryActivate(FlakeArgs),
    /// Lock the newest versions of the winget and npm packages in the config; installs nothing
    UpdateVersions(FlakeArgs),
    /// Apply the config (not implemented yet)
    Switch(FlakeArgs),
}

#[derive(Args)]
struct FlakeArgs {
    /// The folder of the flake, and the host if it isn't this PC's name
    #[arg(long, default_value = ".", value_name = "PATH#HOST")]
    flake: String,
    /// Show every step that led to an evaluation error
    #[arg(long)]
    show_trace: bool,
}

// Everything win-rebuild writes goes through these two, so that no URL shows a login.
fn print_out(text: &str) {
    print!("{}", redact(text));
}

fn print_err(text: &str) {
    eprint!("{}", redact(text));
}

fn run(cli: Cli) -> Result<()> {
    let say = |text: &str| print_err(&format!("{text}\n"));
    let start = |args: &FlakeArgs| -> Result<_> {
        let flake = FlakeRef::parse(&args.flake)?;
        let mut environment = Environment::of_this_pc()?;
        environment.show_trace = args.show_trace;
        let session = Session::new(environment, Appliers::standard(), &say)?;
        Ok((flake, session))
    };
    match cli.command {
        Command::Build(args) => {
            let (flake, session) = start(&args)?;
            print_out(&format!("{}\n", session.build(&flake)?.display()));
        }
        Command::Check(args) => {
            let (flake, session) = start(&args)?;
            print_out(&format!("{}\n", session.check(&flake)?.display()));
        }
        Command::DryActivate(args) => {
            let (flake, session) = start(&args)?;
            print_out(&session.dry_activate(&flake)?);
        }
        Command::UpdateVersions(args) => {
            let (flake, session) = start(&args)?;
            let updated = session.update_versions(&flake)?;
            print_out(&updated.text);
            if !updated.problems.is_empty() {
                let problems: Vec<_> = updated.problems.iter().map(ToString::to_string).collect();
                bail!(
                    "these keep the version they had:\n  {}",
                    problems.join("\n  ")
                );
            }
        }
        Command::Switch(_) => {
            bail!("switch is not implemented yet. dry-activate lists what it would change")
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // Help and the version come this way too.
        Err(e) => {
            let text = e.render().to_string();
            if e.use_stderr() {
                print_err(&text);
            } else {
                print_out(&text);
            }
            return ExitCode::from(e.exit_code() as u8);
        }
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            print_err(&format!("error: {e:#}\n"));
            ExitCode::FAILURE
        }
    }
}

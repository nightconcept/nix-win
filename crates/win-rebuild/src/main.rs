use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use nix_win_core::commands::{Environment, Session};
use nix_win_core::flake::FlakeRef;
use nix_win_core::kinds::Appliers;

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

fn run(cli: Cli) -> Result<()> {
    let say = |text: &str| eprintln!("{text}");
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
            println!("{}", session.build(&flake)?.display());
        }
        Command::Check(args) => {
            let (flake, session) = start(&args)?;
            println!("{}", session.check(&flake)?.display());
        }
        Command::DryActivate(args) => {
            let (flake, session) = start(&args)?;
            print!("{}", session.dry_activate(&flake)?);
        }
        Command::Switch(_) => {
            bail!("switch is not implemented yet. dry-activate lists what it would change")
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use nix_win_core::commands::{
    ELEVATED_STEP, Environment, Session, elevated_step, list_generations,
};
use nix_win_core::flake::FlakeRef;
use nix_win_core::kinds::Appliers;
use nix_win_core::redact::redact;

/// Set up this PC from a Nix flake.
#[derive(Parser)]
#[command(
    version,
    arg_required_else_help = true,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    generations: Generations,
    /// Replace what is no longer as nix-win left it, and keep a copy
    #[arg(long, requires = "Generations")]
    force: bool,
}

#[derive(Args)]
#[group(multiple = false)]
struct Generations {
    /// List the generations of this PC
    #[arg(long)]
    list_generations: bool,
    /// Go back to the generation before the current one
    #[arg(long)]
    rollback: bool,
    /// Go to this generation
    #[arg(long, value_name = "NUMBER")]
    switch_generation: Option<u64>,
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
    /// Bring this PC to the config
    Switch(SwitchArgs),
    /// Show what is no longer as the current generation wants it, and change nothing
    Status,
    /// Put back everything that nix-win set. Apps stay installed
    Restore,
}

#[derive(Args)]
struct SwitchArgs {
    #[command(flatten)]
    flake: FlakeArgs,
    #[command(flatten)]
    generations: Generations,
    /// Replace what is no longer as nix-win left it, and keep a copy
    #[arg(long)]
    force: bool,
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

// Tells whether everything worked; what didn't was said already.
fn run(cli: Cli) -> Result<bool> {
    let say = |text: &str| print_err(&format!("{text}\n"));
    let session = |show_trace| {
        let mut environment = Environment::of_this_pc()?;
        environment.show_trace = show_trace;
        Session::new(environment, Appliers::standard(), &say)
    };
    let start = |args: &FlakeArgs| -> Result<_> {
        let flake = FlakeRef::parse(&args.flake)?;
        Ok((flake, session(args.show_trace)?))
    };
    let older = |wanted: &Generations, force| -> Result<Option<bool>> {
        if wanted.list_generations {
            let store = Environment::of_this_pc()?.state;
            print_out(&list_generations(&store)?);
            return Ok(Some(true));
        }
        if !wanted.rollback && wanted.switch_generation.is_none() {
            return Ok(None);
        }
        let worked = session(false)?.switch_generation(wanted.switch_generation, force)?;
        Ok(Some(worked))
    };
    match cli.command {
        None => return Ok(older(&cli.generations, cli.force)?.unwrap_or(true)),
        Some(Command::Build(args)) => {
            let (flake, session) = start(&args)?;
            print_out(&format!("{}\n", session.build(&flake)?.display()));
        }
        Some(Command::Check(args)) => {
            let (flake, session) = start(&args)?;
            print_out(&format!("{}\n", session.check(&flake)?.display()));
        }
        Some(Command::DryActivate(args)) => {
            let (flake, session) = start(&args)?;
            print_out(&session.dry_activate(&flake)?);
        }
        Some(Command::UpdateVersions(args)) => {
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
        Some(Command::Switch(args)) => {
            if let Some(worked) = older(&args.generations, args.force)? {
                return Ok(worked);
            }
            let (flake, session) = start(&args.flake)?;
            return session.switch(&flake, args.force);
        }
        Some(Command::Status) => {
            let status = session(false)?.status()?;
            print_out(&status.text);
            return Ok(status.is_clean);
        }
        Some(Command::Restore) => return session(false)?.restore(),
    }
    Ok(true)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    // Not a command for people, so it is in no help.
    if args.get(1).is_some_and(|command| command == ELEVATED_STEP) {
        std::process::exit(elevated_step(&args[2..]));
    }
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
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            print_err(&format!("error: {e:#}\n"));
            ExitCode::FAILURE
        }
    }
}

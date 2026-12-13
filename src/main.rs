use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::engine::{ArgValueCompleter, CompletionCandidate};
use nix_pr_patches::commands::{self, AddOptions};
use nix_pr_patches::flake;
use nix_pr_patches::merged::{Checker, Config};
use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

const FLAKE: &str = "flake.nix";
const LOCK: &str = "flake.lock";

/// Manages nixpkgs PR patch inputs (for gepbird/nixpkgs-patcher) in flake.nix.
///
/// Without a subcommand, adds a `nixpkgs-patch-<PR>` input for the PR, unless
/// it is already merged into the nixpkgs locked in flake.lock. nixpkgs-patcher
/// applies patches in alphabetical order of input name; --pre and --post
/// choose names (renaming the --pre target if needed) so the new patch is
/// applied before/after another one.
#[derive(Debug, Parser)]
#[command(
    name = "nix-pr-patches",
    version,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// The nixpkgs PR number to add a patch for
    #[arg(required = true)]
    pr: Option<u64>,

    /// Name the input `nixpkgs-patch-<NAME>` instead of `nixpkgs-patch-<PR>`
    #[arg(value_parser = parse_name)]
    name: Option<String>,

    /// Apply the new patch before TARGET (a PR number or input name)
    #[arg(long, value_name = "TARGET", add = ArgValueCompleter::new(complete_targets))]
    pre: Option<String>,

    /// Apply the new patch after TARGET (a PR number or input name)
    #[arg(long, value_name = "TARGET", add = ArgValueCompleter::new(complete_targets))]
    post: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the patch inputs in the order they are applied
    List,
    /// Remove the patch inputs whose PRs are merged into the locked nixpkgs
    Trim,
}

/// Input names end up as Nix attribute names, so only identifier characters.
fn parse_name(s: &str) -> Result<String, String> {
    if !s.is_empty() && s.chars().all(flake::is_ident_char) {
        Ok(s.to_owned())
    } else {
        Err("must be non-empty and only contain letters, digits, `-`, `_` and `'`".into())
    }
}

/// The patch inputs of ./flake.nix, as --pre/--post candidates.
fn complete_targets(current: &OsStr) -> Vec<CompletionCandidate> {
    let current = current.to_string_lossy();
    let Ok(contents) = std::fs::read_to_string(FLAKE) else {
        return vec![];
    };
    let lines: Vec<String> = contents.lines().map(str::to_owned).collect();
    flake::in_application_order(flake::find_managed_inputs(&lines))
        .into_iter()
        .filter(|i| i.name.starts_with(&*current))
        .map(|i| {
            let help = i.pr.map_or_else(|| "patch".into(), |n| format!("PR #{n}"));
            CompletionCandidate::new(i.name).help(Some(help.into()))
        })
        .collect()
}

#[tokio::main]
async fn main() -> ExitCode {
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    let cli = Cli::parse();
    let (flake, lock) = (Path::new(FLAKE), Path::new(LOCK));
    let checker = || Checker::new(Config::from_env());
    let result = match cli.command {
        Some(Command::List) => commands::list(flake).map(|ls| {
            for l in ls {
                println!("{l}");
            }
        }),
        Some(Command::Trim) => commands::trim(&checker(), flake, lock).await,
        None => {
            let opts = AddOptions {
                pr: cli.pr.expect("required by clap"),
                name: cli.name,
                post: cli.post,
                pre: cli.pre,
            };
            commands::add(&checker(), flake, lock, &opts).await
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

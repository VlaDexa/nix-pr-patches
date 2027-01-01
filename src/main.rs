use clap::{CommandFactory, Parser, Subcommand, ValueHint};
use clap_complete::engine::{ArgValueCompleter, CompletionCandidate};
use nix_pr_patches::commands::{self, AddOptions};
use nix_pr_patches::complete::{self, Flag};
use nix_pr_patches::flake::{self, Sources};
use nix_pr_patches::merged::{Checker, Config};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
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
///
/// If flake-file generates flake.nix, the inputs are read from and edited in
/// its modules instead, and --file names the module to add the patch to.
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
    #[arg(long, value_name = "TARGET", add = ArgValueCompleter::new(|c: &OsStr| complete_targets(Flag::Pre, c)))]
    pre: Option<String>,

    /// Apply the new patch after TARGET (a PR number or input name)
    #[arg(long, value_name = "TARGET", add = ArgValueCompleter::new(|c: &OsStr| complete_targets(Flag::Post, c)))]
    post: Option<String>,

    /// The module to add the patch to, needed if flake-file generates flake.nix
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    file: Option<PathBuf>,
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

/// `flag`'s targets among the inputs of ./flake.nix (or of the modules it is
/// generated from), given the command line being completed.
fn complete_targets(flag: Flag, current: &OsStr) -> Vec<CompletionCandidate> {
    let Ok(sources) = Sources::load(Path::new(FLAKE)) else {
        return vec![];
    };
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let words = complete::command_line_words(&args);
    complete::target_candidates(&sources, flag, &current.to_string_lossy(), &words)
        .into_iter()
        .map(|c| CompletionCandidate::new(c.value).help(Some(c.help.into())))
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
                file: cli.file,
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

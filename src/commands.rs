//! The commands: reading and writing the files, printing what happened.

use crate::flake::{self, AddResult, SourceFile, Sources};
use crate::lock::{self, LockedNixpkgs};
use crate::merged::Checker;
use futures::StreamExt;
use std::path::{Path, PathBuf};

/// How many PRs `trim` checks at once.
const CONCURRENT_CHECKS: usize = 8;

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
}

fn write_files(files: &[SourceFile]) -> Result<(), String> {
    files.iter().try_for_each(|f| write_text(&f.path, &f.text))
}

/// `paths`, comma-separated.
fn join(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The locked nixpkgs from `lock_path`, warning about several candidates.
fn read_lock(lock_path: &Path) -> Result<LockedNixpkgs, String> {
    let contents = std::fs::read_to_string(lock_path)
        .map_err(|e| format!("could not read {}: {e}", lock_path.display()))?;
    let locked =
        lock::locked_nixpkgs(&contents).map_err(|e| format!("{}: {e}", lock_path.display()))?;
    if locked.all_inputs.len() > 1 {
        eprintln!(
            "  warning: {} nixpkgs inputs in the lock ({}); using {}",
            locked.all_inputs.len(),
            locked.all_inputs.join(", "),
            locked.input
        );
    }
    Ok(locked)
}

/// Whether PR `pr` is merged into the nixpkgs locked in `lock_path`; `None`
/// when that cannot be determined (no lock, no nixpkgs in it, api and git
/// both unavailable).
pub async fn pr_merged_into_lock(checker: &Checker, lock_path: &Path, pr: u64) -> Option<bool> {
    if !lock_path.exists() {
        eprintln!("warning: no {}, skipping merged check", lock_path.display());
        return None;
    }
    let locked = read_lock(lock_path)
        .inspect_err(|e| eprintln!("warning: {e}, skipping merged check"))
        .ok()?;
    println!("checking PR {pr} against {}...", locked.rev);
    checker.pr_in_rev(&locked.branch, pr, &locked.rev).await
}

/// The options of the add command.
#[derive(Debug, Clone, Default)]
pub struct AddOptions {
    pub pr: u64,
    /// The input is named `nixpkgs-patch-<name>`; defaults to the PR number.
    pub name: Option<String>,
    /// Apply the new patch after this input.
    pub post: Option<String>,
    /// Apply the new patch before this input.
    pub pre: Option<String>,
}

/// `nix-pr-patches <PR> [NAME] [--post TARGET] [--pre TARGET]`.
///
/// # Errors
///
/// When flake.nix cannot be read or written, has no `inputs` section, the
/// input's name is taken, or a `--pre`/`--post` target is unknown, ambiguous
/// or out of order.
pub async fn add(
    checker: &Checker,
    flake_path: &Path,
    lock_path: &Path,
    opts: &AddOptions,
) -> Result<(), String> {
    let pr = opts.pr;
    let name = opts.name.clone().unwrap_or_else(|| pr.to_string());
    let (post, pre) = (opts.post.as_deref(), opts.pre.as_deref());
    let sources = Sources::load(flake_path)?;
    if !sources.has_nixpkgs_patcher() {
        eprintln!(
            "warning: {} does not reference gepbird/nixpkgs-patcher, so patch inputs will not be applied",
            sources.location()
        );
    }
    // reject bad targets before asking github anything
    sources.resolve_order(post, pre)?;
    if pr_merged_into_lock(checker, lock_path, pr).await == Some(true) {
        println!(
            "PR {pr} is already merged into the locked nixpkgs, nothing to add \
             (run `nix-pr-patches trim` to clean up existing patch inputs)"
        );
        return Ok(());
    }
    match sources.add(0, &name, pr, post, pre)? {
        AddResult::Present { url, files } => {
            println!(
                "PR {pr} is already in {} ({url}), nothing to do",
                join(&files)
            );
        }
        AddResult::Added {
            name,
            renamed,
            changed,
        } => {
            let new_lock = renamed.as_ref().and_then(|r| {
                let lock = std::fs::read_to_string(lock_path).ok()?;
                lock::rename_root_input(&lock, &r.old, &r.new)
            });
            write_files(&changed)?;
            print!("added {name} to {}", sources.location());
            if let Some(r) = &renamed {
                print!(", renamed {} to {} so it is applied first", r.old, r.new);
            }
            println!();
            if let Some(r) = &renamed {
                for f in &r.mentioned_in {
                    eprintln!(
                        "warning: {} still mentions {}, update those references to {}",
                        f.display(),
                        r.old,
                        r.new
                    );
                }
                if let Some(text) = new_lock {
                    write_text(lock_path, &text)?;
                    println!(
                        "renamed {} to {} in {} too, so it keeps its pin",
                        r.old,
                        r.new,
                        lock_path.display()
                    );
                }
            }
            println!("run `nix flake lock` to lock the new input");
        }
    }
    Ok(())
}

/// `nix-pr-patches list`: the managed patch inputs in application order.
///
/// # Errors
///
/// When flake.nix cannot be read.
pub fn list(flake_path: &Path) -> Result<Vec<String>, String> {
    let sources = Sources::load(flake_path)?;
    let inputs = flake::in_application_order(sources.inputs().to_vec());
    Ok(if inputs.is_empty() {
        vec![format!("no nixpkgs-patch inputs in {}", sources.location())]
    } else {
        flake::format_list(&inputs)
    })
}

/// `nix-pr-patches trim`: removes the patch inputs whose PRs are merged into
/// the locked nixpkgs. Inputs whose status cannot be determined are kept.
///
/// # Errors
///
/// When flake.nix or flake.lock cannot be read, flake.lock has no
/// NixOS/nixpkgs input, or flake.nix cannot be written.
pub async fn trim(checker: &Checker, flake_path: &Path, lock_path: &Path) -> Result<(), String> {
    let sources = Sources::load(flake_path)?;
    let blocks: Vec<_> = sources
        .inputs()
        .iter()
        .filter_map(|b| Some((b.pr?, b)))
        .collect();
    if blocks.is_empty() {
        println!("no nixpkgs-patch inputs found, nothing to trim");
        return Ok(());
    }
    let locked = read_lock(lock_path)?;
    println!(
        "nixpkgs: input {}, ref {}, revision {} (from {})",
        locked.input,
        locked.branch,
        locked.rev,
        lock_path.display()
    );
    let results: Vec<_> = futures::stream::iter(blocks)
        .map(|(pr, b)| {
            let locked = &locked;
            async move { (b, checker.pr_in_rev(&locked.branch, pr, &locked.rev).await) }
        })
        .buffered(CONCURRENT_CHECKS)
        .collect()
        .await;
    let mut remove = Vec::new();
    for (b, merged) in results {
        match merged {
            None => println!("  keeping {} (could not determine status)", b.name),
            Some(false) => println!("  keeping {} (not merged into {})", b.name, locked.rev),
            Some(true) => {
                println!("  removing {} (merged into {})", b.name, locked.rev);
                remove.push(b);
            }
        }
    }
    if remove.is_empty() {
        println!("nothing to trim");
        return Ok(());
    }
    let changed = sources.remove(&remove);
    write_files(&changed)?;
    println!(
        "trimmed {} patch input(s) from {}",
        remove.len(),
        join(&changed.into_iter().map(|f| f.path).collect::<Vec<_>>())
    );
    println!("run `nix flake lock` to clean up flake.lock");
    Ok(())
}

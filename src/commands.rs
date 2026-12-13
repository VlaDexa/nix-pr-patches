//! The commands: reading and writing the files, printing what happened.

use crate::flake::{self, AddResult};
use crate::lock::{self, LockedNixpkgs};
use crate::merged::Checker;
use futures::StreamExt;
use std::path::Path;

/// How many PRs `trim` checks at once.
const CONCURRENT_CHECKS: usize = 8;

fn read_text(path: &Path) -> Result<String, String> {
    let s = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    Ok(s)
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("could not write {}: {e}", path.display()))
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
/// When flake.nix cannot be read or written, has no `inputs` section, or
/// a `--pre`/`--post` target is unknown, ambiguous or out of order.
pub async fn add(
    checker: &Checker,
    flake_path: &Path,
    lock_path: &Path,
    opts: &AddOptions,
) -> Result<(), String> {
    let pr = opts.pr;
    let name = opts.name.clone().unwrap_or_else(|| pr.to_string());
    let src = read_text(flake_path)?;
    if !flake::has_nixpkgs_patcher(&src) {
        eprintln!(
            "warning: {} does not reference gepbird/nixpkgs-patcher, so patch inputs will not be applied",
            flake_path.display()
        );
    }
    let ordered = opts.pre.is_some() || opts.post.is_some();
    if ordered {
        // reject bad targets before asking github anything
        flake::resolve_order(
            &flake::find_managed_inputs(&src)
                .map_err(|e| format!("{}: {e}", flake_path.display()))?,
            opts.post.as_deref(),
            opts.pre.as_deref(),
        )?;
    }
    if pr_merged_into_lock(checker, lock_path, pr).await == Some(true) {
        println!(
            "PR {pr} is already merged into the locked nixpkgs, nothing to add \
             (run `nix-pr-patches trim` to clean up existing patch inputs)"
        );
        return Ok(());
    }
    let result = if ordered {
        flake::apply_patch_ordered(&name, pr, opts.post.as_deref(), opts.pre.as_deref(), &src)
    } else {
        flake::apply_patch(&name, pr, &src)
    }
    .map_err(|e| format!("{e} in {}", flake_path.display()))?;
    let flake_name = flake_path.display();
    match result {
        AddResult::Present(url) => {
            println!("PR {pr} is already in {flake_name} ({url}), nothing to do");
        }
        AddResult::Added {
            text,
            name,
            renamed,
        } => {
            write_text(flake_path, &text)?;
            match renamed {
                None => println!("added {name} to {flake_name}"),
                Some((old, new)) => {
                    println!(
                        "added {name} to {flake_name}, renamed {old} to {new} so it is applied first"
                    );
                    if flake::mentions_ident(&text, &old) {
                        eprintln!(
                            "warning: {flake_name} still mentions {old}, update those references to {new}"
                        );
                    }
                    let lock_renamed = std::fs::read_to_string(lock_path)
                        .ok()
                        .and_then(|c| lock::rename_root_input(&c, &old, &new));
                    if let Some(lock_text) = lock_renamed {
                        write_text(lock_path, &lock_text)?;
                        println!(
                            "renamed {old} to {new} in {} too, so it keeps its pin",
                            lock_path.display()
                        );
                    }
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
    let inputs = flake::in_application_order(
        flake::find_managed_inputs(&read_text(flake_path)?)
            .map_err(|e| format!("{}: {e}", flake_path.display()))?,
    );
    Ok(if inputs.is_empty() {
        vec![format!(
            "no nixpkgs-patch inputs in {}",
            flake_path.display()
        )]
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
    let src = read_text(flake_path)?;
    let blocks: Vec<_> = flake::find_managed_inputs(&src)
        .map_err(|e| format!("{}: {e}", flake_path.display()))?
        .into_iter()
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
    let results: Vec<_> = futures::stream::iter(&blocks)
        .map(|(pr, b)| {
            let locked = &locked;
            async move { (b, checker.pr_in_rev(&locked.branch, *pr, &locked.rev).await) }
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
                remove.push(b.clone());
            }
        }
    }
    if remove.is_empty() {
        println!("nothing to trim");
        return Ok(());
    }
    write_text(flake_path, &flake::remove_inputs(&src, &remove))?;
    println!(
        "trimmed {} patch input(s) from {}",
        remove.len(),
        flake_path.display()
    );
    println!("run `nix flake lock` to clean up flake.lock");
    Ok(())
}

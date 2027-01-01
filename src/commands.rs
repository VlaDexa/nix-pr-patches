//! The commands: reading and writing the files, printing what happened.

use crate::flake::{self, AddResult, SourceFile, Sources, join};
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

/// The commands that update flake.lock after an edit of the inputs, which are
/// in modules if flake-file generates flake.nix. With `renamed`, an input was
/// renamed in flake.lock. flake.nix still has its old name, so a nix that may
/// write flake.lock would replace the renamed input and lose its pin.
const fn relock(sources: &Sources, renamed: bool) -> &'static str {
    match (sources.is_generated(), renamed) {
        (false, _) => "`nix flake lock`",
        (true, false) => "`nix run .#write-flake` to regenerate flake.nix, then `nix flake lock`",
        (true, true) => {
            "`nix run --no-write-lock-file .#write-flake` to regenerate flake.nix \
             (the flag keeps the pin), then `nix flake lock`"
        }
    }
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
    /// The module to add the input to, if flake-file generates flake.nix.
    pub file: Option<PathBuf>,
}

/// `nix-pr-patches <PR> [NAME] [--post TARGET] [--pre TARGET] [--file FILE]`.
///
/// # Errors
///
/// When flake.nix or a flake-file module cannot be read, parsed or written, the
/// file to add to has no place for an input or is not the right one, the
/// input's name is taken, or a `--pre`/`--post` target is unknown, ambiguous or
/// out of order.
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
    let file = sources.index_of(opts.file.as_deref())?;
    if !sources.has_nixpkgs_patcher() {
        let flake = flake_path.display();
        let subject = if sources.is_generated() {
            format!("neither {flake} nor a flake-file module references")
        } else {
            format!("{flake} does not reference")
        };
        eprintln!(
            "warning: {subject} gepbird/nixpkgs-patcher, so patch inputs will not be applied"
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
    match sources.add(file, &name, pr, post, pre)? {
        AddResult::Present { url, files } => {
            println!(
                "PR {pr} is already in {} ({url}), nothing to do",
                join(&files)
            );
        }
        AddResult::Added {
            name,
            file,
            renamed,
            changed,
        } => {
            let new_lock = renamed.as_ref().and_then(|r| {
                let lock = std::fs::read_to_string(lock_path).ok()?;
                lock::rename_root_input(&lock, &r.old, &r.new)
            });
            let relock = relock(&sources, new_lock.is_some());
            write_files(&changed)?;
            print!("added {name} to {}", file.display());
            if let Some(r) = &renamed {
                print!(", renamed {} to {}", r.old, r.new);
                if r.files != [file] {
                    print!(" in {}", join(&r.files));
                }
                print!(" so it is applied first");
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
            println!("run {relock} to lock the new input");
        }
    }
    Ok(())
}

/// `nix-pr-patches list`: the managed patch inputs in application order.
///
/// # Errors
///
/// When flake.nix or a flake-file module cannot be read or parsed.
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
/// When flake.nix, a flake-file module or flake.lock cannot be read,
/// flake.lock has no NixOS/nixpkgs input, or a file cannot be written.
pub async fn trim(checker: &Checker, flake_path: &Path, lock_path: &Path) -> Result<(), String> {
    let sources = Sources::load(flake_path)?;
    match sources.only_generated() {
        Ok(names) if names.is_empty() => {}
        Ok(names) => eprintln!(
            "warning: no module defines {}, leaving {} in {}: either that file is out of date \
             (run `nix run .#write-flake`), or a module computes the input",
            names.join(", "),
            if names.len() == 1 { "it" } else { "them" },
            flake_path.display()
        ),
        Err(e) => eprintln!("warning: {e}"),
    }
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
    println!("run {} to clean up flake.lock", relock(&sources, false));
    Ok(())
}

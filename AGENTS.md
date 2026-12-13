# Nix PR patch utility

A CLI app that manages nixpkgs patches in flake.nix.

## Startup: required tools
1. Before any command, check that `curl` is on `PATH` (an executable of that
   name exists in one of its directories).
2. If it is missing, print `error: required tool not found in PATH: curl` and
   exit with status 1 without touching any file.
3. `git` is only the fallback for the merged check, so it is not checked here;
   the git fallback checks for it when it runs (see trim step 4).

## Adding a patch: `nix-pr-patches <PR_NUMBER> [NAME]`
1. We need to find inputs and find their start and end.
2. First cli argument should be a number that represents the github PR number.
   An optional second argument names the input `nixpkgs-patch-${NAME}` instead
   of `nixpkgs-patch-${PR_NUMBER}` (the url still uses the PR number).
3. Check whether the PR is already merged into the nixpkgs revision locked
   in flake.lock (same check as `trim` below: github api, git fallback): if
   it is, do nothing.
4. Check that flake.nix references `gepbird/nixpkgs-patcher` (matched by the
   repository reference, so all written forms count: `github:` shorthand,
   https urls, multiline blocks, pinned refs/revs, renamed inputs). If not,
   warn that the patch inputs will not be applied — but still add.
5. Check by url whether the PR is already in flake.nix: if
   `https://github.com/NixOS/nixpkgs/pull/${PR_NUMBER}.patch` already appears
   in a `nixpkgs-patch-*` input, do nothing. Inputs under other names (e.g.
   `bcachefs-nixpkgs-patch-429126`) are not managed by this tool and are
   ignored by this check.
6. Otherwise we need to add an input in form of
```nix
nixpkgs-patch-${PR_NUMBER} = {
    url = "https://github.com/NixOS/nixpkgs/pull/${PR_NUMBER}.patch";
    flake = false;
};
```
7. With `--pre TARGET` and/or `--post TARGET` (anywhere in the arguments,
   each at most once) the new patch must be applied before the `--pre`
   target and after the `--post` target. A TARGET is a PR number (matched
   against the inputs' patch urls) or a managed input name, with or without
   the `nixpkgs-patch-` prefix. An unknown or ambiguous target, or a
   `--post` target that is not applied before the `--pre` target, is an
   error, checked before the merged check. nixpkgs-patcher applies patches
   in alphabetical order of input name, so ordering is done by naming; the
   first of these that sorts correctly and is not taken is used:
   1. `nixpkgs-patch-${NAME}` (nothing renamed);
   2. with `--post`: `<post target>-1-${NAME}` (nothing renamed);
   3. with `--pre`: `<pre target>-0-${NAME}`, renaming the `--pre` target
      to `<pre target>-1`, so both keep its place relative to all other
      patches. Warn if the old target name is still mentioned elsewhere in
      flake.nix, and tell the user to run `nix flake lock`.
   The new block is inserted directly above the `--pre` target's block, or
   with only `--post`, directly below the `--post` target's block.
8. Done

## Listing patches: `nix-pr-patches list`
1. Find all managed `nixpkgs-patch-*` inputs (also ones whose url is not a
   PR patch, and single-line `nixpkgs-patch-x.url = ...` forms).
2. Print them in application order (sorted by name, as nixpkgs-patcher
   applies them), one per line: input name, `#PR` (or `-`), url (or `-`),
   in aligned columns. With none, say so.

## Trimming merged patches: `nix-pr-patches trim`
1. Find all `nixpkgs-patch-*` inputs in flake.nix (start and end of each block).
   Inputs whose name does not start with `nixpkgs-patch` (e.g.
   `bcachefs-nixpkgs-patch-429126`) are not managed and are never touched.
   The PR number of a block is read from its patch url (input names can be
   arbitrary), falling back to digits in the name.
2. Read flake.lock (parsed with `Lean.Data.Json` / `FromJson` / `ToJson`) to
   find the locked nixpkgs revision and branch. Only the root flake's own
   inputs (`nodes.root.inputs`, in either lock format) are considered, so a
   transitive dependency named `nixpkgs` is never picked. Among the root
   inputs, the one whose node locks NixOS/nixpkgs is used; if several
   qualify, the input literally named `nixpkgs` wins (and a warning is
   printed). The revision and branch are `nodes.<input>.locked.rev` and
   `nodes.<input>.original.ref`.
   NixOS channel tarballs (`https://channels.nixos.org/<channel>/nixexprs.tar.*`
   or `https://nixos.org/channels/<channel>/...`, any archive extension) also
   count as NixOS/nixpkgs; they lock to a `releases.nixos.org` url. For them
   the branch is the channel name (channels are named after nixpkgs
   branches), and if the lock has no `locked.rev`, the abbreviated revision
   at the end of the release directory name
   (`nixos-27.05pre1131287.78cc855faf43`) is used.
3. For each patch PR, ask the public github api whether the PR was merged
   (`pulls/{PR}` -> `merged_at` / `merge_commit_sha`) and whether its merge
   commit is contained in the locked revision (`compare/{mergeCommit}...{rev}`:
   `ahead`/`identical` means contained, `behind`/`diverged` means not).
   `GITHUB_TOKEN` is sent along if set (higher rate limit).
4. If the api is unavailable, fall back to git the way nixpkgs PR checkers
   do (cf. nixpk.gs): a persistent local repo with only the commit graph
   (`--filter=tree:0`, no trees or blobs), kept at
   `$XDG_CACHE_HOME/nix-pr-patches/nixpkgs` (override with
   `NIX_PR_PATCHES_NIXPKGS_REPO`), updated incrementally each run, queried
   with `git merge-base --is-ancestor`. No whole-nixpkgs download. If `git`
   is not on `PATH`, warn and leave the status undetermined.
5. Remove the inputs whose PRs were merged into the locked revision. Keep
   anything whose status could not be determined. Afterwards run
   `nix flake lock` to clean up flake.lock.

If the agent is changing program steps, AGENTS.md should be updated to reflect that.

## Shell completions
`completions/` holds bash (`nix-pr-patches.bash`), zsh (`_nix-pr-patches`) and
fish (`nix-pr-patches.fish`) completions, installed by the flake package via
`installShellFiles`. They complete `list`/`trim` as the first argument, the
`--pre`/`--post` flags (each offered once) after a PR number, and the inputs
printed by `nix-pr-patches list` as their targets. Keep them in sync when
commands or flags change.

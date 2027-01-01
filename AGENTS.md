# Nix PR patch utility

A CLI app that manages nixpkgs patches in flake.nix. Written in Rust: clap
for the CLI (and its shell completions), tokio + reqwest for the GitHub API,
simd-json for all JSON, the `git` CLI for the merged-check fallback. Built
with crane (`flake.nix`).

## Code layout
- `src/flake.rs`: `Sources`, the files that define the inputs and the managed
  inputs in them (one input can have several entries). Files are parsed with
  rnix (a lossless Nix syntax tree): edits are splices at node ranges, so
  formatting and comments outside an edit are kept.
- `src/flake_file.rs`: flake-file projects: detecting them, finding their
  modules, and where a module without inputs can define one.
- `src/lock.rs`: the locked nixpkgs from flake.lock.
- `src/merged.rs`: the merged check (github api, git fallback).
- `src/commands.rs`: the commands (file IO and output).
- `src/complete.rs`: completion candidates for `--pre`/`--post` targets.
- `src/main.rs`: the clap CLI and completions.
- Unit tests live next to the code; `tests/cli.rs` runs the binary end to
  end against temp flakes and a mock api (wiremock). Every command needs
  tests in both.
- Clippy runs with `pedantic` and `nursery` (`[lints.clippy]` in Cargo.toml)
  and warnings denied in CI and `nix flake check`: fix lints rather than
  allowing them.

## Startup
1. Before parsing arguments, handle shell completion requests
   (`COMPLETE=<shell>`, clap_complete's `CompleteEnv`).
2. Usage errors (missing/invalid arguments, a flag given twice, a NAME that
   is not made of Nix identifier characters) exit with status 2. Command
   errors print `error: ...` and exit with status 1.
3. No external tool is required up front; `git` is only the fallback for the
   merged check, which checks for it when it runs (see trim step 4), and `nix`
   is only asked for a GitHub token (see Environment).

## Environment
- `GITHUB_TOKEN`: sent to the github api if set (higher rate limit). If it is
  unset or empty, `add` and `trim` use the token that nix would use for
  NixOS/nixpkgs: the most specific of `github.com/NixOS/nixpkgs`,
  `github.com/NixOS` and `github.com` in `nix config show access-tokens`. If
  nix is missing or fails, requests are sent without a token.
- `NIX_PR_PATCHES_NIXPKGS_REPO`: where the git fallback keeps its repo.
- `NIX_PR_PATCHES_GITHUB_API` (default
  `https://api.github.com/repos/NixOS/nixpkgs`) and
  `NIX_PR_PATCHES_NIXPKGS_URL` (default `https://github.com/NixOS/nixpkgs`):
  where the merged check goes; used by the tests to stay off the network.

## flake-file projects
[flake-file](https://github.com/denful/flake-file) generates flake.nix from
Nix modules, so edits to flake.nix are lost the next time it is generated.
1. A project uses flake-file if flake.nix mentions `vic/flake-file` or
   `denful/flake-file` in any case (the default header comment and the input
   url both do), not followed by another identifier character
   (`vic/flake-file-foo`).
2. All commands and the completions then work on the project's modules instead
   of flake.nix, which is never written. The modules are all `*.nix` files under
   flake.nix's directory, sorted by path, without git-ignored files, hidden
   files, symlinks, flake.nix itself, and directories with a flake.nix of their
   own. Only those that contain `nixpkgs-patch-` are parsed. A syntax error in
   one is an error that names the file.
3. An input is an attribute of `flake-file.inputs`, or of its alias `inputs`
   (from flake-file's `flakeModules.flake`), both also under `config`. Any way to
   write that attribute path counts, and so does one inside functions, `let`,
   `with`, `if`, lists and function calls (`lib.mkIf c { ... }`,
   `lib.mkMerge [ ... ]`). `let` bindings do not. One input can be spread over
   several files.
4. `--file FILE` names the module to add a patch to. It is required in a
   flake-file project, also with `--pre` and `--post`. The error without it
   names the modules that have patches. These are errors too: a FILE that does
   not exist, is flake.nix, or is not one of the modules from step 2 (`trim`
   would not find the patch again), and `--file` in any other project. All are
   checked before the merged check.
5. The new input goes to the first of these places that FILE has:
   1. next to the `--pre` target, or else the `--post` target, in the style of
      that entry;
   2. at the end of an `inputs` block or after the last `inputs.` entry, as in
      flake.nix;
   3. at the end of the module's own attribute set, as a new
      `flake-file.inputs.<name>`. The module can be inside functions and `let`,
      or be the last argument of `mkFlake`. Next to `config` or `options` the
      module system accepts only `config.*`, so the input goes into the
      `config = { ... }` set, or is written as `config.flake-file.inputs.<name>`.

   Conditional sets (`lib.mkIf`, `if`, `//`) and arguments of functions other
   than `mkMerge` and `mkFlake` are not used. If there is no place, or Nix would
   reject the definition (`flake-file = f { };` is there already), it is an
   error and nothing is written.
6. `--pre` renames its target in every module that defines it, and warns about
   each module that still mentions the old name.
7. After an edit, tell the user to run `nix run .#write-flake` and then
   `nix flake lock`. If `--pre` renamed an input in flake.lock, the first
   command is `nix run --no-write-lock-file .#write-flake`. flake.nix still has
   the old name at that point, so a nix that may write flake.lock would replace
   the renamed input and lose its pin.

## Adding a patch: `nix-pr-patches <PR_NUMBER> [NAME] [--post TARGET] [--pre TARGET] [--file FILE]`
1. Parse flake.nix with rnix (a syntax error is an error) and find the
   managed inputs. Inputs may be written in an `inputs = { ... };` block or
   as top-level `inputs.<name>... = ...;` entries, with plain or quoted
   names, and one input may be spread over several entries
   (`x.url = ...; x.flake = false;`). A new input is written in the style of
   its neighbours: at the end of the `inputs` block, or after the last
   top-level `inputs.` entry.
2. First cli argument should be a number that represents the github PR number.
   An optional second argument names the input `nixpkgs-patch-${NAME}` instead
   of `nixpkgs-patch-${PR_NUMBER}` (the url still uses the PR number).
3. Check whether the PR is already merged into the nixpkgs revision locked
   in flake.lock (same check as `trim` below: github api, git fallback): if
   it is, do nothing.
4. Check that flake.nix, or a module in a flake-file project, references
   `gepbird/nixpkgs-patcher` (matched by the
   repository reference, so all written forms count: `github:` shorthand,
   https urls, multiline blocks, pinned refs/revs, renamed inputs). If not,
   warn that the patch inputs will not be applied — but still add.
5. Check by url whether the PR is already in flake.nix or the modules: if a
   `nixpkgs-patch-*` input's url is the PR's patch or diff
   (`.../pull/${PR_NUMBER}.patch` or `.diff`, as nixpkgs-patcher's README
   writes them), say so with its files and that url, and do nothing. Inputs
   under other names (e.g.
   `bcachefs-nixpkgs-patch-429126`) are not managed by this tool and are
   ignored by this check.
6. Otherwise we need to add an input in form of
```nix
nixpkgs-patch-${PR_NUMBER} = {
    url = "https://github.com/NixOS/nixpkgs/pull/${PR_NUMBER}.patch";
    flake = false;
};
```
   If an input with that name already exists (for another PR), it is an error.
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
      flake.nix. Rename it in flake.lock too (only its key in
      `nodes.root.inputs`, the node keeps its name, the rest of the file is
      untouched), so `nix flake lock` keeps its pin instead of re-fetching;
      skip that if the lock has no such key (or the old list form).
   The new block is inserted directly above the `--pre` target's block, or
   with only `--post`, directly below the `--post` target's block.
   After adding, tell the user to run `nix flake lock` to lock the new input.
8. Done

## Listing patches: `nix-pr-patches list`
1. Find all managed `nixpkgs-patch-*` inputs (also ones whose url is not a
   PR patch, and single-line `nixpkgs-patch-x.url = ...` forms).
2. Print them in application order (sorted by name, as nixpkgs-patcher
   applies them), one per line: input name, `#PR` (or `-`), url (or `-`),
   in aligned columns. With none, say so.

## Trimming merged patches: `nix-pr-patches trim`
1. Find all `nixpkgs-patch-*` inputs in flake.nix (all entries of each, as
   in add step 1).
   Inputs whose name does not start with `nixpkgs-patch` (e.g.
   `bcachefs-nixpkgs-patch-429126`) are not managed and are never touched.
   The PR number of an input is read from its `pull/N.patch` or `pull/N.diff`
   url (input names can be arbitrary), falling back to digits in the name.
2. Read flake.lock (parsed with simd-json) to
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
3. For each patch PR (concurrently, up to 8 at a time; results are
   reported in file order), ask the public github api whether the PR was merged
   (`pulls/{PR}` -> `merged_at` / `merge_commit_sha`) and whether its merge
   commit is contained in the locked revision (`compare/{mergeCommit}...{rev}`:
   `ahead`/`identical` means contained, `behind`/`diverged` means not).
   `GITHUB_TOKEN` or nix's token is sent along (see Environment). If `pulls`
   itself fails, the status is undetermined.
4. If the compare endpoint is unavailable, fall back to git the way nixpkgs PR checkers
   do (cf. nixpk.gs): a persistent local repo with only the commit graph
   (`--filter=tree:0`, no trees or blobs), kept at
   `$XDG_CACHE_HOME/nix-pr-patches/nixpkgs` (override with
   `NIX_PR_PATCHES_NIXPKGS_REPO`), updated incrementally each run, queried
   with `git merge-base --is-ancestor`. No whole-nixpkgs download. If `git`
   is not on `PATH`, warn and leave the status undetermined. Fallback runs
   are serialized, since they share the repo.
5. Remove the inputs whose PRs were merged into the locked revision. Keep
   anything whose status could not be determined. Afterwards tell the user
   to run `nix flake lock` to clean up flake.lock. A missing or unusable
   flake.lock is an error (when there are patch inputs to check).
   In a flake-file project the inputs are removed from every module that
   defines them, and the user is told to run `nix run .#write-flake` before
   `nix flake lock`. If flake.nix has managed inputs that no module defines
   (it is out of date, or a module computes them), warn that they are left
   alone, before anything else.

If the agent is changing program steps, AGENTS.md should be updated to reflect that.

## Changelog
Every user-visible change (CLI behavior, output, completions, packaging,
release contents) adds a changelog fragment in the same commit, with
[changie](https://changie.dev) (in the dev shell):
```sh
changie new --kind Fixed --body "One line, written for users."
```
Kinds: Added, Changed, Deprecated, Removed, Fixed, Security. Fragments go to
`.changes/unreleased/`; never edit `CHANGELOG.md` by hand, it is generated.
Refactors, tests and CI-only changes need no fragment.
On pull requests, the `Changelog fragment` workflow fails when `src/`,
`Cargo.toml` or `flake.nix` change without a new fragment; label the PR
`no changelog` when the change is not user-visible. Dependabot PRs are
exempt.

## Releasing
1. `changie batch auto` (or an explicit version; while in 0.x, Changed and
   Removed bump the minor version) writes `.changes/vX.Y.Z.md` from the
   unreleased fragments; `changie merge` regenerates `CHANGELOG.md`.
2. Set the same version in `Cargo.toml` (and `Cargo.lock` via
   `cargo check`), run the tests and `nix flake check`, commit
   `Release X.Y.Z`.
3. Tag with the notes (without their version heading); Radicle users see
   releases as tags, and the default cleanup would drop the `###` headings:
   `tail -n +2 .changes/vX.Y.Z.md | git tag -a vX.Y.Z --cleanup=whitespace -F -`
4. `git push origin main vX.Y.Z`, then
   `tail -n +2 .changes/vX.Y.Z.md | gh release create vX.Y.Z --title X.Y.Z --notes-file -`;
   CI attaches the Linux binary and checksum when the release is published.

## Shell completions
Generated by clap_complete's dynamic engine (`CompleteEnv`): the shell
registration script (`COMPLETE=bash|zsh|fish nix-pr-patches`) calls back
into the binary for candidates. They complete `list`/`trim`, the flags, and
paths for `--file`, and the patch inputs of `./flake.nix` (or of the modules in
a flake-file project) as `--pre`/`--post` targets (logic in
`src/complete.rs`):
- what is typed picks the form: digits complete PR numbers (only ones
  patched by a single input), nothing or a `nixpkgs-patch-` prefix
  completes full input names, anything else names without the prefix;
- with the other flag already on the command line, only targets that keep
  the order valid are offered (`--pre` targets after the `--post` target,
  `--post` targets before the `--pre` target). The command line is read
  from the process arguments, since clap_complete only passes the current
  word to value completers.
The flake package installs the bash, zsh and fish registration scripts.

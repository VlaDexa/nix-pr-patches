# nix-pr-patches

A CLI that manages `nixpkgs-patch-*` inputs (for
[nixpkgs-patcher](https://github.com/gepbird/nixpkgs-patcher)) in `flake.nix`.

```
nix-pr-patches <PR_NUMBER> [NAME] [--post TARGET] [--pre TARGET] [--file FILE]   add a patch input for the PR
nix-pr-patches list                                                              list patch inputs in application order
nix-pr-patches trim                                                              remove patch inputs whose PRs were merged
```

nixpkgs-patcher applies patches in alphabetical order of input name. `--pre TARGET`
(a PR number or input name) adds the patch so it is applied before TARGET, `--post TARGET`
after it; give both to put it between two patches. If the plain name doesn't sort right,
it becomes `<post>-1-<NAME>`, or `<pre>-0-<NAME>` with the `--pre` target renamed to
`<pre>-1`. Run `nix flake lock` afterwards.

For a higher GitHub API rate limit, requests use `GITHUB_TOKEN`, or else the `github.com`
token in Nix's [`access-tokens`](https://nix.dev/manual/nix/latest/command-ref/conf-file#conf-access-tokens).

See [CHANGELOG.md](CHANGELOG.md) for what changed in each release.

## flake-file

If [flake-file](https://github.com/denful/flake-file) generates your `flake.nix`, the
patch inputs are in your modules, and `flake.nix` is never edited. Say which module a new
patch goes to:

```sh
nix-pr-patches 12345 --file modules/patches.nix
nix run .#write-flake
nix flake lock
```

`list`, `trim`, `--pre` and `--post` look at all `.nix` files of the project that git does
not ignore. When `--pre` renames a patch, run `nix run --no-write-lock-file .#write-flake`
instead, as the tool tells you, so that the renamed patch keeps its pin.

## Shell completions

The Nix package installs bash, zsh and fish completions. They complete commands,
flags, and the patch inputs of the flake in `./` as `--pre`/`--post` targets: by full
name, by name without the `nixpkgs-patch-` prefix, or by PR number (type digits).
With `--post A` already given, `--pre` only offers targets after A, and vice versa.
Without Nix, register them yourself:

```sh
source <(COMPLETE=bash nix-pr-patches)       # bash
source <(COMPLETE=zsh nix-pr-patches)        # zsh
COMPLETE=fish nix-pr-patches | source        # fish
```

## Building

`nix build`, or `cargo build --release` (tests: `cargo test`).

This is a piece of vibecoded straight up bullshit. It works, probably.

# nix-pr-patches

A CLI that manages `nixpkgs-patch-*` inputs (for
[nixpkgs-patcher](https://github.com/gepbird/nixpkgs-patcher)) in `flake.nix`.

```
nix-pr-patches <PR_NUMBER> [NAME] [--post TARGET] [--pre TARGET]   add a patch input for the PR
nix-pr-patches list                                                list patch inputs in application order
nix-pr-patches trim                                                remove patch inputs whose PRs were merged
```

nixpkgs-patcher applies patches in alphabetical order of input name. `--pre TARGET`
(a PR number or input name) adds the patch so it is applied before TARGET, `--post TARGET`
after it; give both to put it between two patches. If the plain name doesn't sort right,
it becomes `<post>-1-<NAME>`, or `<pre>-0-<NAME>` with the `--pre` target renamed to
`<pre>-1`. Run `nix flake lock` afterwards.

Set `GITHUB_TOKEN` for a higher GitHub API rate limit.

See [CHANGELOG.md](CHANGELOG.md) for what changed in each release.

## flake-file

If [flake-file](https://github.com/denful/flake-file) generates your `flake.nix`,
`list` and `trim` work on your modules and leave `flake.nix` alone. Run
`nix run .#write-flake` and then `nix flake lock` afterwards.

## Shell completions

The Nix package installs bash, zsh and fish completions. They complete commands,
flags, and the patch inputs of `./flake.nix` as `--pre`/`--post` targets: by full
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

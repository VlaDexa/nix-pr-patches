# nix-pr-patches

A CLI that manages `nixpkgs-patch-*` inputs in `flake.nix`.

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

## Shell completions

bash, zsh and fish completions live in `completions/` and are installed by the Nix
package. They complete `list`/`trim`, the `--pre`/`--post` flags, and the patch inputs
of `./flake.nix` as targets (read via `nix-pr-patches list`).

This is a piece of vibecoded straight up bullshit. It works, probably.

# nix-pr-patches

A CLI that manages `nixpkgs-patch-*` inputs in `flake.nix`.

```
nix-pr-patches <PR_NUMBER> [NAME] [--pre TARGET]   add a patch input for the PR
nix-pr-patches list                                list patch inputs in application order
nix-pr-patches trim                                remove patch inputs whose PRs were merged
```

nixpkgs-patcher applies patches in alphabetical order of input name. `--pre TARGET`
(a PR number or input name) adds the patch so it is applied before TARGET: if its
name doesn't already sort first, it becomes `<target>-0-<NAME>` and the target is
renamed to `<target>-1`. Run `nix flake lock` afterwards.

This is a piece of vibecoded straight up bullshit. It works, probably.

import NixPrPatches
import Trim
import Manage

/-! # nix-pr-patches

A tiny CLI that manages nixpkgs PR patch inputs in flake.nix:

  nix-pr-patches <PR_NUMBER> [NAME] [--pre TARGET]   add a patch input for the PR
  nix-pr-patches list                                list the patch inputs
  nix-pr-patches trim                                remove patch inputs whose PRs were merged
-/

/-- Splits `--pre TARGET` off the arguments. `none` if `--pre` is given
without a target or more than once. -/
def splitPre : List String → Option (List String × Option String)
  | [] => some ([], none)
  | "--pre" :: t :: rest =>
    if t == "" || t.startsWith "-" then none
    else match splitPre rest with
      | some (args, none) => some (args, some t)
      | _ => none
  | ["--pre"] => none
  | a :: rest => (splitPre rest).map fun (args, p) => (a :: args, p)

def main (args : List String) : IO Unit := do
  unless (← isOnPath "curl") do
    IO.eprintln "error: required tool not found in PATH: curl"
    IO.Process.exit 1
  let isPr (s : String) := s != "" && s.toList.all Char.isDigit
  match args with
  | ["trim"] => trimPatches "flake.nix" "flake.lock"
  | ["list"] =>
    try listPatches "flake.nix"
    catch e => IO.eprintln s!"error: {e}"
  | _ =>
    match splitPre args with
    | some ([pr], pre) =>
      if !isPr pr then IO.eprintln usage
      else
        try addPatchCommand "flake.nix" "flake.lock" pr pr pre
        catch e => IO.eprintln s!"error: {e}"
    | some ([pr, name], pre) =>
      if !isPr pr || name = "" || name.startsWith "-" then IO.eprintln usage
      else
        try addPatchCommand "flake.nix" "flake.lock" name pr pre
        catch e => IO.eprintln s!"error: {e}"
    | _ => IO.eprintln usage

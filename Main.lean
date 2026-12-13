import NixPrPatches
import Trim
import Manage

/-! # nix-pr-patches

A tiny CLI that manages nixpkgs PR patch inputs in flake.nix:

  nix-pr-patches <PR_NUMBER> [NAME] [--post TARGET] [--pre TARGET]   add a patch input for the PR
  nix-pr-patches list                                                list the patch inputs
  nix-pr-patches trim                                                remove patch inputs whose PRs were merged
-/

/-- Positional arguments plus the `--post` and `--pre` targets. -/
structure Args where
  positional : List String := []
  post : Option String := none
  pre : Option String := none

/-- Splits `--post TARGET` and `--pre TARGET` off the arguments. `none` if
a flag is given without a target or more than once. -/
def parseArgs : List String → Option Args
  | [] => some {}
  | flag :: t :: rest =>
    if flag == "--pre" || flag == "--post" then
      if t == "" || t.startsWith "-" then none
      else (parseArgs rest).bind fun a =>
        if flag == "--pre" then
          if a.pre.isSome then none else some { a with pre := some t }
        else
          if a.post.isSome then none else some { a with post := some t }
    else (parseArgs (t :: rest)).map fun a => { a with positional := flag :: a.positional }
  | [a] =>
    if a == "--pre" || a == "--post" then none
    else some { positional := [a] }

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
    match parseArgs args with
    | some { positional := [pr], post, pre } =>
      if !isPr pr then IO.eprintln usage
      else
        try addPatchCommand "flake.nix" "flake.lock" pr pr pre post
        catch e => IO.eprintln s!"error: {e}"
    | some { positional := [pr, name], post, pre } =>
      if !isPr pr || name = "" || name.startsWith "-" then IO.eprintln usage
      else
        try addPatchCommand "flake.nix" "flake.lock" name pr pre post
        catch e => IO.eprintln s!"error: {e}"
    | _ => IO.eprintln usage

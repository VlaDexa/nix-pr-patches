import NixPrPatches
import Trim

/-! # Listing and ordering patch inputs

`nix-pr-patches list` prints the managed `nixpkgs-patch-*` inputs, and
`nix-pr-patches <PR> [NAME] [--post <TARGET>] [--pre <TARGET>]` adds a patch
that is applied after and/or before other ones.

nixpkgs-patcher applies patches in alphabetical order of their input names
(Nix sorts attribute names), not in the order they are written in flake.nix.
So listing sorts by name, and `--pre` orders by naming: the new input is
nested under the target's name so that it sorts directly before it,

  nixpkgs-patch-12345          ->  nixpkgs-patch-12345-0-99999   (new)
                                   nixpkgs-patch-12345-1         (target, renamed)

which keeps both where the target was relative to every other patch. If the
new input's plain name already sorts before the target, nothing is renamed.
-/

/-- A managed `nixpkgs-patch-*` input: its full name, the PR it patches (if
it can be determined), its url (if any) and the inclusive line range. -/
structure ManagedInput where
  name : String
  pr : Option Nat
  url : Option String
  start : Nat
  stop : Nat
deriving BEq, Repr

/-- The contents of the first quoted string after `url` on `line`, if any. -/
def urlOfLine (line : String) : Option String :=
  match line.splitOn "url" with
  | _ :: rest@(_ :: _) =>
    match (String.intercalate "url" rest).splitOn "\"" with
    | _ :: u :: _ :: _ => some u
    | _ => none
  | _ => none

/-- The url of the block spanning lines `start`..`stop`, if any. -/
def blockUrl (lines : Array String) (start stop : Nat) : Option String :=
  (List.range (stop + 1 - start)).findSome? fun k => urlOfLine lines[start + k]!

/-- All managed `nixpkgs-patch-*` inputs in `lines`, in order of appearance.
Unlike `findPatchBlocks`, inputs whose PR cannot be determined are kept. -/
partial def findManagedInputsGo (lines : Array String) (i : Nat) (acc : List ManagedInput) :
    List ManagedInput :=
  if i >= lines.size then acc.reverse
  else
    match patchNameOfLine lines[i]! with
    | some namePart =>
      let stop := blockStop lines i
      let inp : ManagedInput :=
        { name := patchPrefix ++ namePart, pr := blockPr lines i stop,
          url := blockUrl lines i stop, start := i, stop := stop }
      findManagedInputsGo lines (stop + 1) (inp :: acc)
    | none => findManagedInputsGo lines (i + 1) acc

def findManagedInputs (lines : Array String) : List ManagedInput :=
  findManagedInputsGo lines 0 []

/-- The managed inputs in the order nixpkgs-patcher applies them (by name). -/
def inApplicationOrder (inputs : List ManagedInput) : List ManagedInput :=
  (inputs.toArray.qsort (fun a b => a.name < b.name)).toList

/-- One line per input for `list`: name, PR, url, columns aligned. -/
def formatList (inputs : List ManagedInput) : List String :=
  let w := inputs.foldl (fun m i => max m i.name.length) 0
  let pad (s : String) (n : Nat) := s ++ String.ofList (List.replicate (n - s.length) ' ')
  let prs := inputs.map fun i => match i.pr with | some n => s!"#{n}" | none => "-"
  let pw := prs.foldl (fun m s => max m s.length) 0
  (inputs.zip prs).map fun (i, p) =>
    s!"{pad i.name w}  {pad p pw}  {i.url.getD "-"}"

/-- `nix-pr-patches list`: prints the managed patch inputs of the flake at
`path` in application order. -/
def listPatches (path : String) : IO Unit := do
  let inputs := inApplicationOrder (findManagedInputs (← IO.FS.lines path))
  if inputs.isEmpty then
    IO.println s!"no nixpkgs-patch inputs in {path}"
  else
    for l in formatList inputs do IO.println l

/-- The input `target` refers to: a PR number (matched against the inputs'
PRs, then against the name `nixpkgs-patch-<target>`) or an input name, with
or without the `nixpkgs-patch-` prefix. -/
def resolveTarget (inputs : List ManagedInput) (target : String) :
    Except String ManagedInput :=
  let byName := inputs.filter fun i => i.name == target || i.name == patchPrefix ++ target
  let byPr : List ManagedInput := match target.toNat? with
    | some n => inputs.filter fun (i : ManagedInput) => i.pr == some n
    | none => []
  match byPr, byName with
  | [i], _ => .ok i
  | _ :: _ :: _, [i] => .ok i
  | _ :: _ :: _, _ =>
    .error s!"PR {target} is patched by several inputs ({", ".intercalate (byPr.map ManagedInput.name)}), name one of them"
  | [], [i] => .ok i
  | _, _ => .error s!"no nixpkgs-patch input matching `{target}` in flake.nix"

/-- Whether `c` can appear in an unquoted Nix identifier. -/
def isIdentChar (c : Char) : Bool :=
  c.isAlphanum || c == '_' || c == '-' || c == '\''

/-- Whether `word` occurs in `s` as a whole identifier. -/
def containsIdent (s word : String) : Bool :=
  let parts := s.splitOn word
  let rec go : List String → Bool
    | a :: b :: rest =>
      let before := a.toList.getLast?.map isIdentChar |>.getD false
      let after := b.toList.head?.map isIdentChar |>.getD false
      (!before && !after) || go (b :: rest)
    | _ => false
  go parts

/-- Resolves the `--post` and `--pre` targets. With both, the `--post`
target must be applied before the `--pre` one, or nothing fits between. -/
def resolveOrder (inputs : List ManagedInput) (post pre : Option String) :
    Except String (Option ManagedInput × Option ManagedInput) := do
  let a ← post.mapM (resolveTarget inputs)
  let b ← pre.mapM (resolveTarget inputs)
  if let (some a, some b) := (a, b) then
    unless a.name < b.name do
      throw s!"{a.name} is not applied before {b.name}, so nothing can go after the first and before the second"
  pure (a, b)

/-- The possible outcomes of adding a patch relative to others. -/
inductive PreResult where
  | present (url : String)
  | error (msg : String)
  /-- `newLines`, the new input's full name, and the `--pre` target's rename
  `(old, new)` if it had to be renamed. -/
  | added (newLines : Array String) (newName : String) (renamed : Option (String × String))

/-- Pure core of `--post`/`--pre`: adds the input for PR `pr` (named after
`name`) so that it is applied after the input `post` refers to and before
the one `pre` refers to. The name is the first that fits of:

1. the plain `nixpkgs-patch-<name>`;
2. `<post>-1-<name>` (sorts right after the `--post` target);
3. `<pre>-0-<name>`, renaming the `--pre` target to `<pre>-1`.

The block goes directly above the `--pre` target, or else directly below
the `--post` target. -/
def applyPatchOrdered (name pr : String) (post pre : Option String) (lines : Array String) :
    PreResult :=
  let url := patchUrl pr
  if patchUrlInManagedBlocks pr lines then .present url
  else
    let inputs := findManagedInputs lines
    match resolveOrder inputs post pre with
    | .error e => .error e
    | .ok (a, b) =>
      let taken (n : String) := inputs.any (·.name == n)
      let fits (n : String) :=
        !taken n && a.all (·.name < n) && b.all (n < ·.name)
      let plain := patchPrefix ++ name
      let afterPost := a.map (·.name ++ "-1-" ++ name)
      let choice : Option (String × Option (String × String)) :=
        if fits plain then some (plain, none)
        else match afterPost with
          | some n => if fits n then some (n, none) else none
          | none => none
      let choice := choice.orElse fun _ =>
        b.map fun t => (t.name ++ "-0-" ++ name, some (t.name, t.name ++ "-1"))
      match choice with
      | none => .error s!"no free name for the new input after {(a.map (·.name)).getD "?"}"
      | some (newName, renamed) =>
        if taken newName then .error s!"an input named {newName} already exists"
        else if renamed.any (fun (_, n) => taken n) then
          .error s!"an input named {(renamed.map (·.2)).getD ""} already exists"
        else
          let ls := lines.toList
          let block (indent : String) :=
            inputBlock (String.ofList (newName.toList.drop patchPrefix.length)) pr indent
          match b, a with
          | some t, _ =>
            let header := lines[t.start]!
            let indent := leadingWhitespace header
            let targetLines := match renamed with
              | none => ls.drop t.start
              | some (old, new) =>
                (indent ++ new ++ String.ofList (header.toList.drop (indent.length + old.length)))
                  :: ls.drop (t.start + 1)
            .added (ls.take t.start ++ block indent ++ targetLines).toArray newName renamed
          | none, some t =>
            let indent := leadingWhitespace lines[t.start]!
            .added (ls.take (t.stop + 1) ++ block indent ++ ls.drop (t.stop + 1)).toArray
              newName none
          | none, none => .error "no --pre or --post target"

/-- `applyPatchOrdered` with only a `--pre` target. -/
def applyPatchPre (name pr target : String) (lines : Array String) : PreResult :=
  applyPatchOrdered name pr none (some target) lines

/-- Adds the input for PR `pr` to the flake at `path`, applied after the
input `post` refers to and before the one `pre` refers to. -/
def addPatchOrderedFile (path name pr : String) (post pre : Option String) : IO Unit := do
  let lines ← IO.FS.lines path
  match applyPatchOrdered name pr post pre lines with
  | .present url => IO.println s!"PR {pr} is already in flake.nix ({url}), nothing to do"
  | .error e => throw (IO.userError e)
  | .added newLines newName renamed =>
    IO.FS.writeFile path (String.intercalate "\n" newLines.toList ++ "\n")
    match renamed with
    | none => IO.println s!"added {newName} to {path}"
    | some (old, new) =>
      IO.println s!"added {newName} to {path}, renamed {old} to {new} so it is applied first"
      -- the target's header line was rewritten; any other mention is a reference
      if newLines.any (containsIdent · old) then
        IO.eprintln s!"warning: {path} still mentions {old}, update those references to {new}"
      IO.println "run `nix flake lock` to update flake.lock for the renamed input"

/-- The add command's decision logic, parameterized over the merged check
for testability: warns when the flake does not reference nixpkgs-patcher,
skips the add when the PR is already merged into the locked nixpkgs, and
otherwise adds the patch input (named `nixpkgs-patch-<name>`), after the
input `post` refers to and before the one `pre` refers to, if given. -/
def addPatchCommandWith (mergedCheck : Nat → IO (Option Bool)) (flakePath : String)
    (name : String) (pr : String) (pre : Option String := none)
    (post : Option String := none) : IO Unit := do
  let n := (pr.toNat?).get!
  let lines ← IO.FS.lines flakePath
  if !(hasNixpkgsPatcher lines) then
    IO.eprintln (s!"warning: {flakePath} does not reference gepbird/nixpkgs-patcher," ++
      " so patch inputs will not be applied")
  -- reject bad targets before asking github anything
  if let .error e := resolveOrder (findManagedInputs lines) post pre then
    throw (IO.userError e)
  match ← mergedCheck n with
  | some true =>
    IO.println (s!"PR {n} is already merged into the locked nixpkgs, nothing to add" ++
      " (run `nix-pr-patches trim` to clean up existing patch inputs)")
  | _ =>
    if pre.isNone && post.isNone then addPatchFile flakePath name pr
    else addPatchOrderedFile flakePath name pr post pre

/-- Adds a patch input for `pr` to `flakePath`, unless the PR is already
merged into the nixpkgs revision locked in `lockPath`. The input is named
`nixpkgs-patch-<name>`; it is applied after `post` and before `pre`. -/
def addPatchCommand (flakePath lockPath : String) (name : String) (pr : String)
    (pre : Option String := none) (post : Option String := none) : IO Unit :=
  addPatchCommandWith (fun n => prMergedIntoLock lockPath n) flakePath name pr pre post

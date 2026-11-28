import Lean.Data.Json
import NixPrPatches

/-! # Trimming merged patches

`nix-pr-patches trim` removes `nixpkgs-patch-<PR>` inputs whose PR has been
merged into the nixpkgs revision locked in `flake.lock`. The nixpkgs node is
looked up among the root flake's own inputs (`nodes.root.inputs`) only, so a
transitive dependency named `nixpkgs` is never mistaken for the flake's
nixpkgs; when several root inputs lock NixOS/nixpkgs, the input literally
named `nixpkgs` wins.

Determining whether a PR is contained in a revision is done via the public
GitHub API when possible:

1. `pulls/{PR}` tells us whether the PR was merged and its merge commit;
2. `compare/{mergeCommit}...{rev}` tells us whether the merge commit is an
   ancestor of the locked revision (`ahead`/`identical` means it is).

If the API is unavailable, a git fallback answers the ancestry question
the way nixpkgs PR checkers do (cf. nixpk.gs): a persistent, local nixpkgs
repo containing only the commit graph (`--filter=tree:0`, so no trees or
blobs are ever downloaded — ~500MB once), updated incrementally on each
run, queried with `git merge-base --is-ancestor`. Anything that cannot be
determined is kept.

JSON handling uses Lean's `Lean.Data.Json` with `FromJson`/`ToJson`.
-/

open Lean

/-- A patch input block in flake.nix: its full input name, its PR number,
and the inclusive line range it spans. -/
structure PatchBlock where
  name : String
  pr : Nat
  start : Nat
  stop : Nat
deriving BEq, Repr

/-- The parts of a `pulls/{PR}` response we care about. -/
structure PullsResponse where
  state : String
  merged_at : Option String
  merge_commit_sha : Option String
deriving FromJson, ToJson, Repr, BEq, Inhabited

/-- The part of a `compare/{m}...{rev}` response we care about. -/
structure CompareResponse where
  status : String
deriving FromJson, ToJson, Repr, BEq, Inhabited

/-- The name of the input (after the `nixpkgs-patch-` prefix) if `line`
starts a patch input block, modulo indentation. -/
def patchNameOfLine (line : String) : Option String :=
  let indent := leadingWhitespace line
  let cs := line.toList
  let pfx := String.ofList (cs.drop indent.length |>.take patchPrefix.length)
  if pfx == patchPrefix then
    let rest := cs.drop (indent.length + patchPrefix.length)
    some (String.ofList (List.takeWhile (fun c => !c.isWhitespace && c != '=' && c != '{') rest))
  else none

/-- If `line` starts a patch input block, the PR number encoded in the input
name (`nixpkgs-patch-<digits> = {`). Used as a fallback when the block has no
patch url. -/
def patchPrOfLine (line : String) : Option Nat :=
  match patchNameOfLine line with
  | none => none
  | some rest => (String.ofList (List.takeWhile (fun c => c.isDigit) rest.toList)).toNat?

/-- Extracts the PR number from a patch url line, e.g.
`url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";` gives `some 12345`. -/
def patchUrlPrOfLine (line : String) : Option Nat :=
  let key := "pull/".toList
  let rec afterKey (cs : List Char) (k : List Char) : Option (List Char) :=
    match k with
    | [] => some cs
    | kc :: krest =>
      match cs with
      | c :: crest => if c == kc then afterKey crest krest else afterKey crest key
      | [] => none
  match afterKey line.toList key with
  | none => none
  | some rest =>
    let digits := List.takeWhile (fun c => c.isDigit) rest
    let suffix := rest.drop digits.length
    if digits.isEmpty then none
    else if String.ofList (suffix.take 6) == ".patch" then (String.ofList digits).toNat?
    else none

/-- Looks for a patch url in lines `i`..`stop`. -/
partial def blockPrFromUrl (lines : Array String) (stop : Nat) (i : Nat) : Option Nat :=
  if i > stop then none
  else
    match patchUrlPrOfLine lines[i]! with
    | some n => some n
    | none => blockPrFromUrl lines stop (i + 1)

/-- The PR number of the block spanning lines `start`..`stop`, taken from the
block's patch url (custom-named inputs encode the PR there); falls back to
digits in the input name. -/
def blockPr (lines : Array String) (start stop : Nat) : Option Nat :=
  match blockPrFromUrl lines stop (start + 1) with
  | some n => some n
  | none => patchPrOfLine lines[start]!

/-- All `nixpkgs-patch-*` input blocks in `lines`, in order of appearance.
Blocks whose PR number cannot be determined are skipped. -/
partial def findPatchBlocksGo (lines : Array String) (i : Nat) (acc : List PatchBlock) :
    List PatchBlock :=
  if i >= lines.size then acc.reverse
  else
    match patchNameOfLine lines[i]! with
    | some namePart =>
      let stop := blockStop lines i
      match blockPr lines i stop with
      | some pr =>
        findPatchBlocksGo lines (stop + 1)
          ({ name := s!"nixpkgs-patch-{namePart}", pr := pr, start := i, stop := stop } :: acc)
      | none => findPatchBlocksGo lines (stop + 1) acc
    | none => findPatchBlocksGo lines (i + 1) acc

def findPatchBlocks (lines : Array String) : List PatchBlock :=
  findPatchBlocksGo lines 0 []

/-- Removes the given (sorted, disjoint) line ranges from `lines`. -/
def removeBlocks (lines : Array String) (blocks : List PatchBlock) : Array String :=
  let rec go (ls : List String) (i : Nat) (bs : List PatchBlock) : List String :=
    match bs with
    | [] => ls
    | b :: rest =>
      let kept := ls.take (b.start - i)
      let restLs := ls.drop (b.stop + 1 - i)
      kept ++ go restLs (b.stop + 1) rest
  (go lines.toList 0 blocks).toArray

/-- The string value of `field` in a json object, if any. -/
def objStr (j : Json) (field : String) : Option String :=
  match j.getObjVal? field with
  | .error _ => none
  | .ok v => v.getStr?.toOption

/-- The root flake's inputs from flake.lock: `(inputName, nodeName)` pairs.
Lock format version 7 records them as an object mapping each input name to
its node name (they can differ when a node was renamed); older formats use
an array of names, where node name = input name. Falls back to
`[("nixpkgs", "nixpkgs")]` when the lock does not record root inputs at all
(old-style locks). -/
def rootInputs (lock : Json) : List (String × String) :=
  let pairs := (do
    let nodes ← lock.getObjVal? "nodes"
    let root ← nodes.getObjVal? "root"
    let inputs ← root.getObjVal? "inputs"
    match inputs.getObj? with
    | .ok obj =>
      pure (obj.toList.map fun (k, v) => (k, ((v : Json).getStr?.toOption).getD k))
    | .error _ =>
      match inputs.getArr? with
      | .ok arr =>
        pure (arr.toList.foldr
          (fun (j : Json) acc => match j.getStr?.toOption with | some s => (s, s) :: acc | none => acc)
          [])
      | .error _ => pure [])
  pairs.toOption.getD [("nixpkgs", "nixpkgs")]

/-- The non-empty `/`-separated segments of a url after its scheme, with any
query or fragment dropped: `https://channels.nixos.org/a/b?x=1` gives
`["channels.nixos.org", "a", "b"]`. -/
def urlSegments (url : String) : List String :=
  let u := ((url.splitOn "?").headD url).splitOn "#" |>.headD url
  let u := match u.splitOn "://" with
    | [_, rest] => rest
    | _ => u
  (u.splitOn "/").filter (· != "")

/-- The nixos channel a channel tarball url points at, e.g. `nixos-unstable`
for `https://channels.nixos.org/nixos-unstable/nixexprs.tar.zst` (or
`https://nixos.org/channels/nixos-unstable/...`). The file name after the
channel is not inspected, so `.tar.xz`, `.tar.zst`, etc. all work. Channel
names are nixpkgs branch names. -/
def channelOfUrl (url : String) : Option String :=
  match urlSegments url with
  | host :: "channels" :: chan :: _ :: _ =>
    if host.toLower == "nixos.org" then some chan else none
  | host :: chan :: _ :: _ =>
    if host.toLower == "channels.nixos.org" then some chan else none
  | _ => none

/-- Whether `url` is a nixos release tarball, which is what channel urls
redirect to and get locked as, e.g.
`https://releases.nixos.org/nixos/unstable/nixos-27.05pre1131287.78cc855faf43/nixexprs.tar.zst`. -/
def isReleaseUrl (url : String) : Bool :=
  match urlSegments url with
  | host :: kind :: _ :: _ =>
    host.toLower == "releases.nixos.org" && (kind == "nixos" || kind == "nixpkgs")
  | _ => false

/-- The abbreviated nixpkgs revision in a release tarball url: the release
directory is named `<name>.<shortrev>` (e.g. `nixos-25.11.12484.b6018f87da91`).
Used when a lock records no `rev` for a channel input. -/
def revOfReleaseUrl (url : String) : Option String :=
  if !isReleaseUrl url then none
  else
    let isHex (s : String) : Bool :=
      s.length >= 7 && s.length <= 40 &&
        s.toList.all fun c => c.isDigit || ('a' ≤ c && c ≤ 'f')
    -- skip the tarball file name, look at the directories closest to it
    (urlSegments url).dropLast.reverse.findSome? fun seg =>
      match (seg.splitOn ".").getLast? with
      | some h => if isHex h then some h else none
      | none => none

/-- Whether a locked node is a NixOS/nixpkgs input: its `locked` (or, when
that has no repo info, `original`) records `repo = "nixpkgs"` with a nixos
owner, the input's url points at `github.com/NixOS/nixpkgs` (covers
`git`-type inputs, which record no owner/repo), or it is a nixos channel
tarball (`channels.nixos.org/<channel>/nixexprs.tar.*`, locked as a
`releases.nixos.org` url). Forks and unrelated repos do not qualify. -/
def isNixpkgsNode (node : Json) : Bool :=
  let locked := (node.getObjVal? "locked").toOption.getD Json.null
  let orig := (node.getObjVal? "original").toOption.getD Json.null
  let repo := (objStr locked "repo").orElse (fun _ => objStr orig "repo")
  let owner := (objStr locked "owner").orElse (fun _ => objStr orig "owner")
  let urls := [objStr locked "url", objStr orig "url"].filterMap id
  let repoOk := repo == some "nixpkgs" && (owner.map String.toLower |>.getD "nixos") == "nixos"
  let urlOk := urls.any (·.toLower.contains "github.com/nixos/nixpkgs")
  let channelOk := urls.any fun u => (channelOfUrl u).isSome || isReleaseUrl u
  repoOk || urlOk || channelOk

/-- The root flake's nixpkgs input in flake.lock: the input listed in
`nodes.root.inputs` whose node locks NixOS/nixpkgs. Inputs that are not root
inputs are ignored (e.g. a transitive dependency named `nixpkgs`); when
several root inputs qualify, the one literally named `nixpkgs` is preferred.
Returns `(inputName, node)` or `none` when the root flake has no nixpkgs
input. -/
def nixpkgsNode (lock : Json) : Option (String × Json) :=
  match lock.getObjVal? "nodes" with
  | .error _ => none
  | .ok nodes =>
    let candidates :=
      (rootInputs lock).foldr (fun (name, nodeName) acc =>
        match nodes.getObjVal? nodeName with
        | .error _ => acc
        | .ok node => if isNixpkgsNode node then (name, node) :: acc else acc) []
    match candidates.find? (fun p => p.1 == "nixpkgs") with
    | some c => some c
    | none => candidates.head?

/-- The names of the root flake's nixpkgs inputs, in lock order. -/
def nixpkgsInputNames (lock : Json) : List String :=
  match lock.getObjVal? "nodes" with
  | .error _ => []
  | .ok nodes =>
    (rootInputs lock).foldr (fun (name, nodeName) acc =>
      match nodes.getObjVal? nodeName with
      | .error _ => acc
      | .ok node => if isNixpkgsNode node then name :: acc else acc) []

/-- Warns when the root flake has several nixpkgs inputs and the tool is
using `name`. -/
def warnMultipleNixpkgs (lock : Json) (name : String) : IO Unit := do
  let names := nixpkgsInputNames lock
  if names.length > 1 then
    IO.eprintln (s!"  warning: {names.length} nixpkgs inputs in the lock" ++
      s!" ({String.intercalate ", " names}); using {name}")

/-- The locked nixpkgs revision from a parsed flake.lock, if the root flake
has a nixpkgs input: `locked.rev`, or for a channel tarball locked without
one, the abbreviated revision in its release url. -/
def nixpkgsRev (lock : Json) : Option String :=
  match nixpkgsNode lock with
  | none => none
  | some (_, node) =>
    match node.getObjVal? "locked" with
    | .error _ => none
    | .ok locked =>
      (objStr locked "rev").orElse fun _ => (objStr locked "url").bind revOfReleaseUrl

/-- The nixpkgs ref from a parsed flake.lock (e.g. `nixos-unstable`), if the
root flake has a nixpkgs input: `original.ref`, or for a channel tarball the
channel name from its url (channels are named after nixpkgs branches). -/
def nixpkgsRef (lock : Json) : Option String :=
  match nixpkgsNode lock with
  | none => none
  | some (_, node) =>
    let orig := (node.getObjVal? "original").toOption.getD Json.null
    let locked := (node.getObjVal? "locked").toOption.getD Json.null
    (objStr orig "ref").orElse fun _ =>
      ([objStr orig "url", objStr locked "url"].filterMap id).findSome? channelOfUrl

/-- `(merged, merge_commit_sha)` from a `pulls/{PR}` response. -/
def mergedInfoOf (j : Json) : Option (Bool × Option String) :=
  match (fromJson? j : Except String PullsResponse) with
  | .error _ => none
  | .ok r => some (r.merged_at.isSome, r.merge_commit_sha)

/-- Whether a compare status means the patch commit is contained in the
revision: `some true` trim, `some false` keep, `none` unknown. -/
def compareStatusTrimmed : String → Option Bool
  | "ahead" => some true
  | "identical" => some true
  | "behind" => some false
  | "diverged" => some false
  | _ => none

/-- GETs `url` via curl, sending `GITHUB_TOKEN` along if it is set. -/
def curlGet (url : String) : IO (Except String String) := do
  let token ← IO.getEnv "GITHUB_TOKEN"
  let args := match token with
    | some t => #["-fsSL", "-H", s!"Authorization: Bearer {t}", url]
    | none => #["-fsSL", url]
  let out ← IO.Process.output { cmd := "curl", args := args }
  if out.exitCode == 0 then pure (Except.ok out.stdout)
  else pure (Except.error s!"curl failed (exit {out.exitCode}): {out.stderr}")

/-- `curl` for the `pulls/{PR}` endpoint, parsed into
`(merged, merge_commit_sha)`; `none` on any failure. -/
def fetchPulls (pr : Nat) : IO (Option (Bool × Option String)) := do
  let url := s!"https://api.github.com/repos/NixOS/nixpkgs/pulls/{pr}"
  match ← curlGet url with
  | .error e => do
    IO.eprintln s!"  warning: could not fetch PR {pr}: {e}"
    pure none
  | .ok body =>
    match Json.parse body with
    | .error e => do
      IO.eprintln s!"  warning: could not parse response for PR {pr}: {e}"
      pure none
    | .ok j => pure (mergedInfoOf j)

/-- `curl` for the `compare/{m}...{rev}` endpoint, parsed into a trim
decision; `none` if the endpoint failed or the status is unknown. -/
def fetchCompare (m rev : String) : IO (Option Bool) := do
  let url := s!"https://api.github.com/repos/NixOS/nixpkgs/compare/{m}...{rev}"
  match ← curlGet url with
  | .error _ => pure none
  | .ok body =>
    match Json.parse body with
    | .error _ => pure none
    | .ok j =>
      match (fromJson? j : Except String CompareResponse) with
      | .error _ => pure none
      | .ok r => pure (compareStatusTrimmed r.status)

/-- The nixpkgs remote url. -/
def nixpkgsUrl : String := "https://github.com/NixOS/nixpkgs"

/-- Where the git fallback keeps its persistent nixpkgs commit-graph repo.

Overridable with the `NIX_PR_PATCHES_NIXPKGS_REPO` environment variable;
defaults to `$XDG_CACHE_HOME/nix-pr-patches/nixpkgs`. -/
def nixpkgsRepoDir : IO String := do
  match ← IO.getEnv "NIX_PR_PATCHES_NIXPKGS_REPO" with
  | some d => pure d
  | none => do
    let base ← match ← IO.getEnv "XDG_CACHE_HOME" with
      | some d => pure d
      | none => do
        match ← IO.getEnv "HOME" with
        | some h => pure (h ++ "/.cache")
        | none => pure ".cache"
    pure (base ++ "/nix-pr-patches/nixpkgs")

/-- Ensures the persistent nixpkgs repo exists and is up to date with the
commit graph of ref `ref`. Commits only: `--filter=tree:0` downloads no
trees or blobs, and later runs only fetch the new commits. -/
def ensureNixpkgsRepo (ref : String) : IO (Except String String) := do
  let dir ← nixpkgsRepoDir
  let _ ← IO.FS.createDirAll dir
  let init ← IO.Process.output { cmd := "git", args := #["-C", dir, "init", "-q"] }
  if init.exitCode != 0 then
    return Except.error s!"git init failed: {init.stderr}"
  let setUrl ← IO.Process.output
    { cmd := "git", args := #["-C", dir, "remote", "set-url", "origin", nixpkgsUrl] }
  if setUrl.exitCode != 0 then
    let add ← IO.Process.output
      { cmd := "git", args := #["-C", dir, "remote", "add", "origin", nixpkgsUrl] }
    if add.exitCode != 0 then
      return Except.error s!"git remote add failed: {add.stderr}"
  let fetch ← IO.Process.output
    { cmd := "git",
      args := #["-C", dir, "fetch", "-q", "--no-tags", "--filter=tree:0", "origin",
        s!"+refs/heads/{ref}:refs/remotes/origin/{ref}"] }
  if fetch.exitCode != 0 then
    return Except.error s!"git fetch failed: {fetch.stderr}"
  pure (Except.ok dir)

/-- git fallback, nixpk.gs-style: is merge commit `m` an ancestor of `rev`?
The ancestry query is answered from the persistent commit-graph repo. -/
def gitAncestor (ref rev m : String) : IO (Option Bool) := do
  unless (← isOnPath "git") do
    IO.eprintln "  warning: git is not on PATH, skipping the git fallback"
    return none
  match ← ensureNixpkgsRepo ref with
  | .error e => do
    IO.eprintln s!"  warning: git fallback failed: {e}"
    pure none
  | .ok dir => do
    -- `m` is usually already in the fetched history (a no-op fetch); if not,
    -- git negotiates and fetches only the missing ancestry.
    let _ ← IO.Process.output
      { cmd := "git",
        args := #["-C", dir, "fetch", "-q", "--no-tags", "--filter=tree:0", "origin", m] }
    let out ← IO.Process.output
      { cmd := "git", args := #["-C", dir, "merge-base", "--is-ancestor", m, rev] }
    if out.exitCode == 0 then pure (some true)
    else if out.exitCode == 1 then pure (some false)
    else do
      IO.eprintln s!"  warning: git merge-base failed: {out.stderr}"
      pure none

/-- Whether PR `pr`'s patch is contained in nixpkgs revision `rev`:
`some true`/`some false`, or `none` when it could not be determined.
`ref` is the nixpkgs branch from flake.lock (for the git fallback). -/
def patchInRev (ref : String) (pr : Nat) (rev : String) : IO (Option Bool) := do
  IO.println s!"checking PR {pr} against {rev}..."
  match ← fetchPulls pr with
  | none => pure none
  | some (false, _) => pure (some false)
  | some (true, none) => do
    IO.eprintln s!"  warning: PR {pr} is merged but has no merge_commit_sha"
    pure none
  | some (true, some m) =>
    match ← fetchCompare m rev with
    | some b => pure (some b)
    | none => do
      IO.eprintln "  falling back to git..."
      gitAncestor ref rev m

/-- Whether PR `pr` is merged into the nixpkgs revision locked in `lockPath`:
`some true`/`some false`, or `none` when it could not be determined
(e.g. the lock is missing, unparseable, or the check failed). -/
def prMergedIntoLock (lockPath : String) (pr : Nat) : IO (Option Bool) := do
  let content ←
    try some <$> IO.FS.readFile lockPath
    catch _ => pure none
  match content with
  | none => do
    IO.eprintln s!"warning: no {lockPath}, skipping merged check"
    pure none
  | some c =>
    match Json.parse c with
    | .error e => do
      IO.eprintln s!"warning: could not parse {lockPath}: {e}, skipping merged check"
      pure none
    | .ok j =>
      match nixpkgsRev j with
      | none => do
        IO.eprintln s!"warning: no locked nixpkgs revision in {lockPath}, skipping merged check"
        pure none
      | some rev => do
        let name := (nixpkgsNode j |>.map fun p => p.1).getD "nixpkgs"
        warnMultipleNixpkgs j name
        patchInRev (nixpkgsRef j |>.getD "master") pr rev

/-- The add command's decision logic, parameterized over the merged check
for testability: warns when the flake does not reference nixpkgs-patcher,
skips the add when the PR is already merged into the locked nixpkgs, and
otherwise adds the patch input (named `nixpkgs-patch-<name>`) as usual. -/
def addPatchCommandWith (mergedCheck : Nat → IO (Option Bool)) (flakePath : String)
    (name : String) (pr : String) : IO Unit := do
  let n := (pr.toNat?).get!
  let lines ← IO.FS.lines flakePath
  if !(hasNixpkgsPatcher lines) then
    IO.eprintln (s!"warning: {flakePath} does not reference gepbird/nixpkgs-patcher," ++
      " so patch inputs will not be applied")
  match ← mergedCheck n with
  | some true =>
    IO.println (s!"PR {n} is already merged into the locked nixpkgs, nothing to add" ++
      " (run `nix-pr-patches trim` to clean up existing patch inputs)")
  | _ => addPatchFile flakePath name pr

/-- Adds a patch input for `pr` to `flakePath`, unless the PR is already
merged into the nixpkgs revision locked in `lockPath`. The input is named
`nixpkgs-patch-<name>`. -/
def addPatchCommand (flakePath lockPath : String) (name : String) (pr : String) : IO Unit :=
  addPatchCommandWith (fun n => prMergedIntoLock lockPath n) flakePath name pr

/-- Removes patch inputs whose PRs are merged into the locked nixpkgs
revision. -/
def trimPatches (flakePath lockPath : String) : IO Unit := do
  let lines ← IO.FS.lines flakePath
  let blocks := findPatchBlocks lines
  if blocks.isEmpty then
    IO.println "no nixpkgs-patch inputs found, nothing to trim"
    return
  let lock ← IO.FS.readFile lockPath
  match Json.parse lock with
  | .error e => IO.eprintln s!"error: could not parse {lockPath}: {e}"
  | .ok lockJson =>
    match nixpkgsRev lockJson with
    | none => IO.eprintln s!"error: no locked nixpkgs revision found in {lockPath}"
    | some rev =>
      let ref := (nixpkgsRef lockJson).getD "master"
      let name := (nixpkgsNode lockJson |>.map fun p => p.1).getD "nixpkgs"
      warnMultipleNixpkgs lockJson name
      IO.println s!"nixpkgs: input {name}, ref {ref}, revision {rev} (from {lockPath})"
      let rec go (bs : List PatchBlock) (toRemove : List PatchBlock) : IO Unit :=
        match bs with
        | [] =>
          if toRemove.isEmpty then
            IO.println "nothing to trim"
          else do
            let newLines := removeBlocks lines toRemove.reverse
            IO.FS.writeFile flakePath (String.intercalate "\n" newLines.toList ++ "\n")
            IO.println s!"trimmed {toRemove.length} patch input(s) from {flakePath}"
            IO.println "run `nix flake lock` to clean up flake.lock"
        | b :: rest => do
          let r ← patchInRev ref b.pr rev
          match r with
          | none => do
            IO.println s!"  keeping {b.name} (could not determine status)"
            go rest toRemove
          | some false => do
            IO.println s!"  keeping {b.name} (not merged into {rev})"
            go rest toRemove
          | some true => do
            IO.println s!"  removing {b.name} (merged into {rev})"
            go rest (b :: toRemove)
      go blocks []

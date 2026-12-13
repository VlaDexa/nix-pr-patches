import Lean.Data.Json
import NixPrPatches
import Trim
import Manage

open Lean

/-! # Tests for nix-pr-patches

Tests the scenarios from AGENTS.md against dummy flake.nix contents in a
temp directory:

1. a new PR gets its input block inserted into the inputs section;
2. a PR already present (checked by url) leaves flake.nix untouched.
-/

/-- Fails the current test with a message unless `cond` holds. -/
def check (cond : Bool) (msg : String) : IO Unit :=
  if cond then pure () else throw (IO.userError msg)

/-- Index of the first line satisfying `p`, if any. -/
def findLine (ls : List String) (p : String → Bool) : Option Nat :=
  let rec go : List String → Nat → Option Nat
    | [], _ => none
    | l :: rest, i => if p l then some i else go rest (i + 1)
  go ls 0

/-- Dummy flake.nix without any patches. -/
def dummyFlake : String :=
  String.intercalate "\n"
    [ "{",
      "  description = \"Test flake\";",
      "  inputs = {",
      "    nixpkgs.url = \"github:NixOS/nixpkgs/nixos-unstable\";",
      "    flake-utils.url = \"github:numtide/flake-utils\";",
      "  };",
      "  outputs = { ... }: { };",
      "}" ] ++ "\n"

/-- Dummy flake.nix that already has a patch input for PR 12345. -/
def dummyFlakeWithPatch : String :=
  String.intercalate "\n"
    [ "{",
      "  inputs = {",
      "    nixpkgs.url = \"github:NixOS/nixpkgs\";",
      "    nixpkgs-patch-12345 = {",
      "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";",
      "        flake = false;",
      "    };",
      "  };",
      "  outputs = { ... }: { };",
      "}" ] ++ "\n"

/-- Dummy flake.nix that has the patch url of PR 4242 under a different name. -/
def dummyFlakeWithOtherName : String :=
  String.intercalate "\n"
    [ "{",
      "  inputs = {",
      "    my-patch.url = \"https://github.com/NixOS/nixpkgs/pull/4242.patch\";",
      "  };",
      "  outputs = { ... }: { };",
      "}" ] ++ "\n"

/-- Runs `f` with a dummy flake.nix written to a temp directory. -/
def withDummyFlake (content : String) (f : String → IO Unit) : IO Unit :=
  IO.FS.withTempDir fun dir => do
    let path := dir.toString ++ "/flake.nix"
    IO.FS.writeFile path content
    f path

/-- Scenario 1: a new PR gets its input block inserted into the inputs section. -/
def testAddNewPatch : IO Unit := do
  withDummyFlake dummyFlake fun path => do
    addPatchFile path "12345" "12345"
    let lines ← IO.FS.lines path
    let ls := lines.toList
    check (ls.contains "    nixpkgs-patch-12345 = {") "patch block header with correct indent"
    check (ls.contains "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";")
      "patch url line"
    check (ls.contains "        flake = false;") "flake = false line"
    check (ls.countP (·.contains "nixpkgs-patch-12345") == 1) "exactly one patch block"
    let headerIdx := findLine ls (· = "    nixpkgs-patch-12345 = {")
    let blockCloseIdx := findLine ls (· = "    };")
    let sectionCloseIdx := findLine ls (· = "  };")
    let outputsIdx := findLine ls (·.contains "outputs =")
    match headerIdx, blockCloseIdx, sectionCloseIdx, outputsIdx with
    | some h, some b, some s, some o =>
      check (h < b && b < s && s < o) "block sits inside the inputs section, before outputs"
    | _, _, _, _ =>
      throw (IO.userError "expected lines not found")
    -- re-adding the same PR must be a no-op
    let before ← IO.FS.readFile path
    addPatchFile path "12345" "12345"
    let after ← IO.FS.readFile path
    check (before == after) "re-adding an existing PR leaves the file unchanged"

/-- Scenario 2: a PR already present (checked by url) is left alone. -/
def testAlreadyPresent : IO Unit := do
  withDummyFlake dummyFlakeWithPatch fun path => do
    let before ← IO.FS.readFile path
    addPatchFile path "12345" "12345"
    let after ← IO.FS.readFile path
    check (before == after) "file unchanged when the PR is already present"

/-- Scenario 2 variant: the url under an unmanaged input name (not a
`nixpkgs-patch-*` block) does not block adding the managed input. -/
def testAlreadyPresentUnderOtherName : IO Unit := do
  withDummyFlake dummyFlakeWithOtherName fun path => do
    addPatchFile path "4242" "4242"
    let ls ← IO.FS.lines path
    check (ls.contains "    nixpkgs-patch-4242 = {") "managed input added despite unmanaged url"
    check (ls.contains "    my-patch.url = \"https://github.com/NixOS/nixpkgs/pull/4242.patch\";")
      "unmanaged input untouched"

/-! # Trim tests -/

/-- JSON basics: escaping, integers, objects, arrays. -/
def testJsonValues : IO Unit := do
  match Json.parse "\"a\\nb\"" with
  | .error e => throw (IO.userError s!"string parse failed: {e}")
  | .ok j => match j.getStr? with
    | .ok s => check (s == "a\nb") "string escape parsing"
    | .error e => throw (IO.userError s!"getStr? failed: {e}")
  match Json.parse "123" with
  | .error e => throw (IO.userError s!"integer parse failed: {e}")
  | .ok j => match j.getInt? with
    | .ok n => check (n == 123) "integer parsing"
    | .error e => throw (IO.userError s!"getInt? failed: {e}")
  match Json.parse "{\"a\": [1, 2, {\"b\": \"x\"}]}" with
  | .error e => throw (IO.userError s!"object parse failed: {e}")
  | .ok j => do
    match j.getObjVal? "a" with
    | .error e => throw (IO.userError e)
    | .ok v => do
      match v.getArr? with
      | .error e => throw (IO.userError e)
      | .ok arr => do
        check (arr.size == 3) "array size"
        match arr[2]!.getObjVal? "b" with
        | .error e => throw (IO.userError e)
        | .ok v2 => match v2.getStr? with
          | .ok "x" => pure ()
          | _ => throw (IO.userError "nested lookup failed")

/-- A structure with derived `FromJson`/`ToJson` instances. -/
structure RevInfo where
  rev : String
deriving FromJson, ToJson, Repr, BEq, Inhabited

/-- `deriving FromJson, ToJson` reads and writes structure fields by name. -/
def testFromToJson : IO Unit := do
  match Json.parse "{\"rev\": \"abc\"}" with
  | .error e => throw (IO.userError s!"parse failed: {e}")
  | .ok j =>
    match (fromJson? j : Except String RevInfo) with
    | .error e => throw (IO.userError s!"fromJson? failed: {e}")
    | .ok r => check (r.rev == "abc") "fromJson? on structure"
  let j := toJson { rev := "def" : RevInfo }
  match j.getObjVal? "rev" with
  | .error e => throw (IO.userError s!"toJson field missing: {e}")
  | .ok v => match v.getStr? with
    | .ok "def" => pure ()
    | _ => throw (IO.userError "toJson roundtrip failed")

/-- A flake.nix with two patch blocks. -/
def twoPatchLines : Array String :=
  #[
    "{",
    "  inputs = {",
    "    nixpkgs.url = \"github:NixOS/nixpkgs\";",
    "    nixpkgs-patch-12345 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";",
    "        flake = false;",
    "    };",
    "    nixpkgs-patch-999 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/999.patch\";",
    "        flake = false;",
    "    };",
    "  };",
    "  outputs = { ... }: { };",
    "}"
  ]

/-- Patch blocks are found with the right PR numbers and line ranges. -/
def testFindPatchBlocks : IO Unit := do
  let blocks := findPatchBlocks twoPatchLines
  check (blocks.length == 2) "two blocks found"
  match blocks with
  | [b1, b2] =>
    check (b1.name == "nixpkgs-patch-12345" && b1.pr == 12345 && b1.start == 3 && b1.stop == 6)
      "first block range"
    check (b2.pr == 999 && b2.start == 7 && b2.stop == 10) "second block range"
  | _ => throw (IO.userError "wrong number of blocks")

/-- Removing the blocks leaves the rest of the file intact. -/
def testRemoveBlocks : IO Unit := do
  let remaining := removeBlocks twoPatchLines (findPatchBlocks twoPatchLines)
  check (!remaining.any (·.contains "nixpkgs-patch-")) "no patch blocks remain"
  check (remaining.size == 6) "8 lines removed (2 blocks x 4)"
  check (remaining.contains "    nixpkgs.url = \"github:NixOS/nixpkgs\";") "other input kept"
  check (remaining.contains "  };") "inputs section close preserved"
  check (remaining.any (·.contains "outputs =")) "outputs preserved"

/-- Removing nothing leaves the lines unchanged. -/
def testRemoveBlocksNoop : IO Unit := do
  check (removeBlocks twoPatchLines [] == twoPatchLines) "no blocks -> unchanged"

/-- A minimal flake.lock. -/
def dummyLock : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"nixpkgs\": {",
      "      \"locked\": {",
      "        \"owner\": \"nixos\",",
      "        \"repo\": \"nixpkgs\",",
      "        \"rev\": \"1306659b587dc277866c7b69eb97e5f07864d8c4\",",
      "        \"type\": \"github\"",
      "      },",
      "      \"original\": {",
      "        \"ref\": \"nixos-unstable\",",
      "        \"repo\": \"nixpkgs\",",
      "        \"type\": \"github\"",
      "      }",
      "    }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 7",
      "}" ] ++ "\n"

/-- The locked nixpkgs rev is extracted from flake.lock. -/
def testNixpkgsRev : IO Unit := do
  match Json.parse dummyLock with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j =>
    match nixpkgsRev j with
    | some rev => check (rev == "1306659b587dc277866c7b69eb97e5f07864d8c4") "rev extracted"
    | none => throw (IO.userError "rev not found")
    match nixpkgsRef j with
    | some ref => check (ref == "nixos-unstable") "ref extracted"
    | none => throw (IO.userError "ref not found")

/-- A flake.lock (format 7) where the root inputs are `pkgs` (a nixpkgs) and
`other`, and `other`'s own nixpkgs dependency is locked under the name
`nixpkgs`. Only root inputs may be picked, so the revision must come from
`pkgs`, never the transitive `nixpkgs` node. -/
def lockWithTransitiveNixpkgs : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"other\": {",
      "      \"inputs\": { \"nixpkgs\": \"nixpkgs\" },",
      "      \"locked\": { \"owner\": \"someone\", \"repo\": \"other\", \"rev\": \"beefdead\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"someone\", \"repo\": \"other\", \"type\": \"github\" }",
      "    },",
      "    \"nixpkgs\": {",
      "      \"locked\": { \"owner\": \"nixos\", \"repo\": \"nixpkgs\", \"rev\": \"transitive-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"NixOS\", \"repo\": \"nixpkgs\", \"ref\": \"nixos-24.11\", \"type\": \"github\" }",
      "    },",
      "    \"pkgs\": {",
      "      \"locked\": { \"owner\": \"nixos\", \"repo\": \"nixpkgs\", \"rev\": \"root-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"NixOS\", \"repo\": \"nixpkgs\", \"ref\": \"nixos-unstable\", \"type\": \"github\" }",
      "    },",
      "    \"root\": { \"inputs\": { \"other\": \"other\", \"pkgs\": \"pkgs\" } }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 7",
      "}" ] ++ "\n"

/-- The locked revision comes from a root input, not a transitive node that
happens to be named `nixpkgs`. -/
def testNixpkgsRevRootInputOnly : IO Unit := do
  match Json.parse lockWithTransitiveNixpkgs with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j =>
    match nixpkgsRev j with
    | some rev => check (rev == "root-rev") "rev taken from the root input, not the transitive node"
    | none => throw (IO.userError "rev not found")
    match nixpkgsRef j with
    | some ref => check (ref == "nixos-unstable") "ref taken from the root input"
    | none => throw (IO.userError "ref not found")
    match nixpkgsInputNames j with
    | ["pkgs"] => pure ()
    | ns => throw (IO.userError s!"expected only pkgs, got {ns}")

/-- A flake.lock (format 7) with two root nixpkgs inputs. -/
def lockWithTwoRootNixpkgs : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"nixpkgs\": {",
      "      \"locked\": { \"owner\": \"nixos\", \"repo\": \"nixpkgs\", \"rev\": \"stable-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"NixOS\", \"repo\": \"nixpkgs\", \"ref\": \"nixos-24.11\", \"type\": \"github\" }",
      "    },",
      "    \"nixpkgs-unstable\": {",
      "      \"locked\": { \"owner\": \"nixos\", \"repo\": \"nixpkgs\", \"rev\": \"unstable-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"NixOS\", \"repo\": \"nixpkgs\", \"ref\": \"nixos-unstable\", \"type\": \"github\" }",
      "    },",
      "    \"root\": { \"inputs\": { \"nixpkgs\": \"nixpkgs\", \"nixpkgs-unstable\": \"nixpkgs-unstable\" } }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 7",
      "}" ] ++ "\n"

/-- With two root nixpkgs inputs, the one literally named `nixpkgs` wins. -/
def testNixpkgsRevPrefersNamed : IO Unit := do
  match Json.parse lockWithTwoRootNixpkgs with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j =>
    match nixpkgsRev j with
    | some rev => check (rev == "stable-rev") "the input named nixpkgs is preferred"
    | none => throw (IO.userError "rev not found")
    check ((nixpkgsInputNames j).length == 2) "both nixpkgs inputs are recognized"

/-- A flake.lock (format 5) where root inputs are recorded as an array. -/
def lockV5 : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"nixpkgs\": {",
      "      \"locked\": { \"owner\": \"nixos\", \"repo\": \"nixpkgs\", \"rev\": \"array-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"NixOS\", \"repo\": \"nixpkgs\", \"ref\": \"nixos-unstable\", \"type\": \"github\" }",
      "    },",
      "    \"root\": { \"inputs\": [\"nixpkgs\"] }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 5",
      "}" ] ++ "\n"

/-- Array-style root inputs (lock format 5) keep working. -/
def testNixpkgsRevV5Array : IO Unit := do
  match Json.parse lockV5 with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j =>
    match nixpkgsRev j with
    | some rev => check (rev == "array-rev") "rev from array-style root inputs"
    | none => throw (IO.userError "rev not found")

/-- A flake.lock (format 7) where the root input `nixpkgs` maps to a node
with a different name. -/
def lockWithRenamedNode : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"nixpkgs_2\": {",
      "      \"locked\": { \"owner\": \"nixos\", \"repo\": \"nixpkgs\", \"rev\": \"renamed-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"NixOS\", \"repo\": \"nixpkgs\", \"ref\": \"nixos-unstable\", \"type\": \"github\" }",
      "    },",
      "    \"root\": { \"inputs\": { \"nixpkgs\": \"nixpkgs_2\" } }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 7",
      "}" ] ++ "\n"

/-- The node name recorded for an input is followed, even when it differs
from the input name. -/
def testNixpkgsRevRenamedNode : IO Unit := do
  match Json.parse lockWithRenamedNode with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j =>
    match nixpkgsRev j with
    | some rev => check (rev == "renamed-rev") "rev from the node the input maps to"
    | none => throw (IO.userError "rev not found")

/-- A flake.lock whose root input `nixpkgs` does not lock NixOS/nixpkgs (a
fork): it is not treated as the nixpkgs to check against. -/
def lockWithFork : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"nixpkgs\": {",
      "      \"locked\": { \"owner\": \"someone\", \"repo\": \"nixpkgs\", \"rev\": \"fork-rev\", \"type\": \"github\" },",
      "      \"original\": { \"owner\": \"someone\", \"repo\": \"nixpkgs\", \"type\": \"github\" }",
      "    },",
      "    \"root\": { \"inputs\": { \"nixpkgs\": \"nixpkgs\" } }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 7",
      "}" ] ++ "\n"

/-- A fork is not a NixOS/nixpkgs input. -/
def testNixpkgsRevRejectsFork : IO Unit := do
  match Json.parse lockWithFork with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j => check (nixpkgsRev j == none) "a fork is not picked as the nixpkgs input"

/-- Pulls responses are classified into merged/open. -/
def testMergedInfo : IO Unit := do
  let merged := "{ \"merged_at\": \"2024-05-01T10:00:00Z\", \"merge_commit_sha\": \"abc123\", \"state\": \"closed\" }"
  let openPr := "{ \"merged_at\": null, \"merge_commit_sha\": null, \"state\": \"open\" }"
  match Json.parse merged, Json.parse openPr with
  | .ok jm, .ok jo =>
    check (mergedInfoOf jm == some (true, some "abc123")) "merged info"
    check (mergedInfoOf jo == some (false, none)) "open info"
  | _, _ => throw (IO.userError "pulls json parse failed")

/-- Compare statuses map to trim decisions. -/
def testCompareStatusTrimmed : IO Unit := do
  check (compareStatusTrimmed "ahead" == some true) "ahead -> trim"
  check (compareStatusTrimmed "identical" == some true) "identical -> trim"
  check (compareStatusTrimmed "behind" == some false) "behind -> keep"
  check (compareStatusTrimmed "diverged" == some false) "diverged -> keep"
  check (compareStatusTrimmed "unknown" == none) "unknown -> none"

/-- The add command adds nothing when the PR is reported as merged. -/
def testAddSkipsWhenMerged : IO Unit := do
  withDummyFlake dummyFlake fun path => do
    addPatchCommandWith (fun _ => pure (some true)) path "12345" "12345"
    let after ← IO.FS.readFile path
    check (after == dummyFlake) "nothing added when the PR is already merged"

/-- The add command adds the input when the PR is not merged. -/
def testAddWhenNotMerged : IO Unit := do
  withDummyFlake dummyFlake fun path => do
    addPatchCommandWith (fun _ => pure (some false)) path "12345" "12345"
    let ls ← IO.FS.lines path
    check (ls.any (·.contains "nixpkgs-patch-12345 = {")) "patch added when the PR is not merged"

/-- Undetermined merge status falls through to adding. -/
def testAddWhenUnknown : IO Unit := do
  withDummyFlake dummyFlake fun path => do
    addPatchCommandWith (fun _ => pure none) path "12345" "12345"
    let ls ← IO.FS.lines path
    check (ls.any (·.contains "nixpkgs-patch-12345 = {")) "patch added when status is undetermined"

/-- Without a flake.lock the merged check is skipped and the patch is added. -/
def testAddWithoutLock : IO Unit := do
  IO.FS.withTempDir fun dir => do
    let path := dir.toString ++ "/flake.nix"
    IO.FS.writeFile path dummyFlake
    addPatchCommand path (dir.toString ++ "/flake.lock") "12345" "12345"
    let ls ← IO.FS.lines path
    check (ls.any (·.contains "nixpkgs-patch-12345 = {")) "patch added without a flake.lock"

/-- A custom-named patch input is added with the given name but the PR's url. -/
def testAddWithCustomName : IO Unit := do
  withDummyFlake dummyFlake fun path => do
    addPatchFile path "bump-libfoo" "12345"
    let ls ← IO.FS.lines path
    check (ls.contains "    nixpkgs-patch-bump-libfoo = {") "custom-named block header"
    check (ls.contains "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";")
      "url still points at the PR"
    check (!ls.any (·.contains "nixpkgs-patch-12345")) "no default-named block"

/-- A flake.nix with a custom-named patch input. -/
def namedPatchLines : Array String :=
  #[
    "{",
    "  inputs = {",
    "    nixpkgs.url = \"github:NixOS/nixpkgs\";",
    "    nixpkgs-patch-bump-libfoo = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/777.patch\";",
    "        flake = false;",
    "    };",
    "  };",
    "  outputs = { ... }: { };",
    "}"
  ]

/-- Trim finds the PR number of custom-named inputs from their patch url. -/
def testFindPatchBlocksNamed : IO Unit := do
  let blocks := findPatchBlocks namedPatchLines
  match blocks with
  | [b] =>
    check (b.name == "nixpkgs-patch-bump-libfoo") "custom name kept"
    check (b.pr == 777) "PR taken from the url, not the name"
    check (b.start == 3 && b.stop == 6) "block range"
  | _ => throw (IO.userError "expected exactly one block")

/-- A flake.nix with an unmanaged patch input (name does not start with
`nixpkgs-patch`) plus a managed one. -/
def mixedPatchLines : Array String :=
  #[
    "{",
    "  inputs = {",
    "    bcachefs-nixpkgs-patch-429126 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/429126.patch\";",
    "        flake = false;",
    "    };",
    "    nixpkgs-patch-12345 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";",
    "        flake = false;",
    "    };",
    "  };",
    "  outputs = { ... }: { };",
    "}"
  ]

/-- A flake.nix with only an unmanaged patch input. -/
def unmanagedPatchLines : Array String :=
  #[
    "{",
    "  inputs = {",
    "    nixpkgs.url = \"github:NixOS/nixpkgs\";",
    "    bcachefs-nixpkgs-patch-429126 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/429126.patch\";",
    "        flake = false;",
    "    };",
    "  };",
    "  outputs = { ... }: { };",
    "}"
  ]

/-- Only inputs whose name starts with `nixpkgs-patch` are managed. -/
def testFindPatchBlocksSkipsUnmanaged : IO Unit := do
  let blocks := findPatchBlocks mixedPatchLines
  match blocks with
  | [b] => check (b.pr == 12345) "only the managed block is found"
  | _ => throw (IO.userError "expected exactly the managed block")

/-- An unmanaged input with the same patch url does not block adding the
managed input. -/
def testAddIgnoresUnmanaged : IO Unit := do
  withDummyFlake (String.intercalate "\n" unmanagedPatchLines.toList ++ "\n") fun path => do
    addPatchFile path "429126" "429126"
    let ls ← IO.FS.lines path
    check (ls.contains "    nixpkgs-patch-429126 = {") "managed input added"
    check (ls.contains "    bcachefs-nixpkgs-patch-429126 = {") "unmanaged input untouched"

/-- Removing the managed blocks leaves unmanaged inputs alone. -/
def testTrimSkipsUnmanaged : IO Unit := do
  let trimmed := removeBlocks mixedPatchLines (findPatchBlocks mixedPatchLines)
  check (trimmed.contains "    bcachefs-nixpkgs-patch-429126 = {") "unmanaged input kept"
  check (!trimmed.contains "    nixpkgs-patch-12345 = {") "managed input removed"

/-- The nixpkgs-patcher reference is found in all its written forms. -/
def testHasNixpkgsPatcher : IO Unit := do
  check (hasNixpkgsPatcher #["    nixpkgs-patcher.url = \"github:gepbird/nixpkgs-patcher\";"])
    "shorthand github scheme"
  check (hasNixpkgsPatcher #["    nixpkgs-patcher.url = \"https://github.com/gepbird/nixpkgs-patcher\";"])
    "https scheme"
  check (hasNixpkgsPatcher #["    nixpkgs-patcher.url = \"github:gepbird/nixpkgs-patcher/abc123def\";"])
    "pinned rev"
  check (hasNixpkgsPatcher #["    nixpkgs-patcher.url = \"github:gepbird/nixpkgs-patcher?ref=main\";"])
    "pinned ref"
  check (hasNixpkgsPatcher
    #[ "    nixpkgs-patcher = {",
       "      url = \"github:gepbird/nixpkgs-patcher\";",
       "      inputs.nixpkgs.follows = \"nixpkgs\";",
       "    };" ])
    "multiline block"
  check (hasNixpkgsPatcher #["    patcher.url = \"github:Gepbird/nixpkgs-patcher\";"])
    "renamed input, different case"
  check (!hasNixpkgsPatcher #[ "    nixpkgs.url = \"github:nixos/nixpkgs/nixos-unstable\";" ])
    "absent"

/-- A missing nixpkgs-patcher only warns; the patch is still added. -/
def testAddStillAddsWithoutPatcher : IO Unit := do
  withDummyFlake dummyFlake fun path => do
    addPatchCommandWith (fun _ => pure none) path "12345" "12345"
    let ls ← IO.FS.lines path
    check (ls.contains "    nixpkgs-patch-12345 = {") "patch added despite missing patcher"

/-- A flake.lock (as written by nix) with nixos channel tarball inputs. -/
def lockWithChannels : String :=
  String.intercalate "\n"
    [ "{",
      "  \"nodes\": {",
      "    \"nixpkgs\": {",
      "      \"locked\": { \"lastModified\": 1795761588, \"rev\": \"78cc855faf4382e44b781c23bf9f456b924ef0e2\", \"type\": \"tarball\",",
      "        \"url\": \"https://releases.nixos.org/nixos/unstable/nixos-27.05pre1131287.78cc855faf43/nixexprs.tar.zst\" },",
      "      \"original\": { \"type\": \"tarball\", \"url\": \"https://channels.nixos.org/nixos-unstable/nixexprs.tar.zst\" }",
      "    },",
      "    \"stable\": {",
      "      \"locked\": { \"type\": \"tarball\",",
      "        \"url\": \"https://releases.nixos.org/nixos/25.11/nixos-25.11.12484.b6018f87da91/nixexprs.tar.xz\" },",
      "      \"original\": { \"type\": \"tarball\", \"url\": \"https://channels.nixos.org/nixos-25.11/nixexprs.tar.xz\" }",
      "    },",
      "    \"root\": { \"inputs\": { \"nixpkgs\": \"nixpkgs\", \"stable\": \"stable\" } }",
      "  },",
      "  \"root\": \"root\",",
      "  \"version\": 7",
      "}" ] ++ "\n"

/-- Channel tarball inputs are recognized as nixpkgs, whatever the archive
extension; the branch is the channel name and the rev comes from
`locked.rev`, or from the release url when the lock has none. -/
def testNixpkgsChannel : IO Unit := do
  check (channelOfUrl "https://channels.nixos.org/nixos-unstable/nixexprs.tar.zst" == some "nixos-unstable")
    "channel from .tar.zst url"
  check (channelOfUrl "https://channels.nixos.org/nixos-25.11/nixexprs.tar.xz" == some "nixos-25.11")
    "channel from .tar.xz url"
  check (channelOfUrl "https://nixos.org/channels/nixpkgs-unstable/nixexprs.tar.gz" == some "nixpkgs-unstable")
    "channel from nixos.org/channels url"
  check (channelOfUrl "https://example.org/nixos-unstable/nixexprs.tar.xz" == none) "other hosts rejected"
  check (revOfReleaseUrl
      "https://releases.nixos.org/nixpkgs/nixpkgs-26.11pre1128667.332be32d7d0c/nixexprs.tar.xz?narHash=x"
      == some "332be32d7d0c") "short rev from release url"
  match Json.parse lockWithChannels with
  | .error e => throw (IO.userError s!"lock parse failed: {e}")
  | .ok j =>
    check ((nixpkgsInputNames j).length == 2) "both channel inputs are nixpkgs"
    check (nixpkgsRev j == some "78cc855faf4382e44b781c23bf9f456b924ef0e2") "rev from locked.rev"
    check (nixpkgsRef j == some "nixos-unstable") "ref from channel url"
    -- without the `nixpkgs` input, `stable` (no locked.rev) is used
    let stableOnly := lockWithChannels.replace "\"nixpkgs\": \"nixpkgs\", " ""
    match Json.parse stableOnly with
    | .error e => throw (IO.userError s!"lock parse failed: {e}")
    | .ok j2 =>
      check (nixpkgsRev j2 == some "b6018f87da91") "rev from release url"
      check (nixpkgsRef j2 == some "nixos-25.11") "stable channel ref"

/-- A tool is on `PATH` when it is there, and not otherwise. -/
def testIsOnPath : IO Unit := do
  check (← isOnPath "sh") "sh found on PATH"
  check (!(← isOnPath "nix-pr-patches-no-such-tool")) "missing tool not found on PATH"


/-- A flake.nix with several managed inputs written in different forms, plus
an unmanaged one. -/
def listLines : Array String :=
  #[
    "{",
    "  inputs = {",
    "    nixpkgs-patch-20000 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/20000.patch\";",
    "        flake = false;",
    "    };",
    "    bcachefs-nixpkgs-patch-429126.url = \"https://github.com/NixOS/nixpkgs/pull/429126.patch\";",
    "    nixpkgs-patch-12345 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";",
    "        flake = false;",
    "    };",
    "    nixpkgs-patch-fix-foo.url = \"https://github.com/NixOS/nixpkgs/commit/abc.diff\";",
    "  };",
    "  outputs = { ... }: { };",
    "}"
  ]

/-- `list` finds every managed input (also ones without a PR), in
application (name) order, with name, PR and url. -/
def testListPatches : IO Unit := do
  let inputs := inApplicationOrder (findManagedInputs listLines)
  check (inputs.map (·.name) ==
      ["nixpkgs-patch-12345", "nixpkgs-patch-20000", "nixpkgs-patch-fix-foo"])
    s!"list order: {inputs.map (·.name)}"
  check (inputs.map (·.pr) == [some 12345, some 20000, none]) "list PRs"
  check (inputs.getLast?.bind (·.url) == some "https://github.com/NixOS/nixpkgs/commit/abc.diff")
    "url of a single-line input"
  check (formatList inputs == [
      "nixpkgs-patch-12345    #12345  https://github.com/NixOS/nixpkgs/pull/12345.patch",
      "nixpkgs-patch-20000    #20000  https://github.com/NixOS/nixpkgs/pull/20000.patch",
      "nixpkgs-patch-fix-foo  -       https://github.com/NixOS/nixpkgs/commit/abc.diff"])
    s!"list format: {formatList inputs}"

/-- `--pre` targets resolve by PR number or by (short or full) input name. -/
def testResolveTarget : IO Unit := do
  let inputs := findManagedInputs listLines
  let nameOf (t : String) := match resolveTarget inputs t with
    | .ok i => some i.name
    | .error _ => none
  check (nameOf "12345" == some "nixpkgs-patch-12345") "by PR"
  check (nameOf "fix-foo" == some "nixpkgs-patch-fix-foo") "by short name"
  check (nameOf "nixpkgs-patch-20000" == some "nixpkgs-patch-20000") "by full name"
  check (nameOf "429126" == none) "unmanaged inputs are not targets"
  check (nameOf "1" == none) "missing target"

/-- Runs `applyPatchPre` and returns the new lines, failing otherwise. -/
def preLines (name pr target : String) (lines : Array String) :
    IO (Array String × String × Option (String × String)) :=
  match applyPatchPre name pr target lines with
  | .added ls n r => pure (ls, n, r)
  | .present _ => throw (IO.userError "unexpected: present")
  | .error e => throw (IO.userError s!"unexpected error: {e}")

/-- `--pre` with a name that sorts after the target nests the new input
under the target and renames the target, so the new one is applied first
and both keep their place relative to the other patches. -/
def testPreNests : IO Unit := do
  let (ls, n, r) ← preLines "99999" "99999" "12345" listLines
  check (n == "nixpkgs-patch-12345-0-99999") s!"new name: {n}"
  check (r == some ("nixpkgs-patch-12345", "nixpkgs-patch-12345-1")) "target renamed"
  let i := findLine ls.toList (· == "    nixpkgs-patch-12345-0-99999 = {")
  let j := findLine ls.toList (· == "    nixpkgs-patch-12345-1 = {")
  check (i.isSome && j == i.map (· + 4)) "new block right above the renamed target"
  check (ls.contains "        url = \"https://github.com/NixOS/nixpkgs/pull/99999.patch\";")
    "new block url"
  let order := (inApplicationOrder (findManagedInputs ls)).map (·.name)
  check (order == ["nixpkgs-patch-12345-0-99999", "nixpkgs-patch-12345-1",
      "nixpkgs-patch-20000", "nixpkgs-patch-fix-foo"]) s!"application order: {order}"
  -- a second --pre on the same PR nests again and still lands right before it
  let (ls2, n2, _) ← preLines "88888" "88888" "12345" ls
  check (n2 == "nixpkgs-patch-12345-1-0-88888") s!"second new name: {n2}"
  let order2 := (inApplicationOrder (findManagedInputs ls2)).map (·.name)
  check (order2.take 3 == ["nixpkgs-patch-12345-0-99999", "nixpkgs-patch-12345-1-0-88888",
      "nixpkgs-patch-12345-1-1"]) s!"second application order: {order2}"

/-- `--pre` with a name that already sorts before the target renames nothing. -/
def testPreNoRename : IO Unit := do
  let (ls, n, r) ← preLines "100" "100" "20000" listLines
  check (n == "nixpkgs-patch-100" && r == none) "plain name kept, target untouched"
  let i := findLine ls.toList (· == "    nixpkgs-patch-100 = {")
  let j := findLine ls.toList (· == "    nixpkgs-patch-20000 = {")
  check (i.isSome && j == i.map (· + 4)) "new block right above the target"

/-- `--pre` refuses a missing target and does nothing for a present PR. -/
def testPreErrors : IO Unit := do
  match applyPatchPre "1" "1" "424242" listLines with
  | .error _ => pure ()
  | _ => throw (IO.userError "missing target must be an error")
  match applyPatchPre "20000" "20000" "12345" listLines with
  | .present _ => pure ()
  | _ => throw (IO.userError "present PR must be left alone")

/-- `containsIdent` matches whole identifiers only. -/
def testContainsIdent : IO Unit := do
  check (containsIdent "inputs.nixpkgs-patch-1 x" "nixpkgs-patch-1") "whole word"
  check (!containsIdent "nixpkgs-patch-12 = {" "nixpkgs-patch-1") "prefix of a longer name"
  check (!containsIdent "nixpkgs-patch-1-1 = {" "nixpkgs-patch-1") "dashed continuation"

/-- The add command with `pre` writes the file through `addPatchPreFile`. -/
def testAddCommandPre : IO Unit := do
  withDummyFlake dummyFlakeWithPatch fun path => do
    addPatchCommandWith (fun _ => pure (some false)) path "99999" "99999" (some "12345")
    let ls ← IO.FS.lines path
    check (ls.contains "    nixpkgs-patch-12345-0-99999 = {") "new nested input"
    check (ls.contains "    nixpkgs-patch-12345-1 = {") "renamed target"

/-- Runs `applyPatchOrdered` and returns the new lines, failing otherwise. -/
def orderedLines (name pr : String) (post pre : Option String) (lines : Array String) :
    IO (Array String × String × Option (String × String)) :=
  match applyPatchOrdered name pr post pre lines with
  | .added ls n r => pure (ls, n, r)
  | .present _ => throw (IO.userError "unexpected: present")
  | .error e => throw (IO.userError s!"unexpected error: {e}")

/-- `--post` with a name that already sorts after the target keeps it and
puts the block right below the target. -/
def testPostPlain : IO Unit := do
  let (ls, n, r) ← orderedLines "99999" "99999" (some "12345") none listLines
  check (n == "nixpkgs-patch-99999" && r == none) s!"plain name kept: {n}"
  let i := findLine ls.toList (· == "    nixpkgs-patch-12345 = {")
  let j := findLine ls.toList (· == "    nixpkgs-patch-99999 = {")
  check (i.isSome && j == i.map (· + 4)) "new block right below the target"

/-- `--post` with a name that sorts before the target nests it after the
target without renaming anything. -/
def testPostNests : IO Unit := do
  let (ls, n, r) ← orderedLines "100" "100" (some "20000") none listLines
  check (n == "nixpkgs-patch-20000-1-100" && r == none) s!"nested name: {n}"
  let order := (inApplicationOrder (findManagedInputs ls)).map (·.name)
  check (order == ["nixpkgs-patch-12345", "nixpkgs-patch-20000", "nixpkgs-patch-20000-1-100",
      "nixpkgs-patch-fix-foo"]) s!"application order: {order}"

/-- `--post A --pre B` puts the new input between A and B: plain if it
fits, after A if that fits, else under B with B renamed. -/
def testPostAndPre : IO Unit := do
  let (_, n1, r1) ← orderedLines "15000" "15000" (some "12345") (some "20000") listLines
  check (n1 == "nixpkgs-patch-15000" && r1 == none) s!"plain fits between: {n1}"
  let (ls2, n2, r2) ← orderedLines "99999" "99999" (some "12345") (some "20000") listLines
  check (n2 == "nixpkgs-patch-12345-1-99999" && r2 == none) s!"after the post target: {n2}"
  let j := findLine ls2.toList (· == "    nixpkgs-patch-20000 = {")
  let i := findLine ls2.toList (· == "    nixpkgs-patch-12345-1-99999 = {")
  check (i.isSome && j == i.map (· + 4)) "block right above the pre target"
  -- after the post target fits too when the pre target is a nested sibling
  let (ls3, _, _) ← preLines "99999" "99999" "12345" listLines
  let (_, n3, r3) ← orderedLines "77777" "77777"
    (some "nixpkgs-patch-12345-0-99999") (some "nixpkgs-patch-12345-1") ls3
  check (n3 == "nixpkgs-patch-12345-0-99999-1-77777" && r3 == none) s!"between siblings: {n3}"
  -- B starts with A's name, so nothing after A sorts before B without renaming B
  let nested : Array String := #[
    "  inputs = {",
    "    nixpkgs-patch-5 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/5.patch\";",
    "    };",
    "    nixpkgs-patch-5-1 = {",
    "        url = \"https://github.com/NixOS/nixpkgs/pull/6.patch\";",
    "    };",
    "  };"]
  let (ls4, n4, r4) ← orderedLines "77777" "77777" (some "5") (some "6") nested
  check (n4 == "nixpkgs-patch-5-1-0-77777") s!"under the pre target: {n4}"
  check (r4 == some ("nixpkgs-patch-5-1", "nixpkgs-patch-5-1-1")) "pre target renamed"
  let order := (inApplicationOrder (findManagedInputs ls4)).map (·.name)
  check (order == ["nixpkgs-patch-5", "nixpkgs-patch-5-1-0-77777", "nixpkgs-patch-5-1-1"])
    s!"application order: {order}"

/-- `--post A --pre B` with B applied before A is an error. -/
def testPostAfterPreErrors : IO Unit := do
  match applyPatchOrdered "1" "1" (some "20000") (some "12345") listLines with
  | .error _ => pure ()
  | _ => throw (IO.userError "post target after pre target must be an error")
def main : IO Unit := do
  testAddNewPatch
  testAlreadyPresent
  testAlreadyPresentUnderOtherName
  testJsonValues
  testFromToJson
  testFindPatchBlocks
  testRemoveBlocks
  testRemoveBlocksNoop
  testNixpkgsRev
  testNixpkgsRevRootInputOnly
  testNixpkgsRevPrefersNamed
  testNixpkgsRevV5Array
  testNixpkgsRevRenamedNode
  testNixpkgsRevRejectsFork
  testNixpkgsChannel
  testMergedInfo
  testCompareStatusTrimmed
  testAddSkipsWhenMerged
  testAddWhenNotMerged
  testAddWhenUnknown
  testAddWithoutLock
  testAddWithCustomName
  testFindPatchBlocksNamed
  testFindPatchBlocksSkipsUnmanaged
  testAddIgnoresUnmanaged
  testTrimSkipsUnmanaged
  testHasNixpkgsPatcher
  testAddStillAddsWithoutPatcher
  testIsOnPath
  testListPatches
  testResolveTarget
  testPreNests
  testPreNoRename
  testPreErrors
  testContainsIdent
  testAddCommandPre
  testPostPlain
  testPostNests
  testPostAndPre
  testPostAfterPreErrors
  IO.println "all tests passed"

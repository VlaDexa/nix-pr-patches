//! End-to-end tests: the real binary, run in a temp dir holding a flake,
//! against a mock GitHub API.

use std::fs;
use std::process::Output;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_nix-pr-patches");

const FLAKE: &str = r#"{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgs-patcher.url = "github:gepbird/nixpkgs-patcher";
    bcachefs-nixpkgs-patch-429126 = {
      url = "https://github.com/NixOS/nixpkgs/pull/429126.patch";
      flake = false;
    };
    nixpkgs-patch-12345 = {
      url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
      flake = false;
    };
    nixpkgs-patch-20000 = {
      url = "https://github.com/NixOS/nixpkgs/pull/20000.patch";
      flake = false;
    };
  };
  outputs = { nixpkgs-patch-12345, ... }: { };
}
"#;

const LOCK: &str = r#"{
  "nodes": {
    "nixpkgs": {
      "locked": { "type": "github", "owner": "NixOS", "repo": "nixpkgs", "rev": "lockedrev" },
      "original": { "type": "github", "owner": "NixOS", "repo": "nixpkgs", "ref": "nixos-unstable" }
    },
    "root": { "inputs": { "nixpkgs": "nixpkgs" } }
  },
  "root": "root",
  "version": 7
}"#;

/// A temp dir with a flake (and optionally a lock), plus the mock api.
struct Env {
    dir: tempfile::TempDir,
    api: Option<String>,
}

impl Env {
    fn new(flake: &str, lock: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("flake.nix"), flake).unwrap();
        if let Some(lock) = lock {
            fs::write(dir.path().join("flake.lock"), lock).unwrap();
        }
        Self { dir, api: None }
    }

    fn with_api(mut self, server: &MockServer) -> Self {
        self.api = Some(format!("{}/repos/NixOS/nixpkgs", server.uri()));
        self
    }

    fn flake(&self) -> String {
        fs::read_to_string(self.dir.path().join("flake.nix")).unwrap()
    }

    fn run_with(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let d = self.dir.path();
        let mut cmd = std::process::Command::new(BIN);
        cmd.current_dir(d)
            .args(args)
            .env_remove("GITHUB_TOKEN")
            .env_remove("COMPLETE")
            // overrides nix.conf: no test sends the developer's own token
            .env("NIX_CONFIG", "access-tokens =")
            // nothing listens on port 9: no test ever reaches github
            .env(
                "NIX_PR_PATCHES_GITHUB_API",
                self.api
                    .as_deref()
                    .unwrap_or("http://127.0.0.1:9/repos/NixOS/nixpkgs"),
            )
            .env("NIX_PR_PATCHES_NIXPKGS_URL", d.join("no-remote"))
            .env("NIX_PR_PATCHES_NIXPKGS_REPO", d.join("cache"));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[track_caller]
fn assert_ok(o: &Output) {
    assert!(
        o.status.success(),
        "failed: {o:?}\nstdout: {}\nstderr: {}",
        stdout(o),
        stderr(o)
    );
}

async fn mock_json(server: &MockServer, p: &str, status: u16, body: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/repos/NixOS/nixpkgs/{p}")))
        .respond_with(
            ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json"),
        )
        .mount(server)
        .await;
}

const MERGED: &str = r#"{"merged_at":"2026-01-01T00:00:00Z","merge_commit_sha":"m"}"#;
const OPEN: &str = r#"{"merged_at":null,"merge_commit_sha":null}"#;

// ---- add -------------------------------------------------------------------

#[test]
fn add_appends_input_and_is_idempotent() {
    let env = Env::new(FLAKE, None);
    let o = env.run(&["30000"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("added nixpkgs-patch-30000"));
    assert!(stderr(&o).contains("no flake.lock, skipping merged check"));
    let flake = env.flake();
    assert!(flake.contains(
        "    nixpkgs-patch-30000 = {\n        url = \"https://github.com/NixOS/nixpkgs/pull/30000.patch\";\n        flake = false;\n    };\n  };"
    ));
    let o = env.run(&["30000"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("already in flake.nix"));
    assert_eq!(env.flake(), flake, "unchanged the second time");
}

#[test]
fn add_with_name() {
    let env = Env::new(FLAKE, None);
    assert_ok(&env.run(&["30000", "bump-libfoo"]));
    let flake = env.flake();
    assert!(flake.contains("nixpkgs-patch-bump-libfoo = {"));
    assert!(flake.contains("pull/30000.patch"));
}

#[test]
fn add_ignores_unmanaged_inputs() {
    let env = Env::new(FLAKE, None);
    assert_ok(&env.run(&["429126"]));
    assert!(
        env.flake()
            .contains("nixpkgs-patch-429126 = {\n        url")
    );
}

#[test]
fn add_warns_without_nixpkgs_patcher() {
    let env = Env::new(
        &FLAKE.replace("gepbird/nixpkgs-patcher", "someone/else"),
        None,
    );
    let o = env.run(&["30000"]);
    assert_ok(&o);
    assert!(stderr(&o).contains("does not reference gepbird/nixpkgs-patcher"));
    assert!(env.flake().contains("nixpkgs-patch-30000"));
}

#[tokio::test]
async fn add_skips_merged_prs() {
    let server = MockServer::start().await;
    mock_json(&server, "pulls/30000", 200, MERGED).await;
    mock_json(
        &server,
        "compare/m...lockedrev",
        200,
        r#"{"status":"ahead"}"#,
    )
    .await;
    mock_json(&server, "pulls/30001", 200, OPEN).await;
    let env = Env::new(FLAKE, Some(LOCK)).with_api(&server);
    let o = env.run(&["30000"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("already merged into the locked nixpkgs"));
    assert_eq!(env.flake(), FLAKE);
    assert_ok(&env.run(&["30001"]));
    assert!(env.flake().contains("nixpkgs-patch-30001"));
}

#[test]
fn add_adds_when_merged_status_is_unknown() {
    // the api is unreachable and the git fallback is never reached
    let env = Env::new(FLAKE, Some(LOCK));
    let o = env.run(&["30000"]);
    assert_ok(&o);
    assert!(env.flake().contains("nixpkgs-patch-30000"));
}

#[test]
fn add_pre_renames_target() {
    let env = Env::new(FLAKE, None);
    let o = env.run(&["99999", "--pre", "12345"]);
    assert_ok(&o);
    assert!(stdout(&o).contains(
        "added nixpkgs-patch-12345-0-99999 to flake.nix, renamed nixpkgs-patch-12345 to nixpkgs-patch-12345-1"
    ));
    assert!(
        stderr(&o).contains("still mentions nixpkgs-patch-12345"),
        "outputs uses it"
    );
    let flake = env.flake();
    let new = flake.find("nixpkgs-patch-12345-0-99999 = {").unwrap();
    let target = flake.find("nixpkgs-patch-12345-1 = {").unwrap();
    assert!(new < target);
}

#[test]
fn add_post_and_both() {
    let env = Env::new(FLAKE, None);
    assert_ok(&env.run(&["100", "--post", "20000"]));
    assert!(env.flake().contains("nixpkgs-patch-20000-1-100 = {"));
    let o = env.run(&["15000", "--post", "nixpkgs-patch-12345", "--pre", "20000"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("added nixpkgs-patch-15000"));
    let list = stdout(&env.run(&["list"]));
    let names: Vec<_> = list
        .lines()
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "nixpkgs-patch-12345",
            "nixpkgs-patch-15000",
            "nixpkgs-patch-20000",
            "nixpkgs-patch-20000-1-100"
        ]
    );
}

#[test]
fn add_bad_targets_fail_without_changes() {
    let env = Env::new(FLAKE, Some(LOCK));
    for args in [
        &["1", "--pre", "424242"][..],
        &["1", "--post", "20000", "--pre", "12345"],
        &["1", "--pre", "429126"],
    ] {
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&o).starts_with("error: "),
            "{args:?}: {}",
            stderr(&o)
        );
        assert!(
            !stdout(&o).contains("checking PR"),
            "checked before the api"
        );
    }
    assert_eq!(env.flake(), FLAKE);
}

#[test]
fn add_rejects_a_taken_name() {
    let env = Env::new(FLAKE, None);
    let o = env.run(&["30000", "12345"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("an input named nixpkgs-patch-12345 already exists in flake.nix"));
    assert_eq!(env.flake(), FLAKE);
}

#[test]
fn add_rejects_bad_arguments() {
    let env = Env::new(FLAKE, None);
    for args in [
        &[][..],
        &["abc"],
        &["1", "bad name"],
        &["1", "--pre"],
        &["1", "--pre", "a", "--pre", "b"],
    ] {
        assert_eq!(env.run(args).status.code(), Some(2), "{args:?}");
    }
    assert_eq!(env.flake(), FLAKE);
}

#[test]
fn missing_flake_is_an_error() {
    let env = Env::new(FLAKE, None);
    fs::remove_file(env.dir.path().join("flake.nix")).unwrap();
    for args in [&["1"][..], &["list"], &["trim"]] {
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(stderr(&o).contains("could not read flake.nix"));
    }
}

// ---- list ------------------------------------------------------------------

#[test]
fn list_prints_inputs_in_application_order() {
    let env = Env::new(
        &FLAKE.replace(
            "  };\n  outputs",
            "    nixpkgs-patch-a.url = \"https://example.com/a.diff\";\n  };\n  outputs",
        ),
        None,
    );
    let o = env.run(&["list"]);
    assert_ok(&o);
    assert_eq!(
        stdout(&o),
        "nixpkgs-patch-12345  #12345  https://github.com/NixOS/nixpkgs/pull/12345.patch\n\
         nixpkgs-patch-20000  #20000  https://github.com/NixOS/nixpkgs/pull/20000.patch\n\
         nixpkgs-patch-a      -       https://example.com/a.diff\n"
    );
}

#[test]
fn list_without_inputs() {
    let env = Env::new("{\n  inputs = {\n  };\n}\n", None);
    let o = env.run(&["list"]);
    assert_ok(&o);
    assert_eq!(stdout(&o), "no nixpkgs-patch inputs in flake.nix\n");
}

// ---- trim ------------------------------------------------------------------

#[tokio::test]
async fn trim_removes_merged_and_keeps_the_rest() {
    let server = MockServer::start().await;
    mock_json(&server, "pulls/12345", 200, MERGED).await;
    mock_json(
        &server,
        "compare/m...lockedrev",
        200,
        r#"{"status":"identical"}"#,
    )
    .await;
    mock_json(&server, "pulls/20000", 200, OPEN).await;
    // 30000: the api fails, so its status is unknown
    let flake = FLAKE.replace(
        "  };\n  outputs",
        "    nixpkgs-patch-30000.url = \"https://github.com/NixOS/nixpkgs/pull/30000.patch\";\n  };\n  outputs",
    );
    let env = Env::new(&flake, Some(LOCK)).with_api(&server);
    let o = env.run(&["trim"]);
    assert_ok(&o);
    let out = stdout(&o);
    assert!(out.contains("nixpkgs: input nixpkgs, ref nixos-unstable, revision lockedrev"));
    assert!(out.contains("  removing nixpkgs-patch-12345 (merged into lockedrev)"));
    assert!(out.contains("  keeping nixpkgs-patch-20000 (not merged into lockedrev)"));
    assert!(out.contains("  keeping nixpkgs-patch-30000 (could not determine status)"));
    assert!(out.contains("trimmed 1 patch input(s)"));
    let after = env.flake();
    assert!(!after.contains("nixpkgs-patch-12345 = {"));
    assert!(after.contains("nixpkgs-patch-20000 = {"));
    assert!(after.contains("nixpkgs-patch-30000.url"));
    assert!(
        after.contains("bcachefs-nixpkgs-patch-429126 = {"),
        "unmanaged inputs stay"
    );
}

/// Whether `trim`, run with `envs`, sends the token `tok`.
async fn trim_sends_tok(envs: &[(&str, &str)]) -> bool {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/NixOS/nixpkgs/pulls/12345"))
        .and(wiremock::matchers::header("authorization", "Bearer tok"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(OPEN, "application/json"))
        .mount(&server)
        .await;
    let env = Env::new(FLAKE, Some(LOCK)).with_api(&server);
    let o = env.run_with(&["trim"], envs);
    assert_ok(&o);
    stdout(&o).contains("keeping nixpkgs-patch-12345 (not merged")
}

#[tokio::test]
async fn trim_uses_github_token() {
    assert!(!trim_sends_tok(&[]).await);
    assert!(
        trim_sends_tok(&[
            ("GITHUB_TOKEN", "tok"),
            ("NIX_CONFIG", "access-tokens = github.com=other"),
        ])
        .await
    );
}

#[tokio::test]
async fn trim_uses_nix_access_token() {
    if !nix_pr_patches::merged::is_on_path("nix") {
        eprintln!("nix not on PATH, skipping");
        return;
    }
    assert!(trim_sends_tok(&[("NIX_CONFIG", "access-tokens = github.com=tok")]).await);
}

#[test]
fn trim_git_fallback() {
    if !nix_pr_patches::merged::is_on_path("git") {
        eprintln!("git not on PATH, skipping");
        return;
    }
    let env = Env::new(FLAKE, None);
    let remote = env.dir.path().join("nixpkgs");
    fs::create_dir_all(&remote).unwrap();
    let git = |args: &[&str]| {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(o.status.success());
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "nixos-unstable"]);
    git(&["commit", "-q", "--allow-empty", "-m", "merge"]);
    let merge = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "later"]);
    let later = git(&["rev-parse", "HEAD"]);
    fs::write(
        env.dir.path().join("flake.lock"),
        LOCK.replace("lockedrev", &later),
    )
    .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        let pulls =
            format!(r#"{{"merged_at":"2026-01-01T00:00:00Z","merge_commit_sha":"{merge}"}}"#);
        mock_json(&server, "pulls/12345", 200, &pulls).await;
        mock_json(&server, "pulls/20000", 200, OPEN).await;
        // no compare mock: 404, so git decides
        server
    });
    let env = env.with_api(&server);
    let o = env.run_with(
        &["trim"],
        &[("NIX_PR_PATCHES_NIXPKGS_URL", remote.to_str().unwrap())],
    );
    assert_ok(&o);
    assert!(stderr(&o).contains("falling back to git"));
    assert!(stdout(&o).contains("removing nixpkgs-patch-12345"));
    assert!(
        env.dir.path().join("cache/.git").is_dir(),
        "persistent repo"
    );
    drop(server);
}

#[test]
fn trim_without_inputs_or_lock() {
    let env = Env::new("{\n  inputs = {\n  };\n}\n", None);
    let o = env.run(&["trim"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("nothing to trim"));
    // with inputs but no lock it is an error, and nothing changes
    let env = Env::new(FLAKE, None);
    let o = env.run(&["trim"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("could not read flake.lock"));
    assert_eq!(env.flake(), FLAKE);
}

// ---- completions -----------------------------------------------------------

#[test]
fn completion_registration_scripts() {
    let env = Env::new(FLAKE, None);
    for shell in ["bash", "zsh", "fish"] {
        let o = env.run_with(&[], &[("COMPLETE", shell)]);
        assert_ok(&o);
        assert!(
            stdout(&o).contains("nix-pr-patches"),
            "{shell}: {}",
            stdout(&o)
        );
    }
}

fn complete(env: &Env, words: &[&str]) -> Vec<String> {
    let mut args = vec!["--", "nix-pr-patches"];
    args.extend_from_slice(words);
    let o = env.run_with(&args, &[("COMPLETE", "fish")]);
    assert_ok(&o);
    stdout(&o)
        .lines()
        .map(|l| l.split('\t').next().unwrap().to_owned())
        .collect()
}

#[test]
fn completes_commands_flags_and_targets() {
    let env = Env::new(FLAKE, None);
    let first = complete(&env, &[""]);
    assert!(first.contains(&"list".into()) && first.contains(&"trim".into()));
    let flags = complete(&env, &["1", "--"]);
    assert!(flags.contains(&"--pre".into()) && flags.contains(&"--post".into()));
    assert_eq!(
        complete(&env, &["1", "--pre", ""]),
        ["nixpkgs-patch-12345", "nixpkgs-patch-20000"]
    );
    assert_eq!(
        complete(&env, &["1", "--post", "nixpkgs-patch-2"]),
        ["nixpkgs-patch-20000"]
    );
}

#[test]
fn completes_pr_numbers_and_short_names() {
    let env = Env::new(
        &FLAKE.replace(
            "  };\n  outputs",
            "    nixpkgs-patch-fix-foo.url = \"https://github.com/NixOS/nixpkgs/pull/12399.patch\";\n  };\n  outputs",
        ),
        None,
    );
    assert_eq!(complete(&env, &["1", "--pre", "123"]), ["12345", "12399"]);
    assert_eq!(complete(&env, &["1", "--post", "fix"]), ["fix-foo"]);
}

#[test]
fn completion_narrows_by_the_other_flag() {
    let env = Env::new(FLAKE, None);
    assert_eq!(
        complete(&env, &["1", "--post", "12345", "--pre", ""]),
        ["nixpkgs-patch-20000"]
    );
    assert_eq!(
        complete(&env, &["1", "--pre", "nixpkgs-patch-20000", "--post", ""]),
        ["nixpkgs-patch-12345"]
    );
    assert_eq!(
        complete(&env, &["1", "--pre", "12345", "--post", ""]),
        Vec::<String>::new()
    );
}

#[test]
fn commands_work_on_flat_inputs() {
    let flat = r#"{
  # top-level inputs.<name> entries, with { braces } in a comment
  inputs.nixpkgs-patcher.url = "github:gepbird/nixpkgs-patcher";
  inputs.nixpkgs-patch-12345.url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
  inputs.nixpkgs-patch-12345.flake = false;
  outputs = _: { };
}
"#;
    let env = Env::new(flat, None);
    assert_eq!(
        stdout(&env.run(&["list"])),
        "nixpkgs-patch-12345  #12345  https://github.com/NixOS/nixpkgs/pull/12345.patch\n"
    );
    assert_ok(&env.run(&["30000"]));
    assert!(env.flake().contains(
        "  inputs.nixpkgs-patch-12345.flake = false;\n  inputs.nixpkgs-patch-30000 = {\n"
    ));
    assert!(env.flake().contains("with { braces } in a comment"));
    assert!(stdout(&env.run(&["12345"])).contains("already in flake.nix"));
}

#[test]
fn unparsable_flake_is_an_error() {
    let env = Env::new("{ inputs = { ", None);
    for args in [&["1"][..], &["list"], &["trim"]] {
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&o).contains("could not parse"),
            "{args:?}: {}",
            stderr(&o)
        );
    }
}

#[tokio::test]
async fn diff_urls_are_pr_patches() {
    let server = MockServer::start().await;
    mock_json(&server, "pulls/402466", 200, MERGED).await;
    mock_json(
        &server,
        "compare/m...lockedrev",
        200,
        r#"{"status":"ahead"}"#,
    )
    .await;
    let flake = FLAKE.replace(
        "  };\n  outputs",
        "    nixpkgs-patch-10-mycelium = {\n      url = \"https://github.com/NixOS/nixpkgs/pull/402466.diff\";\n      flake = false;\n    };\n  };\n  outputs",
    );
    let env = Env::new(&flake, None).with_api(&server);
    assert!(stdout(&env.run(&["list"])).contains(
        "nixpkgs-patch-10-mycelium  #402466  https://github.com/NixOS/nixpkgs/pull/402466.diff"
    ));
    let o = env.run(&["402466"]);
    assert_ok(&o);
    assert!(
        stdout(&o)
            .contains("already in flake.nix (https://github.com/NixOS/nixpkgs/pull/402466.diff)")
    );
    fs::write(env.dir.path().join("flake.lock"), LOCK).unwrap();
    let o = env.run(&["trim"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("removing nixpkgs-patch-10-mycelium (merged into lockedrev)"));
    assert!(!env.flake().contains("mycelium"));
}

#[test]
fn add_pre_renames_target_in_lock() {
    let lock = r#"{
  "nodes": {
    "nixpkgs": {
      "locked": { "owner": "NixOS", "repo": "nixpkgs", "rev": "lockedrev", "type": "github" },
      "original": { "owner": "NixOS", "ref": "nixos-unstable", "repo": "nixpkgs", "type": "github" }
    },
    "nixpkgs-patch-12345": {
      "flake": false,
      "locked": { "narHash": "sha256-pinned", "type": "file", "url": "https://github.com/NixOS/nixpkgs/pull/12345.patch" },
      "original": { "type": "file", "url": "https://github.com/NixOS/nixpkgs/pull/12345.patch" }
    },
    "root": {
      "inputs": {
        "nixpkgs": "nixpkgs",
        "nixpkgs-patch-12345": "nixpkgs-patch-12345"
      }
    }
  },
  "root": "root",
  "version": 7
}
"#;
    let env = Env::new(FLAKE, Some(lock));
    let o = env.run(&["99999", "--pre", "12345"]);
    assert_ok(&o);
    assert!(
        stdout(&o).contains(
            "renamed nixpkgs-patch-12345 to nixpkgs-patch-12345-1 in flake.lock too, so it keeps its pin"
        ),
        "{}",
        stdout(&o)
    );
    assert!(stdout(&o).contains("run `nix flake lock` to lock the new input"));
    let new_lock = fs::read_to_string(env.dir.path().join("flake.lock")).unwrap();
    assert_eq!(
        new_lock,
        lock.replace(
            "        \"nixpkgs-patch-12345\": \"nixpkgs-patch-12345\"",
            "        \"nixpkgs-patch-12345-1\": \"nixpkgs-patch-12345\""
        )
    );
}

// ---- flake-file --------------------------------------------------------------

/// The flake.nix that flake-file generates from [`MODULES`].
const GENERATED: &str = r#"# DO-NOT-EDIT. This file was auto-generated using github:denful/flake-file.
# Use `nix run .#write-flake` to regenerate it.
{
  outputs = inputs: inputs.flake-parts.lib.mkFlake { inherit inputs; } (inputs.import-tree ./modules);

  inputs = {
    flake-file.url = "github:denful/flake-file";
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgs-patch-12345 = {
      url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
      flake = false;
    };
    nixpkgs-patch-20000 = {
      url = "https://github.com/NixOS/nixpkgs/pull/20000.patch";
      flake = false;
    };
    nixpkgs-patcher.url = "github:gepbird/nixpkgs-patcher";
  };
}
"#;

const CORE: &str = r#"{ inputs, ... }:
{
  imports = [ inputs.flake-file.flakeModules.default ];
  flake-file.inputs = {
    flake-file.url = "github:denful/flake-file";
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };
}
"#;

const PATCHES: &str = r#"{ inputs, lib, ... }:
let
  patched = true;
in
{
  flake-file.inputs.nixpkgs-patcher.url = "github:gepbird/nixpkgs-patcher";
  # broken since { forever }
  flake-file.inputs.nixpkgs-patch-12345.url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
  flake-file.inputs.nixpkgs-patch-20000 = {
    url = "https://github.com/NixOS/nixpkgs/pull/20000.patch";
    flake = false;
  };
}
"#;

/// Half of the input `nixpkgs-patch-12345` and a use of it.
const SERVER: &str = r"{ inputs, lib, ... }:
{
  config = lib.mkMerge [
    { flake-file = { inputs.nixpkgs-patch-12345.flake = false; }; }
    (lib.mkIf true { flake.patch = inputs.nixpkgs-patch-12345; })
  ];
}
";

const MODULES: [(&str, &str); 3] = [
    ("modules/core.nix", CORE),
    ("modules/hosts/server.nix", SERVER),
    ("modules/patches.nix", PATCHES),
];

/// A flake-file project. flake.nix is generated, so nothing may change it:
/// that is checked at the end of each test.
struct Project {
    env: Env,
    flake: String,
}

impl Drop for Project {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert_eq!(self.env.flake(), self.flake, "flake.nix is generated");
        }
    }
}

impl std::ops::Deref for Project {
    type Target = Env;

    fn deref(&self) -> &Env {
        &self.env
    }
}

impl Project {
    fn new(flake: &str, modules: &[(&str, &str)], lock: Option<&str>) -> Self {
        let project = Self {
            env: Env::new(flake, lock),
            flake: flake.into(),
        };
        for (path, text) in modules {
            project.write(path, text);
        }
        project
    }

    fn with_api(mut self, server: &MockServer) -> Self {
        self.env.api = Some(format!("{}/repos/NixOS/nixpkgs", server.uri()));
        self
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.dir.path().join(path)).unwrap()
    }

    /// Checks that the files are exactly `modules`.
    #[track_caller]
    fn assert_modules(&self, modules: &[(&str, &str)]) {
        for (path, text) in modules {
            assert_eq!(self.read(path), *text, "{path}");
        }
    }
}

/// A mock api for which 12345 is merged into the locked nixpkgs, and no other
/// PR that is used here.
async fn merged_12345() -> MockServer {
    let server = MockServer::start().await;
    mock_json(&server, "pulls/12345", 200, MERGED).await;
    mock_json(
        &server,
        "compare/m...lockedrev",
        200,
        r#"{"status":"ahead"}"#,
    )
    .await;
    mock_json(&server, "pulls/20000", 200, OPEN).await;
    server
}

#[test]
fn flake_file_list_reads_the_modules() {
    // flake.nix is out of date: it has none of the patches
    let stale = "# auto-generated using github:vic/flake-file\n{ inputs = { }; }\n";
    let env = Project::new(stale, &MODULES, None);
    let o = env.run(&["list"]);
    assert_ok(&o);
    assert_eq!(
        stdout(&o),
        "nixpkgs-patch-12345  #12345  https://github.com/NixOS/nixpkgs/pull/12345.patch\n\
         nixpkgs-patch-20000  #20000  https://github.com/NixOS/nixpkgs/pull/20000.patch\n"
    );
    let env = Project::new(GENERATED, &MODULES[..1], None);
    assert_eq!(
        stdout(&env.run(&["list"])),
        "no nixpkgs-patch inputs in the flake-file modules\n"
    );
}

#[test]
fn flake_file_ignores_files_that_are_not_modules_of_the_project() {
    let env = Project::new(GENERATED, &MODULES, None);
    let other = "{ flake-file.inputs.nixpkgs-patch-1.url = \"x\"; }";
    env.write(".git/HEAD", "");
    env.write(".gitignore", "/build\n");
    env.write("build/m.nix", other);
    env.write(".hidden/m.nix", other);
    env.write("templates/t/flake.nix", "{ }");
    env.write("templates/t/modules/m.nix", other);
    env.write("modules/m.txt", other);
    assert!(!stdout(&env.run(&["list"])).contains("nixpkgs-patch-1 "));
    env.write("modules/m.nix", other);
    assert!(stdout(&env.run(&["list"])).contains("nixpkgs-patch-1 "));
}

#[test]
fn flake_file_names_the_module_that_does_not_parse() {
    let env = Project::new(GENERATED, &MODULES, Some(LOCK));
    env.write("modules/broken.nix", "{ inputs.nixpkgs-patch-1.url = ");
    for args in [&["list"][..], &["trim"]] {
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&o).contains("error: modules/broken.nix: could not parse"),
            "{args:?}: {}",
            stderr(&o)
        );
    }
    env.assert_modules(&MODULES);
}

#[tokio::test]
async fn flake_file_trim_edits_the_modules() {
    let server = merged_12345().await;
    let env = Project::new(GENERATED, &MODULES, Some(LOCK)).with_api(&server);
    let o = env.run(&["trim"]);
    assert_ok(&o);
    let out = stdout(&o);
    assert!(out.contains("  removing nixpkgs-patch-12345 (merged into lockedrev)"));
    assert!(out.contains("  keeping nixpkgs-patch-20000 (not merged into lockedrev)"));
    assert!(
        out.contains("trimmed 1 patch input(s) from modules/hosts/server.nix, modules/patches.nix"),
        "{out}"
    );
    assert!(
        out.ends_with(
            "run `nix run .#write-flake` to regenerate flake.nix, \
             then `nix flake lock` to clean up flake.lock\n"
        ),
        "{out}"
    );
    assert_eq!(stderr(&o), "");
    env.assert_modules(&[
        MODULES[0],
        (
            "modules/hosts/server.nix",
            &SERVER.replace("inputs.nixpkgs-patch-12345.flake = false;", ""),
        ),
        (
            "modules/patches.nix",
            &PATCHES.replace(
                "  flake-file.inputs.nixpkgs-patch-12345.url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";\n",
                "",
            ),
        ),
    ]);
}

#[tokio::test]
async fn flake_file_trim_warns_about_inputs_only_in_flake_nix() {
    let server = merged_12345().await;
    // no module defines 12345 or 20000
    let modules = &MODULES[..1];
    let env = Project::new(GENERATED, modules, Some(LOCK)).with_api(&server);
    let o = env.run(&["trim"]);
    assert_ok(&o);
    assert!(
        stderr(&o).contains(
            "warning: no module defines nixpkgs-patch-12345, nixpkgs-patch-20000, \
             leaving them in flake.nix"
        ),
        "{}",
        stderr(&o)
    );
    assert!(stdout(&o).contains("nothing to trim"));
    env.assert_modules(modules);
}

#[test]
fn flake_file_targets_complete_from_the_modules() {
    let env = Project::new(
        "# auto-generated using github:vic/flake-file\n{ inputs = { }; }\n",
        &MODULES,
        None,
    );
    assert_eq!(
        complete(&env, &["1", "--pre", ""]),
        ["nixpkgs-patch-12345", "nixpkgs-patch-20000"]
    );
}

/// What the flake-file tests add for `pr`, at indentation `indent`.
fn block(indent: &str, attr: &str, pr: u64) -> String {
    format!(
        "{indent}{attr} = {{\n\
         {indent}    url = \"https://github.com/NixOS/nixpkgs/pull/{pr}.patch\";\n\
         {indent}    flake = false;\n\
         {indent}}};\n"
    )
}

#[tokio::test]
async fn flake_file_add_demands_a_module() {
    let server = MockServer::start().await;
    let env = Project::new(GENERATED, &MODULES, Some(LOCK)).with_api(&server);
    for args in [
        &["30000"][..],
        &["30000", "--pre", "12345"],
        &["30000", "--post", "12345"],
    ] {
        let o = env.run(args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        assert_eq!(
            stderr(&o),
            "error: flake.nix is generated by flake-file: pass `--file FILE`, the module to add \
             the patch to (there are patches in modules/hosts/server.nix, modules/patches.nix)\n"
        );
    }
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "checked before the api"
    );
    env.assert_modules(&MODULES);
    // without patches there are no files to suggest
    let env = Project::new(GENERATED, &MODULES[..1], None);
    assert!(stderr(&env.run(&["30000"])).ends_with("the module to add the patch to\n"));
}

#[test]
fn flake_file_add_rejects_files_that_are_not_modules() {
    let env = Project::new(GENERATED, &MODULES, None);
    env.write(".git/HEAD", "");
    env.write(".gitignore", "/build\n");
    env.write("build/m.nix", "{ }");
    env.write("templates/t/flake.nix", "{ }");
    env.write("templates/t/m.nix", "{ }");
    env.write("modules/m.txt", "{ }");
    for (file, message) in [
        ("modules/nope.nix", "could not read modules/nope.nix"),
        ("flake.nix", "flake.nix is generated by flake-file"),
        ("modules/../flake.nix", "is generated by flake-file"),
        (
            "build/m.nix",
            "build/m.nix is not one of the flake-file modules",
        ),
        ("templates/t/m.nix", "is not one of the flake-file modules"),
        ("modules/m.txt", "is not one of the flake-file modules"),
        ("modules", "is not one of the flake-file modules"),
    ] {
        let o = env.run(&["30000", "--file", file]);
        assert_eq!(o.status.code(), Some(1), "{file}");
        assert!(stderr(&o).contains(message), "{file}: {}", stderr(&o));
    }
    env.assert_modules(&MODULES);
    for file in ["build/m.nix", "templates/t/m.nix", "modules/m.txt"] {
        assert_eq!(env.read(file), "{ }");
    }
}

#[test]
fn file_is_only_for_flake_file_projects() {
    let env = Env::new(FLAKE, None);
    let module = env.dir.path().join("module.nix");
    fs::write(&module, "{ }").unwrap();
    for file in ["module.nix", "flake.nix"] {
        let o = env.run(&["30000", "--file", file]);
        assert_eq!(o.status.code(), Some(1), "{file}");
        assert!(stderr(&o).contains("error: flake.nix is not generated by flake-file"));
    }
    assert_eq!(env.flake(), FLAKE);
    assert_eq!(fs::read_to_string(module).unwrap(), "{ }");
}

#[test]
fn flake_file_add_appends_to_the_module() {
    for (module, line) in [
        // into the block
        (
            MODULES[0],
            "    nixpkgs.url = \"github:NixOS/nixpkgs/nixos-unstable\";\n",
        ),
        // after the last `flake-file.inputs.` entry
        (MODULES[2], "    flake = false;\n  };\n"),
    ] {
        let env = Project::new(GENERATED, &MODULES, None);
        let (path, text) = module;
        // any path to the file will do
        let o = env.run(&["30000", "--file", &format!("./modules/../{path}")]);
        assert_ok(&o);
        assert_eq!(
            stdout(&o),
            format!(
                "added nixpkgs-patch-30000 to {path}\n\
                 run `nix run .#write-flake` to regenerate flake.nix, \
                 then `nix flake lock` to lock the new input\n"
            )
        );
        assert_eq!(
            stderr(&o),
            "warning: no flake.lock, skipping merged check\n"
        );
        let new = if path == "modules/core.nix" {
            block("    ", "nixpkgs-patch-30000", 30000)
        } else {
            block("  ", "flake-file.inputs.nixpkgs-patch-30000", 30000)
        };
        let expected = text.replace(line, &format!("{line}{new}"));
        let modules = MODULES.map(|m| {
            if m.0 == path {
                (path, expected.as_str())
            } else {
                m
            }
        });
        env.assert_modules(&modules);
        // a second time it is there, whichever module is given
        let o = env.run(&["30000", "--file", "modules/hosts/server.nix"]);
        assert_ok(&o);
        assert!(stdout(&o).contains(&format!("PR 30000 is already in {path} (https://")));
        env.assert_modules(&modules);
    }
}

#[test]
fn flake_file_add_to_modules_without_inputs() {
    for (module, expected) in [
        (
            "{ }",
            format!(
                "{{ \n{}}}",
                block("  ", "flake-file.inputs.nixpkgs-patch-30000", 30000)
            ),
        ),
        (
            "{ lib, ... }:\n{\n  options.a = lib.mkOption { };\n}\n",
            format!(
                "{{ lib, ... }}:\n{{\n  options.a = lib.mkOption {{ }};\n{}}}\n",
                block("  ", "config.flake-file.inputs.nixpkgs-patch-30000", 30000)
            ),
        ),
    ] {
        let env = Project::new(GENERATED, &MODULES, None);
        env.write("modules/new.nix", module);
        assert_ok(&env.run(&["30000", "--file", "modules/new.nix"]));
        assert_eq!(env.read("modules/new.nix"), expected);
        env.assert_modules(&MODULES);
        assert!(stdout(&env.run(&["list"])).contains("nixpkgs-patch-30000  #30000"));
    }
    // no place that Nix would accept
    let env = Project::new(GENERATED, &MODULES, None);
    let module = "{ lib, ... }: { flake-file = lib.mkIf true { }; }";
    env.write("modules/new.nix", module);
    let o = env.run(&["30000", "--file", "modules/new.nix"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("error: no place for a new input in modules/new.nix"));
    assert_eq!(env.read("modules/new.nix"), module);
    env.assert_modules(&MODULES);
}

/// [`LOCK`] with a pinned `nixpkgs-patch-12345`.
fn lock_with_patch() -> String {
    LOCK.replace(
        "\"root\": { \"inputs\": { \"nixpkgs\": \"nixpkgs\"",
        "\"nixpkgs-patch-12345\": { \"flake\": false },\n    \
         \"root\": { \"inputs\": { \"nixpkgs\": \"nixpkgs\", \"nixpkgs-patch-12345\": \"nixpkgs-patch-12345\"",
    )
}

#[test]
fn flake_file_pre_renames_the_target_everywhere() {
    let lock = lock_with_patch();
    let env = Project::new(GENERATED, &MODULES, Some(&lock));
    let o = env.run(&["99999", "--pre", "12345", "--file", "modules/patches.nix"]);
    assert_ok(&o);
    let out = stdout(&o);
    assert!(
        out.contains(
            "added nixpkgs-patch-12345-0-99999 to modules/patches.nix, \
             renamed nixpkgs-patch-12345 to nixpkgs-patch-12345-1 \
             in modules/hosts/server.nix, modules/patches.nix so it is applied first\n"
        ),
        "{out}"
    );
    // server.nix also uses the input; flake.nix mentions it too, but is generated
    assert!(stderr(&o).ends_with(
        "warning: modules/hosts/server.nix still mentions nixpkgs-patch-12345, \
         update those references to nixpkgs-patch-12345-1\n"
    ));
    assert_eq!(stderr(&o).matches("still mentions").count(), 1);
    // with the old flake.nix, a nix that may write flake.lock drops the pin
    assert!(
        out.contains("run `nix run --no-write-lock-file .#write-flake` to regenerate flake.nix")
            && out.ends_with("then `nix flake lock` to lock the new input\n"),
        "{out}"
    );
    assert_eq!(
        env.read("flake.lock"),
        lock.replace(
            "\"nixpkgs-patch-12345\": \"nixpkgs-patch-12345\"",
            "\"nixpkgs-patch-12345-1\": \"nixpkgs-patch-12345\""
        )
    );
    let old = "  flake-file.inputs.nixpkgs-patch-12345.url";
    env.assert_modules(&[
        MODULES[0],
        (
            "modules/hosts/server.nix",
            &SERVER.replace("nixpkgs-patch-12345.flake", "nixpkgs-patch-12345-1.flake"),
        ),
        (
            "modules/patches.nix",
            &PATCHES.replace(
                old,
                &format!(
                    "{}  flake-file.inputs.nixpkgs-patch-12345-1.url",
                    block("  ", "flake-file.inputs.nixpkgs-patch-12345-0-99999", 99999)
                ),
            ),
        ),
    ]);
}

#[test]
fn flake_file_post_and_targets_in_other_modules() {
    let lock = lock_with_patch();
    let env = Project::new(GENERATED, &MODULES, Some(&lock));
    // the target is not in core.nix, so the patch goes to the end of its block
    let o = env.run(&["15000", "--post", "12345", "--file", "modules/core.nix"]);
    assert_ok(&o);
    let last = "    nixpkgs.url = \"github:NixOS/nixpkgs/nixos-unstable\";\n";
    let core = CORE.replace(
        last,
        &format!("{last}{}", block("    ", "nixpkgs-patch-15000", 15000)),
    );
    env.assert_modules(&[(MODULES[0].0, &core), MODULES[1], MODULES[2]]);
    assert!(
        stdout(&o).contains("run `nix run .#write-flake` to"),
        "nothing is renamed in flake.lock"
    );
    assert_eq!(env.read("flake.lock"), lock);
    // errors about targets do not say that flake.nix was searched
    let o = env.run(&["1", "--pre", "424242", "--file", "modules/core.nix"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        stderr(&o),
        "error: no nixpkgs-patch input matching `424242` in the flake-file modules\n"
    );
}

#[test]
fn flake_file_add_names_the_file_that_does_not_parse() {
    let env = Project::new(GENERATED, &MODULES, None);
    // not parsed unless the patch goes there
    env.write("modules/broken.nix", "{ a = ");
    assert_ok(&env.run(&["list"]));
    let o = env.run(&["30000", "--file", "modules/broken.nix"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stderr(&o).contains("error: modules/broken.nix: could not parse"));
    env.assert_modules(&MODULES);
}

#[test]
fn flake_file_warns_without_nixpkgs_patcher_anywhere() {
    let with = "gepbird/nixpkgs-patcher";
    let without = |s: &str| s.replace(with, "someone/else");
    for (flake, patches, warns) in [
        (without(GENERATED), without(PATCHES), true),
        (without(GENERATED), PATCHES.into(), false),
        (GENERATED.into(), without(PATCHES), false),
    ] {
        let modules = [MODULES[0], ("modules/patches.nix", patches.as_str())];
        let env = Project::new(&flake, &modules, None);
        let o = env.run(&["30000", "--file", "modules/core.nix"]);
        assert_ok(&o);
        assert_eq!(
            stderr(&o).contains(
                "warning: neither flake.nix nor a flake-file module references \
                 gepbird/nixpkgs-patcher"
            ),
            warns,
            "{}",
            stderr(&o)
        );
        assert_eq!(env.flake(), flake);
    }
}

#[test]
fn file_completes_paths() {
    let env = Project::new(GENERATED, &MODULES, None);
    assert_eq!(
        complete(&env, &["1", "--file", "modules/p"]),
        ["modules/patches.nix"]
    );
}

//! Whether a PR is merged into a nixpkgs revision.
//!
//! First via the public GitHub API (`pulls/{PR}` for the merge commit, then
//! `compare/{merge}...{rev}`). If the compare endpoint is unavailable, the
//! ancestry question is answered with git the way nixpkgs PR checkers do
//! (cf. nixpk.gs): a persistent local repo holding only the commit graph
//! (`--filter=tree:0`), updated incrementally, queried with
//! `git merge-base --is-ancestor`.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Mutex;

/// The parts of a `pulls/{PR}` response we use.
#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct PullsResponse {
    pub merged_at: Option<String>,
    pub merge_commit_sha: Option<String>,
}

/// The part of a `compare/{a}...{b}` response we use.
#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct CompareResponse {
    pub status: String,
}

/// Whether a compare status means the merge commit is contained in the
/// revision: `ahead`/`identical` yes, `behind`/`diverged` no.
#[must_use]
pub fn compare_status_contained(status: &str) -> Option<bool> {
    match status {
        "ahead" | "identical" => Some(true),
        "behind" | "diverged" => Some(false),
        _ => None,
    }
}

/// Whether an executable named `tool` is in one of the `PATH` directories.
#[must_use]
pub fn is_on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
}

/// The token nix itself would use for NixOS/nixpkgs, from an `access-tokens`
/// value (`host[/owner[/repo]]=token ...`): the most specific entry wins.
fn nixpkgs_access_token(access_tokens: &str) -> Option<&str> {
    ["github.com/NixOS/nixpkgs", "github.com/NixOS", "github.com"]
        .into_iter()
        .find_map(|scope| {
            access_tokens
                .split_whitespace()
                .filter_map(|entry| entry.split_once('='))
                .find(|(s, token)| *s == scope && !token.is_empty())
        })
        .map(|(_, token)| token)
}

/// The GitHub token in nix's configuration. `None` also when nix is missing or
/// fails: the token is optional.
fn token_from_nix() -> Option<String> {
    let out = std::process::Command::new("nix")
        .args(["--extra-experimental-features", "nix-command"])
        .args(["config", "show", "access-tokens"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    nixpkgs_access_token(&String::from_utf8_lossy(&out.stdout)).map(str::to_owned)
}

/// Configuration of the merged checks. `from_env` reads the real one; the
/// overrides exist so tests can run against local servers and repos.
#[derive(Debug, Clone)]
pub struct Config {
    /// Base url of the nixpkgs repo api (`NIX_PR_PATCHES_GITHUB_API`).
    pub api: String,
    /// `GITHUB_TOKEN`, or else the token in nix's `access-tokens`, sent along
    /// for a higher rate limit.
    pub token: Option<String>,
    /// The nixpkgs git remote (`NIX_PR_PATCHES_NIXPKGS_URL`).
    pub git_url: String,
    /// The persistent commit-graph repo (`NIX_PR_PATCHES_NIXPKGS_REPO`,
    /// default `$XDG_CACHE_HOME/nix-pr-patches/nixpkgs`).
    pub repo_dir: PathBuf,
}

impl Config {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let repo_dir = var("NIX_PR_PATCHES_NIXPKGS_REPO").map_or_else(
            || {
                let cache = var("XDG_CACHE_HOME").map_or_else(
                    || {
                        var("HOME").map_or_else(
                            || PathBuf::from(".cache"),
                            |h| Path::new(&h).join(".cache"),
                        )
                    },
                    PathBuf::from,
                );
                cache.join("nix-pr-patches").join("nixpkgs")
            },
            PathBuf::from,
        );
        Self {
            api: var("NIX_PR_PATCHES_GITHUB_API")
                .unwrap_or_else(|| "https://api.github.com/repos/NixOS/nixpkgs".into()),
            token: var("GITHUB_TOKEN").or_else(token_from_nix),
            git_url: var("NIX_PR_PATCHES_NIXPKGS_URL")
                .unwrap_or_else(|| "https://github.com/NixOS/nixpkgs".into()),
            repo_dir,
        }
    }
}

/// Answers merged questions; safe to use from concurrent tasks (the git
/// fallback is serialized, since it shares one repo).
pub struct Checker {
    config: Config,
    /// The client, or why it could not be set up (e.g. no CA certificates);
    /// then every api call fails and the git fallback decides.
    http: Result<reqwest::Client, String>,
    git_lock: Mutex<()>,
}

impl Checker {
    #[must_use]
    pub fn new(config: Config) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("nix-pr-patches/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("could not set up the http client: {e}"));
        Self {
            config,
            http,
            git_lock: Mutex::new(()),
        }
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let http = self.http.as_ref().map_err(Clone::clone)?;
        let mut req = http
            .get(format!("{}/{path}", self.config.api))
            .header("Accept", "application/vnd.github+json");
        if let Some(t) = &self.config.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("{status}"));
        }
        let mut body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
        simd_json::serde::from_slice(&mut body).map_err(|e| format!("bad response: {e}"))
    }

    /// `pulls/{pr}`: whether the PR is merged, and its merge commit.
    pub async fn fetch_pulls(&self, pr: u64) -> Option<PullsResponse> {
        self.get_json(&format!("pulls/{pr}"))
            .await
            .inspect_err(|e| eprintln!("  warning: could not fetch PR {pr}: {e}"))
            .ok()
    }

    /// `compare/{merge}...{rev}`: whether `merge` is contained in `rev`.
    pub async fn fetch_compare(&self, merge: &str, rev: &str) -> Option<bool> {
        let r: CompareResponse = self
            .get_json(&format!("compare/{merge}...{rev}"))
            .await
            .ok()?;
        compare_status_contained(&r.status)
    }

    async fn git(&self, args: &[&str]) -> Result<std::process::Output, String> {
        Command::new("git")
            .arg("-C")
            .arg(&self.config.repo_dir)
            .args(args)
            .output()
            .await
            .map_err(|e| format!("could not run git: {e}"))
    }

    /// Creates or updates the commit-graph repo with branch `branch`. Only
    /// commits are fetched (`--filter=tree:0`), and only new ones after the
    /// first run.
    async fn ensure_repo(&self, branch: &str) -> Result<(), String> {
        let fail = |what: &str, o: std::process::Output| {
            Err(format!(
                "{what} failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        };
        tokio::fs::create_dir_all(&self.config.repo_dir)
            .await
            .map_err(|e| e.to_string())?;
        let init = self.git(&["init", "-q"]).await?;
        if !init.status.success() {
            return fail("git init", init);
        }
        let url = &self.config.git_url;
        if !self
            .git(&["remote", "set-url", "origin", url])
            .await?
            .status
            .success()
        {
            let add = self.git(&["remote", "add", "origin", url]).await?;
            if !add.status.success() {
                return fail("git remote add", add);
            }
        }
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        let fetch = self
            .git(&[
                "fetch",
                "-q",
                "--no-tags",
                "--filter=tree:0",
                "origin",
                &refspec,
            ])
            .await?;
        if !fetch.status.success() {
            return fail("git fetch", fetch);
        }
        Ok(())
    }

    /// git fallback: whether commit `merge` is an ancestor of `rev`.
    pub async fn git_ancestor(&self, branch: &str, rev: &str, merge: &str) -> Option<bool> {
        if !is_on_path("git") {
            eprintln!("  warning: git is not on PATH, skipping the git fallback");
            return None;
        }
        let _guard = self.git_lock.lock().await;
        if let Err(e) = self.ensure_repo(branch).await {
            eprintln!("  warning: git fallback failed: {e}");
            return None;
        }
        // usually a no-op; otherwise fetches just the missing ancestry
        let _ = self
            .git(&[
                "fetch",
                "-q",
                "--no-tags",
                "--filter=tree:0",
                "origin",
                merge,
            ])
            .await;
        let out = self
            .git(&["merge-base", "--is-ancestor", merge, rev])
            .await
            .inspect_err(|e| eprintln!("  warning: {e}"))
            .ok()?;
        match out.status.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => {
                eprintln!(
                    "  warning: git merge-base failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                None
            }
        }
    }

    /// Whether PR `pr` is merged into nixpkgs revision `rev` (on `branch`):
    /// `None` when it could not be determined.
    pub async fn pr_in_rev(&self, branch: &str, pr: u64, rev: &str) -> Option<bool> {
        let pulls = self.fetch_pulls(pr).await?;
        if pulls.merged_at.is_none() {
            return Some(false);
        }
        let Some(merge) = pulls.merge_commit_sha else {
            eprintln!("  warning: PR {pr} is merged but has no merge_commit_sha");
            return None;
        };
        if let Some(b) = self.fetch_compare(&merge, rev).await {
            Some(b)
        } else {
            eprintln!("  PR {pr}: compare unavailable, falling back to git...");
            self.git_ancestor(branch, rev, &merge).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn parse<T: serde::de::DeserializeOwned>(s: &str) -> simd_json::Result<T> {
        simd_json::serde::from_slice(&mut s.as_bytes().to_vec())
    }

    #[test]
    fn parses_pulls_and_compare() {
        let merged: PullsResponse = parse(
            r#"{"state":"closed","merged_at":"2026-01-01T00:00:00Z","merge_commit_sha":"m"}"#,
        )
        .unwrap();
        assert_eq!(merged.merge_commit_sha.as_deref(), Some("m"));
        assert!(merged.merged_at.is_some());
        let open: PullsResponse =
            parse(r#"{"state":"open","merged_at":null,"merge_commit_sha":null}"#).unwrap();
        assert_eq!(open.merged_at, None);
        assert_eq!(compare_status_contained("ahead"), Some(true));
        assert_eq!(compare_status_contained("identical"), Some(true));
        assert_eq!(compare_status_contained("behind"), Some(false));
        assert_eq!(compare_status_contained("diverged"), Some(false));
        assert_eq!(compare_status_contained("weird"), None);
    }

    #[test]
    fn picks_the_nixpkgs_access_token() {
        for (access_tokens, token) in [
            ("github.com=a", Some("a")),
            ("gitlab.com=x github.com=a\n", Some("a")),
            ("github.com=a github.com/NixOS=b", Some("b")),
            (
                "github.com/NixOS/nixpkgs=c github.com/NixOS=b github.com=a",
                Some("c"),
            ),
            ("github.com=a=b", Some("a=b")),
            ("github.com/other=x gitlab.com=y", None),
            ("github.com=", None),
            ("\n", None),
        ] {
            assert_eq!(
                nixpkgs_access_token(access_tokens),
                token,
                "{access_tokens:?}"
            );
        }
    }

    #[test]
    fn finds_tools_on_path() {
        assert!(!is_on_path("definitely-not-a-real-tool-name"));
    }

    fn merged_json(sha: &str) -> simd_json::OwnedValue {
        simd_json::json!({ "merged_at": "2026-01-01T00:00:00Z", "merge_commit_sha": sha })
    }

    async fn mock(server: &MockServer, p: &str, status: u16, body: simd_json::OwnedValue) {
        Mock::given(method("GET"))
            .and(path(format!("/repos/NixOS/nixpkgs/{p}")))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(server)
            .await;
    }

    fn checker(server: &MockServer, dir: &Path) -> Checker {
        Checker::new(Config {
            api: format!("{}/repos/NixOS/nixpkgs", server.uri()),
            token: None,
            git_url: dir.join("no-such-remote").display().to_string(),
            repo_dir: dir.join("repo"),
        })
    }

    #[tokio::test]
    async fn api_answers() {
        let server = MockServer::start().await;
        mock(&server, "pulls/1", 200, merged_json("m1")).await;
        mock(
            &server,
            "pulls/2",
            200,
            simd_json::json!({ "merged_at": null, "merge_commit_sha": null }),
        )
        .await;
        mock(
            &server,
            "compare/m1...in",
            200,
            simd_json::json!({ "status": "ahead" }),
        )
        .await;
        mock(
            &server,
            "compare/m1...out",
            200,
            simd_json::json!({ "status": "behind" }),
        )
        .await;
        mock(&server, "compare/m1...gone", 404, simd_json::json!({})).await;
        let dir = tempfile::tempdir().unwrap();
        let c = checker(&server, dir.path());
        assert_eq!(c.pr_in_rev("master", 1, "in").await, Some(true));
        assert_eq!(c.pr_in_rev("master", 1, "out").await, Some(false));
        assert_eq!(
            c.pr_in_rev("master", 2, "in").await,
            Some(false),
            "unmerged PR"
        );
        assert_eq!(
            c.pr_in_rev("master", 404, "in").await,
            None,
            "api unavailable"
        );
        // compare unavailable and the git fallback fails: undetermined
        assert_eq!(c.pr_in_rev("master", 1, "gone").await, None);
    }

    #[tokio::test]
    async fn sends_github_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/NixOS/nixpkgs/pulls/7"))
            .and(header("authorization", "Bearer secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(merged_json("m")))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut c = checker(&server, dir.path());
        assert!(c.fetch_pulls(7).await.is_none(), "no token, no match");
        c.config.token = Some("secret".into());
        assert!(c.fetch_pulls(7).await.is_some());
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// A local "nixpkgs" with commits before, at and after a PR's merge.
    pub struct FakeNixpkgs {
        pub url: String,
        pub before: String,
        pub merge: String,
        pub later: String,
    }

    pub fn fake_nixpkgs(dir: &Path) -> FakeNixpkgs {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "nixos-unstable"]);
        let commit = |msg: &str| {
            git(dir, &["commit", "-q", "--allow-empty", "-m", msg]);
            git(dir, &["rev-parse", "HEAD"])
        };
        FakeNixpkgs {
            before: commit("before"),
            merge: commit("merge of PR 1"),
            later: commit("later"),
            url: dir.display().to_string(),
        }
    }

    #[tokio::test]
    async fn broken_http_client_means_api_unavailable() {
        let server = MockServer::start().await;
        mock(&server, "pulls/1", 200, merged_json("m")).await;
        let dir = tempfile::tempdir().unwrap();
        let mut c = checker(&server, dir.path());
        c.http = Err("no CA certificates".into());
        assert_eq!(c.fetch_pulls(1).await, None);
        assert_eq!(c.pr_in_rev("master", 1, "r").await, None);
    }

    #[tokio::test]
    async fn git_fallback_answers_ancestry() {
        if !is_on_path("git") {
            eprintln!("git not on PATH, skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = fake_nixpkgs(&dir.path().join("nixpkgs"));
        let server = MockServer::start().await;
        mock(&server, "pulls/1", 200, merged_json(&repo.merge)).await;
        // no compare mocks: the api answers 404, so git decides
        let mut c = checker(&server, dir.path());
        c.config.git_url = repo.url.clone();
        assert_eq!(
            c.pr_in_rev("nixos-unstable", 1, &repo.later).await,
            Some(true)
        );
        assert_eq!(
            c.pr_in_rev("nixos-unstable", 1, &repo.before).await,
            Some(false)
        );
        // the repo persists between runs
        assert!(c.config.repo_dir.join(".git").is_dir());
    }
}

//! Finding the locked nixpkgs revision and branch in `flake.lock`.
//!
//! Only the root flake's own inputs (`nodes.root.inputs`) are considered, so
//! a transitive dependency named `nixpkgs` is never picked. Among them, the
//! input whose node locks NixOS/nixpkgs is used; when several qualify, the
//! one literally named `nixpkgs` wins.

use simd_json::OwnedValue as Value;
use simd_json::prelude::*;

fn obj_str<'a>(j: Option<&'a Value>, field: &str) -> Option<&'a str> {
    j?.get(field)?.as_str()
}

/// The root flake's inputs as `(input name, node name)` pairs, sorted by
/// input name.
///
/// Lock version 7 maps input names to node names (they differ
/// when a node was renamed); older formats list the names. Old-style locks
/// without root inputs fall back to `[("nixpkgs", "nixpkgs")]`.
#[must_use]
pub fn root_inputs(lock: &Value) -> Vec<(String, String)> {
    let Some(inputs) = lock
        .get("nodes")
        .and_then(|n| n.get("root"))
        .and_then(|r| r.get("inputs"))
    else {
        return vec![("nixpkgs".into(), "nixpkgs".into())];
    };
    let list = || {
        inputs.as_array().map_or_else(Vec::new, |arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| (s.to_owned(), s.to_owned()))
                .collect()
        })
    };
    let mut pairs: Vec<(String, String)> = inputs.as_object().map_or_else(list, |obj| {
        obj.iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or(k).to_owned()))
            .collect()
    });
    pairs.sort();
    pairs
}

/// The non-empty `/`-separated segments of a url after its scheme, without
/// query or fragment.
fn url_segments(url: &str) -> Vec<&str> {
    let u = url.split(['?', '#']).next().unwrap_or(url);
    let u = u.split_once("://").map_or(u, |(_, rest)| rest);
    u.split('/').filter(|s| !s.is_empty()).collect()
}

/// The nixos channel a channel tarball url points at
/// (`https://channels.nixos.org/<channel>/nixexprs.tar.*` or
/// `https://nixos.org/channels/<channel>/...`). Channels are named after
/// nixpkgs branches.
#[must_use]
pub fn channel_of_url(url: &str) -> Option<&str> {
    match url_segments(url).as_slice() {
        [host, "channels", chan, _, ..] if host.eq_ignore_ascii_case("nixos.org") => Some(chan),
        [host, chan, _, ..] if host.eq_ignore_ascii_case("channels.nixos.org") => Some(chan),
        _ => None,
    }
}

/// Whether `url` is a nixos release tarball, which channel urls redirect to
/// and get locked as.
#[must_use]
pub fn is_release_url(url: &str) -> bool {
    matches!(url_segments(url).as_slice(),
        [host, kind, _, ..]
            if host.eq_ignore_ascii_case("releases.nixos.org")
                && (*kind == "nixos" || *kind == "nixpkgs"))
}

/// The abbreviated nixpkgs revision in a release tarball url: the release
/// directory is named `<name>.<shortrev>`
/// (`nixos-27.05pre1131287.78cc855faf43`).
#[must_use]
pub fn rev_of_release_url(url: &str) -> Option<&str> {
    if !is_release_url(url) {
        return None;
    }
    let is_hex = |s: &str| {
        (7..=40).contains(&s.len()) && s.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    };
    let segs = url_segments(url);
    // skip the tarball file name, look at the directories closest to it
    segs[..segs.len() - 1]
        .iter()
        .rev()
        .find_map(|seg| seg.rsplit('.').next().filter(|h| is_hex(h)))
}

/// Whether a lock node is a NixOS/nixpkgs input: github owner/repo, a url
/// pointing at github.com/NixOS/nixpkgs (git inputs), or a nixos channel or
/// release tarball. Forks do not qualify.
#[must_use]
pub fn is_nixpkgs_node(node: &Value) -> bool {
    let locked = node.get("locked");
    let orig = node.get("original");
    let repo = obj_str(locked, "repo").or_else(|| obj_str(orig, "repo"));
    let owner = obj_str(locked, "owner").or_else(|| obj_str(orig, "owner"));
    let urls: Vec<&str> = [obj_str(locked, "url"), obj_str(orig, "url")]
        .into_iter()
        .flatten()
        .collect();
    let repo_ok = repo == Some("nixpkgs") && owner.is_none_or(|o| o.eq_ignore_ascii_case("nixos"));
    let url_ok = urls
        .iter()
        .any(|u| u.to_lowercase().contains("github.com/nixos/nixpkgs"));
    let channel_ok = urls
        .iter()
        .any(|u| channel_of_url(u).is_some() || is_release_url(u));
    repo_ok || url_ok || channel_ok
}

/// The root flake's nixpkgs inputs as `(input name, node)`, in lock order.
#[must_use]
pub fn nixpkgs_inputs(lock: &Value) -> Vec<(String, &Value)> {
    let Some(nodes) = lock.get("nodes") else {
        return vec![];
    };
    root_inputs(lock)
        .into_iter()
        .filter_map(|(name, node_name)| {
            let node = nodes.get(&node_name)?;
            is_nixpkgs_node(node).then_some((name, node))
        })
        .collect()
}

/// The locked nixpkgs input: the one named `nixpkgs` if several qualify.
#[must_use]
pub fn nixpkgs_node(lock: &Value) -> Option<(String, &Value)> {
    let mut candidates = nixpkgs_inputs(lock);
    let i = candidates
        .iter()
        .position(|(n, _)| n == "nixpkgs")
        .unwrap_or(0);
    (!candidates.is_empty()).then(|| candidates.swap_remove(i))
}

/// The locked nixpkgs revision: `locked.rev`, or for a channel tarball
/// locked without one, the abbreviated revision in its release url.
pub fn nixpkgs_rev(lock: &Value) -> Option<String> {
    let (_, node) = nixpkgs_node(lock)?;
    let locked = node.get("locked");
    obj_str(locked, "rev")
        .or_else(|| obj_str(locked, "url").and_then(rev_of_release_url))
        .map(str::to_owned)
}

/// The nixpkgs branch: `original.ref`, or for a channel tarball the channel
/// name.
pub fn nixpkgs_ref(lock: &Value) -> Option<String> {
    let (_, node) = nixpkgs_node(lock)?;
    let orig = node.get("original");
    let locked = node.get("locked");
    obj_str(orig, "ref")
        .or_else(|| {
            [obj_str(orig, "url"), obj_str(locked, "url")]
                .into_iter()
                .flatten()
                .find_map(channel_of_url)
        })
        .map(str::to_owned)
}

/// What the merged checks need from a lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedNixpkgs {
    /// The root input used.
    pub input: String,
    /// All root inputs that lock nixpkgs (more than one gets a warning).
    pub all_inputs: Vec<String>,
    pub rev: String,
    /// The branch; `master` when the lock does not say.
    pub branch: String,
}

/// Reads the locked nixpkgs from a flake.lock's contents.
///
/// # Errors
///
/// When the lock is not valid JSON or has no locked NixOS/nixpkgs input.
pub fn locked_nixpkgs(contents: &str) -> Result<LockedNixpkgs, String> {
    let mut bytes = contents.as_bytes().to_vec();
    let lock: Value =
        simd_json::to_owned_value(&mut bytes).map_err(|e| format!("could not parse: {e}"))?;
    let rev = nixpkgs_rev(&lock).ok_or("no locked nixpkgs revision")?;
    Ok(LockedNixpkgs {
        input: nixpkgs_node(&lock).map_or_else(|| "nixpkgs".into(), |(n, _)| n),
        all_inputs: nixpkgs_inputs(&lock).into_iter().map(|(n, _)| n).collect(),
        rev,
        branch: nixpkgs_ref(&lock).unwrap_or_else(|| "master".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use simd_json::json;

    fn github(owner: &str, rev: &str, r#ref: &str) -> Value {
        json!({
            "locked": { "type": "github", "owner": owner, "repo": "nixpkgs", "rev": rev },
            "original": { "type": "github", "owner": owner, "repo": "nixpkgs", "ref": r#ref }
        })
    }

    #[test]
    fn reads_root_nixpkgs() {
        let lock = json!({
            "nodes": {
                "nixpkgs": github("NixOS", "abc", "nixos-unstable"),
                "root": { "inputs": { "nixpkgs": "nixpkgs" } }
            },
            "root": "root", "version": 7
        });
        assert_eq!(nixpkgs_rev(&lock).as_deref(), Some("abc"));
        assert_eq!(nixpkgs_ref(&lock).as_deref(), Some("nixos-unstable"));
    }

    #[test]
    fn ignores_transitive_nixpkgs() {
        let lock = json!({
            "nodes": {
                "nixpkgs": github("NixOS", "transitive", "x"),
                "nixpkgs_2": github("NixOS", "mine", "nixos-unstable"),
                "dep": { "inputs": { "nixpkgs": "nixpkgs" } },
                "root": { "inputs": { "dep": "dep", "nixpkgs": "nixpkgs_2" } }
            }
        });
        assert_eq!(nixpkgs_rev(&lock).as_deref(), Some("mine"));
    }

    #[test]
    fn prefers_input_named_nixpkgs() {
        let lock = json!({
            "nodes": {
                "a": github("NixOS", "a", "x"),
                "b": github("NixOS", "b", "y"),
                "root": { "inputs": { "aaa": "a", "nixpkgs": "b" } }
            }
        });
        assert_eq!(nixpkgs_rev(&lock).as_deref(), Some("b"));
        let locked = locked_nixpkgs(&lock.encode()).unwrap();
        assert_eq!(locked.input, "nixpkgs");
        assert_eq!(locked.all_inputs.len(), 2);
    }

    #[test]
    fn reads_v5_array_inputs() {
        let lock = json!({
            "nodes": {
                "nixpkgs": github("NixOS", "v5", "master"),
                "root": { "inputs": ["nixpkgs"] }
            }
        });
        assert_eq!(nixpkgs_rev(&lock).as_deref(), Some("v5"));
    }

    #[test]
    fn follows_renamed_nodes_and_git_urls() {
        let lock = json!({
            "nodes": {
                "nixpkgs_3": {
                    "locked": { "type": "git", "url": "https://github.com/NixOS/nixpkgs", "rev": "git" },
                    "original": { "type": "git", "url": "https://github.com/NixOS/nixpkgs", "ref": "nixos-25.11" }
                },
                "root": { "inputs": { "pkgs": "nixpkgs_3" } }
            }
        });
        assert_eq!(nixpkgs_rev(&lock).as_deref(), Some("git"));
        assert_eq!(nixpkgs_ref(&lock).as_deref(), Some("nixos-25.11"));
    }

    #[test]
    fn rejects_forks() {
        let lock = json!({
            "nodes": {
                "nixpkgs": github("someone", "fork", "main"),
                "root": { "inputs": { "nixpkgs": "nixpkgs" } }
            }
        });
        assert_eq!(nixpkgs_rev(&lock), None);
        assert!(locked_nixpkgs(&lock.encode()).is_err());
    }

    #[test]
    fn reads_channel_tarballs() {
        let lock = json!({
            "nodes": {
                "nixpkgs": {
                    "locked": {
                        "type": "tarball",
                        "url": "https://releases.nixos.org/nixos/unstable/nixos-27.05pre1131287.78cc855faf43/nixexprs.tar.zst"
                    },
                    "original": {
                        "type": "tarball",
                        "url": "https://channels.nixos.org/nixos-unstable/nixexprs.tar.zst"
                    }
                },
                "root": { "inputs": { "nixpkgs": "nixpkgs" } }
            }
        });
        assert_eq!(nixpkgs_rev(&lock).as_deref(), Some("78cc855faf43"));
        assert_eq!(nixpkgs_ref(&lock).as_deref(), Some("nixos-unstable"));
        assert_eq!(
            channel_of_url("https://nixos.org/channels/nixos-25.11/nixexprs.tar.xz"),
            Some("nixos-25.11")
        );
    }

    #[test]
    fn defaults_branch_to_master() {
        let lock = json!({
            "nodes": {
                "nixpkgs": { "locked": { "owner": "NixOS", "repo": "nixpkgs", "rev": "r" } },
                "root": { "inputs": { "nixpkgs": "nixpkgs" } }
            }
        });
        assert_eq!(locked_nixpkgs(&lock.encode()).unwrap().branch, "master");
    }
}

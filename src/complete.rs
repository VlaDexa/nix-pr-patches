//! Shell completion candidates for `--pre`/`--post` targets.
//!
//! `clap_complete` only hands a value completer the word being completed, but
//! in completion mode the whole command line is in the process arguments
//! (`nix-pr-patches -- nix-pr-patches <words>...`), so the other flag's
//! target can be read from there.

use crate::flake::{self, ManagedInput, PATCH_PREFIX, Sources};

/// Which flag's value is being completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    Pre,
    Post,
}

impl Flag {
    const fn other(self) -> &'static str {
        match self {
            Self::Pre => "--post",
            Self::Post => "--pre",
        }
    }
}

/// A completion: the value to insert and a description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub value: String,
    pub help: String,
}

/// The words of the command line being completed, from the process
/// arguments in completion mode (everything after `--` and the program
/// name). Empty when not completing.
#[must_use]
pub fn command_line_words(args: &[String]) -> Vec<String> {
    args.iter()
        .position(|a| a == "--")
        .map_or_else(Vec::new, |i| args.iter().skip(i + 2).cloned().collect())
}

/// The last non-empty value given to `flag` (`--flag v` or `--flag=v`).
#[must_use]
pub fn flag_value<'a>(words: &'a [String], flag: &str) -> Option<&'a str> {
    let prefixed = format!("{flag}=");
    let mut value = None;
    for (i, w) in words.iter().enumerate() {
        let v = if w == flag {
            words.get(i + 1).map(String::as_str)
        } else {
            w.strip_prefix(&prefixed)
        };
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            value = Some(v);
        }
    }
    value
}

/// The inputs that can be `flag`'s target given the rest of the command
/// line: with `--post A`, `--pre` targets must sort after A; with `--pre B`,
/// `--post` targets must sort before B. An unresolvable other target does
/// not narrow anything (the command will report it).
fn allowed_targets(sources: &Sources, flag: Flag, words: &[String]) -> Vec<ManagedInput> {
    let inputs = flake::in_application_order(sources.inputs().to_vec());
    let bound = flag_value(words, flag.other())
        .and_then(|t| sources.resolve_target(t).ok())
        .map(|i| i.name.clone());
    let Some(bound) = bound else {
        return inputs;
    };
    inputs
        .into_iter()
        .filter(|i| match flag {
            Flag::Pre => i.name > bound,
            Flag::Post => i.name < bound,
        })
        .collect()
}

/// Completions for `flag`'s target while `current` is being typed, from the
/// inputs of `sources` and the command line `words`. What is offered depends on
/// what is typed:
///
/// - digits: PR numbers (only ones patched by a single input, so they
///   resolve unambiguously), described by their input;
/// - nothing, or a prefix of `nixpkgs-patch-...`: full input names;
/// - anything else: input names without the `nixpkgs-patch-` prefix.
///
/// Candidates are in application order.
#[must_use]
pub fn target_candidates(
    sources: &Sources,
    flag: Flag,
    current: &str,
    words: &[String],
) -> Vec<Candidate> {
    let pr_help = |i: &ManagedInput| i.pr.map_or_else(|| "patch".into(), |n| format!("PR #{n}"));
    let unique_pr = |n: u64| sources.inputs().iter().filter(|i| i.pr == Some(n)).count() == 1;
    let inputs = allowed_targets(sources, flag, words);

    if !current.is_empty() && current.chars().all(|c| c.is_ascii_digit()) {
        return inputs
            .iter()
            .filter_map(|i| Some((i.pr?, i)))
            .filter(|(n, _)| n.to_string().starts_with(current) && unique_pr(*n))
            .map(|(n, i)| Candidate {
                value: n.to_string(),
                help: i.name.clone(),
            })
            .collect();
    }
    let full = current.is_empty()
        || PATCH_PREFIX.starts_with(current)
        || current.starts_with(PATCH_PREFIX);
    inputs
        .iter()
        .map(|i| {
            let value = if full {
                i.name.clone()
            } else {
                i.name[PATCH_PREFIX.len()..].to_owned()
            };
            (value, i)
        })
        .filter(|(value, _)| value.starts_with(current))
        .map(|(value, i)| Candidate {
            value,
            help: pr_help(i),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flake::SourceFile;

    const SRC: &str = r#"{
  inputs = {
    nixpkgs-patch-20000.url = "https://github.com/NixOS/nixpkgs/pull/20000.patch";
    nixpkgs-patch-12345.url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
    nixpkgs-patch-fix-foo.url = "https://github.com/NixOS/nixpkgs/pull/12399.patch";
    nixpkgs-patch-dup-a.url = "https://github.com/NixOS/nixpkgs/pull/777.patch";
    nixpkgs-patch-dup-b.url = "https://github.com/NixOS/nixpkgs/pull/777.patch";
    bcachefs-nixpkgs-patch-1.url = "https://github.com/NixOS/nixpkgs/pull/1.patch";
  };
}
"#;

    fn sources() -> Sources {
        Sources::new(
            vec![SourceFile {
                path: "flake.nix".into(),
                text: SRC.into(),
            }],
            None,
        )
        .unwrap()
    }

    fn words(ws: &[&str]) -> Vec<String> {
        ws.iter().map(|w| (*w).to_owned()).collect()
    }

    fn values(flag: Flag, current: &str, ws: &[&str]) -> Vec<String> {
        target_candidates(&sources(), flag, current, &words(ws))
            .into_iter()
            .map(|c| c.value)
            .collect()
    }

    #[test]
    fn reads_command_line_words() {
        let args = words(&["/bin/x", "--", "nix-pr-patches", "1", "--pre", ""]);
        assert_eq!(command_line_words(&args), ["1", "--pre", ""]);
        assert_eq!(
            command_line_words(&words(&["x", "1"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn finds_flag_values() {
        let ws = words(&["1", "--post", "a", "--pre", ""]);
        assert_eq!(flag_value(&ws, "--post"), Some("a"));
        assert_eq!(flag_value(&ws, "--pre"), None, "empty values do not count");
        assert_eq!(flag_value(&words(&["--post=b"]), "--post"), Some("b"));
    }

    #[test]
    fn full_names_in_application_order() {
        let all = [
            "nixpkgs-patch-12345",
            "nixpkgs-patch-20000",
            "nixpkgs-patch-dup-a",
            "nixpkgs-patch-dup-b",
            "nixpkgs-patch-fix-foo",
        ];
        assert_eq!(values(Flag::Pre, "", &[]), all);
        assert_eq!(values(Flag::Pre, "nixpkgs-p", &[]), all);
        assert_eq!(
            values(Flag::Pre, "nixpkgs-patch-d", &[]),
            ["nixpkgs-patch-dup-a", "nixpkgs-patch-dup-b"]
        );
        let c = &target_candidates(&sources(), Flag::Pre, "", &[])[0];
        assert_eq!(c.help, "PR #12345");
    }

    #[test]
    fn pr_numbers_when_typing_digits() {
        assert_eq!(values(Flag::Pre, "123", &[]), ["12345", "12399"]);
        assert_eq!(
            values(Flag::Pre, "7", &[]),
            Vec::<String>::new(),
            "ambiguous PR numbers are left out"
        );
        let c = &target_candidates(&sources(), Flag::Post, "2", &[])[0];
        assert_eq!(
            (c.value.as_str(), c.help.as_str()),
            ("20000", "nixpkgs-patch-20000")
        );
    }

    #[test]
    fn short_names_otherwise() {
        assert_eq!(values(Flag::Pre, "fix", &[]), ["fix-foo"]);
        assert_eq!(values(Flag::Pre, "dup", &[]), ["dup-a", "dup-b"]);
        assert_eq!(
            values(Flag::Pre, "bcachefs", &[]),
            Vec::<String>::new(),
            "unmanaged inputs"
        );
    }

    #[test]
    fn narrows_by_the_other_flag() {
        // --pre targets must come after the --post target
        assert_eq!(
            values(Flag::Pre, "", &["1", "--post", "20000", "--pre", ""]),
            [
                "nixpkgs-patch-dup-a",
                "nixpkgs-patch-dup-b",
                "nixpkgs-patch-fix-foo"
            ]
        );
        // --post targets must come before the --pre target, in any form
        assert_eq!(
            values(Flag::Post, "", &["1", "--pre=dup-a"]),
            ["nixpkgs-patch-12345", "nixpkgs-patch-20000"]
        );
        assert_eq!(
            values(Flag::Post, "1", &["--pre", "20000", "--post", "1"]),
            ["12345"]
        );
        // an unknown other target narrows nothing
        assert_eq!(values(Flag::Pre, "fix", &["--post", "nope"]), ["fix-foo"]);
    }
}

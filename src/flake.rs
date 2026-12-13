//! Line-based parsing and editing of `flake.nix`.
//!
//! Everything here is pure: functions take the file's lines and return new
//! lines or facts about them. Input blocks are found by their header line
//! (`nixpkgs-patch-... = {` or `nixpkgs-patch-....url = ...`) and their end by
//! brace counting.

/// The prefix of managed patch input names. Inputs whose name does not start
/// with this (e.g. `bcachefs-nixpkgs-patch-429126`) are not managed.
pub const PATCH_PREFIX: &str = "nixpkgs-patch-";

/// The patch url for a PR.
#[must_use]
pub fn patch_url(pr: u64) -> String {
    format!("https://github.com/NixOS/nixpkgs/pull/{pr}.patch")
}

/// The leading whitespace of a line, used to keep indentation consistent.
#[must_use]
pub fn leading_whitespace(s: &str) -> &str {
    let end = s.len() - s.trim_start_matches([' ', '\t']).len();
    &s[..end]
}

/// The net number of opening braces on a line (`{` minus `}`).
#[must_use]
pub fn brace_count(s: &str) -> i64 {
    s.chars().fold(0, |n, c| match c {
        '{' => n + 1,
        '}' => n - 1,
        _ => n,
    })
}

/// The lines of one patch input named `nixpkgs-patch-<name>` for PR `pr`.
/// `indent` is the indentation of entries inside the `inputs` section.
#[must_use]
pub fn input_block(name: &str, pr: u64, indent: &str) -> Vec<String> {
    vec![
        format!("{indent}{PATCH_PREFIX}{name} = {{"),
        format!("{indent}    url = \"{}\";", patch_url(pr)),
        format!("{indent}    flake = false;"),
        format!("{indent}}};"),
    ]
}

/// Whether the flake references the nixpkgs-patcher repository, in any form
/// it can be written (`github:` shorthand, https urls, multiline blocks,
/// pinned refs/revs, renamed inputs).
#[must_use]
pub fn has_nixpkgs_patcher(lines: &[String]) -> bool {
    lines
        .iter()
        .any(|l| l.to_lowercase().contains("gepbird/nixpkgs-patcher"))
}

/// The part of a managed input's name after `nixpkgs-patch-`, if `line`
/// starts a managed input block (modulo indentation).
///
/// Attribute names cannot contain `.`, so `nixpkgs-patch-x.url = ...` names `nixpkgs-patch-x`.
#[must_use]
pub fn patch_name_of_line(line: &str) -> Option<&str> {
    let rest = line
        .trim_start_matches([' ', '\t'])
        .strip_prefix(PATCH_PREFIX)?;
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '=' || c == '{' || c == '.')
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// The index of the line that closes the block opened at `start`.
#[must_use]
pub fn block_stop(lines: &[String], start: usize) -> usize {
    let Some(first) = lines.get(start) else {
        return start;
    };
    let mut depth = brace_count(first);
    let mut i = start;
    while depth > 0 && i + 1 < lines.len() {
        i += 1;
        depth += brace_count(&lines[i]);
    }
    i
}

/// Finds the `inputs = { ... };` section: the line indices of `inputs = {`
/// and of its closing `};`. Nested braces are tracked.
#[must_use]
pub fn find_inputs_section(lines: &[String]) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.contains("inputs = {"))?;
    let mut depth = 0;
    for (i, line) in lines.iter().enumerate().skip(start) {
        depth += brace_count(line);
        if depth == 0 {
            return Some((start, i));
        }
    }
    None
}

/// The PR number of a patch url on `line`
/// (`.../pull/12345.patch` gives `12345`).
#[must_use]
pub fn patch_url_pr_of_line(line: &str) -> Option<u64> {
    line.match_indices("pull/").find_map(|(i, key)| {
        let rest = &line[i + key.len()..];
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 && rest[digits..].starts_with(".patch") {
            rest[..digits].parse().ok()
        } else {
            None
        }
    })
}

/// The contents of the first quoted string after `url` on `line`.
#[must_use]
pub fn url_of_line(line: &str) -> Option<&str> {
    let after = &line[line.find("url")? + 3..];
    let mut parts = after.splitn(3, '"');
    parts.next()?;
    let url = parts.next()?;
    parts.next()?;
    Some(url)
}

/// A managed `nixpkgs-patch-*` input: its full name, the PR it patches (if
/// known), its url (if any) and the inclusive line range of its block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedInput {
    pub name: String,
    pub pr: Option<u64>,
    pub url: Option<String>,
    pub start: usize,
    pub stop: usize,
}

/// All managed inputs in `lines`, in order of appearance. The PR of an input
/// is read from its patch url (names can be arbitrary), falling back to the
/// leading digits of its name.
pub fn find_managed_inputs(lines: &[String]) -> Vec<ManagedInput> {
    let mut inputs = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(name_part) = patch_name_of_line(&lines[i]) else {
            i += 1;
            continue;
        };
        let stop = block_stop(lines, i);
        let block = &lines[i..=stop];
        let pr = block
            .iter()
            .find_map(|l| patch_url_pr_of_line(l))
            .or_else(|| {
                let digits: String = name_part.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            });
        inputs.push(ManagedInput {
            name: format!("{PATCH_PREFIX}{name_part}"),
            pr,
            url: block.iter().find_map(|l| url_of_line(l)).map(str::to_owned),
            start: i,
            stop,
        });
        i = stop + 1;
    }
    inputs
}

/// Whether PR `pr`'s patch url appears in a managed input block. Unmanaged
/// inputs with the same url do not count.
#[must_use]
pub fn patch_url_in_managed_blocks(pr: u64, lines: &[String]) -> bool {
    let url = patch_url(pr);
    find_managed_inputs(lines)
        .iter()
        .any(|inp| lines[inp.start..=inp.stop].iter().any(|l| l.contains(&url)))
}

/// Removes the given inputs' line ranges from `lines`.
#[must_use]
pub fn remove_blocks(lines: &[String], remove: &[ManagedInput]) -> Vec<String> {
    lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !remove.iter().any(|b| b.start <= *i && *i <= b.stop))
        .map(|(_, l)| l.clone())
        .collect()
}

/// The inputs in the order nixpkgs-patcher applies them: by name, as Nix
/// sorts attribute names.
#[must_use]
pub fn in_application_order(mut inputs: Vec<ManagedInput>) -> Vec<ManagedInput> {
    inputs.sort_by(|a, b| a.name.cmp(&b.name));
    inputs
}

/// One line per input for `list`: name, `#PR` (or `-`), url (or `-`), in
/// aligned columns.
pub fn format_list(inputs: &[ManagedInput]) -> Vec<String> {
    let prs: Vec<String> = inputs
        .iter()
        .map(|i| i.pr.map_or_else(|| "-".into(), |n| format!("#{n}")))
        .collect();
    let w = inputs.iter().map(|i| i.name.len()).max().unwrap_or(0);
    let pw = prs.iter().map(String::len).max().unwrap_or(0);
    inputs
        .iter()
        .zip(&prs)
        .map(|(i, p)| {
            format!(
                "{:w$}  {p:pw$}  {}",
                i.name,
                i.url.as_deref().unwrap_or("-")
            )
        })
        .collect()
}

/// The result of adding a patch input.
#[derive(Debug, PartialEq, Eq)]
pub enum AddResult {
    /// The PR's patch url is already in a managed input.
    Present(String),
    /// The new lines; `renamed` is the `--pre` target's `(old, new)` name if
    /// it had to be renamed.
    Added {
        lines: Vec<String>,
        name: String,
        renamed: Option<(String, String)>,
    },
}

/// Adds the input `nixpkgs-patch-<name>` for PR `pr` at the end of the
/// `inputs` section, unless the PR's url is already in a managed input.
///
/// # Errors
///
/// When there is no `inputs = {` section.
pub fn apply_patch(name: &str, pr: u64, lines: &[String]) -> Result<AddResult, String> {
    if patch_url_in_managed_blocks(pr, lines) {
        return Ok(AddResult::Present(patch_url(pr)));
    }
    let (_, stop) = find_inputs_section(lines).ok_or("no `inputs = {` section found")?;
    // entries are indented two more spaces than the section's closing brace
    let indent = format!("{}  ", leading_whitespace(&lines[stop]));
    let mut new = lines[..stop].to_vec();
    new.extend(input_block(name, pr, &indent));
    new.extend_from_slice(&lines[stop..]);
    Ok(AddResult::Added {
        lines: new,
        name: format!("{PATCH_PREFIX}{name}"),
        renamed: None,
    })
}

/// The input `target` refers to: a PR number (matched against the inputs'
/// PRs, then the name `nixpkgs-patch-<target>`) or an input name, with or
/// without the `nixpkgs-patch-` prefix.
///
/// # Errors
///
/// When no managed input matches, or a PR number matches several inputs
/// and none of them is named after it.
pub fn resolve_target<'a>(
    inputs: &'a [ManagedInput],
    target: &str,
) -> Result<&'a ManagedInput, String> {
    let full = format!("{PATCH_PREFIX}{target}");
    let by_name: Vec<_> = inputs
        .iter()
        .filter(|i| i.name == target || i.name == full)
        .collect();
    let by_pr: Vec<_> = target.parse::<u64>().map_or_else(
        |_| vec![],
        |n| inputs.iter().filter(|i| i.pr == Some(n)).collect(),
    );
    match (by_pr.as_slice(), by_name.as_slice()) {
        ([i], _) | ([] | [_, _, ..], [i]) => Ok(i),
        ([_, _, ..], _) => Err(format!(
            "PR {target} is patched by several inputs ({}), name one of them",
            by_pr
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        _ => Err(format!(
            "no nixpkgs-patch input matching `{target}` in flake.nix"
        )),
    }
}

/// Resolves the `--post` and `--pre` targets. With both, the `--post` target
/// must be applied before the `--pre` one.
///
/// # Errors
///
/// When a target is unknown or ambiguous, or the `--post` target is not
/// applied before the `--pre` one.
pub fn resolve_order<'a>(
    inputs: &'a [ManagedInput],
    post: Option<&str>,
    pre: Option<&str>,
) -> Result<(Option<&'a ManagedInput>, Option<&'a ManagedInput>), String> {
    let a = post.map(|t| resolve_target(inputs, t)).transpose()?;
    let b = pre.map(|t| resolve_target(inputs, t)).transpose()?;
    if let (Some(a), Some(b)) = (a, b)
        && a.name >= b.name
    {
        return Err(format!(
            "{} is not applied before {}, so nothing can go after the first and before the second",
            a.name, b.name
        ));
    }
    Ok((a, b))
}

/// Adds the input for PR `pr` (named after `name`) so that it is applied
/// after the input `post` refers to and before the one `pre` refers to.
///
/// nixpkgs-patcher applies patches by name, so the name is the first that
/// sorts right and is free of:
///
/// 1. `nixpkgs-patch-<name>`;
/// 2. `<post>-1-<name>` (sorts right after the `--post` target);
/// 3. `<pre>-0-<name>`, renaming the `--pre` target to `<pre>-1`.
///
/// The block goes directly above the `--pre` target, or else directly below
/// the `--post` target.
///
/// # Errors
///
/// When a target is unknown or ambiguous, the `--post` target is not
/// applied before the `--pre` one, neither is given, or no name is free.
pub fn apply_patch_ordered(
    name: &str,
    pr: u64,
    post: Option<&str>,
    pre: Option<&str>,
    lines: &[String],
) -> Result<AddResult, String> {
    if patch_url_in_managed_blocks(pr, lines) {
        return Ok(AddResult::Present(patch_url(pr)));
    }
    let inputs = find_managed_inputs(lines);
    let (a, b) = resolve_order(&inputs, post, pre)?;
    if a.is_none() && b.is_none() {
        return Err("no --pre or --post target".into());
    }
    let taken = |n: &str| inputs.iter().any(|i| i.name == n);
    let fits = |n: &str| {
        !taken(n) && a.is_none_or(|a| a.name.as_str() < n) && b.is_none_or(|b| n < b.name.as_str())
    };
    let plain = format!("{PATCH_PREFIX}{name}");
    let after_post = a.map(|a| format!("{}-1-{name}", a.name));
    let (new_name, renamed) = if fits(&plain) {
        (plain, None)
    } else if let Some(n) = after_post.filter(|n| fits(n)) {
        (n, None)
    } else if let Some(b) = b {
        let renamed = (b.name.clone(), format!("{}-1", b.name));
        (format!("{}-0-{name}", b.name), Some(renamed))
    } else {
        return Err(format!(
            "no free name for the new input after {}",
            a.map_or("?", |a| &a.name)
        ));
    };
    if taken(&new_name) {
        return Err(format!("an input named {new_name} already exists"));
    }
    if let Some((_, n)) = &renamed
        && taken(n)
    {
        return Err(format!("an input named {n} already exists"));
    }
    let suffix = &new_name[PATCH_PREFIX.len()..];
    let mut new = Vec::with_capacity(lines.len() + 4);
    match (b, a) {
        (Some(t), _) => {
            let header = &lines[t.start];
            let indent = leading_whitespace(header);
            new.extend_from_slice(&lines[..t.start]);
            new.extend(input_block(suffix, pr, indent));
            match &renamed {
                None => new.push(header.clone()),
                Some((old, renamed)) => {
                    new.push(format!(
                        "{indent}{renamed}{}",
                        &header[indent.len() + old.len()..]
                    ));
                }
            }
            new.extend_from_slice(&lines[t.start + 1..]);
        }
        (None, Some(t)) => {
            let indent = leading_whitespace(&lines[t.start]);
            new.extend_from_slice(&lines[..=t.stop]);
            new.extend(input_block(suffix, pr, indent));
            new.extend_from_slice(&lines[t.stop + 1..]);
        }
        (None, None) => unreachable!("checked above"),
    }
    Ok(AddResult::Added {
        lines: new,
        name: new_name,
        renamed,
    })
}

/// Whether `c` can appear in an unquoted Nix identifier.
#[must_use]
pub const fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '\'')
}

/// Whether `word` occurs in `s` as a whole identifier.
#[must_use]
pub fn contains_ident(s: &str, word: &str) -> bool {
    s.match_indices(word).any(|(i, w)| {
        let before = s[..i].chars().next_back().is_some_and(is_ident_char);
        let after = s[i + w.len()..].chars().next().is_some_and(is_ident_char);
        !before && !after
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &[&str]) -> Vec<String> {
        s.iter().map(std::string::ToString::to_string).collect()
    }

    fn dummy_flake() -> Vec<String> {
        lines(&[
            "{",
            "  description = \"Test flake\";",
            "  inputs = {",
            "    nixpkgs.url = \"github:NixOS/nixpkgs/nixos-unstable\";",
            "    flake-utils.url = \"github:numtide/flake-utils\";",
            "  };",
            "  outputs = { ... }: { };",
            "}",
        ])
    }

    fn with_patch() -> Vec<String> {
        lines(&[
            "{",
            "  inputs = {",
            "    nixpkgs.url = \"github:NixOS/nixpkgs\";",
            "    nixpkgs-patch-12345 = {",
            "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";",
            "        flake = false;",
            "    };",
            "  };",
            "}",
        ])
    }

    /// Managed inputs in several forms plus an unmanaged one.
    fn list_lines() -> Vec<String> {
        lines(&[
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
            "}",
        ])
    }

    fn added(r: Result<AddResult, String>) -> (Vec<String>, String, Option<(String, String)>) {
        match r {
            Ok(AddResult::Added {
                lines,
                name,
                renamed,
            }) => (lines, name, renamed),
            other => panic!("expected an added input, got {other:?}"),
        }
    }

    fn names_in_order(ls: &[String]) -> Vec<String> {
        in_application_order(find_managed_inputs(ls))
            .into_iter()
            .map(|i| i.name)
            .collect()
    }

    fn pos(ls: &[String], line: &str) -> usize {
        ls.iter()
            .position(|l| l == line)
            .unwrap_or_else(|| panic!("no line {line:?}"))
    }

    #[test]
    fn add_inserts_block_at_end_of_inputs() {
        let (ls, name, renamed) = added(apply_patch("12345", 12345, &dummy_flake()));
        assert_eq!(name, "nixpkgs-patch-12345");
        assert_eq!(renamed, None);
        let i = pos(&ls, "    nixpkgs-patch-12345 = {");
        assert_eq!(
            ls[i..i + 5],
            lines(&[
                "    nixpkgs-patch-12345 = {",
                "        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";",
                "        flake = false;",
                "    };",
                "  };",
            ])
        );
        assert_eq!(i, 5, "after the existing inputs");
    }

    #[test]
    fn add_custom_name_keeps_pr_url() {
        let (ls, name, _) = added(apply_patch("bump-libfoo", 12345, &dummy_flake()));
        assert_eq!(name, "nixpkgs-patch-bump-libfoo");
        assert!(ls.contains(&"    nixpkgs-patch-bump-libfoo = {".into()));
        assert!(ls.contains(
            &"        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";".into()
        ));
    }

    #[test]
    fn add_present_by_url() {
        assert_eq!(
            apply_patch("12345", 12345, &with_patch()),
            Ok(AddResult::Present(patch_url(12345)))
        );
        // also under a custom name
        let mut ls = with_patch();
        ls[3] = "    nixpkgs-patch-mine = {".into();
        assert!(matches!(
            apply_patch("12345", 12345, &ls),
            Ok(AddResult::Present(_))
        ));
    }

    #[test]
    fn add_ignores_unmanaged_inputs_with_same_url() {
        let ls = lines(&[
            "{",
            "  inputs = {",
            "    my-patch.url = \"https://github.com/NixOS/nixpkgs/pull/4242.patch\";",
            "    bcachefs-nixpkgs-patch-429126 = {",
            "        url = \"https://github.com/NixOS/nixpkgs/pull/429126.patch\";",
            "    };",
            "  };",
            "}",
        ]);
        let (out, _, _) = added(apply_patch("4242", 4242, &ls));
        assert!(out.contains(&"    nixpkgs-patch-4242 = {".into()));
        let (out, _, _) = added(apply_patch("429126", 429_126, &ls));
        assert!(out.contains(&"    nixpkgs-patch-429126 = {".into()));
    }

    #[test]
    fn add_without_inputs_section_errors() {
        assert!(apply_patch("1", 1, &lines(&["{", "  outputs = _: { };", "}"])).is_err());
    }

    #[test]
    fn detects_nixpkgs_patcher_in_any_form() {
        for l in [
            "    nixpkgs-patcher.url = \"github:gepbird/nixpkgs-patcher\";",
            "    patcher.url = \"https://github.com/gepbird/nixpkgs-patcher/archive/main.tar.gz\";",
            "      url = \"github:GepBird/nixpkgs-patcher?ref=v1\";",
        ] {
            assert!(has_nixpkgs_patcher(&lines(&["{", l, "}"])), "{l}");
        }
        assert!(!has_nixpkgs_patcher(&dummy_flake()));
    }

    #[test]
    fn finds_managed_inputs_in_all_forms() {
        let inputs = find_managed_inputs(&list_lines());
        let names: Vec<_> = inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "nixpkgs-patch-20000",
                "nixpkgs-patch-12345",
                "nixpkgs-patch-fix-foo"
            ]
        );
        assert_eq!((inputs[0].start, inputs[0].stop), (2, 5));
        assert_eq!(inputs[2].pr, None);
        assert_eq!(
            inputs[2].url.as_deref(),
            Some("https://github.com/NixOS/nixpkgs/commit/abc.diff")
        );
    }

    #[test]
    fn pr_comes_from_url_then_name() {
        let ls = lines(&[
            "    nixpkgs-patch-bump-libfoo = {",
            "        url = \"https://github.com/NixOS/nixpkgs/pull/777.patch\";",
            "    };",
            "    nixpkgs-patch-single.url = \"https://github.com/NixOS/nixpkgs/pull/888.patch\";",
            "    nixpkgs-patch-999 = {",
            "        url = \"https://example.com/x.diff\";",
            "    };",
        ]);
        let prs: Vec<_> = find_managed_inputs(&ls).iter().map(|i| i.pr).collect();
        assert_eq!(prs, [Some(777), Some(888), Some(999)]);
    }

    #[test]
    fn removes_blocks() {
        let ls = list_lines();
        let inputs = find_managed_inputs(&ls);
        let out = remove_blocks(&ls, &inputs[..2]);
        assert_eq!(names_in_order(&out), ["nixpkgs-patch-fix-foo"]);
        assert!(
            out.iter()
                .any(|l| l.contains("bcachefs-nixpkgs-patch-429126"))
        );
        assert_eq!(out.len(), ls.len() - 8);
        assert_eq!(remove_blocks(&ls, &[]), ls);
    }

    #[test]
    fn list_is_in_application_order_and_aligned() {
        let inputs = in_application_order(find_managed_inputs(&list_lines()));
        assert_eq!(
            format_list(&inputs),
            [
                "nixpkgs-patch-12345    #12345  https://github.com/NixOS/nixpkgs/pull/12345.patch",
                "nixpkgs-patch-20000    #20000  https://github.com/NixOS/nixpkgs/pull/20000.patch",
                "nixpkgs-patch-fix-foo  -       https://github.com/NixOS/nixpkgs/commit/abc.diff",
            ]
        );
    }

    #[test]
    fn resolves_targets() {
        let inputs = find_managed_inputs(&list_lines());
        let name = |t: &str| resolve_target(&inputs, t).ok().map(|i| i.name.clone());
        assert_eq!(name("12345").as_deref(), Some("nixpkgs-patch-12345"));
        assert_eq!(name("fix-foo").as_deref(), Some("nixpkgs-patch-fix-foo"));
        assert_eq!(
            name("nixpkgs-patch-20000").as_deref(),
            Some("nixpkgs-patch-20000")
        );
        assert_eq!(name("429126"), None, "unmanaged inputs are not targets");
        assert_eq!(name("1"), None);
    }

    #[test]
    fn pre_nests_under_target_and_renames_it() {
        let (ls, name, renamed) = added(apply_patch_ordered(
            "99999",
            99999,
            None,
            Some("12345"),
            &list_lines(),
        ));
        assert_eq!(name, "nixpkgs-patch-12345-0-99999");
        assert_eq!(
            renamed,
            Some(("nixpkgs-patch-12345".into(), "nixpkgs-patch-12345-1".into()))
        );
        let i = pos(&ls, "    nixpkgs-patch-12345-0-99999 = {");
        assert_eq!(pos(&ls, "    nixpkgs-patch-12345-1 = {"), i + 4);
        assert_eq!(
            names_in_order(&ls),
            [
                "nixpkgs-patch-12345-0-99999",
                "nixpkgs-patch-12345-1",
                "nixpkgs-patch-20000",
                "nixpkgs-patch-fix-foo"
            ]
        );
        // a second --pre on the same PR still lands right before it
        let (ls2, name2, _) = added(apply_patch_ordered(
            "88888",
            88888,
            None,
            Some("12345"),
            &ls,
        ));
        assert_eq!(name2, "nixpkgs-patch-12345-1-0-88888");
        assert_eq!(
            names_in_order(&ls2)[..3],
            [
                "nixpkgs-patch-12345-0-99999",
                "nixpkgs-patch-12345-1-0-88888",
                "nixpkgs-patch-12345-1-1"
            ]
        );
    }

    #[test]
    fn pre_keeps_plain_name_when_it_sorts_first() {
        let (ls, name, renamed) = added(apply_patch_ordered(
            "100",
            100,
            None,
            Some("20000"),
            &list_lines(),
        ));
        assert_eq!((name.as_str(), renamed), ("nixpkgs-patch-100", None));
        assert_eq!(
            pos(&ls, "    nixpkgs-patch-20000 = {"),
            pos(&ls, "    nixpkgs-patch-100 = {") + 4
        );
    }

    #[test]
    fn post_keeps_plain_name_and_goes_below_target() {
        let (ls, name, renamed) = added(apply_patch_ordered(
            "99999",
            99999,
            Some("12345"),
            None,
            &list_lines(),
        ));
        assert_eq!((name.as_str(), renamed), ("nixpkgs-patch-99999", None));
        assert_eq!(
            pos(&ls, "    nixpkgs-patch-99999 = {"),
            pos(&ls, "    nixpkgs-patch-12345 = {") + 4
        );
    }

    #[test]
    fn post_nests_after_target() {
        let (ls, name, renamed) = added(apply_patch_ordered(
            "100",
            100,
            Some("20000"),
            None,
            &list_lines(),
        ));
        assert_eq!(
            (name.as_str(), renamed),
            ("nixpkgs-patch-20000-1-100", None)
        );
        assert_eq!(
            names_in_order(&ls),
            [
                "nixpkgs-patch-12345",
                "nixpkgs-patch-20000",
                "nixpkgs-patch-20000-1-100",
                "nixpkgs-patch-fix-foo"
            ]
        );
    }

    #[test]
    fn post_and_pre_go_between() {
        let ls = list_lines();
        let (_, n1, r1) = added(apply_patch_ordered(
            "15000",
            15000,
            Some("12345"),
            Some("20000"),
            &ls,
        ));
        assert_eq!((n1.as_str(), r1), ("nixpkgs-patch-15000", None));
        let (ls2, n2, r2) = added(apply_patch_ordered(
            "99999",
            99999,
            Some("12345"),
            Some("20000"),
            &ls,
        ));
        assert_eq!((n2.as_str(), r2), ("nixpkgs-patch-12345-1-99999", None));
        assert_eq!(
            pos(&ls2, "    nixpkgs-patch-20000 = {"),
            pos(&ls2, "    nixpkgs-patch-12345-1-99999 = {") + 4
        );
        // the pre target's name starts with the post target's: rename it
        let nested = lines(&[
            "  inputs = {",
            "    nixpkgs-patch-5 = {",
            "        url = \"https://github.com/NixOS/nixpkgs/pull/5.patch\";",
            "    };",
            "    nixpkgs-patch-5-1 = {",
            "        url = \"https://github.com/NixOS/nixpkgs/pull/6.patch\";",
            "    };",
            "  };",
        ]);
        let (ls3, n3, r3) = added(apply_patch_ordered(
            "77777",
            77777,
            Some("5"),
            Some("6"),
            &nested,
        ));
        assert_eq!(n3, "nixpkgs-patch-5-1-0-77777");
        assert_eq!(
            r3,
            Some(("nixpkgs-patch-5-1".into(), "nixpkgs-patch-5-1-1".into()))
        );
        assert_eq!(
            names_in_order(&ls3),
            [
                "nixpkgs-patch-5",
                "nixpkgs-patch-5-1-0-77777",
                "nixpkgs-patch-5-1-1"
            ]
        );
    }

    #[test]
    fn ordered_errors() {
        let ls = list_lines();
        assert!(apply_patch_ordered("1", 1, None, Some("424242"), &ls).is_err());
        assert!(apply_patch_ordered("1", 1, Some("20000"), Some("12345"), &ls).is_err());
        assert_eq!(
            apply_patch_ordered("20000", 20000, None, Some("12345"), &ls),
            Ok(AddResult::Present(patch_url(20000)))
        );
    }

    #[test]
    fn contains_whole_identifiers_only() {
        assert!(contains_ident(
            "inputs.nixpkgs-patch-1 x",
            "nixpkgs-patch-1"
        ));
        assert!(!contains_ident("nixpkgs-patch-12 = {", "nixpkgs-patch-1"));
        assert!(!contains_ident("nixpkgs-patch-1-1 = {", "nixpkgs-patch-1"));
    }
}

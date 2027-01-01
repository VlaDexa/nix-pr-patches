//! Parsing and editing `flake.nix` with rnix.
//!
//! The flake is parsed into a lossless syntax tree; edits are splices at the
//! byte ranges of its nodes, so everything outside an edit (formatting,
//! comments) is kept as written. Inputs can be written as an
//! `inputs = { ... };` block or as top-level `inputs.<name>... = ...;`
//! entries, and one input can be spread over several entries
//! (`x.url = ...; x.flake = false;`).

use rnix::ast::{self, AstNode, HasEntry, InterpolPart};
use std::ops::Range;

/// The prefix of managed patch input names. Inputs whose name does not start
/// with this (e.g. `bcachefs-nixpkgs-patch-429126`) are not managed.
pub const PATCH_PREFIX: &str = "nixpkgs-patch-";

/// The patch url for a PR.
#[must_use]
pub fn patch_url(pr: u64) -> String {
    format!("https://github.com/NixOS/nixpkgs/pull/{pr}.patch")
}

/// The PR number of a nixpkgs PR patch url: `.../pull/12345.patch`, or
/// `.../pull/12345.diff` as nixpkgs-patcher's README writes them.
#[must_use]
pub fn pr_of_patch_url(url: &str) -> Option<u64> {
    url.match_indices("pull/").find_map(|(i, key)| {
        let rest = &url[i + key.len()..];
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let suffix = &rest[digits..];
        if digits > 0 && (suffix.starts_with(".patch") || suffix.starts_with(".diff")) {
            rest[..digits].parse().ok()
        } else {
            None
        }
    })
}

/// Whether the flake references the nixpkgs-patcher repository, in any form
/// it can be written (`github:` shorthand, https urls, multiline blocks,
/// pinned refs/revs, renamed inputs).
#[must_use]
pub fn has_nixpkgs_patcher(src: &str) -> bool {
    src.to_lowercase().contains("gepbird/nixpkgs-patcher")
}

/// Whether `c` can appear in an unquoted Nix identifier.
#[must_use]
pub const fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '\'')
}

/// Whether `word` is used as an identifier anywhere in `src` (an attribute
/// name or a variable), ignoring strings and comments.
#[must_use]
pub fn mentions_ident(src: &str, word: &str) -> bool {
    rnix::tokenize(src).any(|(kind, text)| kind == rnix::SyntaxKind::TOKEN_IDENT && text == word)
}

/// A managed `nixpkgs-patch-*` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedInput {
    pub name: String,
    /// The PR it patches: from its patch url, else the leading digits of its
    /// name after the prefix.
    pub pr: Option<u64>,
    /// Its url, if written as a plain string.
    pub url: Option<String>,
    /// Byte ranges of the entries that define it, in source order.
    pub entries: Vec<Range<usize>>,
    /// Byte ranges of its name in each entry's attribute path.
    pub name_ranges: Vec<Range<usize>>,
    /// Written as top-level `inputs.<name>...` rather than inside `inputs = { }`.
    pub flat: bool,
}

/// Where `add` puts a new input when no order is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AppendPoint {
    /// Before the closing brace of the `inputs = { ... }` block at this
    /// offset, with entries indented by `indent`.
    Block { close: usize, indent: String },
    /// After the top-level `inputs.<name>...` entry ending at this offset.
    Flat { after: usize },
}

/// The flake's managed inputs and where new ones go.
#[derive(Debug, Clone)]
pub struct Flake {
    pub inputs: Vec<ManagedInput>,
    append: Option<AppendPoint>,
}

fn range(node: &impl AstNode) -> Range<usize> {
    let r = node.syntax().text_range();
    usize::from(r.start())..usize::from(r.end())
}

/// The value of a string without interpolations.
fn static_str(s: &ast::Str) -> Option<String> {
    match s.normalized_parts().as_slice() {
        [] => Some(String::new()),
        [InterpolPart::Literal(t)] => Some(t.clone()),
        _ => None,
    }
}

/// The name of a static attribute (`foo` or `"foo"`).
fn attr_name(a: &ast::Attr) -> Option<String> {
    match a {
        ast::Attr::Ident(i) => i.ident_token().map(|t| t.text().to_owned()),
        ast::Attr::Str(s) => static_str(s),
        ast::Attr::Dynamic(_) => None,
    }
}

/// The static `url = "..."` of an input given as an attribute set.
fn url_in_set(set: &ast::AttrSet) -> Option<String> {
    set.attrpath_values().find_map(|e| {
        let attrs: Vec<_> = e.attrpath()?.attrs().collect();
        match (attrs.as_slice(), e.value()?) {
            ([a], ast::Expr::Str(s)) if attr_name(a).as_deref() == Some("url") => static_str(&s),
            _ => None,
        }
    })
}

/// The indentation of the line containing `pos`.
fn line_indent(src: &str, pos: usize) -> &str {
    let start = line_start(src, pos);
    let line = &src[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn line_start(src: &str, pos: usize) -> usize {
    src[..pos].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end(src: &str, pos: usize) -> usize {
    src[pos..].find('\n').map_or(src.len(), |i| pos + i)
}

impl Flake {
    /// Parses `src`.
    ///
    /// # Errors
    ///
    /// When `src` is not valid Nix or not an attribute set.
    pub fn parse(src: &str) -> Result<Self, String> {
        let root = rnix::Root::parse(src)
            .ok()
            .map_err(|e| format!("could not parse: {e}"))?;
        let Some(ast::Expr::AttrSet(top)) = root.expr() else {
            return Err("not an attribute set".into());
        };
        let mut flake = Self {
            inputs: Vec::new(),
            append: None,
        };
        for entry in top.attrpath_values() {
            let Some(attrpath) = entry.attrpath() else {
                continue;
            };
            let attrs: Vec<_> = attrpath.attrs().collect();
            if attrs.first().and_then(attr_name).as_deref() != Some("inputs") {
                continue;
            }
            match (attrs.len(), entry.value()) {
                (1, Some(ast::Expr::AttrSet(set))) => {
                    if let Some(close) = set.r_curly_token() {
                        let close = usize::from(close.text_range().start());
                        let indent = set.attrpath_values().next().map_or_else(
                            || format!("{}  ", line_indent(src, close)),
                            |first| line_indent(src, range(&first).start).to_owned(),
                        );
                        flake.append = Some(AppendPoint::Block { close, indent });
                    }
                    for inner in set.attrpath_values() {
                        let Some(path) = inner.attrpath() else {
                            continue;
                        };
                        let inner_attrs: Vec<_> = path.attrs().collect();
                        flake.add_entry(&inner, &inner_attrs, false);
                    }
                }
                (n, _) if n >= 2 => {
                    flake.append = Some(AppendPoint::Flat {
                        after: range(&entry).end,
                    });
                    flake.add_entry(&entry, &attrs[1..], true);
                }
                _ => {}
            }
        }
        Ok(flake)
    }

    /// Records an entry whose attribute path (after `inputs`) is `attrs`.
    fn add_entry(&mut self, entry: &ast::AttrpathValue, attrs: &[ast::Attr], flat: bool) {
        let Some(name_attr) = attrs.first() else {
            return;
        };
        let Some(name) = attr_name(name_attr).filter(|n| n.starts_with(PATCH_PREFIX)) else {
            return;
        };
        let rest: Vec<_> = attrs[1..].iter().map(attr_name).collect();
        let url = match (rest.as_slice(), entry.value()) {
            ([], Some(ast::Expr::AttrSet(set))) => url_in_set(&set),
            ([Some(u)], Some(ast::Expr::Str(s))) if u == "url" => static_str(&s),
            _ => None,
        };
        let i = self
            .inputs
            .iter()
            .position(|i| i.name == name)
            .unwrap_or_else(|| {
                self.inputs.push(ManagedInput {
                    name: name.clone(),
                    pr: None,
                    url: None,
                    entries: vec![],
                    name_ranges: vec![],
                    flat,
                });
                self.inputs.len() - 1
            });
        let input = &mut self.inputs[i];
        input.entries.push(range(entry));
        input.name_ranges.push(range(name_attr));
        if input.url.is_none() {
            input.url = url;
        }
        input.pr = input.url.as_deref().and_then(pr_of_patch_url).or_else(|| {
            let digits: String = input.name[PATCH_PREFIX.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse().ok()
        });
    }

    /// The url of the managed input whose url is PR `pr`'s patch (or diff).
    /// Unmanaged inputs with the same url do not count.
    #[must_use]
    pub fn pr_patch_url(&self, pr: u64) -> Option<&str> {
        self.inputs
            .iter()
            .filter_map(|i| i.url.as_deref())
            .find(|u| pr_of_patch_url(u) == Some(pr))
    }
}

/// The managed inputs of `src`, in source order.
///
/// # Errors
///
/// When `src` cannot be parsed.
pub fn find_managed_inputs(src: &str) -> Result<Vec<ManagedInput>, String> {
    Flake::parse(src).map(|f| f.inputs)
}

/// The lines of one patch input named `nixpkgs-patch-<name>` for PR `pr`,
/// at indentation `indent`, as a top-level `inputs.` entry if `flat`.
#[must_use]
pub fn input_block(name: &str, pr: u64, indent: &str, flat: bool) -> String {
    let prefix = if flat { "inputs." } else { "" };
    format!(
        "{indent}{prefix}{PATCH_PREFIX}{name} = {{\n\
         {indent}    url = \"{url}\";\n\
         {indent}    flake = false;\n\
         {indent}}};\n",
        url = patch_url(pr)
    )
}

/// Inserts `block` (whole lines) before the line holding `pos`, or right at
/// `pos` on a new line if something precedes it on its line.
fn insert_before(src: &str, pos: usize, block: &str) -> (usize, String) {
    let ls = line_start(src, pos);
    if src[ls..pos].trim().is_empty() {
        (ls, block.to_owned())
    } else {
        (pos, format!("\n{block}{}", line_indent(src, pos)))
    }
}

/// Inserts `block` (whole lines) after the line holding `pos`.
fn insert_after(src: &str, pos: usize, block: &str) -> (usize, String) {
    let le = line_end(src, pos);
    if le == src.len() {
        (le, format!("\n{}", block.trim_end_matches('\n')))
    } else if src[pos..le].trim().is_empty() {
        (le + 1, block.to_owned())
    } else {
        (pos, format!("\n{}", block.trim_end_matches('\n')))
    }
}

/// Applies non-overlapping replacements to `src`. An insertion at the start
/// of a replaced range goes before the replacement.
fn splice(src: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|(r, _)| std::cmp::Reverse((r.start, r.end)));
    let mut out = src.to_owned();
    for (r, text) in edits {
        out.replace_range(r, &text);
    }
    out
}

/// Removes the given inputs (all their entries) from `src`. Entries on
/// lines of their own take their whole lines with them.
#[must_use]
pub fn remove_inputs(src: &str, remove: &[ManagedInput]) -> String {
    let edits = remove
        .iter()
        .flat_map(|i| &i.entries)
        .map(|r| {
            let ls = line_start(src, r.start);
            let le = line_end(src, r.end);
            if src[ls..r.start].trim().is_empty() && src[r.end..le].trim().is_empty() {
                (ls..(le + 1).min(src.len()), String::new())
            } else {
                (r.clone(), String::new())
            }
        })
        .collect();
    splice(src, edits)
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
#[must_use]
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
    /// The PR is already patched by a managed input with this url.
    Present(String),
    /// The new flake text; `renamed` is the `--pre` target's `(old, new)`
    /// name if it had to be renamed.
    Added {
        text: String,
        name: String,
        renamed: Option<(String, String)>,
    },
}

/// Adds the input `nixpkgs-patch-<name>` for PR `pr` after the existing
/// inputs, unless the PR's url is already in a managed input.
///
/// # Errors
///
/// When `src` cannot be parsed or has no inputs to add to, or the name is
/// taken.
pub fn apply_patch(name: &str, pr: u64, src: &str) -> Result<AddResult, String> {
    let flake = Flake::parse(src)?;
    if let Some(url) = flake.pr_patch_url(pr) {
        return Ok(AddResult::Present(url.to_owned()));
    }
    let full = format!("{PATCH_PREFIX}{name}");
    if flake.inputs.iter().any(|i| i.name == full) {
        return Err(format!("an input named {full} already exists"));
    }
    let (at, text) = match flake.append.ok_or("no inputs found")? {
        AppendPoint::Block { close, indent } => {
            insert_before(src, close, &input_block(name, pr, &indent, false))
        }
        AppendPoint::Flat { after } => {
            let indent = line_indent(src, after).to_owned();
            insert_after(src, after, &input_block(name, pr, &indent, true))
        }
    };
    Ok(AddResult::Added {
        text: splice(src, vec![(at..at, text)]),
        name: full,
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
/// 3. `<pre>-0-<name>`, renaming the `--pre` target to `<pre>-1` (in every
///    entry that defines it).
///
/// The input goes directly above the `--pre` target, or else directly below
/// the `--post` target, written in the same style (block or `inputs.`).
///
/// # Errors
///
/// When `src` cannot be parsed, a target is unknown or ambiguous, the
/// `--post` target is not applied before the `--pre` one, neither is given,
/// or no name is free.
pub fn apply_patch_ordered(
    name: &str,
    pr: u64,
    post: Option<&str>,
    pre: Option<&str>,
    src: &str,
) -> Result<AddResult, String> {
    let flake = Flake::parse(src)?;
    if let Some(url) = flake.pr_patch_url(pr) {
        return Ok(AddResult::Present(url.to_owned()));
    }
    let inputs = &flake.inputs;
    let (a, b) = resolve_order(inputs, post, pre)?;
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
    let mut edits = Vec::new();
    match (b, a) {
        (Some(t), _) => {
            let first = t.entries[0].start;
            let block = input_block(suffix, pr, line_indent(src, first), t.flat);
            let (at, text) = insert_before(src, first, &block);
            edits.push((at..at, text));
            if let Some((_, new)) = &renamed {
                edits.extend(t.name_ranges.iter().map(|r| (r.clone(), new.clone())));
            }
        }
        (None, Some(t)) => {
            let last = t.entries[t.entries.len() - 1].end;
            let block = input_block(suffix, pr, line_indent(src, t.entries[0].start), t.flat);
            let (at, text) = insert_after(src, last, &block);
            edits.push((at..at, text));
        }
        (None, None) => unreachable!("checked above"),
    }
    Ok(AddResult::Added {
        text: splice(src, edits),
        name: new_name,
        renamed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMMY: &str = r#"{
  description = "Test flake";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };
  outputs = { ... }: { };
}
"#;

    const WITH_PATCH: &str = r#"{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs";
    nixpkgs-patch-12345 = {
        url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
        flake = false;
    };
  };
}
"#;

    /// Managed inputs in several forms plus an unmanaged one.
    const LIST: &str = r#"{
  inputs = {
    nixpkgs-patch-20000 = {
        url = "https://github.com/NixOS/nixpkgs/pull/20000.patch";
        flake = false;
    };
    bcachefs-nixpkgs-patch-429126.url = "https://github.com/NixOS/nixpkgs/pull/429126.patch";
    nixpkgs-patch-12345 = {
        url = "https://github.com/NixOS/nixpkgs/pull/12345.patch";
        flake = false;
    };
    nixpkgs-patch-fix-foo.url = "https://github.com/NixOS/nixpkgs/commit/abc.diff";
  };
}
"#;

    /// Top-level `inputs.<name>` entries, comments with braces, an input
    /// spread over two entries and a quoted name.
    const FLAT: &str = r#"{
  # inputs { are } written flat here
  inputs.nixpkgs.url = "github:NixOS/nixpkgs";
  inputs.nixpkgs-patch-20000.url = "https://github.com/NixOS/nixpkgs/pull/20000.patch";
  inputs.nixpkgs-patch-20000.flake = false;
  inputs."nixpkgs-patch-12345" = {
    url = "https://github.com/NixOS/nixpkgs/pull/12345.patch"; # }
    flake = false;
  };
  outputs = { nixpkgs-patch-12345, ... }: { };
}
"#;

    fn added(r: Result<AddResult, String>) -> (String, String, Option<(String, String)>) {
        match r {
            Ok(AddResult::Added {
                text,
                name,
                renamed,
            }) => (text, name, renamed),
            other => panic!("expected an added input, got {other:?}"),
        }
    }

    fn names_in_order(src: &str) -> Vec<String> {
        in_application_order(find_managed_inputs(src).unwrap())
            .into_iter()
            .map(|i| i.name)
            .collect()
    }

    fn pos(src: &str, needle: &str) -> usize {
        src.find(needle)
            .unwrap_or_else(|| panic!("no {needle:?} in\n{src}"))
    }

    #[test]
    fn add_appends_block_at_end_of_inputs() {
        let (text, name, renamed) = added(apply_patch("12345", 12345, DUMMY));
        assert_eq!(name, "nixpkgs-patch-12345");
        assert_eq!(renamed, None);
        assert!(text.contains(
            "    flake-utils.url = \"github:numtide/flake-utils\";\n    nixpkgs-patch-12345 = {\n        url = \"https://github.com/NixOS/nixpkgs/pull/12345.patch\";\n        flake = false;\n    };\n  };\n"
        ), "{text}");
        assert_eq!(
            text.replace(&input_block("12345", 12345, "    ", false), ""),
            DUMMY
        );
    }

    #[test]
    fn add_custom_name_keeps_pr_url() {
        let (text, name, _) = added(apply_patch("bump-libfoo", 12345, DUMMY));
        assert_eq!(name, "nixpkgs-patch-bump-libfoo");
        assert!(text.contains("    nixpkgs-patch-bump-libfoo = {\n"));
        assert!(text.contains("pull/12345.patch"));
    }

    #[test]
    fn add_present_by_url() {
        assert_eq!(
            apply_patch("12345", 12345, WITH_PATCH),
            Ok(AddResult::Present(patch_url(12345)))
        );
        let renamed = WITH_PATCH.replace("nixpkgs-patch-12345 =", "nixpkgs-patch-mine =");
        assert!(matches!(
            apply_patch("12345", 12345, &renamed),
            Ok(AddResult::Present(_))
        ));
        assert!(matches!(
            apply_patch("12345", 12345, FLAT),
            Ok(AddResult::Present(_))
        ));
    }

    #[test]
    fn add_ignores_unmanaged_inputs_with_same_url() {
        let (text, _, _) = added(apply_patch("429126", 429_126, LIST));
        assert!(text.contains("    nixpkgs-patch-429126 = {\n"));
    }

    #[test]
    fn add_to_flat_inputs() {
        let (text, _, _) = added(apply_patch("30000", 30000, FLAT));
        assert!(text.contains(
            "    flake = false;\n  };\n  inputs.nixpkgs-patch-30000 = {\n      url = \"https://github.com/NixOS/nixpkgs/pull/30000.patch\";\n      flake = false;\n  };\n  outputs"
        ), "{text}");
        assert!(
            text.contains("# inputs { are } written flat here"),
            "comments kept"
        );
    }

    #[test]
    fn add_to_empty_and_one_line_blocks() {
        let (text, _, _) = added(apply_patch("1", 1, "{\n  inputs = {\n  };\n}\n"));
        assert_eq!(
            text,
            format!(
                "{{\n  inputs = {{\n{}  }};\n}}\n",
                input_block("1", 1, "    ", false)
            )
        );
        let (text, _, _) = added(apply_patch("1", 1, "{ inputs = { a.url = \"x\"; }; }"));
        assert!(Flake::parse(&text).is_ok(), "{text}");
        assert_eq!(names_in_order(&text), ["nixpkgs-patch-1"]);
    }

    #[test]
    fn add_errors() {
        assert!(
            apply_patch("1", 1, "{ outputs = _: { }; }").is_err(),
            "no inputs"
        );
        assert!(
            apply_patch("1", 1, "{ inputs = { ").is_err(),
            "syntax error"
        );
        assert!(apply_patch("1", 1, "[ ]").is_err(), "not an attribute set");
        assert!(
            apply_patch("foo", 2, "{ inputs = { nixpkgs-patch-foo.url = \"x\"; }; }").is_err(),
            "name taken"
        );
    }

    #[test]
    fn detects_nixpkgs_patcher_in_any_form() {
        for l in [
            "nixpkgs-patcher.url = \"github:gepbird/nixpkgs-patcher\";",
            "patcher.url = \"https://github.com/gepbird/nixpkgs-patcher/archive/main.tar.gz\";",
            "url = \"github:GepBird/nixpkgs-patcher?ref=v1\";",
        ] {
            assert!(has_nixpkgs_patcher(l), "{l}");
        }
        assert!(!has_nixpkgs_patcher(DUMMY));
    }

    #[test]
    fn finds_managed_inputs_in_all_forms() {
        let inputs = find_managed_inputs(LIST).unwrap();
        let names: Vec<_> = inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "nixpkgs-patch-20000",
                "nixpkgs-patch-12345",
                "nixpkgs-patch-fix-foo"
            ]
        );
        assert_eq!(inputs[2].pr, None);
        assert_eq!(
            inputs[2].url.as_deref(),
            Some("https://github.com/NixOS/nixpkgs/commit/abc.diff")
        );
        let flat = find_managed_inputs(FLAT).unwrap();
        assert_eq!(flat.len(), 2);
        assert_eq!(
            (flat[0].name.as_str(), flat[0].pr),
            ("nixpkgs-patch-20000", Some(20000))
        );
        assert_eq!(flat[0].entries.len(), 2, "url and flake entries");
        assert!(flat[0].flat);
        assert_eq!(
            (flat[1].name.as_str(), flat[1].pr),
            ("nixpkgs-patch-12345", Some(12345))
        );
    }

    #[test]
    fn pr_comes_from_url_then_name() {
        let src = r#"{ inputs = {
            nixpkgs-patch-bump-libfoo = { url = "https://github.com/NixOS/nixpkgs/pull/777.patch"; };
            nixpkgs-patch-single.url = "https://github.com/NixOS/nixpkgs/pull/888.patch";
            nixpkgs-patch-999 = { url = "https://example.com/x.diff"; };
            nixpkgs-patch-interp = { url = "https://github.com/NixOS/nixpkgs/pull/${x}.patch"; };
        }; }"#;
        let inputs = find_managed_inputs(src).unwrap();
        let prs: Vec<_> = inputs.iter().map(|i| i.pr).collect();
        assert_eq!(prs, [Some(777), Some(888), Some(999), None]);
        assert_eq!(inputs[3].url, None, "interpolated urls are not static");
    }

    #[test]
    fn removes_inputs_and_their_lines() {
        let inputs = find_managed_inputs(LIST).unwrap();
        let out = remove_inputs(LIST, &inputs[..2]);
        assert_eq!(names_in_order(&out), ["nixpkgs-patch-fix-foo"]);
        assert!(out.contains("bcachefs-nixpkgs-patch-429126"));
        assert_eq!(out.lines().count(), LIST.lines().count() - 8);
        assert_eq!(remove_inputs(LIST, &[]), LIST);
        // every entry of a spread-out input goes
        let flat = find_managed_inputs(FLAT).unwrap();
        let out = remove_inputs(FLAT, &flat[..1]);
        assert!(!out.contains("nixpkgs-patch-20000"), "{out}");
        assert!(out.contains(
            "  inputs.nixpkgs.url = \"github:NixOS/nixpkgs\";\n  inputs.\"nixpkgs-patch-12345\""
        ));
    }

    #[test]
    fn list_is_in_application_order_and_aligned() {
        let inputs = in_application_order(find_managed_inputs(LIST).unwrap());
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
        let inputs = find_managed_inputs(LIST).unwrap();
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
        let (text, name, renamed) = added(apply_patch_ordered(
            "99999",
            99999,
            None,
            Some("12345"),
            LIST,
        ));
        assert_eq!(name, "nixpkgs-patch-12345-0-99999");
        assert_eq!(
            renamed,
            Some(("nixpkgs-patch-12345".into(), "nixpkgs-patch-12345-1".into()))
        );
        assert!(
            pos(&text, "    nixpkgs-patch-12345-0-99999 = {")
                < pos(&text, "    nixpkgs-patch-12345-1 = {")
        );
        assert_eq!(
            names_in_order(&text),
            [
                "nixpkgs-patch-12345-0-99999",
                "nixpkgs-patch-12345-1",
                "nixpkgs-patch-20000",
                "nixpkgs-patch-fix-foo"
            ]
        );
        // a second --pre on the same PR still lands right before it
        let (text2, name2, _) = added(apply_patch_ordered(
            "88888",
            88888,
            None,
            Some("12345"),
            &text,
        ));
        assert_eq!(name2, "nixpkgs-patch-12345-1-0-88888");
        assert_eq!(
            names_in_order(&text2)[..3],
            [
                "nixpkgs-patch-12345-0-99999",
                "nixpkgs-patch-12345-1-0-88888",
                "nixpkgs-patch-12345-1-1"
            ]
        );
    }

    #[test]
    fn pre_renames_every_entry_and_keeps_style() {
        let (text, name, _) = added(apply_patch_ordered(
            "99999",
            99999,
            None,
            Some("20000"),
            FLAT,
        ));
        assert_eq!(name, "nixpkgs-patch-20000-0-99999");
        assert!(text.contains(
            "  inputs.nixpkgs-patch-20000-0-99999 = {\n      url = \"https://github.com/NixOS/nixpkgs/pull/99999.patch\";\n      flake = false;\n  };\n  inputs.nixpkgs-patch-20000-1.url"
        ), "{text}");
        assert!(text.contains("  inputs.nixpkgs-patch-20000-1.flake = false;"));
        assert!(!mentions_ident(&text, "nixpkgs-patch-20000"));
        // quoted names are renamed too
        let (text, _, _) = added(apply_patch_ordered(
            "99999",
            99999,
            None,
            Some("12345"),
            FLAT,
        ));
        assert!(
            text.contains("  inputs.nixpkgs-patch-12345-1 = {"),
            "{text}"
        );
        assert!(
            mentions_ident(&text, "nixpkgs-patch-12345"),
            "outputs still uses it"
        );
    }

    #[test]
    fn pre_renames_target_sharing_its_line() {
        let src = "{ inputs = { nixpkgs-patch-5.url = \"https://github.com/NixOS/nixpkgs/pull/5.patch\"; }; }";
        let (text, name, _) = added(apply_patch_ordered("7", 7, None, Some("5"), src));
        assert_eq!(name, "nixpkgs-patch-5-0-7");
        let inputs = find_managed_inputs(&text).unwrap();
        let found: Vec<_> = inputs.iter().map(|i| (i.name.as_str(), i.pr)).collect();
        assert_eq!(
            found,
            [
                ("nixpkgs-patch-5-0-7", Some(7)),
                ("nixpkgs-patch-5-1", Some(5))
            ],
            "{text}"
        );
    }

    #[test]
    fn pre_keeps_plain_name_when_it_sorts_first() {
        let (text, name, renamed) =
            added(apply_patch_ordered("100", 100, None, Some("20000"), LIST));
        assert_eq!((name.as_str(), renamed), ("nixpkgs-patch-100", None));
        assert!(
            pos(&text, "    nixpkgs-patch-100 = {") < pos(&text, "    nixpkgs-patch-20000 = {")
        );
    }

    #[test]
    fn diff_urls_count_as_pr_patches() {
        let diff = "https://github.com/NixOS/nixpkgs/pull/402466.diff";
        assert_eq!(pr_of_patch_url(diff), Some(402_466));
        assert_eq!(
            pr_of_patch_url("https://github.com/NixOS/nixpkgs/pull/1.patch?full_index=1"),
            Some(1)
        );
        assert_eq!(
            pr_of_patch_url("https://github.com/NixOS/nixpkgs/pull/1.txt"),
            None
        );
        assert_eq!(
            pr_of_patch_url("https://github.com/NixOS/nixpkgs/pull/1"),
            None
        );
        let src = format!(
            "{{ inputs = {{ nixpkgs-patch-10-mycelium = {{ url = \"{diff}\"; flake = false; }}; }}; }}"
        );
        let inputs = find_managed_inputs(&src).unwrap();
        assert_eq!(inputs[0].pr, Some(402_466));
        assert_eq!(
            apply_patch("402466", 402_466, &src),
            Ok(AddResult::Present(diff.into())),
            "present, reported with the url in the flake"
        );
        assert_eq!(
            resolve_target(&inputs, "402466").map(|i| i.name.as_str()),
            Ok("nixpkgs-patch-10-mycelium")
        );
    }

    #[test]
    fn post_keeps_plain_name_and_goes_below_target() {
        let (text, name, renamed) = added(apply_patch_ordered(
            "99999",
            99999,
            Some("12345"),
            None,
            LIST,
        ));
        assert_eq!((name.as_str(), renamed), ("nixpkgs-patch-99999", None));
        assert!(text.contains(
            "        flake = false;\n    };\n    nixpkgs-patch-99999 = {\n        url = \"https://github.com/NixOS/nixpkgs/pull/99999.patch\";\n        flake = false;\n    };\n    nixpkgs-patch-fix-foo"
        ), "{text}");
    }

    #[test]
    fn post_nests_after_target() {
        let (text, name, renamed) =
            added(apply_patch_ordered("100", 100, Some("20000"), None, LIST));
        assert_eq!(
            (name.as_str(), renamed),
            ("nixpkgs-patch-20000-1-100", None)
        );
        assert_eq!(
            names_in_order(&text),
            [
                "nixpkgs-patch-12345",
                "nixpkgs-patch-20000",
                "nixpkgs-patch-20000-1-100",
                "nixpkgs-patch-fix-foo"
            ]
        );
        // after the last entry of a spread-out input
        let (text, _, _) = added(apply_patch_ordered("1", 1, Some("20000"), None, FLAT));
        assert!(
            text.contains(
                "  inputs.nixpkgs-patch-20000.flake = false;\n  inputs.nixpkgs-patch-20000-1-1 = {"
            ),
            "{text}"
        );
    }

    #[test]
    fn post_and_pre_go_between() {
        let (_, n1, r1) = added(apply_patch_ordered(
            "15000",
            15000,
            Some("12345"),
            Some("20000"),
            LIST,
        ));
        assert_eq!((n1.as_str(), r1), ("nixpkgs-patch-15000", None));
        let (text2, n2, r2) = added(apply_patch_ordered(
            "99999",
            99999,
            Some("12345"),
            Some("20000"),
            LIST,
        ));
        assert_eq!((n2.as_str(), r2), ("nixpkgs-patch-12345-1-99999", None));
        assert!(
            pos(&text2, "nixpkgs-patch-12345-1-99999 = {") < pos(&text2, "nixpkgs-patch-20000 = {")
        );
        // the pre target's name starts with the post target's: rename it
        let nested = r#"{
  inputs = {
    nixpkgs-patch-5 = { url = "https://github.com/NixOS/nixpkgs/pull/5.patch"; };
    nixpkgs-patch-5-1 = { url = "https://github.com/NixOS/nixpkgs/pull/6.patch"; };
  };
}
"#;
        let (text3, n3, r3) = added(apply_patch_ordered(
            "77777",
            77777,
            Some("5"),
            Some("6"),
            nested,
        ));
        assert_eq!(n3, "nixpkgs-patch-5-1-0-77777");
        assert_eq!(
            r3,
            Some(("nixpkgs-patch-5-1".into(), "nixpkgs-patch-5-1-1".into()))
        );
        assert_eq!(
            names_in_order(&text3),
            [
                "nixpkgs-patch-5",
                "nixpkgs-patch-5-1-0-77777",
                "nixpkgs-patch-5-1-1"
            ]
        );
    }

    #[test]
    fn ordered_errors() {
        assert!(apply_patch_ordered("1", 1, None, Some("424242"), LIST).is_err());
        assert!(apply_patch_ordered("1", 1, Some("20000"), Some("12345"), LIST).is_err());
        assert_eq!(
            apply_patch_ordered("20000", 20000, None, Some("12345"), LIST),
            Ok(AddResult::Present(patch_url(20000)))
        );
    }

    #[test]
    fn mentions_identifiers_only() {
        assert!(mentions_ident(
            "x = inputs.nixpkgs-patch-1;",
            "nixpkgs-patch-1"
        ));
        assert!(!mentions_ident("nixpkgs-patch-12 = 1;", "nixpkgs-patch-1"));
        assert!(!mentions_ident(
            "x = \"nixpkgs-patch-1\"; # nixpkgs-patch-1",
            "nixpkgs-patch-1"
        ));
    }
}

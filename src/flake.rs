//! The flake's inputs: the files that define them, and the edits to those.
//!
//! Files are parsed with rnix into lossless syntax trees; edits are splices at
//! the byte ranges of their nodes, so everything outside an edit (formatting,
//! comments) is kept as written. Inputs can be written as an
//! `inputs = { ... };` block or as top-level `inputs.<name>... = ...;`
//! entries, and one input can be spread over several entries
//! (`x.url = ...; x.flake = false;`).

use rnix::ast::{self, AstNode, HasEntry, InterpolPart};
use std::ops::Range;
use std::path::{Path, PathBuf};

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

/// A file that defines inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub path: PathBuf,
    pub text: String,
}

/// An entry (`<prefix><name>... = ...;`) that defines an input or a part of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The file it is in, as an index into the files of its [`Sources`].
    pub file: usize,
    /// Its bytes in that file.
    pub range: Range<usize>,
    /// The bytes of the input's name in its attribute path.
    pub name_range: Range<usize>,
    /// What is written before the name: nothing in an `inputs = { }` block,
    /// `inputs.` in a top-level entry.
    pub prefix: String,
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
    /// The entries that define it, in source order. Never empty.
    pub entries: Vec<Entry>,
}

/// A place for a new input in a file, and how to write it there.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Slot {
    at: At,
    prefix: String,
    indent: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// Before the line holding this offset.
    Before(usize),
    /// After the line holding this offset.
    After(usize),
}

/// A replacement of bytes in the file with index `file`.
#[derive(Debug)]
struct Edit {
    file: usize,
    range: Range<usize>,
    text: String,
}

/// The files that define the flake's inputs, and the managed inputs in them.
#[derive(Debug)]
pub struct Sources {
    files: Vec<SourceFile>,
    inputs: Vec<ManagedInput>,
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

/// Collects the managed inputs of one file.
struct Scan<'a> {
    file: usize,
    src: &'a str,
    /// The inputs of all files so far: one input can be spread over files.
    inputs: &'a mut Vec<ManagedInput>,
    /// Where the file has room for a new input.
    slot: Option<Slot>,
}

impl Scan<'_> {
    fn flake(&mut self) -> Result<(), String> {
        let root = rnix::Root::parse(self.src)
            .ok()
            .map_err(|e| format!("could not parse: {e}"))?;
        let Some(ast::Expr::AttrSet(top)) = root.expr() else {
            return Err("not an attribute set".into());
        };
        for entry in top.attrpath_values() {
            let Some(attrpath) = entry.attrpath() else {
                continue;
            };
            let attrs: Vec<_> = attrpath.attrs().collect();
            if attrs.first().and_then(attr_name).as_deref() != Some("inputs") {
                continue;
            }
            match (&attrs[1..], entry.value()) {
                ([], Some(ast::Expr::AttrSet(set))) => {
                    self.slot = Slot::at_end_of(&set, self.src);
                    for inner in set.attrpath_values() {
                        let Some(path) = inner.attrpath() else {
                            continue;
                        };
                        self.entry(&inner, &path.attrs().collect::<Vec<_>>());
                    }
                }
                (path @ [name, ..], _) => {
                    let (range, name) = (range(&entry), range(name));
                    self.slot = Some(Slot {
                        at: At::After(range.end),
                        prefix: self.src[range.start..name.start].to_owned(),
                        indent: line_indent(self.src, range.end).to_owned(),
                    });
                    self.entry(&entry, path);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Records an entry whose attribute path (after `inputs`) is `path`, if it
    /// is a managed input's.
    fn entry(&mut self, entry: &ast::AttrpathValue, path: &[ast::Attr]) {
        let Some((name_attr, rest)) = path.split_first() else {
            return;
        };
        let Some(name) = attr_name(name_attr).filter(|n| n.starts_with(PATCH_PREFIX)) else {
            return;
        };
        let rest: Vec<_> = rest.iter().map(attr_name).collect();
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
                });
                self.inputs.len() - 1
            });
        let input = &mut self.inputs[i];
        let (range, name_range) = (range(entry), range(name_attr));
        input.entries.push(Entry {
            file: self.file,
            prefix: self.src[range.start..name_range.start].to_owned(),
            range,
            name_range,
        });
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
}

impl Slot {
    /// At the end of `set`, in an `inputs = { }` block.
    fn at_end_of(set: &ast::AttrSet, src: &str) -> Option<Self> {
        let close = usize::from(set.r_curly_token()?.text_range().start());
        let indent = set.attrpath_values().next().map_or_else(
            || format!("{}  ", line_indent(src, close)),
            |first| line_indent(src, range(&first).start).to_owned(),
        );
        Some(Self {
            at: At::Before(close),
            prefix: String::new(),
            indent,
        })
    }

    /// Next to `entry`, written in its style.
    fn beside(entry: &Entry, at: At, src: &str) -> Self {
        Self {
            at,
            prefix: entry.prefix.clone(),
            indent: line_indent(src, entry.range.start).to_owned(),
        }
    }

    /// The offset in `src` and the text that insert the input `name` for PR
    /// `pr` there.
    fn insertion(&self, src: &str, name: &str, pr: u64) -> (usize, String) {
        let block = input_block(name, pr, &self.indent, &self.prefix);
        match self.at {
            At::Before(pos) => insert_before(src, pos, &block),
            At::After(pos) => insert_after(src, pos, &block),
        }
    }
}

/// The lines of the input `name` for PR `pr` at indentation `indent`, with
/// `prefix` (e.g. `inputs.`) before its name.
#[must_use]
pub fn input_block(name: &str, pr: u64, indent: &str, prefix: &str) -> String {
    format!(
        "{indent}{prefix}{name} = {{\n\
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

/// A `--pre` target that had to be renamed.
#[derive(Debug, PartialEq, Eq)]
pub struct Rename {
    pub old: String,
    pub new: String,
    /// The files that still use the old name after the rename.
    pub mentioned_in: Vec<PathBuf>,
}

/// The result of adding a patch input.
#[derive(Debug, PartialEq, Eq)]
pub enum AddResult {
    /// The PR is already patched by a managed input with this url, in these
    /// files.
    Present { url: String, files: Vec<PathBuf> },
    Added {
        name: String,
        renamed: Option<Rename>,
        /// The changed files with their new texts.
        changed: Vec<SourceFile>,
    },
}

impl Sources {
    /// Reads the files that define the inputs of the flake at `flake_path`.
    ///
    /// # Errors
    ///
    /// When a file cannot be read or parsed.
    pub fn load(flake_path: &Path) -> Result<Self, String> {
        Self::new(vec![SourceFile::read(flake_path)?])
    }

    /// The managed inputs in `files`.
    ///
    /// # Errors
    ///
    /// When a file cannot be parsed.
    pub fn new(files: Vec<SourceFile>) -> Result<Self, String> {
        let mut inputs = Vec::new();
        for (file, f) in files.iter().enumerate() {
            Scan {
                file,
                src: &f.text,
                inputs: &mut inputs,
                slot: None,
            }
            .flake()
            .map_err(|e| format!("{}: {e}", f.path.display()))?;
        }
        Ok(Self { files, inputs })
    }

    /// The managed inputs in source order.
    #[must_use]
    pub fn inputs(&self) -> &[ManagedInput] {
        &self.inputs
    }

    /// Where the inputs are, for messages.
    #[must_use]
    pub fn location(&self) -> String {
        self.files[0].path.display().to_string()
    }

    /// Whether nixpkgs-patcher is referenced anywhere.
    #[must_use]
    pub fn has_nixpkgs_patcher(&self) -> bool {
        self.files.iter().any(|f| has_nixpkgs_patcher(&f.text))
    }

    /// The input `target` refers to: a PR number (matched against the inputs'
    /// PRs, then the name `nixpkgs-patch-<target>`) or an input name, with or
    /// without the `nixpkgs-patch-` prefix.
    ///
    /// # Errors
    ///
    /// When no managed input matches, or a PR number matches several inputs
    /// and none of them is named after it.
    pub fn resolve_target(&self, target: &str) -> Result<&ManagedInput, String> {
        let full = format!("{PATCH_PREFIX}{target}");
        let by_name: Vec<_> = self
            .inputs
            .iter()
            .filter(|i| i.name == target || i.name == full)
            .collect();
        let by_pr: Vec<_> = target.parse::<u64>().map_or_else(
            |_| vec![],
            |n| self.inputs.iter().filter(|i| i.pr == Some(n)).collect(),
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
                "no nixpkgs-patch input matching `{target}` in {}",
                self.location()
            )),
        }
    }

    /// Resolves the `--post` and `--pre` targets. With both, the `--post`
    /// target must be applied before the `--pre` one.
    ///
    /// # Errors
    ///
    /// When a target is unknown or ambiguous, or the `--post` target is not
    /// applied before the `--pre` one.
    pub fn resolve_order(
        &self,
        post: Option<&str>,
        pre: Option<&str>,
    ) -> Result<(Option<&ManagedInput>, Option<&ManagedInput>), String> {
        let a = post.map(|t| self.resolve_target(t)).transpose()?;
        let b = pre.map(|t| self.resolve_target(t)).transpose()?;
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

    /// Adds an input for PR `pr` (named after `name`) to the file with index
    /// `file`, unless the PR's url is already in a managed input. It is
    /// applied after the input `post` refers to and before the one `pre`
    /// refers to, if given.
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
    /// the `--post` target, or else after the other inputs, written in the same
    /// style (block or `inputs.`).
    ///
    /// # Errors
    ///
    /// When a target is unknown or ambiguous, the `--post` target is not
    /// applied before the `--pre` one, no name is free, or the file has no
    /// inputs to add to.
    pub fn add(
        &self,
        file: usize,
        name: &str,
        pr: u64,
        post: Option<&str>,
        pre: Option<&str>,
    ) -> Result<AddResult, String> {
        let present = self.inputs.iter().find_map(|i| {
            let url = i.url.as_ref()?;
            (pr_of_patch_url(url) == Some(pr)).then_some((i, url))
        });
        if let Some((input, url)) = present {
            return Ok(AddResult::Present {
                url: url.clone(),
                files: self.files_of(input),
            });
        }
        let (a, b) = self.resolve_order(post, pre)?;
        let (name, renamed) = self.free_name(name, a, b)?;
        let src = &self.files[file].text;
        let here = |e: &&Entry| e.file == file;
        let above = b
            .and_then(|b| b.entries.iter().find(here))
            .map(|e| Slot::beside(e, At::Before(e.range.start), src));
        let below = a
            .and_then(|a| a.entries.iter().rfind(here))
            .map(|e| Slot::beside(e, At::After(e.range.end), src));
        let slot = above.or(below).map_or_else(|| self.append_slot(file), Ok)?;
        let (at, text) = slot.insertion(src, &name, pr);
        let mut edits = vec![Edit {
            file,
            range: at..at,
            text,
        }];
        if let (Some(b), Some((_, new))) = (b, &renamed) {
            edits.extend(b.entries.iter().map(|e| Edit {
                file: e.file,
                range: e.name_range.clone(),
                text: new.clone(),
            }));
        }
        let changed = self.apply(&edits);
        Ok(AddResult::Added {
            name,
            renamed: renamed.map(|(old, new)| Rename {
                mentioned_in: self.mentions(&old, &changed),
                old,
                new,
            }),
            changed,
        })
    }

    /// The name for a new input between `a` and `b` (see [`Self::add`]), and
    /// the old and new name of `b` if it has to be renamed.
    fn free_name(
        &self,
        name: &str,
        a: Option<&ManagedInput>,
        b: Option<&ManagedInput>,
    ) -> Result<(String, Option<(String, String)>), String> {
        let taken = |n: &str| self.inputs.iter().any(|i| i.name == n);
        let fits = |n: &str| {
            !taken(n)
                && a.is_none_or(|a| a.name.as_str() < n)
                && b.is_none_or(|b| n < b.name.as_str())
        };
        let exists = |n: &str| {
            Err(format!(
                "an input named {n} already exists in {}",
                self.location()
            ))
        };
        let plain = format!("{PATCH_PREFIX}{name}");
        if fits(&plain) {
            return Ok((plain, None));
        }
        let after_post = a.map(|a| format!("{}-1-{name}", a.name));
        if let Some(n) = after_post.filter(|n| fits(n)) {
            return Ok((n, None));
        }
        match (a, b) {
            (_, Some(b)) => {
                let (new, moved) = (format!("{}-0-{name}", b.name), format!("{}-1", b.name));
                if taken(&new) {
                    exists(&new)
                } else if taken(&moved) {
                    exists(&moved)
                } else {
                    Ok((new, Some((b.name.clone(), moved))))
                }
            }
            (Some(a), None) => Err(format!(
                "no free name for the new input after {} in {}",
                a.name,
                self.location()
            )),
            (None, None) => exists(&plain),
        }
    }

    /// Where the file with index `file` has room for a new input.
    fn append_slot(&self, file: usize) -> Result<Slot, String> {
        let f = &self.files[file];
        let mut scan = Scan {
            file,
            src: &f.text,
            inputs: &mut vec![],
            slot: None,
        };
        scan.flake()?;
        scan.slot
            .ok_or_else(|| format!("no inputs found in {}", f.path.display()))
    }

    /// Removes the given inputs (all their entries): the changed files with
    /// their new texts. Entries on lines of their own take their whole lines
    /// with them.
    #[must_use]
    pub fn remove(&self, remove: &[&ManagedInput]) -> Vec<SourceFile> {
        let edits: Vec<_> = remove
            .iter()
            .flat_map(|i| &i.entries)
            .map(|e| {
                let (src, r) = (&self.files[e.file].text, &e.range);
                let ls = line_start(src, r.start);
                let le = line_end(src, r.end);
                let own_lines =
                    src[ls..r.start].trim().is_empty() && src[r.end..le].trim().is_empty();
                Edit {
                    file: e.file,
                    range: if own_lines {
                        ls..(le + 1).min(src.len())
                    } else {
                        r.clone()
                    },
                    text: String::new(),
                }
            })
            .collect();
        self.apply(&edits)
    }

    /// The files `edits` change, with their new texts.
    fn apply(&self, edits: &[Edit]) -> Vec<SourceFile> {
        self.files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let edits: Vec<_> = edits
                    .iter()
                    .filter(|e| e.file == i)
                    .map(|e| (e.range.clone(), e.text.clone()))
                    .collect();
                (!edits.is_empty()).then(|| SourceFile {
                    path: f.path.clone(),
                    text: splice(&f.text, edits),
                })
            })
            .collect()
    }

    /// The files that use the identifier `word` once `changed` are written.
    fn mentions(&self, word: &str, changed: &[SourceFile]) -> Vec<PathBuf> {
        self.files
            .iter()
            .map(|f| changed.iter().find(|c| c.path == f.path).unwrap_or(f))
            .filter(|f| mentions_ident(&f.text, word))
            .map(|f| f.path.clone())
            .collect()
    }

    /// The files that define `input`.
    #[must_use]
    pub fn files_of(&self, input: &ManagedInput) -> Vec<PathBuf> {
        let mut files: Vec<_> = input.entries.iter().map(|e| e.file).collect();
        files.dedup();
        files
            .into_iter()
            .map(|i| self.files[i].path.clone())
            .collect()
    }
}

impl SourceFile {
    fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        Ok(Self {
            path: path.to_owned(),
            text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(src: &str) -> Result<Sources, String> {
        Sources::new(vec![SourceFile {
            path: "flake.nix".into(),
            text: src.into(),
        }])
    }

    fn find_managed_inputs(src: &str) -> Result<Vec<ManagedInput>, String> {
        sources(src).map(|s| s.inputs)
    }

    fn apply_patch(name: &str, pr: u64, src: &str) -> Result<AddResult, String> {
        sources(src)?.add(0, name, pr, None, None)
    }

    fn apply_patch_ordered(
        name: &str,
        pr: u64,
        post: Option<&str>,
        pre: Option<&str>,
        src: &str,
    ) -> Result<AddResult, String> {
        sources(src)?.add(0, name, pr, post, pre)
    }

    fn remove_inputs(src: &str, remove: &[ManagedInput]) -> String {
        sources(src)
            .unwrap()
            .remove(&remove.iter().collect::<Vec<_>>())
            .pop()
            .map_or_else(|| src.to_owned(), |f| f.text)
    }

    fn present(url: &str) -> AddResult {
        AddResult::Present {
            url: url.into(),
            files: vec!["flake.nix".into()],
        }
    }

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
                name,
                renamed,
                mut changed,
            }) => {
                let text = changed.pop().unwrap().text;
                (text, name, renamed.map(|r| (r.old, r.new)))
            }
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
            text.replace(&input_block("nixpkgs-patch-12345", 12345, "    ", ""), ""),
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
            Ok(present(&patch_url(12345))),
        );
        let renamed = WITH_PATCH.replace("nixpkgs-patch-12345 =", "nixpkgs-patch-mine =");
        assert!(matches!(
            apply_patch("12345", 12345, &renamed),
            Ok(AddResult::Present { .. })
        ));
        assert!(matches!(
            apply_patch("12345", 12345, FLAT),
            Ok(AddResult::Present { .. })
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
                input_block("nixpkgs-patch-1", 1, "    ", "")
            )
        );
        let (text, _, _) = added(apply_patch("1", 1, "{ inputs = { a.url = \"x\"; }; }"));
        assert!(sources(&text).is_ok(), "{text}");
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
        assert_eq!(flat[0].entries[0].prefix, "inputs.");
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
        let sources = sources(LIST).unwrap();
        let name = |t: &str| sources.resolve_target(t).ok().map(|i| i.name.clone());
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
            Ok(present(diff)),
            "present, reported with the url in the flake"
        );
        assert_eq!(
            sources(&src)
                .unwrap()
                .resolve_target("402466")
                .map(|i| i.name.as_str()),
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
            Ok(present(&patch_url(20000))),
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

//! The flake's inputs: the files that define them, and the edits to those.
//! That is flake.nix, or the modules that flake-file generates it from.
//!
//! Files are parsed with rnix into lossless syntax trees; edits are splices at
//! the byte ranges of their nodes, so everything outside an edit (formatting,
//! comments) is kept as written. Inputs can be written as an
//! `inputs = { ... };` block or as top-level `inputs.<name>... = ...;`
//! entries, and one input can be spread over several entries
//! (`x.url = ...; x.flake = false;`).

use crate::flake_file;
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
    /// What is written before the name: nothing in an `inputs = { }` block, else
    /// e.g. `inputs.` or `flake-file.inputs.`.
    pub prefix: String,
    /// Whether a new input can go next to it. An entry in a module can be in a
    /// conditional set or in a function's argument, where it cannot.
    pub open: bool,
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

/// The files that define the flake's inputs, and the managed inputs in them,
/// merged by name: one input can be spread over several files.
#[derive(Debug)]
pub struct Sources {
    /// flake.nix, or the modules it is generated from.
    files: Vec<SourceFile>,
    /// The flake.nix that flake-file generates from `files`. Never edited.
    generated: Option<SourceFile>,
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
pub(crate) fn attr_name(a: &ast::Attr) -> Option<String> {
    match a {
        ast::Attr::Ident(i) => i.ident_token().map(|t| t.text().to_owned()),
        ast::Attr::Str(s) => static_str(s),
        ast::Attr::Dynamic(_) => None,
    }
}

/// The string `expr` is written as, looking through function calls
/// (`lib.mkDefault "..."`).
fn string(expr: ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Str(s) => static_str(&s),
        ast::Expr::Paren(e) => string(e.expr()?),
        ast::Expr::Apply(e) => string(e.argument()?),
        _ => None,
    }
}

/// The name of the function `apply` calls: `mkIf` for `lib.mkIf c { }`.
pub(crate) fn callee(apply: &ast::Apply) -> Option<String> {
    match apply.lambda()? {
        ast::Expr::Apply(inner) => callee(&inner),
        ast::Expr::Select(s) => attr_name(&s.attrpath()?.attrs().last()?),
        ast::Expr::Ident(i) => i.ident_token().map(|t| t.text().to_owned()),
        _ => None,
    }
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

/// How far an attribute path has come towards an input's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// At the top of flake.nix.
    Flake,
    /// At the top of a flake-file module.
    Module,
    /// In a module's `config`.
    Config,
    /// In a module's `flake-file`.
    FlakeFile,
    /// In `inputs`: an input's name comes next.
    Inputs,
}

impl Scope {
    /// The scope in the attribute `attr`, if inputs can be defined there.
    fn enter(self, attr: &str) -> Option<Self> {
        match (self, attr) {
            // flake-file's `flakeModules.flake` makes `inputs` an alias of
            // `flake-file.inputs`
            (Self::Flake | Self::Module | Self::Config | Self::FlakeFile, "inputs") => {
                Some(Self::Inputs)
            }
            (Self::Module | Self::Config, "flake-file") => Some(Self::FlakeFile),
            (Self::Module, "config") => Some(Self::Config),
            _ => None,
        }
    }
}

/// Collects the managed inputs of one file.
struct Scan<'a> {
    file: usize,
    src: &'a str,
    /// What the file is: [`Scope::Flake`] or [`Scope::Module`].
    top: Scope,
    /// The inputs of all files so far: one input can be spread over files.
    inputs: &'a mut Vec<ManagedInput>,
    /// Where the file has room for a new input.
    slot: Option<Slot>,
}

/// Adds the managed inputs in `f`, the file with index `file`, to `inputs`.
/// Returns where the file has room for a new one.
fn scan(
    file: usize,
    f: &SourceFile,
    top: Scope,
    inputs: &mut Vec<ManagedInput>,
) -> Result<Option<Slot>, String> {
    let mut scan = Scan {
        file,
        src: &f.text,
        top,
        inputs,
        slot: None,
    };
    scan.run()
        .map_err(|e| format!("{}: {e}", f.path.display()))?;
    Ok(scan.slot)
}

impl Scan<'_> {
    fn run(&mut self) -> Result<(), String> {
        let root = rnix::Root::parse(self.src)
            .ok()
            .map_err(|e| format!("could not parse: {e}"))?;
        let sets = root.expr().map_or_else(Vec::new, |e| self.sets(e, true));
        if sets.is_empty() && self.top == Scope::Flake {
            return Err("not an attribute set".into());
        }
        for (set, open) in sets {
            self.attrs(&set, self.top, open);
        }
        Ok(())
    }

    /// The attribute sets that `expr` is made of, and whether a new input can
    /// go in them. In flake.nix that is only `expr` itself. Modules can have
    /// functions, conditions, lists and function calls around them. A new input
    /// would then depend on the condition, or be an argument to a function that
    /// may not expect it.
    fn sets(&self, expr: ast::Expr, open: bool) -> Vec<(ast::AttrSet, bool)> {
        use ast::Expr;
        let (parts, open) = match expr {
            Expr::AttrSet(set) => return vec![(set, open)],
            _ if self.top == Scope::Flake => return vec![],
            Expr::Paren(e) => (vec![e.expr()], open),
            Expr::Lambda(e) => (vec![e.body()], open),
            Expr::LetIn(e) => (vec![e.body()], open),
            Expr::With(e) => (vec![e.body()], open),
            Expr::Assert(e) => (vec![e.body()], open),
            Expr::List(e) => (e.items().map(Some).collect(), open),
            Expr::IfElse(e) => (vec![e.body(), e.else_body()], false),
            Expr::BinOp(e) => (vec![e.lhs(), e.rhs()], false),
            Expr::Apply(e) => {
                let open = open && matches!(callee(&e).as_deref(), Some("mkMerge" | "mkFlake"));
                (vec![e.lambda(), e.argument()], open)
            }
            _ => return vec![],
        };
        parts
            .into_iter()
            .flatten()
            .flat_map(|e| self.sets(e, open))
            .collect()
    }

    /// Collects the inputs in `set`, whose attributes are in `scope`.
    fn attrs(&mut self, set: &ast::AttrSet, scope: Scope, open: bool) {
        for entry in set.attrpath_values() {
            if let Some(path) = entry.attrpath() {
                self.entry(&entry, &path.attrs().collect::<Vec<_>>(), scope, open);
            }
        }
    }

    /// Collects the inputs in `entry`, whose attribute path in `scope` is `path`.
    fn entry(
        &mut self,
        entry: &ast::AttrpathValue,
        path: &[ast::Attr],
        mut scope: Scope,
        open: bool,
    ) {
        for (i, attr) in path.iter().enumerate() {
            if scope == Scope::Inputs {
                let (range, name) = (range(entry), range(attr));
                if i > 0 && open {
                    self.slot = Some(Slot {
                        at: At::After(range.end),
                        prefix: self.src[range.start..name.start].to_owned(),
                        indent: line_indent(self.src, range.end).to_owned(),
                    });
                }
                self.input(entry, attr, &path[i + 1..], open);
                return;
            }
            let Some(inner) = attr_name(attr).and_then(|a| scope.enter(&a)) else {
                return;
            };
            scope = inner;
        }
        for (set, open) in entry.value().map_or_else(Vec::new, |e| self.sets(e, open)) {
            if scope == Scope::Inputs && open {
                self.slot = Slot::at_end_of(&set, "", self.src);
            }
            self.attrs(&set, scope, open);
        }
    }

    /// Records an entry that defines `rest` of the input named by `name_attr`,
    /// if that is a managed input.
    fn input(
        &mut self,
        entry: &ast::AttrpathValue,
        name_attr: &ast::Attr,
        rest: &[ast::Attr],
        open: bool,
    ) {
        let Some(name) = attr_name(name_attr).filter(|n| n.starts_with(PATCH_PREFIX)) else {
            return;
        };
        let url = entry.value().and_then(|value| match rest {
            [] => self
                .sets(value, open)
                .iter()
                .find_map(|(set, _)| self.url_in_set(set)),
            [attr] => self.url(attr, value),
            _ => None,
        });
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
            open,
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

    /// The static `url = "..."` of an input given as an attribute set.
    fn url_in_set(&self, set: &ast::AttrSet) -> Option<String> {
        set.attrpath_values().find_map(|e| {
            let attrs: Vec<_> = e.attrpath()?.attrs().collect();
            let [attr] = attrs.as_slice() else {
                return None;
            };
            self.url(attr, e.value()?)
        })
    }

    /// `value` if it is a static string and `attr` is `url`.
    fn url(&self, attr: &ast::Attr, value: ast::Expr) -> Option<String> {
        if attr_name(attr)? != "url" {
            return None;
        }
        match value {
            ast::Expr::Str(s) => static_str(&s),
            _ if self.top == Scope::Flake => None,
            value => string(value),
        }
    }
}

impl Slot {
    /// At the end of `set`, with `prefix` before the input's name.
    fn at_end_of(set: &ast::AttrSet, prefix: &str, src: &str) -> Option<Self> {
        let close = usize::from(set.r_curly_token()?.text_range().start());
        let indent = set.attrpath_values().next().map_or_else(
            || format!("{}  ", line_indent(src, close)),
            |first| line_indent(src, range(&first).start).to_owned(),
        );
        Some(Self {
            at: At::Before(close),
            prefix: prefix.to_owned(),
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

/// Inserts `block` (whole lines) after the line holding `pos`, or right at
/// `pos` on a new line if something follows it on its line.
fn insert_after(src: &str, pos: usize, block: &str) -> (usize, String) {
    let le = line_end(src, pos);
    if src[pos..le].trim().is_empty() {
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

/// `paths`, comma-separated.
#[must_use]
pub fn join(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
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
    /// The files that define it.
    pub files: Vec<PathBuf>,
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
        /// The file it was added to.
        file: PathBuf,
        renamed: Option<Rename>,
        /// The changed files with their new texts.
        changed: Vec<SourceFile>,
    },
}

impl Sources {
    /// Reads the files that define the inputs of the flake at `flake_path`:
    /// that file, or the project's modules if flake-file generates it.
    ///
    /// # Errors
    ///
    /// When a file cannot be read, or one that can have managed inputs cannot
    /// be parsed.
    pub fn load(flake_path: &Path) -> Result<Self, String> {
        let flake = SourceFile::read(flake_path)?;
        if !flake_file::generates(&flake.text) {
            return Self::new(vec![flake], None);
        }
        let modules = flake_file::module_files(flake_path)?
            .iter()
            .map(|p| SourceFile::read(p))
            .collect::<Result<_, _>>()?;
        Self::new(modules, Some(flake))
    }

    /// The managed inputs in `files`: a flake.nix, or the modules that the
    /// flake.nix `generated` is generated from.
    ///
    /// # Errors
    ///
    /// When a file that can have managed inputs cannot be parsed.
    pub fn new(files: Vec<SourceFile>, generated: Option<SourceFile>) -> Result<Self, String> {
        let mut sources = Self {
            files,
            generated,
            inputs: vec![],
        };
        let top = sources.top();
        for (file, f) in sources.files.iter().enumerate() {
            if top == Scope::Flake || f.text.contains(PATCH_PREFIX) {
                scan(file, f, top, &mut sources.inputs)?;
            }
        }
        Ok(sources)
    }

    /// Whether flake-file generates flake.nix, so that modules define the inputs.
    #[must_use]
    pub const fn is_generated(&self) -> bool {
        self.generated.is_some()
    }

    /// The index of the file to add an input to: `file` (from `--file`), a
    /// module of a flake-file project, or else flake.nix.
    ///
    /// # Errors
    ///
    /// When `file` is missing in a flake-file project or given in another one,
    /// or is not one of the project's modules.
    pub fn index_of(&self, file: Option<&Path>) -> Result<usize, String> {
        let (flake, file) = match (&self.generated, file) {
            (None, None) => return Ok(0),
            (None, Some(_)) => {
                return Err(format!(
                    "{} is not generated by flake-file, so the patch goes there: leave out `--file`",
                    self.location()
                ));
            }
            (Some(flake), None) => {
                let mut with_patches: Vec<_> =
                    self.inputs.iter().flat_map(|i| self.files_of(i)).collect();
                with_patches.sort();
                with_patches.dedup();
                let hint = if with_patches.is_empty() {
                    String::new()
                } else {
                    format!(" (there are patches in {})", join(&with_patches))
                };
                return Err(format!(
                    "{} is generated by flake-file: pass `--file FILE`, the module to add the patch to{hint}",
                    flake.path.display()
                ));
            }
            (Some(flake), Some(file)) => (flake, file),
        };
        let real = |p: &Path| {
            p.canonicalize()
                .map_err(|e| format!("could not read {}: {e}", p.display()))
        };
        let wanted = real(file)?;
        if real(&flake.path)? == wanted {
            return Err(format!(
                "{} is generated by flake-file, so a patch added to it would be lost: \
                 pass the module to add the patch to",
                file.display()
            ));
        }
        self.files
            .iter()
            .position(|f| real(&f.path).is_ok_and(|p| p == wanted))
            .ok_or_else(|| {
                format!(
                    "{} is not one of the flake-file modules, so `trim` would not find the patch: \
                     they are the .nix files next to and below {} that are not ignored by git, \
                     hidden, or in a directory with its own flake.nix",
                    file.display(),
                    flake.path.display()
                )
            })
    }

    /// What the files are.
    const fn top(&self) -> Scope {
        if self.is_generated() {
            Scope::Module
        } else {
            Scope::Flake
        }
    }

    /// The managed inputs in source order.
    #[must_use]
    pub fn inputs(&self) -> &[ManagedInput] {
        &self.inputs
    }

    /// Where the inputs are, for messages.
    #[must_use]
    pub fn location(&self) -> String {
        if self.is_generated() {
            "the flake-file modules".into()
        } else {
            self.files[0].path.display().to_string()
        }
    }

    /// Whether nixpkgs-patcher is referenced anywhere.
    #[must_use]
    pub fn has_nixpkgs_patcher(&self) -> bool {
        self.files
            .iter()
            .chain(&self.generated)
            .any(|f| has_nixpkgs_patcher(&f.text))
    }

    /// The managed inputs that are in the generated flake.nix but in no module:
    /// flake.nix is out of date, or a module computes them.
    ///
    /// # Errors
    ///
    /// When the generated flake.nix cannot be parsed.
    pub fn only_generated(&self) -> Result<Vec<String>, String> {
        let mut inputs = Vec::new();
        if let Some(flake) = &self.generated {
            scan(0, flake, Scope::Flake, &mut inputs)?;
        }
        Ok(inputs
            .into_iter()
            .map(|i| i.name)
            .filter(|n| !self.inputs.iter().any(|i| i.name == *n))
            .collect())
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
    /// place for an input.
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
        let here = |e: &&Entry| e.file == file && e.open;
        let above = b
            .and_then(|b| b.entries.iter().find(here))
            .map(|e| Slot::beside(e, At::Before(e.range.start), src));
        let below = a
            .and_then(|a| a.entries.iter().rfind(here))
            .map(|e| Slot::beside(e, At::After(e.range.end), src));
        let slot = above
            .or(below)
            .map_or_else(|| self.append_slot(file, &name), Ok)?;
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
        let renamed = b.zip(renamed).map(|(b, (old, new))| Rename {
            files: self.files_of(b),
            mentioned_in: self.mentions(&old, &changed),
            old,
            new,
        });
        Ok(AddResult::Added {
            name,
            file: self.files[file].path.clone(),
            renamed,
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

    /// Where the file with index `file` has room for the new input `name`.
    fn append_slot(&self, file: usize, name: &str) -> Result<Slot, String> {
        let f = &self.files[file];
        let path = f.path.display();
        if let Some(slot) = scan(file, f, self.top(), &mut vec![])? {
            return Ok(slot);
        }
        if !self.is_generated() {
            return Err(format!("no inputs found in {path}"));
        }
        let module = rnix::Root::parse(&f.text).tree().expr();
        let (set, prefix) = module
            .ok_or_else(|| "it is empty".into())
            .and_then(|m| flake_file::place_for_input(m, name))
            .map_err(|e| format!("no place for a new input in {path}: {e}; pass another module"))?;
        Slot::at_end_of(&set, prefix, &f.text)
            .ok_or_else(|| format!("no place for a new input in {path}"))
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
        Sources::new(
            vec![SourceFile {
                path: "flake.nix".into(),
                text: src.into(),
            }],
            None,
        )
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
                ..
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
    fn add_after_an_entry_on_the_last_line() {
        let src = "{ inputs.nixpkgs-patch-5.url = \"x\"; }";
        for post in [None, Some("5")] {
            let (text, _, _) = added(apply_patch_ordered("7", 7, post, None, src));
            assert_eq!(
                names_in_order(&text),
                ["nixpkgs-patch-5", "nixpkgs-patch-7"],
                "{text}"
            );
        }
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

    fn modules(texts: &[&str]) -> Result<Sources, String> {
        let file = |path: String, text: &str| SourceFile {
            path: path.into(),
            text: text.into(),
        };
        Sources::new(
            texts
                .iter()
                .enumerate()
                .map(|(i, t)| file(format!("{i}.nix"), t))
                .collect(),
            Some(file("flake.nix".into(), "{ }")),
        )
    }

    /// The names and PRs of the inputs in the module `src`.
    fn module_inputs(src: &str) -> Vec<(String, Option<u64>)> {
        let inputs = modules(&[src]).unwrap().inputs;
        inputs.into_iter().map(|i| (i.name, i.pr)).collect()
    }

    #[test]
    fn finds_inputs_in_every_spelling_of_a_module() {
        let input = r#"nixpkgs-patch-a = { url = "https://github.com/NixOS/nixpkgs/pull/7.patch"; flake = false; };"#;
        for module in [
            "{ flake-file.inputs = { INPUT }; }",
            "{ flake-file = { inputs = { INPUT }; }; }",
            "{ flake-file = { inputs.INPUT }; }",
            "{ flake-file.inputs.INPUT }",
            "{ inputs = { INPUT }; }",
            "{ inputs.INPUT }",
            "{ config.flake-file.inputs.INPUT }",
            "{ config = { flake-file = { inputs.INPUT }; }; }",
            "{ config.inputs.INPUT }",
            "{ \"flake-file\".\"inputs\".INPUT }",
            "{ lib, ... }: { flake-file.inputs.INPUT }",
            "{ ... }@top: { x, ... }: ({ flake-file.inputs.INPUT })",
            "{ lib, ... }: let x = 1; in with lib; assert true; rec { flake-file.inputs.INPUT }",
            "{ lib, c, ... }: { config = lib.mkIf c { flake-file.inputs.INPUT }; }",
            "{ lib, c, ... }: { config = lib.mkMerge [ { } (lib.mkIf c { inputs.INPUT }) ]; }",
            "{ lib, c, ... }: { flake-file.inputs = lib.optionalAttrs c { INPUT }; }",
            "{ lib, c, ... }: { flake-file.inputs = { } // (if c then { INPUT } else { }); }",
            "inputs: inputs.flake-parts.lib.mkFlake { inherit inputs; } { flake-file.inputs.INPUT }",
        ] {
            assert_eq!(
                module_inputs(&module.replace("INPUT", input)),
                [("nixpkgs-patch-a".into(), Some(7))],
                "{module}"
            );
        }
        let url = r#"lib.mkDefault "https://github.com/NixOS/nixpkgs/pull/7.patch""#;
        for src in [
            format!("{{ lib, ... }}: {{ inputs.nixpkgs-patch-a.url = {url}; }}"),
            format!(
                "{{ lib, c, ... }}: {{ inputs.nixpkgs-patch-a = lib.mkIf c {{ url = {url}; }}; }}"
            ),
        ] {
            assert_eq!(
                module_inputs(&src),
                [("nixpkgs-patch-a".into(), Some(7))],
                "{src}"
            );
        }
    }

    #[test]
    fn other_attributes_of_a_module_are_not_inputs() {
        for src in [
            "let inputs.nixpkgs-patch-1.url = \"x\"; in { }",
            "let flake-file.inputs = { nixpkgs-patch-1.url = \"x\"; }; in { inherit flake-file; }",
            "{ perSystem.inputs.nixpkgs-patch-1.url = \"x\"; }",
            "{ flake-file.nixpkgs-patch-1.url = \"x\"; }",
            "{ flake-file.config.inputs.nixpkgs-patch-1.url = \"x\"; }",
            "{ flake-file.inputs.nixpkgs.inputs.nixpkgs-patch-1.follows = \"x\"; }",
            "{ flake-file.inputs.bcachefs-nixpkgs-patch-1.url = \"x\"; }",
            "{ nixpkgs-patch-1.url = \"x\"; }",
        ] {
            assert_eq!(module_inputs(src), [], "{src}");
        }
    }

    #[test]
    fn inputs_are_merged_across_modules() {
        let sources = modules(&[
            "{ flake-file.inputs.nixpkgs-patch-a.flake = false; }",
            "{ }",
            "{ inputs.nixpkgs-patch-a.url = \"https://github.com/NixOS/nixpkgs/pull/7.diff\"; }",
        ])
        .unwrap();
        let [input] = sources.inputs() else {
            panic!("expected one input, got {:?}", sources.inputs());
        };
        assert_eq!(
            (input.name.as_str(), input.pr),
            ("nixpkgs-patch-a", Some(7))
        );
        assert_eq!(
            sources.files_of(input),
            ["0.nix", "2.nix"].map(PathBuf::from)
        );
        let removed = sources.remove(&[input]);
        let texts: Vec<_> = removed.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(
            texts,
            ["{  }", "{  }"],
            "the module without it is unchanged"
        );
    }

    #[test]
    fn only_modules_with_patches_are_parsed() {
        assert!(modules(&["{ not nix"]).is_ok());
        let error = modules(&["{ }", "{ inputs.nixpkgs-patch-1"]).unwrap_err();
        assert!(error.starts_with("1.nix: could not parse"), "{error}");
    }

    /// `src` after adding PR 1 to it, on one line, with the new input's value
    /// as `NEW`.
    fn with_pr_1(src: &str) -> Result<String, String> {
        let (text, _, _) = added(Ok(modules(&[src])?.add(0, "1", 1, None, None)?));
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        Ok(text.replace(
            "{ url = \"https://github.com/NixOS/nixpkgs/pull/1.patch\"; flake = false; };",
            "NEW",
        ))
    }

    #[test]
    fn modules_get_inputs_next_to_the_existing_ones() {
        for (module, expected) in [
            (
                "{ inputs = { a.url = \"x\"; }; b = 1; }",
                "{ inputs = { a.url = \"x\"; nixpkgs-patch-1 = NEW }; b = 1; }",
            ),
            (
                "{ flake-file.inputs.a.url = \"x\"; b = 1; }",
                "{ flake-file.inputs.a.url = \"x\"; flake-file.inputs.nixpkgs-patch-1 = NEW b = 1; }",
            ),
            (
                "{ flake-file = { inputs.a.url = \"x\"; }; }",
                "{ flake-file = { inputs.a.url = \"x\"; inputs.nixpkgs-patch-1 = NEW }; }",
            ),
            (
                "{ lib, c, ... }: { config = lib.mkMerge [ { inputs.a.url = \"x\"; } (lib.mkIf c { inputs.b.url = \"y\"; }) ]; }",
                "{ lib, c, ... }: { config = lib.mkMerge [ { inputs.a.url = \"x\"; inputs.nixpkgs-patch-1 = NEW } (lib.mkIf c { inputs.b.url = \"y\"; }) ]; }",
            ),
        ] {
            assert_eq!(with_pr_1(module).as_deref(), Ok(expected));
        }
    }

    #[test]
    fn modules_without_inputs_get_them_in_their_own_set() {
        for (module, expected) in [
            ("{ }", "{ flake-file.inputs.nixpkgs-patch-1 = NEW }"),
            (
                "{ lib, ... }: let x = { }; in { imports = [ ]; }",
                "{ lib, ... }: let x = { }; in { imports = [ ]; flake-file.inputs.nixpkgs-patch-1 = NEW }",
            ),
            (
                "{ flake-file = { description = \"x\"; }; }",
                "{ flake-file = { description = \"x\"; }; flake-file.inputs.nixpkgs-patch-1 = NEW }",
            ),
            (
                "{ options.a = 1; }",
                "{ options.a = 1; config.flake-file.inputs.nixpkgs-patch-1 = NEW }",
            ),
            (
                "{ config.a = 1; }",
                "{ config.a = 1; config.flake-file.inputs.nixpkgs-patch-1 = NEW }",
            ),
            (
                "{ options.a = 1; config = ({ a = 1; }); b = 1; }",
                "{ options.a = 1; config = ({ a = 1; flake-file.inputs.nixpkgs-patch-1 = NEW }); b = 1; }",
            ),
            (
                "inputs: inputs.flake-parts.lib.mkFlake { inherit inputs; } { imports = [ ]; }",
                "inputs: inputs.flake-parts.lib.mkFlake { inherit inputs; } { imports = [ ]; flake-file.inputs.nixpkgs-patch-1 = NEW }",
            ),
        ] {
            assert_eq!(with_pr_1(module).as_deref(), Ok(expected));
        }
    }

    #[test]
    fn modules_without_a_place_for_an_input_are_errors() {
        for module in [
            // Nix rejects a second definition next to these
            "{ flake-file = f { }; }",
            "{ inherit (x) flake-file; }",
            "{ flake-file.inputs = import ./inputs.nix; }",
            "{ options.a = 1; config = lib.mkMerge [ ]; }",
            // the new input would be conditional, or an argument
            "{ flake-file.inputs = lib.mkIf c { a.url = \"x\"; }; }",
            "{ config = lib.mkIf c { inputs.a.url = \"x\"; }; }",
            "{ flake-file.inputs = lib.mapAttrs f { a = \"x\"; }; }",
            // no attribute set that is the module's
            "import ./x.nix",
            "inputs: inputs.flake-parts.lib.mkFlake { inherit inputs; }",
            "inputs: inputs.flake-parts.lib.mkFlake { inherit inputs; } ./modules",
        ] {
            let error = with_pr_1(module).unwrap_err();
            assert!(
                error.starts_with("no place for a new input in 0.nix"),
                "{module}: {error}"
            );
        }
    }

    #[test]
    fn targets_in_modules_order_the_new_input() {
        let a = "{\n  flake-file.inputs.nixpkgs-patch-5.url = \"https://github.com/NixOS/nixpkgs/pull/5.patch\";\n  x = 1;\n}\n";
        let b = "{\n  flake-file = {\n    inputs.nixpkgs-patch-5.flake = false;\n  };\n}\n";
        let sources = modules(&[a, b, "{ }"]).unwrap();
        let texts = |file, post, pre| match sources.add(file, "7", 7, post, pre).unwrap() {
            AddResult::Added { changed, .. } => changed
                .into_iter()
                .map(|f| (f.path.display().to_string(), f.text))
                .collect::<Vec<_>>(),
            other @ AddResult::Present { .. } => panic!("{other:?}"),
        };
        let block = |indent: &str, name: &str| input_block(name, 7, indent, "inputs.");
        let renamed = |s: &str| s.replace("nixpkgs-patch-5", "nixpkgs-patch-5-1");
        // next to the target if it is in the file, in that entry's style
        assert_eq!(
            texts(1, None, Some("5")),
            [
                ("0.nix".into(), renamed(a)),
                (
                    "1.nix".into(),
                    renamed(b).replace(
                        "    inputs.",
                        &format!("{}    inputs.", block("    ", "nixpkgs-patch-5-0-7"))
                    )
                )
            ]
        );
        assert_eq!(
            texts(1, Some("5"), None),
            [(
                "1.nix".into(),
                b.replace(
                    "= false;\n",
                    &format!("= false;\n{}", block("    ", "nixpkgs-patch-7"))
                )
            )]
        );
        // in a file without the target, at the end
        let [first, second, third] = &texts(2, None, Some("5"))[..] else {
            panic!("three files change");
        };
        assert_eq!((&first.1, &second.1), (&renamed(a), &renamed(b)));
        assert!(
            third
                .1
                .contains("flake-file.inputs.nixpkgs-patch-5-0-7 = {")
        );
    }

    #[test]
    fn conditional_entries_do_not_attract_the_new_input() {
        let module = "{ lib, c, ... }: {\n  config = lib.mkMerge [\n    { inputs.a.url = \"x\"; }\n    (lib.mkIf c { inputs.nixpkgs-patch-5.url = \"y\"; })\n  ];\n}";
        for (post, pre, name) in [
            (None, Some("5"), "nixpkgs-patch-5-0-7"),
            (Some("5"), None, "nixpkgs-patch-7"),
        ] {
            let sources = modules(&[module]).unwrap();
            let (text, new, _) = added(sources.add(0, "7", 7, post, pre));
            assert_eq!(new, name);
            assert!(pos(&text, name) < pos(&text, "lib.mkIf"), "{text}");
        }
    }
}

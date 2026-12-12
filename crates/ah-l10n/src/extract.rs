// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Rust side of `just l10n-extract` (feature `build`; specs/Localization.md
//! § Message API, "Extraction").
//!
//! A `syn` scanner finds every `t!` and `tn!` call in a crate's `src/`,
//! describes it with the same code the macros run (so the keys agree), and
//! writes `<crate>/l10n/en/<namespace>.literals.ftl`: one entry per key with
//! its context, translator comment, declared variables and source locations
//! as comments. It fails when two literals hash to the same key with a
//! different identity, which no single macro expansion can see.
//!
//! Translations follow a reworded literal: when an old key disappears and a
//! new key appears at one of its source locations, each locale's entry is
//! renamed to the new key under `# fuzzy: was <old key>` and is not shown
//! until a translator removes that line. A translation whose key is gone with
//! no successor is kept as an `# obsolete:` comment.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use syn::visit::Visit;

use crate::catalog;
use crate::shared::args::{TInput, TnInput};
use crate::shared::describe::{Described, describe};
use crate::shared::namespace;

/// One literal and every place it is used.
pub struct Literal {
    pub described: Described,
    /// `path:line`, relative to the crate directory, sorted.
    pub locations: BTreeSet<String>,
}

/// The literals of one crate.
pub struct CrateLiterals {
    pub crate_dir: PathBuf,
    pub namespace: String,
    pub literals: BTreeMap<String, Literal>,
}

struct Scanner<'a> {
    file: &'a str,
    found: Vec<(Described, String)>,
    errors: Vec<String>,
    /// The line of every call the scanner handled, for the completeness check.
    lines: Vec<usize>,
}

/// One `t!`/`tn!` call found in a token stream.
struct Call {
    plural: bool,
    tokens: proc_macro2::TokenStream,
    line: usize,
}

/// Every `t!`/`tn!` call in `tokens`, at any depth: `t` or `tn`, an `!` that
/// is not part of `!=`, then a delimited group. `syn` keeps the arguments of
/// any other macro (`format!`, `vec!`, …) as opaque tokens, so a call written
/// inside one is only visible this way (fleet-review-2, review-l10n-tui-bc).
/// A call's own arguments are searched too. `macro_rules!` bodies are
/// skipped: their `$` fragments are templates, not calls; a literal call in
/// one is reported by [`literal_template_calls`].
fn calls_in(tokens: proc_macro2::TokenStream, out: &mut Vec<Call>) {
    use proc_macro2::{Spacing, TokenTree};
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut i = 0;
    while i < trees.len() {
        match (&trees[i], trees.get(i + 1), trees.get(i + 2)) {
            (TokenTree::Ident(ident), Some(TokenTree::Punct(bang)), next)
                if bang.as_char() == '!' && bang.spacing() == Spacing::Alone =>
            {
                let name = ident.to_string();
                if let (true, Some(TokenTree::Group(group))) = (name == "t" || name == "tn", next) {
                    out.push(Call {
                        plural: name == "tn",
                        tokens: group.stream(),
                        line: ident.span().start().line,
                    });
                    // A call can sit in another call's arguments:
                    // t!("…", name = tr(&t!("…"))).
                    calls_in(group.stream(), out);
                    i += 3;
                    continue;
                }
                if name == "macro_rules" {
                    // `macro_rules! name { … }`: skip the name and the body.
                    i += 4;
                    continue;
                }
            }
            (TokenTree::Group(group), _, _) => calls_in(group.stream(), out),
            _ => {}
        }
        i += 1;
    }
}

/// The lines of `t!`/`tn!` calls inside `macro_rules!` bodies whose
/// arguments hold no `$` fragment: a literal message written in a template,
/// which extraction does not see (each expansion site holds only the macro's
/// own arguments), so it is an error rather than a silently dropped message.
fn literal_template_calls(tokens: proc_macro2::TokenStream) -> Vec<usize> {
    use proc_macro2::TokenTree;
    fn has_fragment(tokens: proc_macro2::TokenStream) -> bool {
        tokens.into_iter().any(|tree| match tree {
            TokenTree::Punct(punct) => punct.as_char() == '$',
            TokenTree::Group(group) => has_fragment(group.stream()),
            _ => false,
        })
    }
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut lines = Vec::new();
    for (i, tree) in trees.iter().enumerate() {
        match (tree, trees.get(i + 1), trees.get(i + 3)) {
            (
                TokenTree::Ident(ident),
                Some(TokenTree::Punct(bang)),
                Some(TokenTree::Group(body)),
            ) if ident == "macro_rules" && bang.as_char() == '!' => {
                let mut calls = Vec::new();
                calls_in_template(body.stream(), &mut calls);
                lines.extend(
                    calls
                        .into_iter()
                        .filter(|call| !has_fragment(call.tokens.clone()))
                        .map(|call| call.line),
                );
            }
            (TokenTree::Group(group), _, _) => lines.extend(literal_template_calls(group.stream())),
            _ => {}
        }
    }
    lines
}

/// Like [`calls_in`] but inside a `macro_rules!` body, where no nested body
/// is skipped: every `t!`/`tn!` token sequence counts.
fn calls_in_template(tokens: proc_macro2::TokenStream, out: &mut Vec<Call>) {
    use proc_macro2::{Spacing, TokenTree};
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, tree) in trees.iter().enumerate() {
        match (tree, trees.get(i + 1), trees.get(i + 2)) {
            (
                TokenTree::Ident(ident),
                Some(TokenTree::Punct(bang)),
                Some(TokenTree::Group(group)),
            ) if (ident == "t" || ident == "tn")
                && bang.as_char() == '!'
                && bang.spacing() == Spacing::Alone =>
            {
                out.push(Call {
                    plural: ident == "tn",
                    tokens: group.stream(),
                    line: ident.span().start().line,
                });
            }
            (TokenTree::Group(group), _, _) => calls_in_template(group.stream(), out),
            _ => {}
        }
    }
}

impl Scanner<'_> {
    fn record(&mut self, call: Call) {
        let location = format!("{}:{}", self.file, call.line);
        self.lines.push(call.line);
        let described = if call.plural {
            syn::parse2::<TnInput>(call.tokens).and_then(|TnInput(input)| describe(&input, true))
        } else {
            syn::parse2::<TInput>(call.tokens).and_then(|TInput(input)| describe(&input, false))
        };
        match described {
            Ok(described) => self.found.push((described, location)),
            Err(error) => self.errors.push(format!("{location}: {error}")),
        }
    }
}

impl<'ast> Visit<'ast> for Scanner<'_> {
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let Some(last) = mac.path.segments.last() else {
            return;
        };
        let name = last.ident.to_string();
        if name == "t" || name == "tn" {
            self.record(Call {
                plural: name == "tn",
                tokens: mac.tokens.clone(),
                line: last.ident.span().start().line,
            });
            // Calls in this call's own arguments.
            let mut calls = Vec::new();
            calls_in(mac.tokens.clone(), &mut calls);
            for call in calls {
                self.record(call);
            }
        } else if name != "macro_rules" {
            // Any other macro: its arguments are tokens, so search them.
            let mut calls = Vec::new();
            calls_in(mac.tokens.clone(), &mut calls);
            for call in calls {
                self.record(call);
            }
        }
    }
}

/// The lines of calls `tokens` (a whole file) holds that the scanner did not
/// handle: anywhere `syn`'s visitor does not reach, such as an attribute.
fn missed_calls(file_tokens: proc_macro2::TokenStream, handled: &[usize]) -> Vec<usize> {
    let mut all = Vec::new();
    calls_in(file_tokens, &mut all);
    let mut handled = handled.to_vec();
    let mut missed = Vec::new();
    for call in all {
        if let Some(at) = handled.iter().position(|line| *line == call.line) {
            handled.swap_remove(at);
        } else {
            missed.push(call.line);
        }
    }
    missed
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn package_name(crate_dir: &Path) -> Result<String, String> {
    let manifest = crate_dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest)
        .map_err(|e| format!("cannot read {}: {e}", manifest.display()))?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("{}: {e}", manifest.display()))?;
    value
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("{}: no [package] name", manifest.display()))
}

/// Scans `<crate_dir>/src` (and `tests/`, `examples/`, `benches/`).
pub fn scan_crate(crate_dir: &Path) -> Result<CrateLiterals, String> {
    let package = package_name(crate_dir)?;
    let namespace = namespace::resolve(crate_dir, &package)?;
    let mut files = Vec::new();
    for sub in ["src", "tests", "examples", "benches"] {
        rust_files(&crate_dir.join(sub), &mut files);
    }
    let mut errors = Vec::new();
    let mut literals: BTreeMap<String, Literal> = BTreeMap::new();
    for path in files {
        let relative = path.strip_prefix(crate_dir).unwrap_or(&path).display().to_string();
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let syntax = match syn::parse_file(&text) {
            Ok(syntax) => syntax,
            Err(error) => {
                errors.push(format!("{relative}: does not parse: {error}"));
                continue;
            }
        };
        let mut scanner = Scanner {
            file: &relative,
            found: Vec::new(),
            errors: Vec::new(),
            lines: Vec::new(),
        };
        scanner.visit_file(&syntax);
        errors.extend(scanner.errors);
        // Completeness: every call in the file's tokens was extracted, so a
        // place the scanner cannot reach fails the build and `--check`
        // instead of leaving a message out of the catalog unnoticed.
        if let Ok(tokens) = text.parse::<proc_macro2::TokenStream>() {
            for line in missed_calls(tokens.clone(), &scanner.lines) {
                errors.push(format!(
                    "{relative}:{line}: a t!/tn! call the extractor cannot reach; move it into an expression"
                ));
            }
            for line in literal_template_calls(tokens) {
                errors.push(format!(
                    "{relative}:{line}: a literal t!/tn! inside a macro_rules! body is not extracted; pass the message to the macro instead"
                ));
            }
        }
        for (described, location) in scanner.found {
            match literals.get_mut(&described.fluent_id) {
                Some(existing) => {
                    if existing.described.entry != described.entry
                        || existing.described.ctx != described.ctx
                    {
                        errors.push(format!(
                            "key collision: {location} and {} both have key {} but different texts ({:?} vs {:?})",
                            existing.locations.iter().next().cloned().unwrap_or_default(),
                            described.fluent_id,
                            described.texts,
                            existing.described.texts
                        ));
                    } else {
                        existing.locations.insert(location);
                    }
                }
                None => {
                    let id = described.fluent_id.clone();
                    literals.insert(
                        id,
                        Literal {
                            described,
                            locations: BTreeSet::from([location]),
                        },
                    );
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(CrateLiterals {
            crate_dir: crate_dir.to_path_buf(),
            namespace,
            literals,
        })
    } else {
        Err(errors.join("\n"))
    }
}

/// The English `<namespace>.literals.ftl` for a crate's literals.
pub fn render_literals(literals: &CrateLiterals) -> String {
    let mut out = String::from(
        "# GENERATED by `just l10n-extract` (ah-l10n-extract) from this crate's t!/tn! calls; do not edit.\n",
    );
    for literal in literals.literals.values() {
        let d = &literal.described;
        out.push('\n');
        if let Some(ctx) = &d.ctx {
            out.push_str(&format!("# ctx: {}\n", one_line(ctx)));
        }
        if let Some(id) = &d.explicit_id {
            out.push_str(&format!("# id: {}\n", one_line(id)));
        }
        if let Some(comment) = &d.comment {
            out.push_str(&format!("# comment: {}\n", one_line(comment)));
        }
        if let Some(count) = &d.count {
            out.push_str(&format!("# count: {count}\n"));
        }
        if !d.vars.is_empty() {
            out.push_str(&format!("# vars: {}\n", d.vars.join(", ")));
        }
        for location in &literal.locations {
            out.push_str(&format!("# at: {location}\n"));
        }
        out.push_str(&d.entry);
    }
    out
}

fn one_line(text: &str) -> String {
    text.replace('\n', "\\n")
}

/// The result of extracting one crate.
pub struct Report {
    pub namespace: String,
    pub literals_file: PathBuf,
    /// Whether the English file changed (or would, with `check`).
    pub changed: bool,
    /// Locale files whose translations were carried or marked obsolete.
    pub carried: Vec<PathBuf>,
}

/// Extracts a crate. With `check`, writes nothing and reports whether the
/// committed English file is current.
pub fn extract_crate(crate_dir: &Path, check: bool) -> Result<Report, String> {
    let literals = scan_crate(crate_dir)?;
    let tree = crate_dir.join("l10n");
    let literals_file = tree.join("en").join(format!("{}.literals.ftl", literals.namespace));
    let rendered = render_literals(&literals);
    let existing = std::fs::read_to_string(&literals_file).ok();
    // A crate with no literals needs no literals file: only a file that exists
    // must match what extraction writes.
    let changed = match &existing {
        Some(old) => *old != rendered,
        None => !literals.literals.is_empty(),
    };
    let old = existing.unwrap_or_default();
    let mut report = Report {
        namespace: literals.namespace.clone(),
        literals_file: literals_file.clone(),
        changed,
        carried: Vec::new(),
    };
    if check || !changed {
        return Ok(report);
    }

    // Successors of removed keys: a new key at one of the old key's locations.
    let old_entries = catalog::split_entries(&old);
    let mut successors: BTreeMap<String, Option<String>> = BTreeMap::new();
    for entry in &old_entries {
        let Some(id) = &entry.id else { continue };
        if literals.literals.contains_key(id) {
            continue;
        }
        let old_locations: BTreeSet<String> = entry
            .text
            .lines()
            .filter_map(|line| line.strip_prefix("# at: "))
            .map(str::to_string)
            .collect();
        let successor = literals
            .literals
            .iter()
            .find(|(new_id, literal)| {
                !old_entries.iter().any(|e| e.id.as_deref() == Some(new_id.as_str()))
                    && !literal.locations.is_disjoint(&old_locations)
            })
            .map(|(new_id, _)| new_id.clone());
        successors.insert(id.clone(), successor);
    }

    std::fs::create_dir_all(literals_file.parent().expect("en dir"))
        .map_err(|e| format!("cannot create {}: {e}", tree.display()))?;
    std::fs::write(&literals_file, &rendered)
        .map_err(|e| format!("cannot write {}: {e}", literals_file.display()))?;

    if successors.is_empty() {
        return Ok(report);
    }
    let Ok(locales) = std::fs::read_dir(&tree) else {
        return Ok(report);
    };
    let mut dirs: Vec<PathBuf> = locales
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        if dir.file_name().is_some_and(|n| n == "en") {
            continue;
        }
        let path = dir.join(format!("{}.literals.ftl", literals.namespace));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let entries = catalog::split_entries(&text);
        let present: BTreeSet<String> = entries.iter().filter_map(|e| e.id.clone()).collect();
        let mut out = String::new();
        let mut touched = false;
        for entry in entries {
            let successor = entry
                .id
                .as_ref()
                .and_then(|id| successors.get(id).map(|s| (id.clone(), s.clone())));
            match successor {
                Some((old_id, Some(new_id))) if !present.contains(&new_id) => {
                    touched = true;
                    out.push_str(&format!("# fuzzy: was {old_id}\n"));
                    out.push_str(&rename_entry(&entry.text, &old_id, &new_id));
                }
                Some((old_id, _)) => {
                    touched = true;
                    for line in entry.text.lines() {
                        if line.starts_with('#') {
                            out.push_str(line);
                        } else {
                            out.push_str(&format!("# obsolete: {line}"));
                        }
                        out.push('\n');
                    }
                    let _ = old_id;
                }
                None => out.push_str(&entry.text),
            }
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
        if touched {
            std::fs::write(&path, out)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            report.carried.push(path);
        }
    }
    Ok(report)
}

fn rename_entry(text: &str, old_id: &str, new_id: &str) -> String {
    let mut out = String::new();
    let mut renamed = false;
    for line in text.split_inclusive('\n') {
        if !renamed && line.starts_with(old_id) {
            out.push_str(new_id);
            out.push_str(&line[old_id.len()..]);
            renamed = true;
        } else {
            out.push_str(line);
        }
    }
    out
}

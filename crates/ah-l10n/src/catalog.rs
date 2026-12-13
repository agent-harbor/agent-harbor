// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading and checking Fluent catalogs.
//!
//! Every provider checks a translation against the English message of the
//! same key before using it (specs/Localization.md § Catalog providers,
//! "Checked at load"): an entry for an unknown key, one that uses a variable
//! the English message does not declare, uses a text argument as a number,
//! has an attribute English lacks, does not parse, or is marked fuzzy
//! (`# fuzzy: was <key>`) is refused with its reason, and the rest of the
//! file is used. The `static` provider runs the same checks in `build.rs`
//! and fails the build instead.
//!
//! Fluent's own parser reports no spans, so a file is first split into
//! entries by its line structure (an entry starts at a line that begins with
//! an identifier or `-`, together with the `#` comment lines directly above
//! it), and each entry is parsed on its own; the accepted entries are
//! joined back into the source the bundle is built from.

use std::collections::{BTreeMap, BTreeSet};

use fluent_syntax::ast;

/// CLDR plural categories; a selector with one of these keys is numeric.
const PLURAL_CATEGORIES: &[&str] = &["zero", "one", "two", "few", "many"];

/// What a message uses: its variables, the ones it uses as numbers, its
/// attributes, and the variables its comment declares (`# vars: a, b`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Signature {
    pub vars: BTreeSet<String>,
    pub numeric: BTreeSet<String>,
    pub attributes: BTreeSet<String>,
    pub declared: BTreeSet<String>,
}

impl Signature {
    /// Every variable a translation of this message may use.
    pub fn allowed(&self) -> BTreeSet<String> {
        self.vars.union(&self.declared).cloned().collect()
    }
}

/// One entry of a Fluent file.
#[derive(Debug, Clone)]
pub struct Entry {
    /// The entry's text, comment lines included.
    pub text: String,
    /// The message or term identifier (`-name` for a term); `None` for a
    /// standalone comment or junk.
    pub id: Option<String>,
    pub signature: Signature,
    /// Set by `# fuzzy: was <key>` in the entry's comment.
    pub fuzzy: bool,
    /// Parse errors, when the entry is junk.
    pub error: Option<String>,
}

/// Splits a Fluent source into entries (see the module comment).
pub fn split_entries(source: &str) -> Vec<Entry> {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut pending_comment = String::new();
    for line in source.split_inclusive('\n') {
        // A message starts with its identifier (an ASCII letter) and a term
        // with `-`. Fluent lets a select's `[key]`, `*[key]` and closing `}`
        // sit at column 0, so those continue the entry above.
        let starts_entry = line.starts_with(|c: char| c.is_ascii_alphabetic() || c == '-');
        if line.starts_with('#') {
            // A `#` comment attaches to the entry right below it; `##` and
            // `###` comments and comments followed by a blank line stand alone.
            pending_comment.push_str(line);
            continue;
        }
        if starts_entry {
            if !current.trim().is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            current.clear();
            current.push_str(&pending_comment);
            pending_comment.clear();
            current.push_str(line);
            continue;
        }
        if !pending_comment.is_empty() {
            // A blank or indented line after comments detaches them.
            if !current.trim().is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            chunks.push(std::mem::take(&mut pending_comment));
        }
        current.push_str(line);
    }
    if !current.trim().is_empty() {
        chunks.push(current);
    }
    if !pending_comment.is_empty() {
        chunks.push(pending_comment);
    }
    chunks.into_iter().map(|chunk| parse_entry(&chunk)).collect()
}

fn parse_entry(text: &str) -> Entry {
    let mut entry = Entry {
        text: text.to_string(),
        id: None,
        signature: Signature::default(),
        fuzzy: false,
        error: None,
    };
    let resource = match fluent_syntax::parser::parse(text) {
        Ok(resource) => resource,
        Err((resource, errors)) => {
            entry.error = Some(format!("{errors:?}"));
            resource
        }
    };
    for item in resource.body {
        match item {
            ast::Entry::Message(message) => {
                entry.id = Some(message.id.name.to_string());
                if let Some(comment) = &message.comment {
                    apply_comment(&mut entry, &comment.content);
                }
                if let Some(value) = &message.value {
                    collect_pattern(value, &mut entry.signature);
                }
                for attribute in &message.attributes {
                    entry.signature.attributes.insert(attribute.id.name.to_string());
                    collect_pattern(&attribute.value, &mut entry.signature);
                }
            }
            ast::Entry::Term(term) => {
                entry.id = Some(format!("-{}", term.id.name));
                if let Some(comment) = &term.comment {
                    apply_comment(&mut entry, &comment.content);
                }
            }
            ast::Entry::Junk { content } => {
                entry
                    .error
                    .get_or_insert_with(|| format!("does not parse: {}", content.trim_end()));
            }
            _ => {}
        }
    }
    entry
}

fn apply_comment(entry: &mut Entry, lines: &[&str]) {
    for line in lines {
        let line = line.trim();
        if line.starts_with("fuzzy:") {
            entry.fuzzy = true;
        }
        if let Some(vars) = line.strip_prefix("vars:") {
            for var in vars.split(',').map(str::trim).filter(|v| !v.is_empty()) {
                entry.signature.declared.insert(var.to_string());
            }
        }
    }
}

fn collect_pattern(pattern: &ast::Pattern<&str>, signature: &mut Signature) {
    for element in &pattern.elements {
        if let ast::PatternElement::Placeable { expression } = element {
            collect_expression(expression, signature);
        }
    }
}

fn collect_expression(expression: &ast::Expression<&str>, signature: &mut Signature) {
    match expression {
        ast::Expression::Select { selector, variants } => {
            let numeric = variants.iter().any(|variant| match &variant.key {
                ast::VariantKey::NumberLiteral { .. } => true,
                ast::VariantKey::Identifier { name } => PLURAL_CATEGORIES.contains(name),
            });
            if let ast::InlineExpression::VariableReference { id } = selector {
                if numeric {
                    signature.numeric.insert(id.name.to_string());
                }
            }
            collect_inline(selector, signature);
            for variant in variants {
                collect_pattern(&variant.value, signature);
            }
        }
        ast::Expression::Inline(inline) => collect_inline(inline, signature),
    }
}

fn collect_inline(inline: &ast::InlineExpression<&str>, signature: &mut Signature) {
    match inline {
        ast::InlineExpression::VariableReference { id } => {
            signature.vars.insert(id.name.to_string());
        }
        ast::InlineExpression::FunctionReference { id, arguments } => {
            for argument in &arguments.positional {
                if id.name == "NUMBER" {
                    if let ast::InlineExpression::VariableReference { id: var } = argument {
                        signature.numeric.insert(var.name.to_string());
                    }
                }
                collect_inline(argument, signature);
            }
            for named in &arguments.named {
                collect_inline(&named.value, signature);
            }
        }
        ast::InlineExpression::Placeable { expression } => {
            collect_expression(expression, signature)
        }
        ast::InlineExpression::TermReference {
            arguments: Some(arguments),
            ..
        } => {
            for argument in &arguments.positional {
                collect_inline(argument, signature);
            }
        }
        _ => {}
    }
}

/// The English signatures of a namespace, by message ID.
pub fn english_signatures<'a>(
    sources: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, Signature> {
    let mut signatures = BTreeMap::new();
    for source in sources {
        for entry in split_entries(source) {
            if let Some(id) = entry.id {
                if !id.starts_with('-') && !entry.fuzzy && entry.error.is_none() {
                    signatures.insert(id, entry.signature);
                }
            }
        }
    }
    signatures
}

/// Why an entry was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Where the entry came from (a provider name and file or source label).
    pub origin: String,
    pub locale: String,
    pub namespace: String,
    pub id: Option<String>,
    pub reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{}/{}]", self.origin, self.locale, self.namespace)?;
        if let Some(id) = &self.id {
            write!(f, " {id}")?;
        }
        write!(f, ": {}", self.reason)
    }
}

/// Checks one translation entry against the English signatures; `Err` holds
/// the reason it is refused.
pub fn check_entry(entry: &Entry, english: &BTreeMap<String, Signature>) -> Result<(), String> {
    if let Some(error) = &entry.error {
        return Err(format!("does not parse ({error})"));
    }
    let Some(id) = &entry.id else { return Ok(()) };
    if id.starts_with('-') {
        return Ok(());
    }
    if entry.fuzzy {
        return Err("fuzzy: an unconfirmed translation is never shown".to_string());
    }
    let Some(source) = english.get(id) else {
        return Err("no English message has this ID".to_string());
    };
    let allowed = source.allowed();
    if let Some(var) = entry.signature.vars.iter().find(|v| !allowed.contains(*v)) {
        return Err(format!(
            "uses ${var}, which the English message does not declare"
        ));
    }
    if let Some(var) = entry
        .signature
        .numeric
        .iter()
        .find(|v| allowed.contains(*v) && !source.numeric.contains(*v))
    {
        return Err(format!(
            "uses ${var} as a number, but the English message passes it as text"
        ));
    }
    if let Some(attribute) =
        entry.signature.attributes.iter().find(|a| !source.attributes.contains(*a))
    {
        return Err(format!(
            "has attribute .{attribute}, which the English message lacks"
        ));
    }
    Ok(())
}

/// Checks a translation source and returns the accepted text plus refusals.
pub fn filter_translation(
    source: &str,
    english: &BTreeMap<String, Signature>,
    origin: &str,
    locale: &str,
    namespace: &str,
) -> (String, Vec<Refusal>) {
    let mut accepted = String::new();
    let mut refusals = Vec::new();
    for entry in split_entries(source) {
        match check_entry(&entry, english) {
            Ok(()) => {
                accepted.push_str(&entry.text);
                if !entry.text.ends_with('\n') {
                    accepted.push('\n');
                }
            }
            Err(reason) => refusals.push(Refusal {
                origin: origin.to_string(),
                locale: locale.to_string(),
                namespace: namespace.to_string(),
                id: entry.id.clone(),
                reason,
            }),
        }
    }
    (accepted, refusals)
}

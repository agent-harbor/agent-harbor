// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slint's `@tr()` text for a launcher build (feature `build`;
//! specs/Localization.md § Slint launcher, L10N-AREQ5).
//!
//! Slint translates `.slint` text from gettext catalogs it bundles at build
//! time, `<dir>/<lang>/LC_MESSAGES/<crate>.po`
//! (`slint_build::CompilerConfiguration::with_bundled_translations`), and has
//! no transform hook. So the pseudo-locales are catalogs too: [`bundle`]
//! copies a crate's real catalogs into one directory and writes `en-XA` and
//! `ar-XB` catalogs beside them from the `@tr()` calls of its `.slint` files,
//! with the shared transforms of [`crate::pseudo::transform_parts`].
//!
//! A `@tr()` call's context is its explicit `"ctx" =>`, else the name of the
//! enclosing component or global, as the Slint compiler assigns it
//! (`i-slint-compiler` 1.13, `passes/resolving.rs`, `from_at_tr`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::pseudo::{self, Part, Pseudo};

/// One translatable `@tr()` call.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TrString {
    pub context: String,
    pub text: String,
    pub plural: Option<String>,
}

/// Reads a Slint string literal starting at `input[0] == '"'`; returns the
/// unescaped value and the rest after the closing quote.
fn string_literal(input: &str) -> Result<(String, &str), String> {
    let body = input.strip_prefix('"').ok_or("expected a string literal")?;
    let mut value = String::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((value, &body[i + 1..])),
            '\\' => match chars.next() {
                Some((_, '"')) => value.push('"'),
                Some((_, '\\')) => value.push('\\'),
                Some((_, 'n')) => value.push('\n'),
                Some((_, 't')) => value.push('\t'),
                Some((j, 'u')) => {
                    let rest = &body[j + 1..];
                    let close = rest.find('}').ok_or("an unclosed \\u{…} escape")?;
                    let hex = rest
                        .strip_prefix('{')
                        .map(|r| &r[..close - 1])
                        .ok_or("a malformed \\u escape")?;
                    let ch = u32::from_str_radix(hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .ok_or("an invalid \\u escape")?;
                    value.push(ch);
                    for _ in 0..=close {
                        chars.next();
                    }
                }
                _ => return Err("an unknown escape in a string literal".into()),
            },
            _ => value.push(c),
        }
    }
    Err("an unterminated string literal".into())
}

/// Finds every `@tr(…)` in a `.slint` source. A call must start its string
/// literals on the line of `@tr(`, which is how the launcher writes them.
pub fn scan(source: &str) -> Result<Vec<TrString>, String> {
    let mut found = Vec::new();
    let mut component = String::new();
    for (number, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        let declaration = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        for keyword in ["component ", "global "] {
            if let Some(rest) = declaration.strip_prefix(keyword) {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                    .collect();
                if !name.is_empty() {
                    component = name;
                }
            }
        }
        let mut rest = line;
        while let Some(at) = rest.find("@tr(") {
            let call = rest[at + 4..].trim_start();
            let parsed = (|| -> Result<(TrString, &str), String> {
                let (first, after) = string_literal(call)?;
                let after = after.trim_start();
                let (context, text, after) = if let Some(after_arrow) = after.strip_prefix("=>") {
                    let (text, after) = string_literal(after_arrow.trim_start())?;
                    (first, text, after)
                } else {
                    (component.clone(), first, after)
                };
                let after = after.trim_start();
                let (plural, after) = if let Some(after_bar) = after.strip_prefix('|') {
                    let (plural, after) = string_literal(after_bar.trim_start())?;
                    (Some(plural), after)
                } else {
                    (None, after)
                };
                Ok((
                    TrString {
                        context,
                        text,
                        plural,
                    },
                    after,
                ))
            })();
            match parsed {
                Ok((tr, after)) => {
                    found.push(tr);
                    rest = after;
                }
                Err(error) => return Err(format!("line {}: @tr(…): {error}", number + 1)),
            }
        }
    }
    Ok(found)
}

/// Splits a Slint format string into text and placeholders (`{}`, `{0}`,
/// `{n}`); `{{` and `}}` are literal braces.
fn parts(text: &str) -> Vec<Part<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' if bytes.get(i + 1) == Some(&b'{') => i += 2,
            b'}' if bytes.get(i + 1) == Some(&b'}') => i += 2,
            b'{' => {
                if let Some(close) = text[i..].find('}') {
                    if start < i {
                        out.push(Part::Text(&text[start..i]));
                    }
                    out.push(Part::Placeholder(&text[i..i + close + 1]));
                    i += close + 1;
                    start = i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    if start < text.len() {
        out.push(Part::Text(&text[start..]));
    }
    out
}

/// A pseudo-locale's rendering of a Slint format string.
pub fn pseudo_text(pseudo: Pseudo, text: &str) -> String {
    pseudo::transform_parts(pseudo, &parts(text))
}

fn po_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The header of a gettext catalog for `language`. Slint reads catalogs with
/// `polib`, whose metadata parser requires every standard field
/// (polib 0.2, `CatalogMetadata::parse`); the values are fixed so a build
/// is reproducible.
pub fn po_header(language: &str) -> String {
    [
        "Project-Id-Version: ah-background",
        "POT-Creation-Date: 2026-12-11 00:00+0000",
        "PO-Revision-Date: 2026-12-11 00:00+0000",
        "Last-Translator: ",
        "Language-Team: ",
        "MIME-Version: 1.0",
        "Content-Type: text/plain; charset=UTF-8",
        "Content-Transfer-Encoding: 8bit",
        &format!("Language: {language}"),
        "Plural-Forms: nplurals=2; plural=(n != 1);",
    ]
    .iter()
    .map(|field| format!("\"{field}\\n\"\n"))
    .collect()
}

/// A gettext catalog of `strings` translated by `pseudo`.
pub fn pseudo_po(pseudo: Pseudo, strings: &[TrString]) -> String {
    let mut unique: BTreeMap<(String, String), &TrString> = BTreeMap::new();
    for tr in strings {
        unique.entry((tr.context.clone(), tr.text.clone())).or_insert(tr);
    }
    let mut out = format!(
        "# Generated by ah_l10n::build::slint from the @tr() calls; do not edit.\n\
         msgid \"\"\nmsgstr \"\"\n{}",
        po_header(pseudo.tag())
    );
    for tr in unique.values() {
        out.push('\n');
        if !tr.context.is_empty() {
            out.push_str(&format!("msgctxt {}\n", po_string(&tr.context)));
        }
        out.push_str(&format!("msgid {}\n", po_string(&tr.text)));
        match &tr.plural {
            Some(plural) => {
                out.push_str(&format!("msgid_plural {}\n", po_string(plural)));
                out.push_str(&format!(
                    "msgstr[0] {}\n",
                    po_string(&pseudo_text(pseudo, &tr.text))
                ));
                out.push_str(&format!(
                    "msgstr[1] {}\n",
                    po_string(&pseudo_text(pseudo, plural))
                ));
            }
            None => out.push_str(&format!(
                "msgstr {}\n",
                po_string(&pseudo_text(pseudo, &tr.text))
            )),
        }
    }
    out
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let entries =
        std::fs::read_dir(from).map_err(|e| format!("cannot read {}: {e}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("cannot copy {}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Builds the directory to pass to `with_bundled_translations`: the crate's
/// real catalogs from `translations` (when it exists) and `en-XA`/`ar-XB`
/// catalogs generated from the `@tr()` calls of `slint_files`, all named
/// `<crate>.po`. Prints the `rerun-if-changed` directives Cargo needs.
pub fn bundle(
    slint_files: &[PathBuf],
    translations: &Path,
    out_dir: &Path,
    crate_name: &str,
) -> Result<PathBuf, String> {
    let dir = out_dir.join("slint-translations");
    let _ = std::fs::remove_dir_all(&dir);
    if translations.is_dir() {
        copy_tree(translations, &dir)?;
    }
    let mut strings = Vec::new();
    for file in slint_files {
        let source = std::fs::read_to_string(file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        strings.extend(scan(&source).map_err(|e| format!("{}: {e}", file.display()))?);
    }
    for pseudo in [Pseudo::EnXA, Pseudo::ArXB] {
        let messages = dir.join(pseudo.tag()).join("LC_MESSAGES");
        std::fs::create_dir_all(&messages)
            .map_err(|e| format!("cannot create {}: {e}", messages.display()))?;
        let path = messages.join(format!("{crate_name}.po"));
        std::fs::write(&path, pseudo_po(pseudo, &strings))
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(dir)
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `build.rs` helper (feature `build`; specs/Localization.md § Message
//! API, "Typed IDs", and § Catalog providers).
//!
//! A consumer's build script calls [`generate`]; its crate then writes
//! `include!(concat!(env!("OUT_DIR"), "/ah_l10n_generated.rs"));` and gets:
//!
//! - `CATALOGS: ah_l10n::Catalogs`, the English files and the compiled
//!   translations, every translation checked against English here (an entry
//!   that would be refused at load fails the build; a fuzzy entry is left
//!   out);
//! - `msg::<namespace>::<message>(…) -> Msg`, one function per English typed
//!   ID with one parameter per variable: a variable used as a number (a plural
//!   selector or `NUMBER()`) takes `impl ToNumArg`, any other `impl ToArg`.
//!   A missing ID or argument is then a compile error.
//!
//! The tree is `<crate>/l10n/<locale>/<namespace>.ftl` (typed IDs, each
//! starting with its namespace) and `<namespace>.literals.ftl` (literals,
//! written by the extractor).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::catalog::{self, Signature};
use crate::shared::key;

/// Name of the generated file in `OUT_DIR`.
pub const GENERATED_FILE: &str = "ah_l10n_generated.rs";

/// Generates the consumer's catalogs and `msg` module from
/// `$CARGO_MANIFEST_DIR/l10n` into `$OUT_DIR`. Call from `build.rs`; a
/// returned error should fail the build (`.unwrap_or_else(|e| panic!("{e}"))`).
pub fn generate() -> Result<(), String> {
    let manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").map_err(|_| "CARGO_MANIFEST_DIR is not set")?;
    let out_dir = std::env::var("OUT_DIR").map_err(|_| "OUT_DIR is not set")?;
    let tree = Path::new(&manifest_dir).join("l10n");
    cargo_directive(&format!("rerun-if-changed={}", tree.display()));
    let generated = generate_source(&tree)?;
    for file in &generated.inputs {
        cargo_directive(&format!("rerun-if-changed={}", file.display()));
    }
    let out = Path::new(&out_dir).join(GENERATED_FILE);
    std::fs::write(&out, generated.code).map_err(|e| format!("cannot write {}: {e}", out.display()))
}

/// Prints one `cargo:` directive. Build scripts talk to Cargo on stdout
/// (<https://doc.rust-lang.org/cargo/reference/build-scripts.html#outputs-of-the-build-script>);
/// a failed write is not recoverable from a build script, so it is ignored.
fn cargo_directive(directive: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stdout().lock(), "cargo:{directive}");
}

/// Generated code and the files it was made from.
pub struct Generated {
    pub code: String,
    pub inputs: Vec<PathBuf>,
}

struct CatalogFile {
    locale: String,
    namespace: String,
    path: PathBuf,
    text: String,
}

/// Reads `<tree>/<locale>/*.ftl`, skipping `templates` and `_`-prefixed entries.
fn read_tree(tree: &Path) -> Result<Vec<CatalogFile>, String> {
    let mut files = Vec::new();
    let mut locales: Vec<PathBuf> = std::fs::read_dir(tree)
        .map_err(|e| format!("cannot read {}: {e}", tree.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    locales.sort();
    for dir in locales {
        let Some(locale) = dir.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if locale.starts_with('_') || locale == "templates" {
            continue;
        }
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".ftl") else {
                continue;
            };
            let namespace = stem.strip_suffix(".literals").unwrap_or(stem).to_string();
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            files.push(CatalogFile {
                locale: locale.clone(),
                namespace,
                path,
                text,
            });
        }
    }
    Ok(files)
}

/// A Rust identifier for a kebab-case name.
fn rust_ident(kebab: &str) -> String {
    let snake = kebab.replace(['-', '.'], "_");
    const KEYWORDS: &[&str] = &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true",
        "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final",
        "macro", "override", "priv", "try", "typeof", "unsized", "virtual", "yield",
    ];
    if KEYWORDS.contains(&snake.as_str()) {
        format!("r#{snake}")
    } else {
        snake
    }
}

/// Generates the code for a tree (see the module comment).
pub fn generate_source(tree: &Path) -> Result<Generated, String> {
    let files = read_tree(tree)?;
    let mut errors: Vec<String> = Vec::new();
    let english_files: Vec<&CatalogFile> = files.iter().filter(|f| f.locale == "en").collect();
    if english_files.is_empty() {
        return Err(format!(
            "{}: no English catalogs (en/<namespace>.ftl)",
            tree.display()
        ));
    }

    let mut english: BTreeMap<String, BTreeMap<String, Signature>> = BTreeMap::new();
    for file in &english_files {
        let signatures = catalog::english_signatures([file.text.as_str()]);
        for entry in catalog::split_entries(&file.text) {
            if let Some(error) = &entry.error {
                errors.push(format!(
                    "{}: {} does not parse: {error}",
                    file.path.display(),
                    entry.id.unwrap_or_default()
                ));
            }
        }
        english.entry(file.namespace.clone()).or_default().extend(signatures);
    }

    let mut code = String::new();
    code.push_str("// @generated by ah_l10n::build from the l10n/ tree; do not edit.\n\n");

    // Compiled catalogs.
    code.push_str("/// The crate's compiled catalogs (ah_l10n::build).\n");
    code.push_str(
        "pub static CATALOGS: ::ah_l10n::Catalogs = ::ah_l10n::Catalogs {\n    english: &[\n",
    );
    for file in &english_files {
        let _ = writeln!(
            code,
            "        ::ah_l10n::StaticCatalog {{ locale: \"en\", namespace: {:?}, source: include_str!({:?}) }},",
            file.namespace,
            file.path.display().to_string()
        );
    }
    code.push_str("    ],\n    translations: ::ah_l10n::__static_translations![\n");
    for file in files.iter().filter(|f| f.locale != "en") {
        if file.locale.parse::<unic_langid::LanguageIdentifier>().is_err() {
            errors.push(format!(
                "{}: `{}` is not a BCP 47 language tag",
                file.path.display(),
                file.locale
            ));
            continue;
        }
        let Some(signatures) = english.get(&file.namespace) else {
            errors.push(format!(
                "{}: no English catalog has namespace `{}`",
                file.path.display(),
                file.namespace
            ));
            continue;
        };
        let (accepted, refusals) = catalog::filter_translation(
            &file.text,
            signatures,
            &file.path.display().to_string(),
            &file.locale,
            &file.namespace,
        );
        for refusal in refusals {
            // A fuzzy entry is left out of the compiled catalog; anything else
            // that would be refused at load fails the build.
            if !refusal.reason.starts_with("fuzzy:") {
                errors.push(refusal.to_string());
            }
        }
        let _ = writeln!(
            code,
            "        ::ah_l10n::StaticCatalog {{ locale: {:?}, namespace: {:?}, source: {:?} }},",
            file.locale, file.namespace, accepted
        );
    }
    code.push_str("    ],\n};\n\n");

    // Typed IDs.
    code.push_str("/// Typed message IDs, one module per namespace (ah_l10n::build).\n#[allow(dead_code)]\npub mod msg {\n");
    for file in english_files.iter().filter(|f| {
        f.path
            .file_name()
            .is_some_and(|n| !n.to_string_lossy().ends_with(".literals.ftl"))
    }) {
        let namespace = &file.namespace;
        let _ = writeln!(code, "    pub mod {} {{", rust_ident(namespace));
        let source_path = file.path.display().to_string();
        let mut names: BTreeSet<String> = BTreeSet::new();
        for entry in catalog::split_entries(&file.text) {
            let Some(id) = entry.id.clone() else { continue };
            if id.starts_with('-') || entry.error.is_some() {
                continue;
            }
            let Some(rest) = id.strip_prefix(&format!("{namespace}-")) else {
                errors.push(format!(
                    "{}: typed ID `{id}` does not start with its namespace `{namespace}-`",
                    file.path.display()
                ));
                continue;
            };
            let mut targets: Vec<(String, Option<String>)> = vec![(rest.to_string(), None)];
            for attribute in &entry.signature.attributes {
                targets.push((format!("{rest}-{attribute}"), Some(attribute.clone())));
            }
            for (name, attribute) in targets {
                let function = rust_ident(&name);
                if !names.insert(function.clone()) {
                    errors.push(format!(
                        "{}: two messages generate `msg::{}::{function}`",
                        file.path.display(),
                        rust_ident(namespace)
                    ));
                    continue;
                }
                let full_id = match &attribute {
                    Some(attribute) => format!("{id}.{attribute}"),
                    None => id.clone(),
                };
                let key = key::id_key(&full_id);
                let params: Vec<String> = entry
                    .signature
                    .vars
                    .iter()
                    .map(|var| {
                        let bound = if entry.signature.numeric.contains(var) {
                            "ToNumArg"
                        } else {
                            "ToArg"
                        };
                        format!("{}: impl ::ah_l10n::{bound}", rust_ident(var))
                    })
                    .collect();
                let bindings: Vec<String> = entry
                    .signature
                    .vars
                    .iter()
                    .map(|var| {
                        let call = if entry.signature.numeric.contains(var) {
                            "ToNumArg::to_num_arg"
                        } else {
                            "ToArg::to_arg"
                        };
                        format!("({var:?}, ::ah_l10n::{call}(&{}))", rust_ident(var))
                    })
                    .collect();
                let attribute_tokens = match &attribute {
                    Some(attribute) => format!("Some({attribute:?})"),
                    None => "None".to_string(),
                };
                let _ = writeln!(code, "        /// `{full_id}`");
                let _ = writeln!(
                    code,
                    "        pub fn {function}({}) -> ::ah_l10n::Msg {{\n            ::ah_l10n::__private::typed_msg({namespace:?}, {id:?}, {attribute_tokens}, include_str!({source_path:?}), {key}u64, ::std::vec![{}])\n        }}",
                    params.join(", "),
                    bindings.join(", ")
                );
            }
        }
        code.push_str("    }\n");
    }
    code.push_str("}\n");

    if errors.is_empty() {
        Ok(Generated {
            code,
            inputs: files.into_iter().map(|f| f.path).collect(),
        })
    } else {
        Err(format!(
            "ah-l10n catalogs under {} are invalid:\n  {}",
            tree.display(),
            errors.join("\n  ")
        ))
    }
}

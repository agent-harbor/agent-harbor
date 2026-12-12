// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The namespace of a crate's literals (specs/Localization.md § Message API,
//! "Namespaces of literals"): `ah-tui` is `tui`, `ah-background` is
//! `launcher`, and any other crate declares
//! `[package.metadata.ah-l10n] namespace = "…"` in its `Cargo.toml`.
//!
//! Shared by the macros (which read `CARGO_MANIFEST_DIR` and
//! `CARGO_PKG_NAME`) and the extractor through `#[path]`.

use std::path::Path;

/// Namespaces of the crates the spec names.
const BUILT_IN: &[(&str, &str)] = &[("ah-tui", "tui"), ("ah-background", "launcher")];

/// Resolves the namespace of the package whose manifest is in `manifest_dir`.
pub fn resolve(manifest_dir: &Path, package: &str) -> Result<String, String> {
    let manifest = manifest_dir.join("Cargo.toml");
    if let Ok(text) = std::fs::read_to_string(&manifest) {
        let value: toml::Value = toml::from_str(&text)
            .map_err(|e| format!("{} does not parse: {e}", manifest.display()))?;
        let declared = value
            .get("package")
            .and_then(|p| p.get("metadata"))
            .and_then(|m| m.get("ah-l10n"))
            .and_then(|l| l.get("namespace"));
        if let Some(declared) = declared {
            return declared.as_str().filter(|ns| is_namespace(ns)).map(str::to_string).ok_or_else(
                || {
                    format!(
                        "{}: [package.metadata.ah-l10n] namespace must be a kebab-case string",
                        manifest.display()
                    )
                },
            );
        }
    }
    BUILT_IN
        .iter()
        .find(|(name, _)| *name == package)
        .map(|(_, ns)| (*ns).to_string())
        .ok_or_else(|| {
            format!(
                "crate `{package}` has no localization namespace: declare \
                 [package.metadata.ah-l10n] namespace = \"…\" in its Cargo.toml"
            )
        })
}

/// Whether `ns` is a namespace name: lower-case kebab-case.
pub fn is_namespace(ns: &str) -> bool {
    !ns.is_empty()
        && ns.starts_with(|c: char| c.is_ascii_lowercase())
        && ns.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !ns.ends_with('-')
}

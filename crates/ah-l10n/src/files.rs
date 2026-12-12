// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `files` provider (feature `files`): catalog files read at start from
//! the directory the `l10n.dir` key names, laid out like a consumer's tree,
//! `<dir>/<locale>/<namespace>.ftl` and `<namespace>.literals.ftl`
//! (specs/Localization.md § Catalog providers, § Catalog layout). Each entry
//! is checked against the English message of its key before it is used.
//!
//! A build without the feature contains none of this module; the loader keeps
//! an unmangled name so a test can tell the two builds apart.

use std::path::Path;

use crate::catalog::Refusal;
use crate::localizer::{Provider, RawCatalog};

/// Reads every catalog file under `dir`. Unreadable entries become refusals.
#[no_mangle]
#[inline(never)]
pub(crate) fn ah_l10n_files_provider_load(
    dir: &Path,
    refusals: &mut Vec<Refusal>,
) -> Vec<RawCatalog> {
    let mut out = Vec::new();
    let refuse = |refusals: &mut Vec<Refusal>, origin: &Path, reason: String| {
        refusals.push(Refusal {
            origin: format!("files {}", origin.display()),
            locale: String::new(),
            namespace: String::new(),
            id: None,
            reason,
        });
    };
    let locales = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            refuse(
                refusals,
                dir,
                format!("cannot read the l10n.dir directory: {error}"),
            );
            return out;
        }
    };
    let mut locale_dirs: Vec<_> = locales
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    locale_dirs.sort();
    for locale_dir in locale_dirs {
        let Some(locale) = locale_dir.file_name().and_then(|n| n.to_str()).map(str::to_string)
        else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(&locale_dir) else {
            continue;
        };
        let mut paths: Vec<_> = files.filter_map(Result::ok).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".ftl") else {
                continue;
            };
            let namespace = stem.strip_suffix(".literals").unwrap_or(stem).to_string();
            match std::fs::read_to_string(&path) {
                Ok(source) => out.push(RawCatalog {
                    provider: Provider::Files,
                    origin: format!("files {}", path.display()),
                    locale: locale.clone(),
                    namespace,
                    source,
                    checked: false,
                }),
                Err(error) => refuse(refusals, &path, format!("cannot read: {error}")),
            }
        }
    }
    out
}

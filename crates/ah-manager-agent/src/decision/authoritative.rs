// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading the developer's **authoritative requirements** from the project
//! spec files (deliverable 5).
//!
//! Per `specs/Public/Manager-Agent.md` §Autonomy bias and
//! `specs/Public/Spec-Writing.md` §Provenance, the authoritative requirements
//! are **not** injected into the Manager prompt as content — only the
//! spec-root **location** (`{{SPEC_ROOT}}`) is. The Manager (and, for tests,
//! this reader) then **reads** them from:
//!
//! 1. `Authoritative-Requirements.md` at the spec root (Tier 1, always
//!    generated), and
//! 2. the `:origin: developer` feature files (`*.org`) anywhere under the spec
//!    root (see `Feature-Catalog.md` `:origin:`).
//!
//! This module implements the *reading mechanism*. The **production population**
//! of these files is the separate Authoritative-Requirements & Provenance
//! initiative (`specs/Public/Authoritative-Requirements.milestones.org`); M0
//! only reads them, and is tested against a fixture spec-root.

use std::fs;
use std::path::{Path, PathBuf};

/// Errors from reading authoritative requirements.
#[derive(Debug, thiserror::Error)]
pub enum AuthoritativeRequirementsError {
    /// The spec root does not exist or is not a directory.
    #[error("spec root {0} does not exist or is not a directory")]
    SpecRootMissing(PathBuf),
    /// An IO error occurred while reading a spec file.
    #[error("failed to read {path}: {source}")]
    Io {
        /// The offending path.
        path: PathBuf,
        /// The underlying IO error.
        source: std::io::Error,
    },
}

/// A `:origin: developer` feature discovered under the spec root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeveloperFeature {
    /// The feature file path (relative to the spec root).
    pub path: PathBuf,
    /// The feature title (`#+TITLE:` line), if present.
    pub title: Option<String>,
}

/// The authoritative requirements read from a project spec root.
///
/// The Manager treats these as BINDING (see the shared Manager prompt prefix).
/// This struct is the *read result*; the framework itself only injects the
/// spec-root location, keeping the goals authoritative and versioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoritativeRequirements {
    /// The spec root the requirements were read from.
    pub spec_root: PathBuf,
    /// The full text of `Authoritative-Requirements.md`, if present.
    pub authoritative_requirements_md: Option<String>,
    /// Every `:origin: developer` feature found under the spec root, sorted by
    /// path for determinism.
    pub developer_features: Vec<DeveloperFeature>,
}

impl AuthoritativeRequirements {
    /// Read the authoritative requirements from `spec_root`.
    ///
    /// - Loads `Authoritative-Requirements.md` at the root (if present).
    /// - Recursively scans for `*.org` feature files carrying
    ///   `:origin: developer`.
    ///
    /// A missing `Authoritative-Requirements.md` or zero developer features is
    /// **not** an error (the production population is a separate initiative and
    /// may not have run yet) — only a missing/invalid spec root is.
    pub fn read(spec_root: impl AsRef<Path>) -> Result<Self, AuthoritativeRequirementsError> {
        let spec_root = spec_root.as_ref();
        if !spec_root.is_dir() {
            return Err(AuthoritativeRequirementsError::SpecRootMissing(
                spec_root.to_path_buf(),
            ));
        }

        let ar_path = spec_root.join("Authoritative-Requirements.md");
        let authoritative_requirements_md = if ar_path.is_file() {
            Some(read_file(&ar_path)?)
        } else {
            None
        };

        let mut developer_features = Vec::new();
        collect_developer_features(spec_root, spec_root, &mut developer_features)?;
        developer_features.sort_by(|a, b| a.path.cmp(&b.path));

        Ok(Self {
            spec_root: spec_root.to_path_buf(),
            authoritative_requirements_md,
            developer_features,
        })
    }

    /// `true` if any authoritative source was found (the MD file or at least
    /// one developer feature). When `false`, the spec-producing process has not
    /// populated the files yet (the separate initiative's job).
    pub fn is_populated(&self) -> bool {
        self.authoritative_requirements_md.is_some() || !self.developer_features.is_empty()
    }
}

fn read_file(path: &Path) -> Result<String, AuthoritativeRequirementsError> {
    fs::read_to_string(path).map_err(|source| AuthoritativeRequirementsError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Recursively collect `:origin: developer` `*.org` features under `dir`,
/// recording paths relative to `root`.
fn collect_developer_features(
    root: &Path,
    dir: &Path,
    out: &mut Vec<DeveloperFeature>,
) -> Result<(), AuthoritativeRequirementsError> {
    let entries = fs::read_dir(dir).map_err(|source| AuthoritativeRequirementsError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| AuthoritativeRequirementsError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_developer_features(root, &path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("org") {
            let text = read_file(&path)?;
            if is_developer_origin(&text) {
                let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                out.push(DeveloperFeature {
                    path: rel,
                    title: extract_org_title(&text),
                });
            }
        }
    }
    Ok(())
}

/// `true` if the org file has an `:origin: developer` property. Tolerant of
/// surrounding whitespace, matching the `:origin:` drawer form documented in
/// `Feature-Catalog.md`.
fn is_developer_origin(text: &str) -> bool {
    text.lines().any(|line| {
        let l = line.trim();
        l.strip_prefix(":origin:")
            .map(|rest| rest.trim() == "developer")
            .unwrap_or(false)
    })
}

/// Extract the `#+TITLE:` value from an org file, if present.
fn extract_org_title(text: &str) -> Option<String> {
    for line in text.lines() {
        let l = line.trim_start();
        if let Some(rest) = l.strip_prefix("#+TITLE:") {
            return Some(rest.trim().to_string());
        }
        // Org is case-insensitive on keyword names.
        if let Some(rest) = l.strip_prefix("#+title:") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        fs::write(
            root.join("Authoritative-Requirements.md"),
            "# Authoritative Requirements\n\n- Must use SQLite, not Postgres.\n",
        )
        .unwrap();
        let features = root.join("features");
        fs::create_dir_all(&features).unwrap();
        fs::write(
            features.join("offline-first.org"),
            "#+TITLE: Offline-first sync\n\n* Feature\n  :PROPERTIES:\n  :status: approved\n  :origin: developer\n  :END:\n",
        )
        .unwrap();
        fs::write(
            features.join("telemetry.org"),
            "#+TITLE: Telemetry\n\n* Feature\n  :PROPERTIES:\n  :origin: agent\n  :END:\n",
        )
        .unwrap();
        (dir, root)
    }

    #[test]
    fn reads_md_and_developer_features_only() {
        let (_g, root) = fixture();
        let ar = AuthoritativeRequirements::read(&root).unwrap();
        assert!(ar.is_populated());
        assert!(ar.authoritative_requirements_md.as_deref().unwrap().contains("SQLite"));
        // Only the developer-origin feature is collected; the agent one is not.
        assert_eq!(ar.developer_features.len(), 1);
        assert_eq!(
            ar.developer_features[0].title.as_deref(),
            Some("Offline-first sync")
        );
    }

    #[test]
    fn missing_spec_root_is_an_error() {
        let err = AuthoritativeRequirements::read("/nonexistent/spec/root").unwrap_err();
        assert!(matches!(
            err,
            AuthoritativeRequirementsError::SpecRootMissing(_)
        ));
    }

    #[test]
    fn empty_but_valid_root_is_unpopulated_not_error() {
        let dir = tempfile::tempdir().unwrap();
        let ar = AuthoritativeRequirements::read(dir.path()).unwrap();
        assert!(!ar.is_populated());
        assert!(ar.authoritative_requirements_md.is_none());
        assert!(ar.developer_features.is_empty());
    }
}

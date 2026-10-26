// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authoritative-requirements capture and feature **provenance** for the
//! spec-generation process (`ah research` / `ah spec`).
//!
//! This module implements the *production population* side of the
//! Authoritative-Requirements & Provenance initiative
//! (`milestones/Authoritative-Requirements.milestones.org` M0). It is the
//! counterpart to the Manager-side reader
//! (`ah_manager_agent::decision::AuthoritativeRequirements::read`) built in
//! MDM M0: this module *emits* the files that reader consumes.
//!
//! Two mechanisms encode the distinction between what we are **certain the
//! developer wants** and what the **agents decided or inferred** (see
//! `specs/Spec-Writing.md` §Provenance and
//! `ah-lib/specs/Feature-Catalog.md` `:origin:`):
//!
//! 1. [`FeatureOrigin`] — per-feature provenance written as the `:origin:`
//!    property (`developer` = authoritative, `agent` = revisable). It matches
//!    exactly what the reader parses.
//! 2. [`render_authoritative_requirements`] — the Tier-1
//!    `Authoritative-Requirements.md` document, populated from the developer's
//!    description and the developer-origin features — **not** from agent
//!    inference.
//!
//! Agents may *propose* additions to the authoritative set, but such proposals
//! are recorded as `agent`-origin with an explicit proposal marker and are only
//! elevated to `developer` when the developer confirms
//! (see [`confirm_authoritative_proposals`]).

use std::path::Path;

/// The canonical file name of the Tier-1 authoritative-requirements document.
///
/// Must match `ah_manager_agent::decision::AuthoritativeRequirements::read`,
/// which looks for `<spec_root>/Authoritative-Requirements.md`.
pub const AUTHORITATIVE_REQUIREMENTS_FILE: &str = "Authoritative-Requirements.md";

/// Provenance of a generated feature or requirement.
///
/// Written to feature `.org` files as the `:origin:` property. `developer`
/// content is authoritative (agents must not drop or contradict it); `agent`
/// content is revisable. See `ah-lib/specs/Feature-Catalog.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeatureOrigin {
    /// The developer stated or mandated this — part of the authoritative
    /// requirements.
    Developer,
    /// The agents discovered or inferred this (table-stakes / infrastructure)
    /// — revisable. This is the default: provenance is only ever *raised* to
    /// `developer` by an explicit developer statement, never by accident.
    #[default]
    Agent,
}

impl FeatureOrigin {
    /// The `:origin:` property value, exactly as the reader expects it.
    pub fn as_org_value(self) -> &'static str {
        match self {
            FeatureOrigin::Developer => "developer",
            FeatureOrigin::Agent => "agent",
        }
    }

    /// Parse an `:origin:` value. Unknown / missing values default to
    /// [`FeatureOrigin::Agent`] — provenance is only ever *raised* to
    /// `developer` by an explicit, confirmed developer statement, never by
    /// accident (deliverable 3: never silently elevate agent content).
    pub fn parse(value: &str) -> FeatureOrigin {
        match value.trim().to_ascii_lowercase().as_str() {
            "developer" => FeatureOrigin::Developer,
            _ => FeatureOrigin::Agent,
        }
    }
}

/// A developer-authoritative feature referenced from
/// `Authoritative-Requirements.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeveloperFeatureRef {
    /// Feature basename (no `.org` extension).
    pub basename: String,
    /// Feature title (`#+TITLE:`).
    pub title: String,
    /// Short description.
    pub description: String,
}

/// An agent-proposed addition to the authoritative set, pending developer
/// confirmation. It is NOT authoritative until confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthoritativeProposal {
    /// Feature basename (no `.org` extension).
    pub basename: String,
    /// Feature title (`#+TITLE:`).
    pub title: String,
    /// Short description / rationale for why the agent believes this belongs in
    /// the authoritative set.
    pub description: String,
}

/// Render the Tier-1 `Authoritative-Requirements.md` document.
///
/// The document is populated from:
/// - the developer's project `description` (their certain intent, verbatim),
/// - the `developer`-origin features (mandated differentiators), and
/// - any `agent` proposals, listed **separately** and explicitly marked as
///   NOT yet authoritative (pending developer confirmation).
///
/// This is deliberately distinct from the agent-generated `PRD.md`: it records
/// only what we are sure the developer wants, so the Manager can treat it as
/// binding.
pub fn render_authoritative_requirements(
    description: &str,
    developer_features: &[DeveloperFeatureRef],
    proposals: &[AuthoritativeProposal],
) -> String {
    let mut out = String::new();

    out.push_str("# Authoritative Requirements\n\n");
    out.push_str("<!-- provenance: developer -->\n\n");
    out.push_str(
        "> This document captures the **developer's authoritative, certain intent** — \
         verbatim or explicitly confirmed. It is populated from the developer's description \
         and the developer-stated features, NOT from agent inference. Agents MUST NOT drop \
         or contradict these requirements; the Manager Agent treats them as binding. \
         Everything else in the spec suite (`PRD.md`, `Architecture.md`, agent-discovered \
         features, etc.) is agent-decided and revisable. See \
         [Spec-Writing.md](Spec-Writing.md) §Provenance.\n\n",
    );

    out.push_str("## Project Intent\n\n");
    let trimmed = description.trim();
    if trimmed.is_empty() {
        out.push_str("_No developer description was provided._\n\n");
    } else {
        // Quote the developer's own words verbatim.
        for line in trimmed.lines() {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str("## Mandated Features (developer-stated)\n\n");
    if developer_features.is_empty() {
        out.push_str("_No features have been confirmed as developer-authoritative yet._\n\n");
    } else {
        for f in developer_features {
            out.push_str(&format!(
                "- **{title}** — {desc} (see [`{basename}.org`](features/{basename}.org), `:origin: developer`)\n",
                title = f.title.trim(),
                desc = f.description.trim(),
                basename = f.basename,
            ));
        }
        out.push('\n');
    }

    out.push_str("## Agent-Proposed Additions (pending developer confirmation)\n\n");
    if proposals.is_empty() {
        out.push_str("_None. Agents have not proposed additions to the authoritative set._\n\n");
    } else {
        out.push_str(
            "These are agent proposals only. They are NOT authoritative until the developer \
             confirms them; until then they remain `:origin: agent`.\n\n",
        );
        for p in proposals {
            out.push_str(&format!(
                "- [ ] **{title}** — {desc} (proposed from [`{basename}.org`](features/{basename}.org))\n",
                title = p.title.trim(),
                desc = p.description.trim(),
                basename = p.basename,
            ));
        }
        out.push('\n');
    }

    out
}

/// Resolve the **spec root** for a features directory.
///
/// The canonical layout (see `ah-lib/specs/Feature-Catalog.md`) places feature
/// files under `<spec_root>/features/`, so when the features directory is named
/// `features` the spec root is its parent; otherwise the features directory
/// itself is treated as the spec root. `Authoritative-Requirements.md` is
/// written at the spec root so the Manager reader (which scans the root for
/// both the MD file and `:origin: developer` features under it) finds both.
pub fn spec_root_for_features_dir(features_dir: &Path) -> std::path::PathBuf {
    if features_dir.file_name().and_then(|n| n.to_str()) == Some("features") {
        if let Some(parent) = features_dir.parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    features_dir.to_path_buf()
}

/// Write `Authoritative-Requirements.md` at the given spec root, matching the
/// path the Manager reader expects.
///
/// Returns the path written.
pub fn write_authoritative_requirements(
    spec_root: &Path,
    description: &str,
    developer_features: &[DeveloperFeatureRef],
    proposals: &[AuthoritativeProposal],
) -> std::io::Result<std::path::PathBuf> {
    let content = render_authoritative_requirements(description, developer_features, proposals);
    let path = spec_root.join(AUTHORITATIVE_REQUIREMENTS_FILE);
    std::fs::write(&path, content)?;
    Ok(path)
}

/// Read feature provenance from a feature-catalog directory of `.org` files.
///
/// Returns the developer-authoritative features and the (unconfirmed) agent
/// proposals, parsed from the `:origin:` and `:authoritative_proposal:`
/// properties. Non-`.org` files and `Feature-Index.org` are ignored.
pub fn read_catalog_provenance(
    features_dir: &Path,
) -> std::io::Result<(Vec<DeveloperFeatureRef>, Vec<AuthoritativeProposal>)> {
    let mut developer_features = Vec::new();
    let mut proposals = Vec::new();

    let mut entries: Vec<_> = std::fs::read_dir(features_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|e| e.to_str()) == Some("org")
                && p.file_name().and_then(|n| n.to_str()) != Some("Feature-Index.org")
        })
        .collect();
    entries.sort();

    for path in entries {
        let text = std::fs::read_to_string(&path)?;
        let basename = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        let title = org_title(&text).unwrap_or_else(|| basename.clone());
        let description = org_description(&text).unwrap_or_default();
        let origin = org_property(&text, ":origin:")
            .map(|v| FeatureOrigin::parse(&v))
            .unwrap_or_default();
        let is_proposal = org_property(&text, ":authoritative_proposal:")
            .map(|v| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        match origin {
            FeatureOrigin::Developer => developer_features.push(DeveloperFeatureRef {
                basename,
                title,
                description,
            }),
            FeatureOrigin::Agent if is_proposal => proposals.push(AuthoritativeProposal {
                basename,
                title,
                description,
            }),
            FeatureOrigin::Agent => {}
        }
    }

    Ok((developer_features, proposals))
}

/// Extract the `#+TITLE:` value from org text.
fn org_title(text: &str) -> Option<String> {
    for line in text.lines() {
        let l = line.trim_start();
        for prefix in ["#+TITLE:", "#+title:"] {
            if let Some(rest) = l.strip_prefix(prefix) {
                let v = rest.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Extract a PROPERTIES-drawer value like `:origin: developer`.
fn org_property(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix(key) {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Extract the short description between the `:END:` of the properties drawer
/// and the next `*` heading.
fn org_description(text: &str) -> Option<String> {
    let end = text.find(":END:")?;
    let after = &text[end + ":END:".len()..];
    let stop = after.find("\n*").unwrap_or(after.len());
    let desc = after[..stop].trim();
    if desc.is_empty() {
        None
    } else {
        Some(desc.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn origin_round_trips_and_defaults_to_agent() {
        assert_eq!(FeatureOrigin::parse("developer"), FeatureOrigin::Developer);
        assert_eq!(
            FeatureOrigin::parse(" Developer "),
            FeatureOrigin::Developer
        );
        assert_eq!(FeatureOrigin::parse("agent"), FeatureOrigin::Agent);
        // Anything unknown / empty is agent (never silently authoritative).
        assert_eq!(FeatureOrigin::parse(""), FeatureOrigin::Agent);
        assert_eq!(FeatureOrigin::parse("nonsense"), FeatureOrigin::Agent);
        assert_eq!(FeatureOrigin::Developer.as_org_value(), "developer");
        assert_eq!(FeatureOrigin::Agent.as_org_value(), "agent");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn ar_document_is_distinct_from_prd_and_quotes_developer() {
        let devs = vec![DeveloperFeatureRef {
            basename: "offline-first-sync".to_string(),
            title: "Offline-first sync".to_string(),
            description: "Edits must sync when reconnecting.".to_string(),
        }];
        let proposals = vec![AuthoritativeProposal {
            basename: "audit-log".to_string(),
            title: "Audit log".to_string(),
            description: "Track who changed what.".to_string(),
        }];
        let md = render_authoritative_requirements(
            "Build a note app that works offline first.",
            &devs,
            &proposals,
        );
        assert!(md.contains("# Authoritative Requirements"));
        assert!(md.contains("> Build a note app that works offline first."));
        assert!(md.contains("Offline-first sync"));
        assert!(md.contains(":origin: developer"));
        // Proposal is present but NOT elevated to authoritative.
        assert!(md.contains("pending developer confirmation"));
        assert!(md.contains("Audit log"));
    }
}

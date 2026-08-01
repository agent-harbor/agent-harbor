// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authoritative-requirements capture and feature **provenance** for the
//! spec-generation process (`ah research` / `ah spec`).
//!
//! This module implements the *production population* side of the
//! Authoritative-Requirements & Provenance initiative
//! (`specs/Public/Authoritative-Requirements.milestones.org` M0). It is the
//! counterpart to the Manager-side reader
//! (`ah_manager_agent::decision::AuthoritativeRequirements::read`) built in
//! MDM M0: this module *emits* the files that reader consumes.
//!
//! Two mechanisms encode the distinction between what we are **certain the
//! developer wants** and what the **agents decided or inferred** (see
//! `specs/Public/Spec-Writing.md` §Provenance and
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
use anyhow::{Context, Result};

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
pub struct Feature {
    name: String,
    description: String,
    priority: String,
    complexity: String,
    depends_on: Vec<String>,
    acceptance_criteria: Vec<String>,
    /// Provenance: `developer` (authoritative, developer-stated) vs `agent`
    /// (discovered/inferred, revisable). See `ah-lib/specs/Feature-Catalog.md`
    /// `:origin:`.
    origin: FeatureOrigin,
    /// When `true`, the agents believe this (agent-origin) feature belongs in
    /// the developer's authoritative set. It is recorded as a *proposal* and is
    /// NOT elevated to `developer` origin until the developer confirms it.
    authoritative_proposal: bool,
}

impl Feature {
    /// The feature's provenance.
    pub fn origin(&self) -> FeatureOrigin {
        self.origin
    }

    /// Whether this is an unconfirmed agent proposal for the authoritative set.
    pub fn is_authoritative_proposal(&self) -> bool {
        self.authoritative_proposal
    }

    /// Convert the feature name to a kebab-case filename.
    pub fn filename(&self) -> String {
        let kebab = self
            .name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>();
        // Collapse multiple hyphens and trim
        let mut result = String::new();
        let mut prev_hyphen = false;
        for c in kebab.chars() {
            if c == '-' {
                if !prev_hyphen && !result.is_empty() {
                    result.push('-');
                }
                prev_hyphen = true;
            } else {
                result.push(c);
                prev_hyphen = false;
            }
        }
        let trimmed = result.trim_end_matches('-').to_string();
        format!("{}.org", trimmed)
    }

    /// Convert the feature name to a kebab-case basename (no extension).
    pub fn basename(&self) -> String {
        let filename = self.filename();
        filename.strip_suffix(".org").unwrap_or(&filename).to_string()
    }

    /// Render this feature as an org-mode file.
    ///
    /// Emits the `:origin:` provenance property exactly as
    /// `ah_manager_agent::decision::AuthoritativeRequirements::read` parses it
    /// (`:origin: developer` / `:origin: agent`). Agent proposals for the
    /// authoritative set keep `:origin: agent` and carry an explicit
    /// `:authoritative_proposal: true` marker so they are never silently
    /// elevated (deliverable 3).
    pub fn to_org(&self) -> String {
        let depends_str = if self.depends_on.is_empty() {
            String::new()
        } else {
            self.depends_on.iter().map(|d| to_kebab_case(d)).collect::<Vec<_>>().join(" ")
        };

        let criteria = self
            .acceptance_criteria
            .iter()
            .map(|c| format!("- [ ] {}", c))
            .collect::<Vec<_>>()
            .join("\n");

        let proposal_line = if self.authoritative_proposal {
            "  :authoritative_proposal: true\n"
        } else {
            ""
        };

        format!(
            r#"#+TITLE: {name}

* Feature
  :PROPERTIES:
  :status: proposed
  :origin: {origin}
{proposal_line}  :priority: {priority}
  :complexity: {complexity}
  :depends_on: {depends}
  :END:

{description}

* Acceptance Criteria

{criteria}
"#,
            name = self.name,
            origin = self.origin.as_org_value(),
            proposal_line = proposal_line,
            priority = self.priority,
            complexity = self.complexity,
            depends = depends_str,
            description = self.description,
            criteria = criteria,
        )
    }

    /// A developer-authoritative reference for the Authoritative-Requirements
    /// document, or `None` if this feature is not developer-origin.
    pub fn as_developer_ref(&self) -> Option<DeveloperFeatureRef> {
        if self.origin == FeatureOrigin::Developer {
            Some(DeveloperFeatureRef {
                basename: self.basename(),
                title: self.name.clone(),
                description: self.description.clone(),
            })
        } else {
            None
        }
    }

    /// An authoritative-set proposal for the Authoritative-Requirements
    /// document, or `None` if this feature is not an (unconfirmed) proposal.
    pub fn as_authoritative_proposal(&self) -> Option<AuthoritativeProposal> {
        if self.authoritative_proposal && self.origin == FeatureOrigin::Agent {
            Some(AuthoritativeProposal {
                basename: self.basename(),
                title: self.name.clone(),
                description: self.description.clone(),
            })
        } else {
            None
        }
    }
}

/// Confirm agent-proposed authoritative additions, elevating the named features
/// to `developer` origin.
///
/// Models the developer confirming an agent's proposal. Only features that are
/// currently unconfirmed agent proposals AND whose basename appears in
/// `confirmed_basenames` are elevated; nothing else is touched, so agent
/// content is never silently promoted (deliverable 3).
pub fn confirm_authoritative_proposals(features: &mut [Feature], confirmed_basenames: &[String]) {
    for feature in features.iter_mut() {
        if feature.authoritative_proposal
            && feature.origin == FeatureOrigin::Agent
            && confirmed_basenames.contains(&feature.basename())
        {
            feature.origin = FeatureOrigin::Developer;
            feature.authoritative_proposal = false;
        }
    }
}

/// Collect the developer-authoritative feature references from a catalog.
pub fn developer_feature_refs(features: &[Feature]) -> Vec<DeveloperFeatureRef> {
    features.iter().filter_map(Feature::as_developer_ref).collect()
}

/// Collect the (unconfirmed) agent proposals for the authoritative set.
pub fn authoritative_proposals(features: &[Feature]) -> Vec<AuthoritativeProposal> {
    features.iter().filter_map(Feature::as_authoritative_proposal).collect()
}

/// Convert a feature name to kebab-case (for depends_on references).
fn to_kebab_case(name: &str) -> String {
    let kebab: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let mut result = String::new();
    let mut prev_hyphen = false;
    for c in kebab.chars() {
        if c == '-' {
            if !prev_hyphen && !result.is_empty() {
                result.push('-');
            }
            prev_hyphen = true;
        } else {
            result.push(c);
            prev_hyphen = false;
        }
    }
    result.trim_end_matches('-').to_string()
}

/// Parse features from the AI response content.
///
/// Tries to find a JSON array in the response. The AI may wrap it in markdown
/// code fences, so we strip those first.
///
/// Each feature object may carry an `origin` field (`developer` | `agent`) and
/// an `authoritative_proposal` boolean. `origin` defaults to `agent`
/// (revisable) when absent — provenance is only ever raised to `developer` by
/// an explicit developer statement, never by default.
pub fn parse_features(content: &str) -> Result<Vec<Feature>> {
    // Try to extract JSON from the response
    let json_str = extract_json_array(content)
        .ok_or_else(|| anyhow::anyhow!("Could not find a JSON array in the AI response"))?;

    let values: Vec<serde_json::Value> = serde_json::from_str(&json_str)
        .with_context(|| "Failed to parse features JSON from AI response")?;

    let mut features = Vec::new();
    for value in values {
        let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();

        if name.is_empty() {
            continue;
        }

        let description =
            value.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();

        let priority = value.get("priority").and_then(|v| v.as_str()).unwrap_or("P3").to_string();

        let complexity =
            value.get("complexity").and_then(|v| v.as_str()).unwrap_or("medium").to_string();

        let depends_on = value
            .get("depends_on")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();

        let acceptance_criteria = value
            .get("acceptance_criteria")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();

        // Provenance: default to `agent` (revisable) unless the developer
        // explicitly stated this feature. Never silently authoritative.
        let origin = value
            .get("origin")
            .and_then(|v| v.as_str())
            .map(FeatureOrigin::parse)
            .unwrap_or_default();

        let authoritative_proposal =
            value.get("authoritative_proposal").and_then(|v| v.as_bool()).unwrap_or(false);

        // A developer-origin feature is authoritative outright, so a proposal
        // marker on it is meaningless — an agent may only *propose* additions.
        let authoritative_proposal = authoritative_proposal && origin == FeatureOrigin::Agent;

        features.push(Feature {
            name,
            description,
            priority,
            complexity,
            depends_on,
            acceptance_criteria,
            origin,
            authoritative_proposal,
        });
    }

    Ok(features)
}

/// Extract a JSON array from text that may contain markdown code fences or prose.
fn extract_json_array(content: &str) -> Option<String> {
    // Strategy 1: Look for ```json ... ``` fenced block
    if let Some(start) = content.find("```json") {
        let after_fence = &content[start + 7..];
        if let Some(end) = after_fence.find("```") {
            let json = after_fence[..end].trim();
            if json.starts_with('[') {
                return Some(json.to_string());
            }
        }
    }

    // Strategy 2: Look for ``` ... ``` fenced block containing an array
    if let Some(start) = content.find("```") {
        let after_fence = &content[start + 3..];
        // Skip optional language identifier on the same line
        let after_lang = if let Some(nl) = after_fence.find('\n') {
            &after_fence[nl + 1..]
        } else {
            after_fence
        };
        if let Some(end) = after_lang.find("```") {
            let json = after_lang[..end].trim();
            if json.starts_with('[') {
                return Some(json.to_string());
            }
        }
    }

    // Strategy 3: Find the outermost [ ... ] in the content
    let trimmed = content.trim();
    if let Some(start) = trimmed.find('[') {
        // Find the matching closing bracket by counting nesting
        let bytes = trimmed.as_bytes();
        let mut depth = 0;
        let mut in_string = false;
        let mut escape_next = false;
        for (i, &b) in bytes[start..].iter().enumerate() {
            if escape_next {
                escape_next = false;
                continue;
            }
            match b {
                b'\\' if in_string => escape_next = true,
                b'"' => in_string = !in_string,
                b'[' if !in_string => depth += 1,
                b']' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(trimmed[start..start + i + 1].to_string());
                    }
                }
                _ => {}
            }
        }
    }

    None
}



// =============================================================================
// Tests
// =============================================================================


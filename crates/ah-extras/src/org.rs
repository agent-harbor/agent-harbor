// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A minimal, real slice of the **organizational context** grant model
//! ([`specs/Public/Organizational-Context.md`]) — enough to gate the Extras
//! Marketplace publish path on the `publication.approve` grant.
//!
//! This parses the authoritative part of `.ah/org/org.toml` (roles + their
//! grants, and people + their roles) and resolves a requester's grants as the
//! union of their roles' grants, honoring the `founder`-style `"*"` wildcard.
//! It is deliberately a subset of the full spec (no escalation chains, no
//! project scoping, no spend envelopes): those are not needed to enforce the
//! publish gate, and the model is structured so they can be added later without
//! changing this module's callers.
//!
//! ```toml
//! # .ah/org/org.toml (subset consumed here)
//! [[roles]]
//! id = "founder"
//! grants = ["*"]
//!
//! [[roles]]
//! id = "product-owner"
//! grants = ["publication.approve", "task.create"]
//!
//! [[people]]
//! id = "maria"
//! roles = ["product-owner"]
//! ```

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

/// The wildcard grant token (`"*"`) that a `founder`-class role carries, which
/// satisfies every request category.
const GRANT_WILDCARD: &str = "*";

/// A role and the request-category grants it confers.
#[derive(Debug, Clone, Deserialize)]
pub struct Role {
    /// Stable role id (e.g. `founder`, `product-owner`).
    pub id: String,
    /// Granted request categories. A single `"*"` entry grants every category.
    #[serde(default)]
    pub grants: Vec<String>,
}

/// A person and the roles they hold.
#[derive(Debug, Clone, Deserialize)]
pub struct Person {
    /// Stable person id (matches the AMPA-bound identity in the full spec).
    pub id: String,
    /// The role ids this person holds.
    #[serde(default)]
    pub roles: Vec<String>,
}

/// The parsed org context: the roles and people from `.ah/org/org.toml`.
///
/// Construct it from a workspace ([`OrgContext::load`]), from an inline TOML
/// document ([`OrgContext::from_toml_str`], the deterministic path tests drive),
/// or as an unrestricted solo-developer context ([`OrgContext::solo`]).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OrgContext {
    #[serde(default)]
    roles: Vec<Role>,
    #[serde(default)]
    people: Vec<Person>,
    /// The solo-developer default: no `.ah/org/` exists, so the workspace
    /// developer implicitly holds every grant (per the spec's "Solo developer"
    /// process variant). This is a genuine spec-defined mode, not a bypass of
    /// the gate: [`OrgContext::has_grant`] still runs; it just resolves to true
    /// because an unrestricted context grants everything.
    #[serde(skip)]
    unrestricted: bool,
}

impl OrgContext {
    /// The unrestricted **solo-developer** context: every grant is held. Used
    /// when a workspace has no `.ah/org/` directory.
    pub fn solo() -> Self {
        Self {
            unrestricted: true,
            ..Default::default()
        }
    }

    /// Parse an org context from an `org.toml` document string.
    pub fn from_toml_str(toml_str: &str) -> Result<Self> {
        let ctx: OrgContext =
            toml::from_str(toml_str).context("failed to parse org context (org.toml)")?;
        Ok(ctx)
    }

    /// Load the org context for a workspace: read `<repo_root>/.ah/org/org.toml`.
    /// A workspace with no `.ah/org/` directory resolves to [`OrgContext::solo`]
    /// (the solo-developer variant), so callers get a well-defined context
    /// everywhere.
    pub fn load(repo_root: &Path) -> Result<Self> {
        let org_toml = repo_root.join(".ah/org/org.toml");
        if !org_toml.is_file() {
            return Ok(OrgContext::solo());
        }
        let text = std::fs::read_to_string(&org_toml)
            .with_context(|| format!("failed to read org context '{}'", org_toml.display()))?;
        Self::from_toml_str(&text)
    }

    /// The role ids a person holds (empty when the person is unknown).
    pub fn roles_of(&self, person_id: &str) -> Vec<String> {
        self.people
            .iter()
            .find(|p| p.id == person_id)
            .map(|p| p.roles.clone())
            .unwrap_or_default()
    }

    /// The set of grants a person holds — the union of their roles' grants.
    /// A `"*"` wildcard from any role is preserved verbatim in the set; callers
    /// should use [`OrgContext::has_grant`] rather than testing the set directly
    /// so the wildcard is honored.
    pub fn grants_of(&self, person_id: &str) -> BTreeSet<String> {
        let mut grants = BTreeSet::new();
        let roles = self.roles_of(person_id);
        for role in &self.roles {
            if roles.iter().any(|r| r == &role.id) {
                grants.extend(role.grants.iter().cloned());
            }
        }
        grants
    }

    /// Whether `person_id` holds `grant`. An unrestricted (solo-developer)
    /// context holds every grant; otherwise a person holds `grant` when any of
    /// their roles grants it directly or carries the `"*"` wildcard.
    pub fn has_grant(&self, person_id: &str, grant: &str) -> bool {
        if self.unrestricted {
            return true;
        }
        let grants = self.grants_of(person_id);
        grants.contains(GRANT_WILDCARD) || grants.contains(grant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: &str = r#"
[[roles]]
id = "founder"
grants = ["*"]

[[roles]]
id = "product-owner"
grants = ["task.create", "publication.approve"]

[[roles]]
id = "contributor"
grants = ["task.create", "task.steer"]

[[people]]
id = "zahary"
roles = ["founder"]

[[people]]
id = "maria"
roles = ["product-owner"]

[[people]]
id = "sam"
roles = ["contributor"]
"#;

    #[test]
    fn wildcard_and_direct_grants_resolve() {
        let org = OrgContext::from_toml_str(ORG).unwrap();

        // founder holds everything via "*".
        assert!(org.has_grant("zahary", "publication.approve"));
        assert!(org.has_grant("zahary", "anything.at.all"));

        // product-owner holds publication.approve directly.
        assert!(org.has_grant("maria", "publication.approve"));
        assert!(!org.has_grant("maria", "org.change"));

        // contributor lacks publication.approve.
        assert!(!org.has_grant("sam", "publication.approve"));
        assert!(org.has_grant("sam", "task.create"));

        // Unknown person holds nothing.
        assert!(!org.has_grant("nobody", "publication.approve"));

        // roles_of reflects the binding.
        assert_eq!(org.roles_of("maria"), vec!["product-owner".to_string()]);
    }

    #[test]
    fn solo_context_holds_every_grant() {
        let org = OrgContext::solo();
        assert!(org.has_grant("anyone", "publication.approve"));
        assert!(org.has_grant("anyone", "org.change"));
    }
}

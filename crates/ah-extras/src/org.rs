// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extras Marketplace's view of the **organizational context** grant model
//! ([`specs/Public/Organizational-Context.md`]) — enough to gate the publish
//! path on the `publication.approve` grant.
//!
//! The parsing and grant model now live in the pure [`ah_org_context`] crate;
//! this module is a thin compatibility wrapper that preserves the legacy
//! string-grant API the Marketplace publish gate calls
//! ([`OrgContext::roles_of`], [`OrgContext::has_grant`], …). It deliberately uses
//! a **lenient** parse (no schema-version enforcement) so the existing
//! subset-`org.toml` documents the publish gate has always accepted keep
//! working; the schema-checked entry point is [`ah_org_context::parse`], adopted
//! by the server wiring in a later stage.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};

pub use ah_org_context::{Person, Role};

/// The wildcard grant token (`"*"`) that a `founder`-class role carries, which
/// satisfies every request category.
const GRANT_WILDCARD: &str = "*";

/// The parsed org context: the roles and people from `.ah/org/org.toml`.
///
/// A thin wrapper over [`ah_org_context::OrgContext`] preserving the legacy
/// string-grant API. Construct it from a workspace ([`OrgContext::load`]), from an
/// inline TOML document ([`OrgContext::from_toml_str`], the deterministic path
/// tests drive), or as an unrestricted solo-developer context
/// ([`OrgContext::solo`]).
#[derive(Debug, Clone)]
pub struct OrgContext(ah_org_context::OrgContext);

impl OrgContext {
    /// The unrestricted **solo-developer** context: every grant is held. Used
    /// when a workspace has no `.ah/org/` directory.
    pub fn solo() -> Self {
        Self(ah_org_context::solo())
    }

    /// Parse an org context from an `org.toml` document string.
    ///
    /// Lenient: the `schema` version is not enforced here (the publish gate has
    /// always accepted subset documents). Use [`ah_org_context::parse`] for the
    /// schema-checked path.
    pub fn from_toml_str(toml_str: &str) -> Result<Self> {
        let ctx: ah_org_context::OrgContext =
            toml::from_str(toml_str).context("failed to parse org context (org.toml)")?;
        Ok(Self(ctx))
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
        self.0
            .people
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
        for role in &self.0.roles {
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
        if self.0.is_unrestricted() {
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

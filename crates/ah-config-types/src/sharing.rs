// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-sharing configuration (Session-Sharing **M5**,
//! `Session-Sharing.md` §"Custom Domains and Permalink Base URL").
//!
//! These keys extend the existing `service-base-url` mechanism rather than
//! adding a parallel one:
//!
//! * `sharing.share-base-url` — optional dedicated share origin distinct from the
//!   app origin (defaults to `service-base-url`).
//! * `sharing.default-scope` / `sharing.max-scope` — the operator's default and
//!   ceiling for a link's audience scope on this server; the defaults keep
//!   *Anyone with the link* an explicit opt-in.

use serde::{Deserialize, Serialize};

/// Audience scope of a session share link.
///
/// Ordered from the **narrowest** (`org_members`) to the **broadest**
/// (`anyone_with_link`) reach. Serialized as snake_case to match the
/// `share_grant.scope` vocabulary in `Session-Sharing.md` §"Token record".
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ShareScope {
    /// People in the owning organization. Never leaves the org boundary.
    OrgMembers,
    /// Any signed-in platform user the token authorizes. A real identity is
    /// still established by login/SSO, but the reach is beyond the org.
    SignedIn,
    /// Anyone holding the link, including anonymous viewers. The most permissive
    /// scope; always an explicit opt-in (never a default or an implicit max).
    AnyoneWithLink,
}

impl ShareScope {
    /// Whether this scope permits access from outside the owning organization.
    ///
    /// External scopes (`signed_in`, `anyone_with_link`) are the ones that
    /// require a non-loopback, TLS origin to mint against; `org_members` is
    /// internal and imposes no such origin requirement.
    pub fn is_external(self) -> bool {
        matches!(self, ShareScope::SignedIn | ShareScope::AnyoneWithLink)
    }
}

/// Operator opt-in extending external-share redaction beyond the always-on
/// secret scrub (Redaction milestone **S4**).
///
/// Secrets/credentials are **always** scrubbed for an external audience (the
/// security MUST). These flags let an operator additionally scrub whole content
/// *categories* from an external viewer's projection. Every flag defaults to
/// **off**, so a server that never sets `sharing.redact-categories` keeps the
/// pre-S4 behavior (external ⇒ secrets-only) unchanged. Maps to
/// `ah_rest_api_contract::redaction::ContentRedaction`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", default, deny_unknown_fields)]
pub struct RedactCategories {
    /// Replace known file-*path* field values with a `[FILE_PATH_REDACTED]`
    /// placeholder in an external viewer's stream.
    pub file_paths: bool,
    /// Replace file-*content*/body field values with a `[FILE_CONTENT_REDACTED]`
    /// placeholder in an external viewer's stream.
    pub file_content: bool,
    /// Replace tool-*output* field values with a `[TOOL_OUTPUT_REDACTED]`
    /// placeholder in an external viewer's stream.
    pub tool_output: bool,
}

impl RedactCategories {
    /// Whether any content category is enabled. When `false`, an external share
    /// stays secrets-only (nothing beyond the always-on secret scrub).
    pub fn any(&self) -> bool {
        self.file_paths || self.file_content || self.tool_output
    }
}

/// Session-sharing configuration section (`sharing.*`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SharingConfig {
    /// Optional dedicated share origin distinct from `service-base-url`. Links
    /// are minted against this when set, so an org can serve shares from, e.g.,
    /// `https://share.example.com` while the app lives at
    /// `https://ah.example.com`. Defaults to `service-base-url`.
    pub share_base_url: Option<String>,
    /// The default audience scope pre-selected in the Share control. Defaults to
    /// the narrowest scope so *Anyone with the link* is never the default.
    pub default_scope: Option<ShareScope>,
    /// The broadest audience scope an operator permits on this server. A mint
    /// request for a broader scope is rejected. Absent means no operator ceiling
    /// beyond the per-mint confirmation the UI enforces.
    pub max_scope: Option<ShareScope>,
    /// Operator opt-in extending external-share redaction beyond secrets
    /// (file paths / file content / tool output). Every flag defaults to off, so
    /// an external share stays secrets-only unless the operator opts in.
    #[serde(default)]
    pub redact_categories: RedactCategories,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_ordering_narrowest_to_broadest() {
        assert!(ShareScope::OrgMembers < ShareScope::SignedIn);
        assert!(ShareScope::SignedIn < ShareScope::AnyoneWithLink);
    }

    #[test]
    fn only_org_members_is_internal() {
        assert!(!ShareScope::OrgMembers.is_external());
        assert!(ShareScope::SignedIn.is_external());
        assert!(ShareScope::AnyoneWithLink.is_external());
    }

    #[test]
    fn scope_serializes_snake_case() {
        assert_eq!(
            serde_json::to_string(&ShareScope::AnyoneWithLink).unwrap(),
            "\"anyone_with_link\""
        );
        assert_eq!(
            serde_json::from_str::<ShareScope>("\"org_members\"").unwrap(),
            ShareScope::OrgMembers
        );
    }

    #[test]
    fn sharing_config_kebab_case_keys() {
        let json = serde_json::json!({
            "share-base-url": "https://share.example.com",
            "default-scope": "org_members",
            "max-scope": "signed_in",
        });
        let cfg: SharingConfig = serde_json::from_value(json).unwrap();
        assert_eq!(
            cfg.share_base_url.as_deref(),
            Some("https://share.example.com")
        );
        assert_eq!(cfg.default_scope, Some(ShareScope::OrgMembers));
        assert_eq!(cfg.max_scope, Some(ShareScope::SignedIn));
    }

    #[test]
    fn redact_categories_default_off() {
        // An operator that never mentions the block gets all-off (external ⇒
        // secrets-only), preserving pre-S4 behavior for existing deployments.
        let cfg: SharingConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!cfg.redact_categories.any());
        assert!(!cfg.redact_categories.file_paths);
        assert!(!cfg.redact_categories.file_content);
        assert!(!cfg.redact_categories.tool_output);
    }

    #[test]
    fn redact_categories_parses_kebab_case_opt_in() {
        let json = serde_json::json!({
            "redact-categories": { "file-paths": true, "tool-output": true },
        });
        let cfg: SharingConfig = serde_json::from_value(json).unwrap();
        assert!(cfg.redact_categories.file_paths);
        assert!(cfg.redact_categories.tool_output);
        // Unmentioned category stays off.
        assert!(!cfg.redact_categories.file_content);
        assert!(cfg.redact_categories.any());
    }
}

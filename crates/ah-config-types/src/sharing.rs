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
}

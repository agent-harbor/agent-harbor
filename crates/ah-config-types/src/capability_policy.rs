// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration sections of the capability policy
//! (`specs/Interactive-Login-Requests.md` APR-AREQ9, APR-AREQ10):
//!
//! - `[org.capability_policy.cap]`, in the trusted layers of an org
//!   configuration (tenant, team, user): per key, the loosest effect a
//!   workspace may set, with optional bounds on limits and a minimum cancel
//!   window. It bounds every workspace's policy, as the organization record's
//!   cap does.
//! - `[capability_policy.effects]`, in a workspace's or repository's own
//!   configuration files: entries that may only make an effect stricter. A
//!   looser value there is ignored with a warning, since an agent can write
//!   those files.
//!
//! An entry is kept as JSON here and read by the server with the REST
//! contract's `CapEntry`, so the two stay one shape: `{ effect = "approval" }`,
//! `{ session = "denied", trigger = "approval" }`, with optional `limits` and
//! `min-cancel-window-seconds` (written `minCancelWindowSeconds` in JSON).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `[org.capability_policy]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct OrgCapabilityPolicyConfig {
    /// `[org.capability_policy.cap]`: per key (`pay`, `class:spend`,
    /// `bundle:spend.approve`, `tier:read_only`, `*`, …), the loosest effect
    /// a workspace may set.
    #[serde(default)]
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub cap: BTreeMap<String, serde_json::Value>,
}

/// `[capability_policy]` of a workspace or repository file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CapabilityPolicyFileConfig {
    /// `[capability_policy.effects]`: entries that may only make an effect
    /// stricter; a looser value is ignored with a warning.
    #[serde(default)]
    #[cfg_attr(feature = "utoipa", schema(value_type = Object))]
    pub effects: BTreeMap<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sections_parse_from_toml() {
        let org: crate::org::OrgConfig = toml::from_str(
            r#"
[capability_policy.cap]
sign = { effect = "approval" }
"class:spend" = { session = "approval", trigger = "denied" }
"#,
        )
        .expect("the org cap parses");
        let cap = org.capability_policy.expect("a cap").cap;
        assert_eq!(cap["sign"]["effect"], "approval");
        assert_eq!(cap["class:spend"]["trigger"], "denied");

        let file: CapabilityPolicyFileConfig =
            toml::from_str("[effects]\nsolve_captcha = { effect = \"denied\" }\n").expect("parses");
        assert_eq!(file.effects["solve_captcha"]["effect"], "denied");
        assert!(
            toml::from_str::<CapabilityPolicyFileConfig>("preset = \"unattended-all\"").is_err()
        );
    }
}

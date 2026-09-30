// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[monitoring]` and `[session]` configuration sections — the two the
//! third-party-grant policy floor constrains that had no schema at all.
//!
//! TPWI **M17**. The floor's key classification
//! ([`crate::policy_floor::SecurityCriticalKey`]) names `monitoring.profile`,
//! `monitoring.plaintext-artifacts`, `monitoring.record-llm-bodies` and
//! `session.trust-class`. `config-core`'s schema root is
//! `#[serde(deny_unknown_fields)]`, so a key with no schema is not merely
//! unconstrained — it makes the whole configuration file fail to load. A floor
//! over keys nobody can write is a floor over nothing, which is why these types
//! land with the floor rather than after it.
//!
//! Both sections are **security-critical in their entirety**: every key in them
//! appears in the security-critical set, so they are resolved by the monotonic
//! lattice rather than by ordinary precedence.

use serde::{Deserialize, Serialize};

/// The `[monitoring]` section: the request-capture / artifact-writer profile.
///
/// See `platform/specs/Third-Party-Web-Integration.md` §"Data handling, no-store,
/// and redaction" for the enforced third-party profile these keys select.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MonitoringConfig {
    /// The named capture profile.
    ///
    /// A third-party grant requires exactly
    /// [`crate::policy_floor::THIRD_PARTY_MONITORING_PROFILE`]; `--no-monitoring`
    /// requests `disabled` and is **refused** under a grant with the typed
    /// `third_party_monitoring_required` error rather than silently honoured.
    ///
    /// Free-form for the same reason `sandbox.profile` is: the profile set is an
    /// open, named artifact set, and an unknown name must be refused by the gate
    /// that cares rather than by the config parser.
    ///
    /// Key: `monitoring.profile`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,

    /// Whether the MITM / request-capture stack may write **plaintext** request
    /// and response artifacts under `plaintext/`.
    ///
    /// Unreachable under a third-party grant (TPWI round-3 finding N8).
    ///
    /// Key: `monitoring.plaintext-artifacts`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plaintext_artifacts: Option<bool>,

    /// Whether raw LLM request/response bodies are recorded.
    ///
    /// Key: `monitoring.record-llm-bodies`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_llm_bodies: Option<bool>,
}

/// The `[session]` section.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct SessionConfig {
    /// The requested session trust class
    /// ([`crate::session_trust::SessionTrustClass::ALL_IDS`]).
    ///
    /// A **request**, not an assignment: the effective class is the maximum of
    /// this, the strictest class any trusted scope asked for, and the executor's
    /// `AH_THIRD_PARTY_GRANT` marker — see
    /// [`crate::session_trust::resolve_session_trust_class_with_scope`]. A
    /// lower-trust scope asking for a weaker class than the floor is a refusal,
    /// never a silent downgrade.
    ///
    /// Typed as a string rather than as the enum so an unrecognized spelling is
    /// refused by the resolver (which reports *which* spelling, and treats the
    /// refusal as a security decision) instead of failing schema validation for
    /// the whole file.
    ///
    /// Key: `session.trust-class`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust_class: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::{SecurityCriticalKey, THIRD_PARTY_MONITORING_PROFILE};

    /// Every key these two sections declare is in the security-critical set, and
    /// the dotted spellings the floor uses are the ones serde actually produces.
    ///
    /// The second half is the load-bearing one: the floor looks keys up by dotted
    /// path against `config-core`'s merged JSON, so a `rename_all` that produced
    /// `plaintext_artifacts` instead of `plaintext-artifacts` would leave the key
    /// permanently unset — a floor that silently never fires. Round-tripping the
    /// struct through JSON is the only check that models that.
    #[test]
    fn t_monitoring_and_session_keys_serialize_to_their_floor_spellings() {
        let monitoring = MonitoringConfig {
            profile: Some(THIRD_PARTY_MONITORING_PROFILE.to_string()),
            plaintext_artifacts: Some(false),
            record_llm_bodies: Some(false),
        };
        let json = serde_json::to_value(&monitoring).expect("serializes");
        let object = json.as_object().expect("an object");
        // Three keys, all present, all spelled as the floor's dotted suffixes.
        assert_eq!(object.len(), 3);
        for suffix in ["profile", "plaintext-artifacts", "record-llm-bodies"] {
            assert!(object.contains_key(suffix), "missing {suffix}: {json}");
            let dotted = format!("monitoring.{suffix}");
            assert!(
                SecurityCriticalKey::from_dotted(&dotted).is_some(),
                "{dotted} is not in the security-critical set"
            );
        }

        let session = SessionConfig {
            trust_class: Some(
                crate::session_trust::SessionTrustClass::THIRD_PARTY_NO_STORE_ID.to_string(),
            ),
        };
        let json = serde_json::to_value(&session).expect("serializes");
        let object = json.as_object().expect("an object");
        assert_eq!(object.len(), 1);
        assert!(object.contains_key("trust-class"), "{json}");
        assert!(SecurityCriticalKey::from_dotted("session.trust-class").is_some());
    }

    /// An empty section serializes to `{}` rather than to explicit nulls, so a
    /// scope that declares `[monitoring]` and nothing else does not *request* a
    /// value it never wrote. A null request would read as a relaxation to the
    /// floor's default rather than as an absence.
    #[test]
    fn t_an_empty_section_requests_nothing() {
        assert_eq!(
            serde_json::to_value(MonitoringConfig::default()).expect("serializes"),
            serde_json::json!({})
        );
        assert_eq!(
            serde_json::to_value(SessionConfig::default()).expect("serializes"),
            serde_json::json!({})
        );
    }
}

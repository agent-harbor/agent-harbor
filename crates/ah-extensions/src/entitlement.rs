// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Paid-Extension entitlement: the injectable [`EntitlementSource`] seam and the
//! fail-closed gate (EX9 of the Extensions initiative).
//!
//! A **paid** Extension declares a `[pricing]` `sku` in its manifest
//! ([`crate::schema::Pricing`]). Before such an Extension is materialized / has its
//! credentials injected at launch, the launch path consults an
//! [`EntitlementSource`] for the requesting org: only a positively
//! [`Entitled`](EntitlementDecision::Entitled) answer lets it proceed. A
//! [`NotEntitled`](EntitlementDecision::NotEntitled) answer, an
//! [`Unknown`](EntitlementDecision::Unknown) answer (the source could not
//! determine entitlement — e.g. a transport error), or an outright `Err` all
//! **REFUSE** the launch — *fail-closed*, mirroring the EX7 revocation refusal.
//!
//! The trait is the same injectable-gate pattern as the EX6a
//! [`OrgContext`](crate::org::OrgContext) grant slice and the EX7
//! [`TrustPolicy`](crate::manage::TrustPolicy): production selects the real
//! source (a thin HTTP client for the platform entitlement endpoint
//! `GET /api/v1/orgs/:org/entitlements/:sku`); tests inject a deterministic
//! in-memory source. The [`InMemoryEntitlementSource`] here is for tests/dev
//! ONLY — it is never an always-allow production default; a deployment with no
//! configured platform simply cannot entitle a paid Extension, so paid Extensions
//! fail-closed there (free / skills-only Extensions are unaffected).

use std::collections::HashMap;

use anyhow::{Result, bail};

/// The decision an [`EntitlementSource`] returns for an `(org, sku)` query.
///
/// [`Unknown`](Self::Unknown) is distinct from
/// [`NotEntitled`](Self::NotEntitled): the source *positively* determined the
/// org is not entitled in the latter, but could *not determine* entitlement in
/// the former (a stale cache, a transport error, an unconfigured backend). Both
/// — and any `Err` from the source — cause the gate to refuse, so the
/// entitlement check is never satisfied by an absence of evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntitlementDecision {
    /// The org holds an active entitlement for the SKU: the Extension may proceed.
    Entitled,
    /// The org positively does NOT hold an entitlement for the SKU (e.g. no
    /// subscription, expired, or dunning): refuse fail-closed.
    NotEntitled {
        /// Human-readable reason surfaced in the refusal.
        reason: String,
    },
    /// Entitlement could not be determined (transport error, stale snapshot,
    /// unconfigured backend): refuse fail-closed — absence of evidence is not
    /// evidence of entitlement.
    Unknown {
        /// Human-readable reason surfaced in the refusal.
        reason: String,
    },
}

/// The injectable source of paid-Extension entitlement decisions.
///
/// Production wires a real implementation that queries the platform entitlement
/// endpoint (`GET /api/v1/orgs/:org/entitlements/:sku`); tests inject
/// [`InMemoryEntitlementSource`]. The trait is deliberately tiny — one
/// `(org, sku) -> decision` query — so the gate logic ([`enforce_entitlement`])
/// is what carries (and is tested for) the fail-closed semantics.
pub trait EntitlementSource: Send + Sync {
    /// Whether `org` holds an active entitlement for `sku`. Returning `Err`
    /// (as opposed to `Ok(Unknown{..})`) is also treated as fail-closed by the
    /// gate; implementations may use whichever is more natural.
    fn is_entitled(&self, org: &str, sku: &str) -> Result<EntitlementDecision>;
}

/// A deterministic in-memory [`EntitlementSource`] for tests and local dev.
///
/// **Not a production always-allow.** Only the `(org, sku)` pairs explicitly
/// granted via [`grant`](Self::grant) are [`Entitled`](EntitlementDecision::Entitled);
/// every other query is [`NotEntitled`](EntitlementDecision::NotEntitled) (or, for
/// pairs marked via [`with_unknown`](Self::with_unknown),
/// [`Unknown`](EntitlementDecision::Unknown)) — so a test can drive the entitled,
/// not-entitled, and unknown/fail-closed arms independently.
#[derive(Debug, Default, Clone)]
pub struct InMemoryEntitlementSource {
    entitled: HashMap<(String, String), bool>,
    unknown: HashMap<(String, String), String>,
}

impl InMemoryEntitlementSource {
    /// An empty source: every query is `NotEntitled` (deny-all).
    pub fn new() -> Self {
        Self::default()
    }

    /// Grant `(org, sku)` an active entitlement.
    pub fn grant(mut self, org: &str, sku: &str) -> Self {
        self.entitled.insert((org.to_string(), sku.to_string()), true);
        self
    }

    /// Mark `(org, sku)` as UNKNOWN (the source cannot determine entitlement),
    /// so the gate exercises the fail-closed `Unknown` arm.
    pub fn with_unknown(mut self, org: &str, sku: &str, reason: &str) -> Self {
        self.unknown.insert((org.to_string(), sku.to_string()), reason.to_string());
        self
    }
}

impl EntitlementSource for InMemoryEntitlementSource {
    fn is_entitled(&self, org: &str, sku: &str) -> Result<EntitlementDecision> {
        let key = (org.to_string(), sku.to_string());
        if let Some(reason) = self.unknown.get(&key) {
            return Ok(EntitlementDecision::Unknown {
                reason: reason.clone(),
            });
        }
        if self.entitled.get(&key).copied().unwrap_or(false) {
            Ok(EntitlementDecision::Entitled)
        } else {
            Ok(EntitlementDecision::NotEntitled {
                reason: format!("no active entitlement for SKU '{sku}' in org '{org}'"),
            })
        }
    }
}

/// Enforce the paid-Extension entitlement gate for one Extension, **fail-closed**.
///
/// - `org` is the requesting platform org, or `None` when no org/platform is
///   configured. A paid Extension with **no** org to check against is REFUSED
///   (there is no way to establish entitlement) — the source is not even
///   consulted.
/// - Otherwise the [`EntitlementSource`] is queried:
///   [`Entitled`](EntitlementDecision::Entitled) ⇒ `Ok(())`;
///   [`NotEntitled`](EntitlementDecision::NotEntitled),
///   [`Unknown`](EntitlementDecision::Unknown), and any transport `Err` ⇒ refuse.
///
/// The error message names the Extension and its SKU so an operator can see exactly
/// which entitlement is required. Callers MUST run this **before** any
/// materialization or credential injection for the Extension.
pub fn enforce_entitlement(
    source: &dyn EntitlementSource,
    org: Option<&str>,
    extra_name: &str,
    sku: &str,
) -> Result<()> {
    let Some(org) = org else {
        bail!(
            "refusing to launch paid Extension '{extra_name}': it requires an entitlement for SKU \
             '{sku}', but no platform org is configured to check it against (fail-closed, nothing \
             materialized, no credentials injected)"
        );
    };

    match source.is_entitled(org, sku) {
        Ok(EntitlementDecision::Entitled) => Ok(()),
        Ok(EntitlementDecision::NotEntitled { reason }) => bail!(
            "refusing to launch paid Extension '{extra_name}': org '{org}' is not entitled to SKU \
             '{sku}' ({reason}) (fail-closed, nothing materialized, no credentials injected)"
        ),
        Ok(EntitlementDecision::Unknown { reason }) => bail!(
            "refusing to launch paid Extension '{extra_name}': could not confirm org '{org}' \
             entitlement to SKU '{sku}' ({reason}) — treating an undetermined entitlement as \
             not-entitled (fail-closed, nothing materialized, no credentials injected)"
        ),
        Err(error) => bail!(
            "refusing to launch paid Extension '{extra_name}': the entitlement check for SKU '{sku}' \
             (org '{org}') failed ({error}) (fail-closed, nothing materialized, no credentials \
             injected)"
        ),
    }
}

/// Map a platform entitlement endpoint HTTP `(status, body)` to an
/// [`EntitlementDecision`], **fail-closed**. This is the shared, deterministic
/// wire-shape parser for the PM1 endpoint contract
/// (`GET /api/v1/orgs/:org/entitlements/:sku`):
///
/// - `200` + `{"entitled": true}`  ⇒ [`Entitled`](EntitlementDecision::Entitled).
/// - `200` + `{"entitled": false, "reason"?}` ⇒ [`NotEntitled`](EntitlementDecision::NotEntitled).
/// - `403` / `404` (no catalog entry / forbidden org) ⇒ [`NotEntitled`](EntitlementDecision::NotEntitled).
/// - any other status, or an unparseable / field-missing `200` body
///   ⇒ [`Unknown`](EntitlementDecision::Unknown) (fail-closed).
///
/// Both the CLI launch path and the REST server materialization path map the
/// platform response through this one function so the two production
/// [`EntitlementSource`] HTTP clients share a single decision mapping rather than
/// re-deriving the wire contract.
pub fn parse_entitlement_response(status: u16, body: &str) -> EntitlementDecision {
    match status {
        200 => match serde_json::from_str::<serde_json::Value>(body) {
            Ok(value) => {
                let entitled = value.get("entitled").and_then(|v| v.as_bool());
                let reason = value.get("reason").and_then(|v| v.as_str()).map(|s| s.to_string());
                match entitled {
                    Some(true) => EntitlementDecision::Entitled,
                    Some(false) => EntitlementDecision::NotEntitled {
                        reason: reason.unwrap_or_else(|| "platform reports no entitlement".into()),
                    },
                    None => EntitlementDecision::Unknown {
                        reason: "platform entitlement response missing `entitled` field".into(),
                    },
                }
            }
            Err(error) => EntitlementDecision::Unknown {
                reason: format!("unparseable platform entitlement response: {error}"),
            },
        },
        // A missing catalog entry or a forbidden org is a positive "not entitled".
        403 | 404 => EntitlementDecision::NotEntitled {
            reason: format!("platform returned HTTP {status} for the entitlement query"),
        },
        other => EntitlementDecision::Unknown {
            reason: format!("unexpected platform entitlement HTTP status {other}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_response_maps_status_and_body_fail_closed() {
        assert_eq!(
            parse_entitlement_response(200, r#"{"sku":"x","entitled":true,"reason":null}"#),
            EntitlementDecision::Entitled
        );
        assert!(matches!(
            parse_entitlement_response(200, r#"{"entitled":false,"reason":"expired"}"#),
            EntitlementDecision::NotEntitled { reason } if reason == "expired"
        ));
        assert!(matches!(
            parse_entitlement_response(404, ""),
            EntitlementDecision::NotEntitled { .. }
        ));
        assert!(matches!(
            parse_entitlement_response(403, ""),
            EntitlementDecision::NotEntitled { .. }
        ));
        // Unparseable body / missing field / unexpected status ⇒ Unknown (fail-closed).
        assert!(matches!(
            parse_entitlement_response(200, "not json"),
            EntitlementDecision::Unknown { .. }
        ));
        assert!(matches!(
            parse_entitlement_response(200, r#"{"sku":"x"}"#),
            EntitlementDecision::Unknown { .. }
        ));
        assert!(matches!(
            parse_entitlement_response(500, ""),
            EntitlementDecision::Unknown { .. }
        ));
    }

    #[test]
    fn decision_mapping_entitled_allows_others_refuse() {
        let source = InMemoryEntitlementSource::new()
            .grant("acme", "extra-figma-pro")
            .with_unknown("acme", "extra-flaky", "backend unreachable");

        // Entitled ⇒ Ok.
        assert!(enforce_entitlement(&source, Some("acme"), "figma-pro", "extra-figma-pro").is_ok());

        // NotEntitled ⇒ refuse (a SKU not granted for this org).
        let err = enforce_entitlement(&source, Some("acme"), "figma-pro", "extra-not-owned")
            .expect_err("an unentitled SKU must refuse");
        assert!(format!("{err:#}").contains("not entitled"));

        // Unknown ⇒ refuse (fail-closed on undetermined entitlement).
        let err = enforce_entitlement(&source, Some("acme"), "flaky", "extra-flaky")
            .expect_err("an unknown decision must refuse");
        assert!(format!("{err:#}").contains("could not confirm"));

        // A different org is not entitled to acme's SKU.
        let err = enforce_entitlement(&source, Some("other"), "figma-pro", "extra-figma-pro")
            .expect_err("a different org must refuse");
        assert!(format!("{err:#}").contains("not entitled"));
    }

    #[test]
    fn missing_org_refuses_without_consulting_source() {
        // A source that would ENTITLE if consulted; but with no org configured
        // the gate must refuse without ever consulting it.
        let source = InMemoryEntitlementSource::new().grant("acme", "extra-figma-pro");
        let err = enforce_entitlement(&source, None, "figma-pro", "extra-figma-pro")
            .expect_err("no org ⇒ fail-closed");
        assert!(format!("{err:#}").contains("no platform org is configured"));
    }

    #[test]
    fn transport_error_refuses_fail_closed() {
        struct ErroringSource;
        impl EntitlementSource for ErroringSource {
            fn is_entitled(&self, _org: &str, _sku: &str) -> Result<EntitlementDecision> {
                bail!("connection refused")
            }
        }
        let err = enforce_entitlement(
            &ErroringSource,
            Some("acme"),
            "figma-pro",
            "extra-figma-pro",
        )
        .expect_err("a transport error must refuse");
        assert!(format!("{err:#}").contains("entitlement check for SKU"));
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When passkey-PRF unlock may be used for **operator-private BYOS**, what to do
//! where it may not, and how an already-enrolled single-factor vault is reported
//! and migrated (TPWI M9, deliverables 3, 5 and 6).
//!
//! Three decisions live here, and each is a separately callable predicate so a
//! test can prove it fires *and* prove it does not over-fire:
//!
//! 1. [`passkey_prf_disposition`] — may passkey-PRF unlock be offered as an
//!    operator-private path on this host? Only when the second factor is
//!    released by a non-replaceable client root, **or** when the platform
//!    provides a documented app-bound PRF mechanism that no HTTPS web origin can
//!    invoke. Otherwise it is disabled for operator-private BYOS and the caller
//!    is told which non-AH-replaceable paths remain.
//! 2. [`deliver_unlocked_key`] — the *post-unlock* gate. The spec is explicit
//!    that the code handling the unlocked key must also run only in a
//!    non-replaceable root, so AH cannot swap the post-unlock handler. Unlocking
//!    correctly and then handing the UMK to replaceable code is the same
//!    compromise one step later.
//! 3. [`PrfDerivation`] + [`OperatorPrivacyDefect`] — what an entry on the old
//!    single-factor derivation is, how it is reported, and the fact that it is
//!    **not** operator-private until re-enrolled.

use crate::error::Result;
use crate::unlock::UnlockMethod;
use crate::unlock::client_root::ClientRoot;
use ah_vault_crypto::SymmetricKey;
use serde::{Deserialize, Serialize};

// =============================================================================
// Deliverable 3 — where passkey-PRF unlock is disabled for operator-private BYOS
// =============================================================================

/// Whether the platform provides an **app-bound** passkey/PRF mechanism that is
/// provably not invokable from any normal HTTPS web origin.
///
/// The spec requires the *exact OS/browser API guarantee* to be documented, so
/// the "yes" arm cannot be constructed without a citation. A `&'static str` is a
/// low bar, but it is a bar: a value cannot be produced by a shrug.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppBoundPrfGuarantee {
    /// No documented app-binding on this platform. The default, and the only
    /// honest answer where nobody has written the analysis down.
    None,
    /// A documented mechanism, with the API guarantee it rests on.
    Documented {
        /// The OS/browser mechanism (e.g. `apple-asauthorization-app-bound`).
        mechanism: &'static str,
        /// Where the guarantee is written down.
        citation: &'static str,
    },
}

impl AppBoundPrfGuarantee {
    /// Whether this guarantee is sufficient on its own.
    pub fn is_documented(&self) -> bool {
        matches!(self, Self::Documented { .. })
    }

    /// The mechanism and its citation, for the audit record and the consent
    /// copy. `None` when there is no documented guarantee.
    pub fn describe(&self) -> Option<String> {
        match self {
            Self::None => None,
            Self::Documented {
                mechanism,
                citation,
            } => Some(format!("`{mechanism}` ({citation})")),
        }
    }
}

/// Unlock paths that are **not** AH-replaceable and therefore remain available
/// where passkey-PRF is disabled for operator-private BYOS.
///
/// `os-keychain` is deliberately absent: the OS keystore releases to the logged-in
/// session, not to a measured artifact, so on its own it does not survive an
/// operator that can ship a different binary to that session. It becomes a
/// non-replaceable path only under M23's measured-release binding, which is M23's
/// claim to make.
pub const NON_REPLACEABLE_FALLBACK_METHODS: &[UnlockMethod] =
    &[UnlockMethod::Password, UnlockMethod::Tpm];

/// The verdict for offering passkey-PRF unlock as an operator-private path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrfUnlockDisposition {
    /// Permitted: the second factor is released by a non-replaceable root, or
    /// the platform's app-bound mechanism makes web invocation impossible.
    OperatorPrivate {
        /// Why it is permitted, for the audit record and the consent copy.
        basis: String,
    },
    /// Refused for operator-private BYOS on this host.
    DisabledForOperatorPrivateByos {
        /// Why.
        reason: String,
        /// The paths that remain. Always non-empty (`password` is the universal
        /// floor), so the refusal is never a dead end.
        alternatives: &'static [UnlockMethod],
    },
}

impl PrfUnlockDisposition {
    /// Whether the `local_native_operator_private` / "AH cannot exfiltrate"
    /// consent copy may be shown for this path. The spec permits that copy
    /// **only** when the active unlock path cannot be driven by AH-served web
    /// code and cannot be silently replaced by AH.
    pub fn may_claim_operator_private(&self) -> bool {
        matches!(self, Self::OperatorPrivate { .. })
    }
}

/// Decide whether passkey-PRF unlock may be offered as an operator-private path.
///
/// Separately callable, and the M9 tests hand it every combination of
/// [`ClientRoot`] × [`AppBoundPrfGuarantee`] — including the ones that must be
/// permitted — so a "nothing is disabled" result cannot come from a rule that
/// never fires.
pub fn passkey_prf_disposition(
    root: &ClientRoot,
    guarantee: &AppBoundPrfGuarantee,
) -> PrfUnlockDisposition {
    if root.is_non_replaceable() {
        return PrfUnlockDisposition::OperatorPrivate {
            basis: format!(
                "local_device_secret is released by a non-replaceable client root: {}",
                root.describe()
            ),
        };
    }
    if let Some(mechanism) = guarantee.describe() {
        return PrfUnlockDisposition::OperatorPrivate {
            basis: format!(
                "the platform provides an app-bound PRF mechanism no HTTPS web origin can \
                 invoke: {mechanism}"
            ),
        };
    }
    PrfUnlockDisposition::DisabledForOperatorPrivateByos {
        reason: format!(
            "neither a non-replaceable client root nor a documented app-bound PRF mechanism is \
             available here (root: {}); the PRF output alone would be sufficient to unlock, and \
             AH-served web code can obtain it",
            root.describe()
        ),
        alternatives: NON_REPLACEABLE_FALLBACK_METHODS,
    }
}

// =============================================================================
// Deliverable 5 — the post-unlock handler also runs in a non-replaceable root
// =============================================================================

/// The operation label used by both post-unlock entry points — the public
/// [`deliver_unlocked_key`] and [`crate::vault::Vault`]'s internal gate — so the
/// two cannot describe the same refusal differently.
pub const POST_UNLOCK_OPERATION: &str = "handling the unlocked User Master Key";

/// Hand the unlocked User Master Key to a post-unlock handler.
///
/// Refuses unless `handler_root` is non-replaceable. Unlocking inside a measured
/// binary and then passing the UMK to server-delivered JavaScript reintroduces
/// exactly the compromise the two-factor derivation removed, one step later — so
/// the same [`ClientRoot::require_non_replaceable`] check applies on the way out.
///
/// Returning the key rather than taking a callback keeps the caller in control of
/// lifetime; the gate is the point, not the plumbing.
pub fn deliver_unlocked_key(handler_root: &ClientRoot, umk: SymmetricKey) -> Result<SymmetricKey> {
    handler_root.require_non_replaceable(POST_UNLOCK_OPERATION)?;
    Ok(umk)
}

// =============================================================================
// Deliverable 6 — migration from the single-factor derivation
// =============================================================================

/// Which derivation an enrolled passkey entry was created with.
///
/// `#[serde(default)]` on the field resolves to [`PrfDerivation::SingleFactorV1`]
/// so an `unlock.json` written before M9 — which has no such field — parses as
/// the legacy value rather than failing or, worse, defaulting to the safe-looking
/// one and claiming a property it does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrfDerivation {
    /// `HKDF(PRF_output, "AH/vault/passkey-prf/v1")` — M5 as shipped. **Not
    /// operator-private**: the PRF output alone is sufficient.
    #[default]
    SingleFactorV1,
    /// `HKDF(PRF_output ‖ local_device_secret, "AH/vault/passkey-prf/v2")` — M9.
    TwoFactorV2,
}

impl PrfDerivation {
    /// Whether an entry on this derivation can support an operator-private
    /// claim.
    pub fn is_operator_private(self) -> bool {
        match self {
            Self::SingleFactorV1 => false,
            Self::TwoFactorV2 => true,
        }
    }

    /// The stable label used in `unlock-method show` and in errors.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleFactorV1 => "single-factor-v1",
            Self::TwoFactorV2 => "two-factor-v2",
        }
    }
}

/// A reason an enrolled unlock path cannot support an operator-private claim.
///
/// This is the *reporting* half of the migration path: `ah credentials
/// unlock-method show` renders these, and the consent surface refuses the
/// `local_native_operator_private` copy while any of them concerns the active
/// path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperatorPrivacyDefect {
    /// A passkey entry is still on the M5 single-factor derivation.
    SingleFactorPasskeyPrf {
        /// The remediation, spelled out because the user has to choose to run it.
        remedy: &'static str,
    },
    /// A passkey entry carries no RP ID, so it predates RP-ID separation and may
    /// be a credential under `agent-harbor.com` that web code can assert.
    PasskeyWithoutVaultRpId {
        /// What was recorded (empty when the entry predates the field).
        recorded_rp_id: String,
    },
}

impl std::fmt::Display for OperatorPrivacyDefect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SingleFactorPasskeyPrf { remedy } => write!(
                f,
                "the enrolled passkey-PRF path uses the single-factor derivation \
                 `AH/vault/passkey-prf/v1`; the PRF output alone unlocks this vault, so it is \
                 NOT operator-private until re-enrolled ({remedy})"
            ),
            Self::PasskeyWithoutVaultRpId { recorded_rp_id } => {
                let recorded = if recorded_rp_id.is_empty() {
                    "none recorded".to_string()
                } else {
                    format!("`{recorded_rp_id}`")
                };
                write!(
                    f,
                    "the enrolled passkey-PRF path does not name the vault RP ID \
                     `vault.agent-harbor.com` ({recorded}); it may be a credential the web \
                     application origins can assert, so it is NOT operator-private until \
                     re-enrolled"
                )
            }
        }
    }
}

/// The standard remedy string, in one place so the CLI and the error text cannot
/// drift.
///
/// It names the **library** call rather than a CLI command, because the CLI
/// command does not exist yet: `ah credentials unlock-method rotate passkey`
/// bails with *"rotate is only wired for os-keychain in this CLI build"*, and
/// naming a command that refuses is worse than naming none — a user who runs it
/// concludes the report was wrong rather than that the tooling is incomplete.
/// Wiring it needs an interactive WebAuthn driver **and** a real
/// `local_device_secret`, both of which are TPWI M23; until then the honest
/// remedy is the API, which is complete and tested.
pub const REENROLL_REMEDY: &str = "re-enroll the passkey path from a non-replaceable client root via \
     `Vault::migrate_passkey_to_two_factor`; the `ah credentials unlock-method rotate passkey` \
     CLI path is not wired in this build (TPWI M23)";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::VaultError;

    fn roots() -> Vec<(ClientRoot, bool)> {
        vec![
            (
                ClientRoot::PinnedNativeVerifier {
                    measurement: "m".into(),
                },
                true,
            ),
            (
                ClientRoot::ExternallyPinnedIwaReferenceMonitor {
                    bundle_id: "b".into(),
                },
                true,
            ),
            (
                ClientRoot::OsBoundMeasuredClient {
                    mechanism: "x".into(),
                },
                true,
            ),
            (
                ClientRoot::web_origin("https://vault.agent-harbor.com"),
                false,
            ),
            (ClientRoot::web_origin("https://agent-harbor.com"), false),
        ]
    }

    /// The full cross product, asserted row by row — including the rows that
    /// must be *permitted*, so the rule is shown to fire selectively.
    #[test]
    fn disposition_covers_every_root_and_guarantee_combination() {
        let documented = AppBoundPrfGuarantee::Documented {
            mechanism: "test-app-bound-prf",
            citation: "test citation",
        };
        let mut rows = 0usize;
        for (root, trusted) in roots() {
            for guarantee in [AppBoundPrfGuarantee::None, documented.clone()] {
                let d = passkey_prf_disposition(&root, &guarantee);
                let expected_ok = trusted || guarantee.is_documented();
                assert_eq!(
                    d.may_claim_operator_private(),
                    expected_ok,
                    "root={root:?} guarantee={guarantee:?}"
                );
                match (&d, expected_ok) {
                    (PrfUnlockDisposition::OperatorPrivate { basis }, true) => {
                        assert!(!basis.is_empty(), "the basis must say why");
                    }
                    (
                        PrfUnlockDisposition::DisabledForOperatorPrivateByos {
                            reason,
                            alternatives,
                        },
                        false,
                    ) => {
                        assert!(reason.contains("PRF output alone"), "got: {reason}");
                        assert!(
                            !alternatives.is_empty()
                                && alternatives.contains(&UnlockMethod::Password),
                            "a refusal must leave at least the passphrase floor"
                        );
                        assert!(
                            !alternatives.contains(&UnlockMethod::Passkey),
                            "the disabled method must not be offered as its own alternative"
                        );
                        assert!(
                            !alternatives.contains(&UnlockMethod::OsKeychain),
                            "the OS keystore releases to the session, not to a measured \
                             artifact; it is not a non-AH-replaceable path on its own"
                        );
                    }
                    (other, _) => panic!("unexpected disposition {other:?}"),
                }
                rows += 1;
            }
        }
        assert_eq!(
            rows, 10,
            "every root × guarantee row must have been visited"
        );
    }

    #[test]
    fn a_web_origin_with_no_guarantee_is_the_disabled_case() {
        let d = passkey_prf_disposition(
            &ClientRoot::web_origin("https://vault.agent-harbor.com"),
            &AppBoundPrfGuarantee::None,
        );
        assert!(!d.may_claim_operator_private());
        let PrfUnlockDisposition::DisabledForOperatorPrivateByos { reason, .. } = &d else {
            panic!("expected the disabled arm, got {d:?}");
        };
        assert!(
            reason.contains("vault.agent-harbor.com"),
            "the reason must name the origin it refuses to trust, got: {reason}"
        );
    }

    #[test]
    fn post_unlock_delivery_is_gated_on_the_same_root_property() {
        let umk = SymmetricKey::generate();
        let trusted = ClientRoot::PinnedNativeVerifier {
            measurement: "m".into(),
        };
        let delivered = deliver_unlocked_key(&trusted, umk.clone())
            .expect("a trusted handler receives the UMK");
        assert_eq!(delivered.as_bytes(), umk.as_bytes());

        for host in ["vault.agent-harbor.com", "embed.agent-harbor.com"] {
            let err = deliver_unlocked_key(
                &ClientRoot::web_origin(format!("https://{host}")),
                umk.clone(),
            )
            .expect_err("a replaceable handler must not receive the UMK");
            assert!(
                matches!(err, VaultError::ReplaceableClientRoot(_)),
                "got {err:?}"
            );
            assert!(
                err.to_string().contains("handling the unlocked User Master Key"),
                "got: {err}"
            );
        }
    }

    #[test]
    fn prf_derivation_default_is_the_legacy_value() {
        // The on-disk default must be the UNSAFE one: an entry written before M9
        // has no field, and assuming the safe value would silently claim a
        // property the entry does not have.
        assert_eq!(PrfDerivation::default(), PrfDerivation::SingleFactorV1);
        assert!(!PrfDerivation::SingleFactorV1.is_operator_private());
        assert!(PrfDerivation::TwoFactorV2.is_operator_private());
        // And the serde spelling is stable.
        assert_eq!(
            serde_json::to_string(&PrfDerivation::TwoFactorV2).expect("ser"),
            "\"two-factor-v2\""
        );
        assert_eq!(
            serde_json::to_string(&PrfDerivation::SingleFactorV1).expect("ser"),
            "\"single-factor-v1\""
        );
    }

    #[test]
    fn defect_text_says_not_operator_private_and_names_the_remedy() {
        let d = OperatorPrivacyDefect::SingleFactorPasskeyPrf {
            remedy: REENROLL_REMEDY,
        };
        let text = d.to_string();
        assert!(text.contains("NOT operator-private"), "{text}");
        assert!(text.contains("AH/vault/passkey-prf/v1"), "{text}");
        assert!(text.contains(REENROLL_REMEDY), "{text}");

        let d = OperatorPrivacyDefect::PasskeyWithoutVaultRpId {
            recorded_rp_id: String::new(),
        };
        let text = d.to_string();
        assert!(text.contains("none recorded"), "{text}");
        assert!(text.contains("vault.agent-harbor.com"), "{text}");

        let d = OperatorPrivacyDefect::PasskeyWithoutVaultRpId {
            recorded_rp_id: "agent-harbor.com".into(),
        };
        assert!(d.to_string().contains("`agent-harbor.com`"), "{d}");
    }
}

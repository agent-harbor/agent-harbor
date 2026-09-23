// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which **client root** a piece of unlock code runs in, and whether AH can
//! silently replace it (TPWI M9, deliverables 3 and 5).
//!
//! The operator-non-exfiltration claim has exactly one load-bearing premise:
//! *the code that asks for the second factor, and the code that handles the
//! unlocked key, cannot be swapped by the operator.* Everything else in M9 —
//! RP-ID separation, the two-factor combiner, the `authenticatorData` rule — is
//! built on top of that premise and is worth nothing without it.
//!
//! So the premise is a value: [`ClientRoot`]. It has three non-replaceable arms
//! and one replaceable one, and the replaceable one is
//! [`ClientRoot::ServedWebOrigin`] — **including
//! `https://vault.agent-harbor.com` itself**. That is the whole point of the
//! spec's "necessary but not sufficient" paragraph: a dedicated RP ID stops
//! sibling origins, but the operator serves the vault origin too, so web code
//! there is exactly as replaceable as web code anywhere else.
//!
//! There is no `Unknown` arm. A root nobody can name is replaceable, and making
//! that unrepresentable is cheaper than remembering to treat it that way.

use crate::error::{Result, VaultError};

/// Where unlock-critical code is running, and therefore whether AH can replace
/// it without the user noticing.
///
/// The non-replaceable arms each carry *what makes them* non-replaceable, so a
/// value cannot claim the property without naming its mechanism. The mechanisms
/// themselves are **M23**'s (native) and **M24**'s (IWA) to implement; M9 models
/// the seam and refuses everything that does not present one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientRoot {
    /// A locally installed native binary whose identity was measured by
    /// something **outside** the binary: OS code-signing identity plus a
    /// measured path (macOS codesign plus launch constraints, Windows
    /// Authenticode plus WDAC, Linux dm-verity/IMA, or a Nix store path), or a
    /// separately pinned updater that measures the main binary before it runs.
    ///
    /// Provided by **M23** (`local_native_operator_private`). M9 does not
    /// implement the measurement and must not pretend to: the payload is the
    /// external measurement's own description, and the milestone that lands M23
    /// is what makes it true.
    PinnedNativeVerifier {
        /// The externally supplied measurement identity (a signing identity, a
        /// store path, a WDAC policy id — whatever the platform measured).
        measurement: String,
    },
    /// An Isolated Web App whose bundle id and signing key are pinned by a
    /// reference monitor **outside** the AH deployment, so a new bundle cannot
    /// be served by changing what the origin returns.
    ///
    /// Provided by **M24** (`browser_iwa_operator_private`).
    ExternallyPinnedIwaReferenceMonitor {
        /// The externally pinned bundle identity.
        bundle_id: String,
    },
    /// An OS-bound measured client: the secret is released by the platform
    /// keystore/secure element **only** to a process matching a measured
    /// artifact hash and signing identity, so a different binary on the same
    /// machine cannot obtain it.
    OsBoundMeasuredClient {
        /// The platform mechanism relied on (e.g. `macos-keychain-acl`,
        /// `windows-wdac-bound-dpapi`, `tpm2-policy-signed`).
        mechanism: String,
    },
    /// Code delivered over HTTPS by an origin the operator controls.
    ///
    /// **Always replaceable**, with no exception for the vault RP ID: the
    /// browser enforces WebAuthn correctly and the operator simply controls the
    /// RP. This arm exists so the hostile case is a value the tests can pass
    /// around, not a scenario a comment describes.
    ServedWebOrigin {
        /// The serving origin, e.g. `https://vault.agent-harbor.com`.
        origin: String,
    },
}

impl ClientRoot {
    /// Whether AH can replace this root without the user's pinned verifier
    /// noticing.
    ///
    /// Written as an exhaustive `match` rather than a `matches!` over the
    /// replaceable arm, so adding a fifth arm later stops the crate compiling
    /// until somebody classifies it. "Fail open by omission" is the failure mode
    /// this shape removes.
    pub fn is_non_replaceable(&self) -> bool {
        match self {
            Self::PinnedNativeVerifier { .. }
            | Self::ExternallyPinnedIwaReferenceMonitor { .. }
            | Self::OsBoundMeasuredClient { .. } => true,
            Self::ServedWebOrigin { .. } => false,
        }
    }

    /// Whether this root is HTTPS web code served by an operator-controlled
    /// origin. Kept separate from `!is_non_replaceable()` because the *reason*
    /// differs in the refusal text, and because a future replaceable-but-native
    /// arm would need to be classified by both.
    pub fn is_served_web_origin(&self) -> bool {
        matches!(self, Self::ServedWebOrigin { .. })
    }

    /// A short, non-secret description for refusal text and audit records.
    pub fn describe(&self) -> String {
        match self {
            Self::PinnedNativeVerifier { measurement } => {
                format!("pinned native verifier (measured as `{measurement}`)")
            }
            Self::ExternallyPinnedIwaReferenceMonitor { bundle_id } => {
                format!("externally pinned IWA reference monitor (bundle `{bundle_id}`)")
            }
            Self::OsBoundMeasuredClient { mechanism } => {
                format!("OS-bound measured client (`{mechanism}`)")
            }
            Self::ServedWebOrigin { origin } => {
                format!("HTTPS web code served by `{origin}`")
            }
        }
    }

    /// Refuse unless this root is non-replaceable.
    ///
    /// `operation` names what was being attempted, so the audit record says
    /// which invariant was hit. Separately callable, and the M9 tests hand it
    /// every arm — including the three that must *not* fire — so a "no
    /// violations" result is never produced by a check that never fires.
    pub fn require_non_replaceable(&self, operation: &str) -> Result<()> {
        if self.is_non_replaceable() {
            return Ok(());
        }
        Err(VaultError::ReplaceableClientRoot(format!(
            "{operation} is not permitted from {}: the operator can replace server-delivered code \
             at any time, including on the vault RP ID itself, so this root cannot hold or handle \
             vault key material",
            self.describe()
        )))
    }

    /// A convenience constructor for the hostile case the M9 tests sweep.
    pub fn web_origin(origin: impl Into<String>) -> Self {
        Self::ServedWebOrigin {
            origin: origin.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unlock::rp_id::{VAULT_RP_ID, WEB_APPLICATION_HOSTS};

    /// Every arm, classified — so the classification itself is asserted rather
    /// than inferred from one happy-path call.
    #[test]
    fn client_root_classification_is_exhaustive_and_correct() {
        let non_replaceable = [
            ClientRoot::PinnedNativeVerifier {
                measurement: "/nix/store/abc-ah-native".into(),
            },
            ClientRoot::ExternallyPinnedIwaReferenceMonitor {
                bundle_id: "isolated-app://ah".into(),
            },
            ClientRoot::OsBoundMeasuredClient {
                mechanism: "tpm2-policy-signed".into(),
            },
        ];
        for root in &non_replaceable {
            assert!(root.is_non_replaceable(), "{:?} must be trusted", root);
            assert!(!root.is_served_web_origin());
            root.require_non_replaceable("unit-test operation")
                .expect("a non-replaceable root must NOT be refused");
        }

        let replaceable = ClientRoot::web_origin(format!("https://{VAULT_RP_ID}"));
        assert!(
            !replaceable.is_non_replaceable(),
            "the vault RP ID is AH-served and therefore replaceable"
        );
        assert!(replaceable.is_served_web_origin());
        let err = replaceable
            .require_non_replaceable("releasing local_device_secret")
            .expect_err("a served web origin must be refused");
        let text = err.to_string();
        assert!(
            text.contains("releasing local_device_secret")
                && text.contains(VAULT_RP_ID)
                && text.contains("including on the vault RP ID itself"),
            "refusal must name the operation, the origin, and the vault-origin carve-out it \
             refuses to make; got: {text}"
        );
    }

    /// The sweep every RP-valid web origin must fail — with the vault origin
    /// explicitly in the corpus, because the spec calls out that testing only
    /// `agent-harbor.com` / `embed.agent-harbor.com` is insufficient.
    #[test]
    fn no_web_origin_is_ever_a_non_replaceable_root() {
        let mut checked = 0usize;
        for host in WEB_APPLICATION_HOSTS.iter().chain([&VAULT_RP_ID]) {
            let root = ClientRoot::web_origin(format!("https://{host}"));
            assert!(
                !root.is_non_replaceable(),
                "https://{host} must never be a non-replaceable root"
            );
            assert!(
                root.require_non_replaceable("unlock").is_err(),
                "https://{host} must be refused"
            );
            checked += 1;
        }
        assert_eq!(
            checked,
            WEB_APPLICATION_HOSTS.len() + 1,
            "the sweep must have visited every web host plus the vault origin; a sweep that \
             silently visits nothing proves nothing"
        );
    }
}

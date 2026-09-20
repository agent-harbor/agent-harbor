// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `local_device_secret` seam — M9's half of the contract **M23**
//! (`local_native_operator_private`) implements.
//!
//! M9 owns the *rule*: the second factor of the passkey-PRF root unlock key is a
//! non-exportable, per-device secret that is **released only by a
//! non-replaceable client root**, and is never readable or requestable by any
//! HTTPS web origin — including `vault.agent-harbor.com` itself. M23 owns the
//! *mechanism*: reproducible artifacts, transparency-log inclusion, external
//! measurement, keystore release bound to the measured hash, and the
//! old-verifier-gates-the-upgrade rule. M9 must not invent any of that.
//!
//! ## The seam, stated precisely
//!
//! M23 supplies an implementation of [`LocalDeviceSecretSource`]. It answers two
//! questions and nothing else:
//!
//! 1. [`client_root`](LocalDeviceSecretSource::client_root) — *in what root am I
//!    running?* The answer is a [`ClientRoot`], which M23 fills in from its
//!    external measurement. M23's job is to make this answer **true**; M9's job
//!    is to refuse when the answer is a replaceable root.
//! 2. [`release`](LocalDeviceSecretSource::release) — *give me this vault's
//!    per-device secret.* M23 binds the release to the measured artifact hash
//!    and signing identity where the OS supports it.
//!
//! Every caller in the vault goes through the free function
//! [`release_local_device_secret`], **never** through the trait method directly.
//! The free function applies the invariants that do not depend on the mechanism:
//! the root must be non-replaceable, the request must be for the vault RP ID,
//! and the released material must not be a degenerate all-zero or all-equal
//! block. An implementation that lies is still bounded by those.
//!
//! ## What the seam cannot enforce, said plainly
//!
//! A Rust trait is not a security boundary against code compiled into the same
//! process: a hostile [`LocalDeviceSecretSource`] can return
//! [`ClientRoot::PinnedNativeVerifier`] while being nothing of the kind. The
//! real boundary is M23's *external* measurement — the OS refusing to release
//! the keystore item to an unmeasured binary. What this module buys is that
//! there is exactly one place the claim is made, it is typed, and the web case
//! is refused structurally rather than by convention.

use crate::error::{Result, VaultError};
use crate::unlock::client_root::ClientRoot;
use crate::unlock::rp_id::{CredentialRole, RpId};
use zeroize::Zeroizing;

/// Length of `local_device_secret`, in bytes. Matched to the PRF output so the
/// two-factor IKM is two fixed-width halves and the concatenation `‖` is
/// unambiguous without a length prefix.
pub const LOCAL_DEVICE_SECRET_LEN: usize = 32;

/// What the vault is asking the non-replaceable root to release a secret *for*.
///
/// Carrying the RP ID and credential id makes the request checkable: a source
/// asked for the vault credential's secret cannot be handed an authorization
/// ceremony's identifiers, and the free-function wrapper refuses any request
/// that does not name the vault RP ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSecretRequest {
    /// The vault this secret belongs to (the same stable id the OS-keystore
    /// backend uses).
    pub vault_id: String,
    /// The RP ID of the credential the PRF half came from. Must be the vault RP
    /// ID; see [`release_local_device_secret`].
    pub rp_id: RpId,
    /// The credential id of the vault-unlock passkey.
    pub credential_id: String,
}

impl DeviceSecretRequest {
    /// Build a request for the vault-unlock credential.
    pub fn for_vault_unlock(vault_id: impl Into<String>, credential_id: impl Into<String>) -> Self {
        Self {
            vault_id: vault_id.into(),
            rp_id: RpId::vault(),
            credential_id: credential_id.into(),
        }
    }
}

/// A source of the per-device second factor. **Implemented by M23**, not here.
///
/// Implementations must be non-exportable at the mechanism level: the secret
/// never leaves the measured process, is never written to a file the operator
/// can read, and is never returned over any HTTPS surface.
pub trait LocalDeviceSecretSource {
    /// The client root this source runs in. M23 fills this in from its external
    /// measurement; a source that cannot prove a root must report
    /// [`ClientRoot::ServedWebOrigin`] or the arm that actually describes it,
    /// never the most convenient one.
    fn client_root(&self) -> ClientRoot;

    /// Release the per-device secret for `request`.
    ///
    /// Callers **must not** call this directly — use
    /// [`release_local_device_secret`], which applies the root and RP-ID
    /// invariants first. It is on the trait rather than hidden behind a sealed
    /// wrapper so M23 can implement it from another crate.
    fn release(
        &self,
        request: &DeviceSecretRequest,
    ) -> Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>>;
}

/// The **only** sanctioned way to obtain `local_device_secret`.
///
/// Order matters and is part of the guarantee: the client root is checked
/// *before* [`LocalDeviceSecretSource::release`] is called, so a source running
/// in AH-served web code is never even asked. A source that would have answered
/// is therefore not the thing that makes the refusal correct.
///
/// Refusals, in order:
/// 1. [`VaultError::ReplaceableClientRoot`] — the root is replaceable (every
///    `ServedWebOrigin`, with no carve-out for `vault.agent-harbor.com`).
/// 2. [`VaultError::RpIdSeparation`] — the request does not name the vault RP
///    ID, i.e. something is trying to combine an authorization-ceremony PRF with
///    the device secret.
/// 3. [`VaultError::WeakDeviceSecret`] — the source returned an all-equal block
///    (all zeros, all `0xff`, …), which is what a stub or a failed read looks
///    like and which would silently degrade the combiner back to one factor.
pub fn release_local_device_secret<S: LocalDeviceSecretSource + ?Sized>(
    source: &S,
    request: &DeviceSecretRequest,
) -> Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
    source.client_root().require_non_replaceable("releasing local_device_secret")?;
    if request.rp_id != RpId::vault() {
        return Err(VaultError::RpIdSeparation(format!(
            "local_device_secret is released only for the vault-unlock credential under RP ID \
             `{}`; this request named `{}` (role `{}` material cannot be combined into the vault \
             root unlock key)",
            RpId::vault(),
            request.rp_id,
            CredentialRole::Authorization.as_str()
        )));
    }
    let secret = source.release(request)?;
    if secret.iter().all(|b| *b == secret[0]) {
        return Err(VaultError::WeakDeviceSecret(
            "local_device_secret is a constant block; a stub or a failed read would silently \
             degrade the two-factor combiner back to the PRF output alone",
        ));
    }
    Ok(secret)
}

/// A [`LocalDeviceSecretSource`] modelling **AH-served web code** — the hostile
/// case the spec names.
///
/// It reports the origin it is served from and refuses to release anything. Both
/// halves are load-bearing and both are tested: the free function refuses it on
/// the root check, and `release` refuses it again if anybody ever calls the trait
/// method directly. There is no constructor that produces a non-web origin, so
/// this type cannot be accidentally used as a trusted source.
#[derive(Clone, Debug)]
pub struct WebOriginDeviceSecretSource {
    origin: String,
}

impl WebOriginDeviceSecretSource {
    /// A source representing script served from `origin` (e.g.
    /// `https://vault.agent-harbor.com`).
    pub fn new(origin: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
        }
    }

    /// The origin this source is served from.
    pub fn origin(&self) -> &str {
        &self.origin
    }
}

impl LocalDeviceSecretSource for WebOriginDeviceSecretSource {
    fn client_root(&self) -> ClientRoot {
        ClientRoot::web_origin(self.origin.clone())
    }

    fn release(
        &self,
        _request: &DeviceSecretRequest,
    ) -> Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
        Err(VaultError::ReplaceableClientRoot(format!(
            "local_device_secret is never readable or requestable by an HTTPS web origin; \
             `{}` asked for it",
            self.origin
        )))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stand-in for M23's real source, used by the vault's own tests. It is
    /// *here* rather than in each test module so every test exercises the same
    /// seam the production code will.
    #[derive(Clone, Debug)]
    pub(crate) struct FixedDeviceSecretSource {
        root: ClientRoot,
        secret: [u8; LOCAL_DEVICE_SECRET_LEN],
    }

    impl FixedDeviceSecretSource {
        /// A trusted source releasing exactly `secret`. Used where the test
        /// needs the bytes to be a specific value — including the degenerate
        /// constant blocks that must be refused.
        pub(crate) fn trusted(secret: [u8; LOCAL_DEVICE_SECRET_LEN]) -> Self {
            Self {
                root: ClientRoot::PinnedNativeVerifier {
                    measurement: "test:/nix/store/deadbeef-ah-native".into(),
                },
                secret,
            }
        }

        /// A trusted source releasing a **non-degenerate** secret derived from
        /// `byte`. Every distinct `byte` gives a distinct secret, so tests that
        /// only need "two different devices" get one without tripping the
        /// constant-block refusal.
        pub(crate) fn varied(byte: u8) -> Self {
            let mut secret = [byte; LOCAL_DEVICE_SECRET_LEN];
            secret[0] ^= 0x01;
            Self::trusted(secret)
        }
    }

    impl LocalDeviceSecretSource for FixedDeviceSecretSource {
        fn client_root(&self) -> ClientRoot {
            self.root.clone()
        }
        fn release(
            &self,
            _request: &DeviceSecretRequest,
        ) -> Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
            Ok(Zeroizing::new(self.secret))
        }
    }

    /// A source that **lies** about its root: it claims a pinned native verifier
    /// and is in fact web code. It exists to make the residual explicit — the
    /// wrapper cannot catch it, and only M23's external measurement can.
    struct LyingSource;
    impl LocalDeviceSecretSource for LyingSource {
        fn client_root(&self) -> ClientRoot {
            ClientRoot::PinnedNativeVerifier {
                measurement: "i-promise".into(),
            }
        }
        fn release(
            &self,
            _request: &DeviceSecretRequest,
        ) -> Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
            let mut secret = [0x5au8; LOCAL_DEVICE_SECRET_LEN];
            secret[0] ^= 0x01;
            Ok(Zeroizing::new(secret))
        }
    }

    #[test]
    fn trusted_source_releases_and_untrusted_does_not() {
        let req = DeviceSecretRequest::for_vault_unlock("vault-1", "cred-vault");

        // Positive control: the check does not over-fire.
        let good = FixedDeviceSecretSource::varied(0x11);
        let released = release_local_device_secret(&good, &req).expect("trusted root releases");
        let mut expected = [0x11u8; LOCAL_DEVICE_SECRET_LEN];
        expected[0] ^= 0x01;
        assert_eq!(released.as_slice(), &expected);

        // Web origin: refused by the wrapper *before* `release` is reached...
        let web = WebOriginDeviceSecretSource::new("https://vault.agent-harbor.com");
        let err = release_local_device_secret(&web, &req).expect_err("web origin must be refused");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "got {err:?}"
        );
        assert!(
            err.to_string().contains("releasing local_device_secret"),
            "got: {err}"
        );
        // ...and refused again if the trait method is called directly.
        let direct = web.release(&req).expect_err("direct release must also refuse");
        assert!(
            direct
                .to_string()
                .contains("never readable or requestable by an HTTPS web origin"),
            "got: {direct}"
        );
    }

    #[test]
    fn release_requires_the_vault_rp_id() {
        let good = FixedDeviceSecretSource::varied(0x22);
        let authz_request = DeviceSecretRequest {
            vault_id: "vault-1".into(),
            rp_id: RpId::authorization(),
            credential_id: "cred-authz".into(),
        };
        let err = release_local_device_secret(&good, &authz_request)
            .expect_err("an authorization-RP request must not yield the device secret");
        assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");
        assert!(
            err.to_string().contains("vault.agent-harbor.com")
                && err.to_string().contains("agent-harbor.com"),
            "got: {err}"
        );
    }

    #[test]
    fn a_constant_block_is_refused_as_a_degenerate_second_factor() {
        for byte in [0x00u8, 0xff] {
            let stub = FixedDeviceSecretSource::trusted([byte; LOCAL_DEVICE_SECRET_LEN]);
            let err = release_local_device_secret(
                &stub,
                &DeviceSecretRequest::for_vault_unlock("v", "c"),
            )
            .expect_err("a constant block must be refused");
            assert!(
                matches!(err, VaultError::WeakDeviceSecret(_)),
                "got {err:?}"
            );
        }
        // A secret that merely *starts* with zeros is fine — the check is
        // "all bytes equal", not "starts with zero".
        let mut nearly = [0u8; LOCAL_DEVICE_SECRET_LEN];
        nearly[LOCAL_DEVICE_SECRET_LEN - 1] = 1;
        let ok = FixedDeviceSecretSource::trusted(nearly);
        release_local_device_secret(&ok, &DeviceSecretRequest::for_vault_unlock("v", "c"))
            .expect("only an all-equal block is degenerate");
    }

    /// The residual, tested rather than asserted: an in-process liar gets
    /// through. Written down so that nobody reads the wrapper as a boundary it
    /// is not.
    #[test]
    fn an_in_process_liar_is_not_caught_here_and_that_is_m23s_job() {
        let released = release_local_device_secret(
            &LyingSource,
            &DeviceSecretRequest::for_vault_unlock("v", "c"),
        )
        .expect("a lying in-process source is NOT caught by a Rust trait");
        assert_eq!(released.len(), LOCAL_DEVICE_SECRET_LEN);
        // The point of the assertion: this is the boundary M23 must supply, and
        // if this test ever starts failing it is because somebody added an
        // in-process attestation that this module should then depend on.
    }
}

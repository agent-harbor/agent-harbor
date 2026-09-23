// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The WebAuthn-PRF unlock derivation (TPWI M9, deliverable 2).
//!
//! ## What changed, and why
//!
//! `Platform-Login-and-Credential-Sync` M5 shipped
//!
//! ```text
//! RUK = HKDF-SHA-256(salt = prf_salt, ikm = PRF_output, info = "AH/vault/passkey-prf/v1")
//! ```
//!
//! — **one factor**, under the ordinary RP ID. A WebAuthn relying-party script
//! controls the `get()` extensions, so malicious AH-served JavaScript on any
//! RP-valid origin could request the `prf` extension with the vault's salt in
//! the same ceremony, read `clientExtensionResults.prf.results.first`,
//! exfiltrate it, and `delete` the property before submitting the assertion. With
//! one factor, that PRF output **is** the root unlock key. This is the
//! load-bearing assumption under the entire operator-non-exfiltration claim, and
//! it did not hold.
//!
//! M9 derives
//!
//! ```text
//! RUK = HKDF-SHA-256(salt = prf_salt,
//!                    ikm  = PRF_output ‖ local_device_secret,
//!                    info = "AH/vault/passkey-prf/v2")
//! ```
//!
//! where `local_device_secret` comes from [`super::device_secret`] — released
//! only by a non-replaceable client root, never by any HTTPS web origin,
//! including `vault.agent-harbor.com` itself.
//!
//! Three details are deliberate:
//!
//! - **Both halves are fixed-width 32 bytes**, so `‖` is unambiguous and no
//!   length prefix is needed. A variable-width concatenation would admit two
//!   different `(prf, secret)` pairs producing the same IKM.
//! - **The `info` label changed to `/v2`.** A v1 RUK and a v2 RUK are different
//!   keys even given the same PRF output and salt, so a downgrade is a
//!   decryption failure rather than a silent success.
//! - **The PRF output carries its provenance.** [`PrfOutput`] records the RP ID,
//!   credential id and ceremony purpose it came from, and
//!   [`PrfOutput::require_matches`] refuses anything that does not match the
//!   request. An authorization-ceremony PRF output therefore has no path into a
//!   vault RUK, regardless of what the caller does with it.
//!
//! The raw PRF output has **no public accessor**. It can be constructed (an
//! evaluator must live outside this crate) and consumed by the derivation in
//! this module, and that is all — so "the PRF output alone unlocks nothing" is a
//! property of the API surface, not of a reviewer's discipline.

use crate::error::{Result, VaultError};
use crate::unlock::RootUnlockKey;
use crate::unlock::client_root::ClientRoot;
use crate::unlock::device_secret::{
    DeviceSecretRequest, LOCAL_DEVICE_SECRET_LEN, LocalDeviceSecretSource,
    release_local_device_secret,
};
use crate::unlock::rp_id::{CredentialRole, RegisteredCredential, RpId};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::hkdf_util::hkdf_sha256;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// Length of a WebAuthn PRF output, in bytes.
pub const PRF_OUTPUT_LEN: usize = 32;

/// Domain-separation label for the **single-factor** (M5, pre-M9) derivation.
///
/// Retained only so already-enrolled vaults can still be unlocked and migrated;
/// no new enrollment uses it. See [`super::operator_private`] for why an entry
/// derived under this label is reported as **not** operator-private.
pub const INFO_PASSKEY_PRF_V1: &[u8] = b"AH/vault/passkey-prf/v1";

/// Domain-separation label for the **two-factor** derivation
/// (`PRF_output ‖ local_device_secret`).
pub const INFO_PASSKEY_PRF_V2: &[u8] = b"AH/vault/passkey-prf/v2";

/// The fixed WebAuthn PRF evaluation label for vault unlock, per
/// `Third-Party-Web-Integration.md`. It is *not* accepted in the authorization
/// role and the authorization request hash is not accepted here; the disjoint
/// inputs stop honest-code cross-use, and [`CeremonyPurpose`] plus RP-ID
/// separation stop the dishonest kind.
pub const VAULT_PRF_LABEL: &[u8] = b"ah:vault-unlock:v1";

/// Which ceremony a PRF evaluation belongs to.
///
/// Closed on purpose: a third purpose would have to state whether its outputs
/// may enter a vault RUK, and the compiler will ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CeremonyPurpose {
    /// A vault-unlock ceremony under [`RpId::vault`].
    VaultUnlock,
    /// A TPWI Transport-B authorization ceremony under [`RpId::authorization`].
    Authorization,
}

impl CeremonyPurpose {
    /// The RP ID a ceremony for this purpose runs under.
    pub fn rp_id(self) -> RpId {
        match self {
            Self::VaultUnlock => RpId::vault(),
            Self::Authorization => RpId::authorization(),
        }
    }

    /// The stable label used in errors.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VaultUnlock => "vault-unlock",
            Self::Authorization => "authorization",
        }
    }
}

/// A request to evaluate the authenticator's PRF.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrfRequest {
    /// The RP ID the ceremony runs under.
    pub rp_id: RpId,
    /// The credential the PRF is scoped to.
    pub credential_id: String,
    /// The PRF input (the per-vault salt). Not secret.
    pub salt: [u8; PRF_OUTPUT_LEN],
    /// Which ceremony this is.
    pub purpose: CeremonyPurpose,
}

impl PrfRequest {
    /// A vault-unlock PRF request: RP ID [`RpId::vault`], purpose
    /// [`CeremonyPurpose::VaultUnlock`]. There is no constructor that produces a
    /// vault-unlock request under any other RP ID.
    pub fn vault_unlock(credential_id: impl Into<String>, salt: [u8; PRF_OUTPUT_LEN]) -> Self {
        Self {
            rp_id: RpId::vault(),
            credential_id: credential_id.into(),
            salt,
            purpose: CeremonyPurpose::VaultUnlock,
        }
    }

    /// An authorization-ceremony PRF request. Exists so the M9 tests can build
    /// the hostile case as a real value rather than describing it.
    pub fn authorization(credential_id: impl Into<String>, salt: [u8; PRF_OUTPUT_LEN]) -> Self {
        Self {
            rp_id: RpId::authorization(),
            credential_id: credential_id.into(),
            salt,
            purpose: CeremonyPurpose::Authorization,
        }
    }
}

/// A PRF output **with its provenance attached**.
///
/// The secret has no public accessor. Everything a caller can do with a
/// `PrfOutput` is ask where it came from, or hand it to a derivation in this
/// module that will refuse it unless it came from the right place and is
/// accompanied by the second factor.
pub struct PrfOutput {
    rp_id: RpId,
    credential_id: String,
    purpose: CeremonyPurpose,
    secret: Zeroizing<[u8; PRF_OUTPUT_LEN]>,
}

impl std::fmt::Debug for PrfOutput {
    /// Never prints the secret. A `{:?}` in a log line is the cheapest possible
    /// way to lose a key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrfOutput")
            .field("rp_id", &self.rp_id)
            .field("credential_id", &self.credential_id)
            .field("purpose", &self.purpose)
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl PrfOutput {
    /// Build a PRF output. Called by [`PrfEvaluator`] implementations, which
    /// live outside this crate (they drive real hardware).
    pub fn new(
        rp_id: RpId,
        credential_id: impl Into<String>,
        purpose: CeremonyPurpose,
        secret: Zeroizing<[u8; PRF_OUTPUT_LEN]>,
    ) -> Self {
        Self {
            rp_id,
            credential_id: credential_id.into(),
            purpose,
            secret,
        }
    }

    /// The RP ID the evaluation ran under.
    pub fn rp_id(&self) -> &RpId {
        &self.rp_id
    }

    /// The credential the evaluation was scoped to.
    pub fn credential_id(&self) -> &str {
        &self.credential_id
    }

    /// Which ceremony produced this output.
    pub fn purpose(&self) -> CeremonyPurpose {
        self.purpose
    }

    /// Refuse unless this output is the answer to `request`.
    ///
    /// All three components are compared, each with its own refusal text, so a
    /// test can tell which one fired. A hostile or buggy evaluator that answers
    /// a vault-unlock request with authorization-ceremony material is caught
    /// here, before any key derivation happens.
    pub fn require_matches(&self, request: &PrfRequest) -> Result<()> {
        if self.purpose != request.purpose {
            return Err(VaultError::PrfProvenance(format!(
                "PRF output is from a `{}` ceremony but a `{}` ceremony was requested",
                self.purpose.as_str(),
                request.purpose.as_str()
            )));
        }
        if self.rp_id != request.rp_id {
            return Err(VaultError::RpIdSeparation(format!(
                "PRF output was evaluated under RP ID `{}` but `{}` was requested",
                self.rp_id, request.rp_id
            )));
        }
        if self.credential_id != request.credential_id {
            return Err(VaultError::PrfProvenance(format!(
                "PRF output is scoped to credential `{}` but `{}` was requested",
                self.credential_id, request.credential_id
            )));
        }
        Ok(())
    }

    /// The raw secret. **Crate-private on purpose** — the only consumers are the
    /// derivations below.
    fn secret(&self) -> &[u8; PRF_OUTPUT_LEN] {
        &self.secret
    }
}

/// A source of WebAuthn PRF / CTAP2 `hmac-secret` outputs.
///
/// The real implementation drives a hardware authenticator from inside a
/// non-replaceable client root. Tests inject a deterministic double so the
/// derivation and the policy are exercised without hardware.
///
/// References:
/// - WebAuthn PRF extension: <https://www.w3.org/TR/webauthn-3/#prf-extension>
/// - CTAP2 `hmac-secret`: <https://fidoalliance.org/specs/fido-v2.1-ps-20210615/fido-client-to-authenticator-protocol-v2.1-ps-20210615.html#sctn-hmac-secret-extension>
pub trait PrfEvaluator {
    /// Evaluate the authenticator's PRF for `request`.
    ///
    /// Implementations return [`VaultError::BackendUnavailable`] when no
    /// authenticator is present, and must stamp the returned [`PrfOutput`] with
    /// the RP ID, credential id and purpose the evaluation actually ran under —
    /// not the ones that were asked for. The caller verifies the two agree.
    fn evaluate_prf(&self, request: &PrfRequest) -> Result<PrfOutput>;
}

/// Everything the vault needs to run a passkey-PRF unlock: the authenticator,
/// the non-replaceable root that holds the second factor, and *which* credential
/// the ceremony is for.
///
/// Bundled into one value because the three are meaningless apart — an evaluator
/// without a device-secret source is the single-factor derivation M9 removed,
/// and either without a credential cannot be RP-ID-scoped. Passing them
/// separately is how a caller ends up accidentally reconstructing M5.
pub struct PasskeyUnlockContext<'a> {
    /// The authenticator.
    pub evaluator: &'a dyn PrfEvaluator,
    /// The M23-supplied source of `local_device_secret`.
    pub device_secret: &'a dyn LocalDeviceSecretSource,
    /// The vault-unlock credential (role [`CredentialRole::VaultUnlock`], RP ID
    /// [`RpId::vault`]).
    pub credential: RegisteredCredential,
}

impl PasskeyUnlockContext<'_> {
    /// The client root the second factor would come from.
    pub fn client_root(&self) -> ClientRoot {
        self.device_secret.client_root()
    }
}

/// The passkey-PRF unlock backend: the **two-factor** root-unlock-key derivation.
///
/// Constructing one is itself a check — [`PasskeyPrfBackend::new`] refuses a
/// credential that is not a [`CredentialRole::VaultUnlock`] credential under
/// [`RpId::vault`] — so there is no way to reach the derivation with the
/// authorization passkey.
pub struct PasskeyPrfBackend<'a> {
    evaluator: &'a dyn PrfEvaluator,
    device_secret: &'a dyn LocalDeviceSecretSource,
    vault_id: String,
    credential: RegisteredCredential,
    salt: [u8; PRF_OUTPUT_LEN],
}

impl<'a> PasskeyPrfBackend<'a> {
    /// Build the backend.
    ///
    /// Refuses when `credential` is not the vault-unlock credential under the
    /// vault RP ID ([`VaultError::RpIdSeparation`]).
    pub fn new(
        evaluator: &'a dyn PrfEvaluator,
        device_secret: &'a dyn LocalDeviceSecretSource,
        vault_id: impl Into<String>,
        credential: RegisteredCredential,
        salt: [u8; PRF_OUTPUT_LEN],
    ) -> Result<Self> {
        if credential.role != CredentialRole::VaultUnlock {
            return Err(VaultError::RpIdSeparation(format!(
                "the passkey-PRF unlock backend requires the `{}` credential; it was handed the \
                 `{}` credential",
                CredentialRole::VaultUnlock.as_str(),
                credential.role.as_str()
            )));
        }
        if credential.rp_id != RpId::vault() {
            return Err(VaultError::RpIdSeparation(format!(
                "the vault-unlock credential must be registered under RP ID `{}`, not `{}`",
                RpId::vault(),
                credential.rp_id
            )));
        }
        Ok(Self {
            evaluator,
            device_secret,
            vault_id: vault_id.into(),
            credential,
            salt,
        })
    }

    /// The client root the second factor would be released by. Surfaced so a
    /// caller can report the operator-privacy disposition without attempting an
    /// unlock.
    pub fn client_root(&self) -> ClientRoot {
        self.device_secret.client_root()
    }

    /// Derive the Root Unlock Key:
    /// `HKDF-SHA-256(salt = prf_salt, ikm = PRF_output ‖ local_device_secret,
    /// info = "AH/vault/passkey-prf/v2")`.
    ///
    /// Both inputs are zeroized as they leave scope.
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        let request = PrfRequest::vault_unlock(self.credential.credential_id.clone(), self.salt);
        let prf = self.evaluator.evaluate_prf(&request)?;
        prf.require_matches(&request)?;

        let device_secret = release_local_device_secret(
            self.device_secret,
            &DeviceSecretRequest::for_vault_unlock(
                self.vault_id.clone(),
                self.credential.credential_id.clone(),
            ),
        )?;

        combine_two_factors(prf.secret(), &device_secret, &self.salt)
    }
}

/// `HKDF(prf ‖ local_device_secret)` — the combiner, isolated so it has exactly
/// one implementation and one set of tests.
///
/// Private: no caller outside this module may combine arbitrary bytes, because
/// the whole guarantee is that the second half came through
/// [`release_local_device_secret`].
fn combine_two_factors(
    prf: &[u8; PRF_OUTPUT_LEN],
    device_secret: &[u8; LOCAL_DEVICE_SECRET_LEN],
    salt: &[u8; PRF_OUTPUT_LEN],
) -> Result<RootUnlockKey> {
    let mut ikm = Zeroizing::new([0u8; PRF_OUTPUT_LEN + LOCAL_DEVICE_SECRET_LEN]);
    ikm[..PRF_OUTPUT_LEN].copy_from_slice(prf);
    ikm[PRF_OUTPUT_LEN..].copy_from_slice(device_secret);
    let okm: [u8; 32] = hkdf_sha256(salt, ikm.as_slice(), INFO_PASSKEY_PRF_V2)?;
    Ok(SymmetricKey::from_bytes(okm))
}

/// The **legacy, single-factor** derivation M5 shipped, retained solely so a
/// vault enrolled before M9 can still be unlocked *in order to be migrated*.
///
/// An entry unlocked this way is **not operator-private**: the PRF output alone
/// is sufficient, so AH-served web code that harvests it can unwrap the vault.
/// [`super::operator_private`] is what reports that, and
/// [`crate::vault::Vault::migrate_passkey_to_two_factor`] is what fixes it.
///
/// It still refuses an authorization-ceremony PRF output: being stuck on the old
/// derivation is not a reason to also let the authorization flow unlock.
pub fn legacy_single_factor_root_unlock_key(
    prf: &PrfOutput,
    salt: &[u8; PRF_OUTPUT_LEN],
) -> Result<RootUnlockKey> {
    if prf.purpose != CeremonyPurpose::VaultUnlock {
        return Err(VaultError::PrfProvenance(format!(
            "the legacy single-factor unlock derivation accepts only `{}` PRF output; it was \
             handed `{}` output",
            CeremonyPurpose::VaultUnlock.as_str(),
            prf.purpose.as_str()
        )));
    }
    let okm: [u8; 32] = hkdf_sha256(salt, prf.secret(), INFO_PASSKEY_PRF_V1)?;
    Ok(SymmetricKey::from_bytes(okm))
}

/// Generate a fresh random per-vault PRF salt (the WebAuthn PRF input).
pub fn generate_prf_salt() -> [u8; PRF_OUTPUT_LEN] {
    let mut salt = [0u8; PRF_OUTPUT_LEN];
    OsRng.fill_bytes(&mut salt);
    salt
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::unlock::device_secret::WebOriginDeviceSecretSource;

    /// A deterministic PRF double: `prf(rp_id, credential, salt) =
    /// SHA-256("double" ‖ key ‖ rp_id ‖ credential ‖ salt)`.
    ///
    /// It stamps the output with the request's own provenance, which is what an
    /// honest authenticator does. The dishonest variants below override that.
    pub(crate) struct FakeAuthenticator {
        pub(crate) key: [u8; 32],
        pub(crate) available: bool,
    }

    impl FakeAuthenticator {
        pub(crate) fn new(key: [u8; 32]) -> Self {
            Self {
                key,
                available: true,
            }
        }

        /// The raw PRF bytes, computed the way an exfiltrating attacker would
        /// have them. Tests use this to prove that *possessing them* is not
        /// enough.
        pub(crate) fn raw(&self, request: &PrfRequest) -> [u8; PRF_OUTPUT_LEN] {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(b"double");
            h.update(self.key);
            h.update(request.rp_id.as_str().as_bytes());
            h.update(request.credential_id.as_bytes());
            h.update(request.salt);
            h.finalize().into()
        }
    }

    impl PrfEvaluator for FakeAuthenticator {
        fn evaluate_prf(&self, request: &PrfRequest) -> Result<PrfOutput> {
            if !self.available {
                return Err(VaultError::BackendUnavailable("no authenticator present"));
            }
            Ok(PrfOutput::new(
                request.rp_id.clone(),
                request.credential_id.clone(),
                request.purpose,
                Zeroizing::new(self.raw(request)),
            ))
        }
    }

    /// An evaluator that answers a vault-unlock request with
    /// authorization-ceremony material — the cross-use a malicious consent page
    /// would attempt.
    struct CrossCeremonyAuthenticator;
    impl PrfEvaluator for CrossCeremonyAuthenticator {
        fn evaluate_prf(&self, request: &PrfRequest) -> Result<PrfOutput> {
            Ok(PrfOutput::new(
                RpId::authorization(),
                request.credential_id.clone(),
                CeremonyPurpose::Authorization,
                Zeroizing::new([0xAB; PRF_OUTPUT_LEN]),
            ))
        }
    }

    /// An evaluator that keeps the requested purpose but swaps the credential —
    /// the "same ceremony, other credential" shape.
    struct WrongCredentialAuthenticator;
    impl PrfEvaluator for WrongCredentialAuthenticator {
        fn evaluate_prf(&self, request: &PrfRequest) -> Result<PrfOutput> {
            Ok(PrfOutput::new(
                request.rp_id.clone(),
                "some-other-credential",
                request.purpose,
                Zeroizing::new([0xCD; PRF_OUTPUT_LEN]),
            ))
        }
    }

    pub(crate) fn vault_credential(id: &str) -> RegisteredCredential {
        RegisteredCredential {
            role: CredentialRole::VaultUnlock,
            rp_id: RpId::vault(),
            credential_id: id.into(),
        }
    }

    fn trusted_source(secret: u8) -> impl LocalDeviceSecretSource {
        crate::unlock::device_secret::tests::FixedDeviceSecretSource::varied(secret)
    }

    #[test]
    fn two_factor_derivation_round_trips_and_is_not_the_single_factor_key() {
        let salt = generate_prf_salt();
        let auth = FakeAuthenticator::new([7u8; 32]);
        let src = trusted_source(0x33);
        let cred = vault_credential("cred-vault");
        let backend =
            PasskeyPrfBackend::new(&auth, &src, "vault-1", cred.clone(), salt).expect("backend");
        let ruk = backend.root_unlock_key().expect("derive");

        // Deterministic: the same authenticator + same device secret + same salt.
        let backend2 = PasskeyPrfBackend::new(&auth, &src, "vault-1", cred.clone(), salt)
            .expect("backend again");
        assert_eq!(
            backend2.root_unlock_key().expect("re-derive").as_bytes(),
            ruk.as_bytes()
        );

        // A DIFFERENT device secret gives a different RUK — the second factor is
        // actually in the IKM, not merely obtained and dropped.
        let other_src = trusted_source(0x44);
        let other = PasskeyPrfBackend::new(&auth, &other_src, "vault-1", cred.clone(), salt)
            .expect("backend")
            .root_unlock_key()
            .expect("derive");
        assert_ne!(
            other.as_bytes(),
            ruk.as_bytes(),
            "changing local_device_secret must change the RUK"
        );

        // A different authenticator gives a different RUK.
        let other_auth = FakeAuthenticator::new([9u8; 32]);
        let other2 = PasskeyPrfBackend::new(&other_auth, &src, "vault-1", cred.clone(), salt)
            .expect("backend")
            .root_unlock_key()
            .expect("derive");
        assert_ne!(other2.as_bytes(), ruk.as_bytes());

        // And it is NOT the v1 single-factor key: the label change makes a
        // downgrade a different key rather than a silent success.
        let request = PrfRequest::vault_unlock("cred-vault", salt);
        let legacy_out = auth.evaluate_prf(&request).expect("prf");
        let legacy = legacy_single_factor_root_unlock_key(&legacy_out, &salt).expect("legacy");
        assert_ne!(
            legacy.as_bytes(),
            ruk.as_bytes(),
            "the v2 two-factor RUK must differ from the v1 single-factor RUK"
        );
    }

    #[test]
    fn the_info_labels_are_the_versioned_strings_the_spec_names() {
        // Pinned separately from the derivation so a test that merely re-derives
        // with whatever the constant says cannot hide a label change.
        assert_eq!(INFO_PASSKEY_PRF_V1, b"AH/vault/passkey-prf/v1");
        assert_eq!(INFO_PASSKEY_PRF_V2, b"AH/vault/passkey-prf/v2");
        assert_ne!(INFO_PASSKEY_PRF_V1, INFO_PASSKEY_PRF_V2);
        assert_eq!(VAULT_PRF_LABEL, b"ah:vault-unlock:v1");
        assert_eq!(PRF_OUTPUT_LEN, 32);
        assert_eq!(LOCAL_DEVICE_SECRET_LEN, 32);
    }

    #[test]
    fn combiner_is_order_sensitive_and_full_width() {
        // A combiner that XORed, or that used only one half, would pass a
        // round-trip test. These do not.
        let salt = [1u8; 32];
        let a = [0xAAu8; 32];
        let b = [0xBBu8; 32];
        let ab = combine_two_factors(&a, &b, &salt).expect("ab");
        let ba = combine_two_factors(&b, &a, &salt).expect("ba");
        assert_ne!(
            ab.as_bytes(),
            ba.as_bytes(),
            "PRF ‖ secret must not equal secret ‖ PRF"
        );

        // Flipping a single bit in EITHER half changes the key.
        for half in 0..2 {
            let mut a2 = a;
            let mut b2 = b;
            if half == 0 {
                a2[31] ^= 1;
            } else {
                b2[31] ^= 1;
            }
            let k = combine_two_factors(&a2, &b2, &salt).expect("k");
            assert_ne!(
                k.as_bytes(),
                ab.as_bytes(),
                "a bit flip in half {half} must change the RUK"
            );
        }

        // And the salt is bound too.
        let other_salt = [2u8; 32];
        assert_ne!(
            combine_two_factors(&a, &b, &other_salt).expect("k").as_bytes(),
            ab.as_bytes()
        );
    }

    /// A **known-answer** test over the combiner.
    ///
    /// `ab != ba` does not pin the concatenation order — swapping both halves
    /// preserves that inequality — and re-deriving with `INFO_PASSKEY_PRF_V2`
    /// does not pin the label, because the constant moves with the code.
    ///
    /// Neither does **recomputing the expected value with `hkdf_sha256`**, which
    /// is what this test did when it was written, and which is why it did not
    /// deserve its name: a change *inside* `hkdf_sha256` — a different hash, a
    /// swapped salt/IKM, an extra `info` prefix — moves the expectation with the
    /// implementation and the assertion passes. The expected OKM is therefore a
    /// **literal**, computed once out-of-band from
    /// [RFC 5869](https://www.rfc-editor.org/rfc/rfc5869) HKDF-SHA256 over
    /// `salt = 0x03×32`, `IKM = 0x01×32 ‖ 0x02×32`, `info =
    /// "AH/vault/passkey-prf/v2"`, `L = 32`, with an independent implementation
    /// (Python `hmac`/`hashlib`). The two near-misses — the reversed IKM and the
    /// `/v1` label — are literals from the same computation, so the
    /// "order matters"/"label matters" assertions are pins too rather than
    /// restatements of whatever the code currently does.
    ///
    /// This is also the compatibility guarantee: an enrolled vault's RUK is a
    /// function of these exact inputs, and changing either of them silently
    /// would lock every enrolled user out. A failure here is that lockout,
    /// caught.
    #[test]
    fn combiner_is_a_known_answer_over_prf_then_device_secret() {
        let prf = [0x01u8; PRF_OUTPUT_LEN];
        let lds = [0x02u8; LOCAL_DEVICE_SECRET_LEN];
        let salt = [0x03u8; PRF_OUTPUT_LEN];

        /// HKDF-SHA256(salt = 0x03×32, IKM = 0x01×32 ‖ 0x02×32,
        /// info = "AH/vault/passkey-prf/v2", L = 32).
        const EXPECTED_V2: [u8; 32] = [
            0xa3, 0x1a, 0x91, 0xfd, 0xb7, 0x41, 0x08, 0x61, 0xd3, 0x13, 0xf3, 0x4b, 0x15, 0x81,
            0x42, 0x1d, 0x58, 0xf6, 0xdb, 0x47, 0x7c, 0x23, 0x5a, 0x01, 0x0c, 0x1e, 0xe7, 0x29,
            0xcf, 0x29, 0x61, 0x07,
        ];
        /// The same inputs with the two IKM halves **swapped** — what a
        /// `device_secret ‖ PRF` concatenation would produce.
        const EXPECTED_REVERSED: [u8; 32] = [
            0xeb, 0x60, 0x80, 0x42, 0x10, 0x88, 0x7e, 0x5b, 0xe6, 0xa0, 0xd4, 0xc5, 0x0e, 0x9f,
            0x68, 0x47, 0xe6, 0xe1, 0xd7, 0xd1, 0x48, 0xf0, 0x80, 0x1a, 0x7b, 0x40, 0xdb, 0x99,
            0x83, 0x82, 0x6e, 0x60,
        ];
        /// The same IKM under the **`/v1`** label — what a downgrade produces.
        const EXPECTED_V1: [u8; 32] = [
            0x29, 0xe9, 0x42, 0x97, 0x05, 0x47, 0xc1, 0xe0, 0x9f, 0xa7, 0x36, 0x05, 0xdd, 0x5a,
            0xd0, 0x0e, 0x75, 0xbd, 0xaa, 0x93, 0x1c, 0x28, 0x5e, 0x03, 0xdd, 0x66, 0x75, 0x34,
            0x45, 0xa3, 0xa9, 0x79,
        ];

        assert_eq!(
            combine_two_factors(&prf, &lds, &salt).expect("combine").as_bytes(),
            &EXPECTED_V2,
            "the RUK must be HKDF-SHA256(salt, PRF_output ‖ local_device_secret, \
             \"AH/vault/passkey-prf/v2\") — in that order, under that label, with that hash"
        );

        // The three literals are distinct, so none of the near-miss assertions
        // below can be satisfied by two constants that happen to be equal.
        assert_ne!(EXPECTED_V2, EXPECTED_REVERSED, "order must matter");
        assert_ne!(EXPECTED_V2, EXPECTED_V1, "the label must matter");

        // And the crate's own HKDF agrees with the out-of-band computation for
        // the near-misses too — which is what makes THIS test's disagreement
        // with `hkdf_sha256` (if it ever came) a real signal rather than a
        // stale literal.
        let mut ikm = [0u8; PRF_OUTPUT_LEN + LOCAL_DEVICE_SECRET_LEN];
        ikm[..PRF_OUTPUT_LEN].copy_from_slice(&prf);
        ikm[PRF_OUTPUT_LEN..].copy_from_slice(&lds);
        let expected: [u8; 32] = EXPECTED_V2;
        assert_eq!(
            hkdf_sha256::<32>(&salt, &ikm, b"AH/vault/passkey-prf/v2").expect("hkdf"),
            EXPECTED_V2,
            "`hkdf_sha256` must itself be RFC 5869 HKDF-SHA256"
        );

        // The reversed order is a different key.
        let mut reversed = [0u8; PRF_OUTPUT_LEN + LOCAL_DEVICE_SECRET_LEN];
        reversed[..LOCAL_DEVICE_SECRET_LEN].copy_from_slice(&lds);
        reversed[LOCAL_DEVICE_SECRET_LEN..].copy_from_slice(&prf);
        let reversed_okm: [u8; 32] =
            hkdf_sha256(&salt, &reversed, b"AH/vault/passkey-prf/v2").expect("hkdf");
        assert_eq!(reversed_okm, EXPECTED_REVERSED);
        assert_ne!(reversed_okm, expected, "order must matter");

        // The v1 label is a different key over the same IKM.
        let v1_okm: [u8; 32] = hkdf_sha256(&salt, &ikm, b"AH/vault/passkey-prf/v1").expect("hkdf");
        assert_eq!(v1_okm, EXPECTED_V1);
        assert_ne!(v1_okm, expected, "the label must matter");

        // And the end-to-end derivation agrees with the combiner, so the
        // known answer covers `PasskeyPrfBackend::root_unlock_key` too.
        struct FixedPrf([u8; PRF_OUTPUT_LEN]);
        impl PrfEvaluator for FixedPrf {
            fn evaluate_prf(&self, request: &PrfRequest) -> Result<PrfOutput> {
                Ok(PrfOutput::new(
                    request.rp_id.clone(),
                    request.credential_id.clone(),
                    request.purpose,
                    Zeroizing::new(self.0),
                ))
            }
        }
        let source = crate::unlock::device_secret::tests::FixedDeviceSecretSource::trusted(lds);
        let ruk = PasskeyPrfBackend::new(
            &FixedPrf(prf),
            &source,
            "vault-1",
            vault_credential("cred-vault"),
            salt,
        )
        .expect("backend")
        .root_unlock_key();
        // `lds` is an all-equal block, so the degenerate-secret guard fires —
        // which is itself the assertion: the end-to-end path cannot be reached
        // with a constant second factor.
        assert!(
            matches!(ruk, Err(VaultError::WeakDeviceSecret(_))),
            "got {ruk:?}"
        );

        // With a non-degenerate secret the end-to-end RUK equals the combiner's
        // answer over the same two halves.
        let mut real_lds = lds;
        real_lds[0] ^= 0x01;
        let good = crate::unlock::device_secret::tests::FixedDeviceSecretSource::trusted(real_lds);
        let end_to_end = PasskeyPrfBackend::new(
            &FixedPrf(prf),
            &good,
            "vault-1",
            vault_credential("cred-vault"),
            salt,
        )
        .expect("backend")
        .root_unlock_key()
        .expect("derives");
        assert_eq!(
            end_to_end.as_bytes(),
            combine_two_factors(&prf, &real_lds, &salt).expect("combine").as_bytes(),
            "root_unlock_key must be exactly the combiner over (PRF, released secret)"
        );
    }

    #[test]
    fn backend_refuses_the_authorization_credential() {
        let salt = generate_prf_salt();
        let auth = FakeAuthenticator::new([7u8; 32]);
        let src = trusted_source(0x33);

        // Each of the two checks is fired ALONE, by a fixture the other one
        // would not catch, and the refusal text is pinned — otherwise the role
        // check is subsumed by the RP-ID check for every realistic value and
        // could be deleted with the suite still green.
        for (bad, expected) in [
            // Wrong role, and an RP ID the *other* check would also refuse —
            // so this row alone does not isolate anything...
            (
                RegisteredCredential {
                    role: CredentialRole::Authorization,
                    rp_id: RpId::authorization(),
                    credential_id: "cred-authz".into(),
                },
                "requires the `vault-unlock` credential",
            ),
            // ...which is why this row exists: wrong role, but the *vault* RP
            // ID, so only the role check can refuse it. `CredentialRegistry`
            // would never produce this pairing; the struct can still express
            // it, and the backend must not accept it.
            (
                RegisteredCredential {
                    role: CredentialRole::Authorization,
                    rp_id: RpId::vault(),
                    credential_id: "cred-authz".into(),
                },
                "requires the `vault-unlock` credential",
            ),
            // Right role, wrong RP ID — only the RP-ID check can refuse this.
            (
                RegisteredCredential {
                    role: CredentialRole::VaultUnlock,
                    rp_id: RpId::authorization(),
                    credential_id: "cred-vault".into(),
                },
                "must be registered under RP ID",
            ),
        ] {
            let err = PasskeyPrfBackend::new(&auth, &src, "vault-1", bad, salt)
                .err()
                .expect("must refuse");
            assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");
            assert!(
                err.to_string().contains(expected),
                "expected the `{expected}` refusal, got: {err}"
            );
        }

        // Positive control: the correct credential is accepted.
        PasskeyPrfBackend::new(&auth, &src, "vault-1", vault_credential("cred-vault"), salt)
            .expect("the vault-unlock credential is accepted");
    }

    #[test]
    fn a_dishonest_evaluator_cannot_smuggle_authorization_material_in() {
        let salt = generate_prf_salt();
        let src = trusted_source(0x33);
        let cred = vault_credential("cred-vault");

        let err =
            PasskeyPrfBackend::new(&CrossCeremonyAuthenticator, &src, "v", cred.clone(), salt)
                .expect("backend builds; the refusal is at derivation")
                .root_unlock_key()
                .expect_err("authorization-ceremony PRF output must not derive a vault RUK");
        assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");
        assert!(
            err.to_string().contains("authorization") && err.to_string().contains("vault-unlock"),
            "got: {err}"
        );

        let err = PasskeyPrfBackend::new(&WrongCredentialAuthenticator, &src, "v", cred, salt)
            .expect("backend")
            .root_unlock_key()
            .expect_err("a swapped credential must be refused");
        assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");
        assert!(
            err.to_string().contains("some-other-credential"),
            "got: {err}"
        );
    }

    /// `require_matches` has three clauses; each is fired individually so none
    /// can be deleted without a test going red.
    #[test]
    fn require_matches_fires_on_each_component_independently() {
        let salt = [5u8; 32];
        let request = PrfRequest::vault_unlock("cred-vault", salt);

        // Positive control.
        PrfOutput::new(
            RpId::vault(),
            "cred-vault",
            CeremonyPurpose::VaultUnlock,
            Zeroizing::new([1u8; 32]),
        )
        .require_matches(&request)
        .expect("a matching output is accepted");

        // Purpose only.
        let err = PrfOutput::new(
            RpId::vault(),
            "cred-vault",
            CeremonyPurpose::Authorization,
            Zeroizing::new([1u8; 32]),
        )
        .require_matches(&request)
        .expect_err("purpose mismatch");
        assert!(matches!(err, VaultError::PrfProvenance(_)));
        assert!(err.to_string().contains("ceremony was requested"), "{err}");

        // RP ID only.
        let err = PrfOutput::new(
            RpId::authorization(),
            "cred-vault",
            CeremonyPurpose::VaultUnlock,
            Zeroizing::new([1u8; 32]),
        )
        .require_matches(&request)
        .expect_err("rp id mismatch");
        assert!(matches!(err, VaultError::RpIdSeparation(_)));
        assert!(err.to_string().contains("evaluated under RP ID"), "{err}");

        // Credential only.
        let err = PrfOutput::new(
            RpId::vault(),
            "cred-other",
            CeremonyPurpose::VaultUnlock,
            Zeroizing::new([1u8; 32]),
        )
        .require_matches(&request)
        .expect_err("credential mismatch");
        assert!(matches!(err, VaultError::PrfProvenance(_)));
        assert!(err.to_string().contains("scoped to credential"), "{err}");
    }

    #[test]
    fn no_ruk_without_the_second_factor() {
        let salt = generate_prf_salt();
        let auth = FakeAuthenticator::new([7u8; 32]);
        let web = WebOriginDeviceSecretSource::new("https://vault.agent-harbor.com");
        let err = PasskeyPrfBackend::new(&auth, &web, "v", vault_credential("cred-vault"), salt)
            .expect("backend builds")
            .root_unlock_key()
            .expect_err("web-origin second factor must not be released");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "got {err:?}"
        );
    }

    #[test]
    fn unavailable_authenticator_surfaces_backend_unavailable() {
        let salt = generate_prf_salt();
        let auth = FakeAuthenticator {
            key: [7u8; 32],
            available: false,
        };
        let src = trusted_source(0x33);
        let err = PasskeyPrfBackend::new(&auth, &src, "v", vault_credential("c"), salt)
            .expect("backend")
            .root_unlock_key()
            .expect_err("no authenticator");
        assert!(matches!(err, VaultError::BackendUnavailable(_)), "{err:?}");
    }

    #[test]
    fn legacy_derivation_still_refuses_authorization_material() {
        let salt = [3u8; 32];
        let out = PrfOutput::new(
            RpId::authorization(),
            "cred-authz",
            CeremonyPurpose::Authorization,
            Zeroizing::new([0xEE; 32]),
        );
        let err = legacy_single_factor_root_unlock_key(&out, &salt)
            .expect_err("legacy path must still refuse authorization output");
        assert!(matches!(err, VaultError::PrfProvenance(_)), "{err:?}");

        // Positive control: a vault-unlock output still derives (that is what
        // makes migration possible).
        let ok = PrfOutput::new(
            RpId::vault(),
            "cred-vault",
            CeremonyPurpose::VaultUnlock,
            Zeroizing::new([0xEE; 32]),
        );
        legacy_single_factor_root_unlock_key(&ok, &salt).expect("legacy vault output derives");
    }

    #[test]
    fn prf_output_debug_never_prints_the_secret() {
        let out = PrfOutput::new(
            RpId::vault(),
            "cred",
            CeremonyPurpose::VaultUnlock,
            Zeroizing::new([0x5A; 32]),
        );
        let rendered = format!("{out:?}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(
            !rendered.contains("90") || !rendered.contains("5a"),
            "{rendered}"
        );
    }

    #[test]
    fn salts_are_random() {
        assert_ne!(generate_prf_salt(), generate_prf_salt());
    }
}

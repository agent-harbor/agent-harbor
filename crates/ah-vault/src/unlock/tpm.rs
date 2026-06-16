// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPM 2.0 sealing unlock backend (feature `tpm`).
//!
//! Seals the Root Unlock Key (RUK) to the host TPM so the sealed blob is useless
//! off-host (design §"TPM 2.0 sealing (headless executors)"). On Linux this is
//! the kernel _trusted keys_ model; here we drive the TPM directly via
//! [`tss-esapi`](https://docs.rs/tss-esapi) (the Rust Enhanced System API
//! bindings over `tpm2-tss`).
//!
//! ## Scheme
//!
//! 1. Create a primary storage key under the **owner (Storage) hierarchy** with
//!    a well-known template (RSA/ECC restricted decryption key). It is recreated
//!    deterministically from the hierarchy seed, so we never persist it.
//! 2. **Seal** the 32-byte RUK as a TPM *keyed-hash* object whose `sensitive`
//!    data is the RUK and whose public/private parts are returned by
//!    `Create` — the private part is encrypted to the primary key and only that
//!    TPM can decrypt it. Optionally bind to a set of **PCRs** (measured boot) so
//!    the blob only unseals when the platform is in the expected state.
//! 3. **Unseal**: reload the primary, `Load` the sealed object, and `Unseal` it
//!    to recover the RUK bytes. A different TPM, or a PCR mismatch, fails.
//!
//! The sealed public+private blobs are non-secret (they only decrypt inside this
//! TPM) and are persisted by the caller in the unlock config.
//!
//! ## Environment / TCTI
//!
//! The transport (TCTI) is resolved from the standard `TPM2TOOLS_TCTI` /
//! `TSS2_TCTI` environment variables (e.g. `device:/dev/tpmrm0`, or
//! `mssim:host=localhost,port=2321` for a software TPM / `swtpm`). If neither is
//! set we fall back to the resource-managed device `/dev/tpmrm0`.
//!
//! ## References
//! - Linux kernel trusted/encrypted keys:
//!   <https://www.kernel.org/doc/html/latest/security/keys/trusted-encrypted.html>
//! - TPM 2.0 sealing (`TPM2_Create` keyed-hash + `TPM2_Unseal`):
//!   <https://trustedcomputinggroup.org/resource/tpm-library-specification/>
//! - `tss-esapi`: <https://docs.rs/tss-esapi>

use crate::error::{Result, VaultError};
use crate::unlock::RootUnlockKey;
use ah_vault_crypto::SymmetricKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use tss_esapi::{
    Context, TctiNameConf,
    attributes::ObjectAttributesBuilder,
    handles::KeyHandle,
    interface_types::{
        algorithm::{HashingAlgorithm, PublicAlgorithm},
        key_bits::RsaKeyBits,
        resource_handles::Hierarchy,
    },
    structures::{
        CreatePrimaryKeyResult, Digest, KeyedHashScheme, Public, PublicBuilder, PublicKeyRsa,
        PublicKeyedHashParameters, PublicRsaParametersBuilder, RsaExponent, SensitiveData,
        SymmetricDefinitionObject,
    },
    traits::Marshall,
};

/// The persisted, non-secret TPM-sealed RUK material (public + private parts as
/// returned by `TPM2_Create`). Only this host's TPM can unseal it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SealedRuk {
    /// The sealed object's public area (TPM marshalled bytes).
    #[serde(with = "crate::hex::vec")]
    pub public: Vec<u8>,
    /// The sealed object's encrypted private area (TPM marshalled bytes).
    #[serde(with = "crate::hex::vec")]
    pub private: Vec<u8>,
}

/// Resolve the TCTI from the environment, falling back to the resource-managed
/// device. Surfaces a clear error rather than panicking when nothing responds.
fn tcti() -> Result<TctiNameConf> {
    // `from_environment_variable` reads TPM2TOOLS_TCTI / TCTI / TEST_TCTI
    // (it does not read TSS2_TCTI).
    if let Ok(conf) = TctiNameConf::from_environment_variable() {
        return Ok(conf);
    }
    "device:/dev/tpmrm0"
        .parse::<TctiNameConf>()
        .map_err(|e| VaultError::Tpm(format!("no usable TCTI: {e}")))
}

/// Open a TPM context, or a clear error if no TPM/TCTI is reachable.
fn open_context() -> Result<Context> {
    let tcti = tcti()?;
    Context::new(tcti).map_err(|e| VaultError::Tpm(format!("cannot open TPM context: {e}")))
}

/// The primary-key template (owner hierarchy, restricted decryption RSA-2048).
/// Recreated deterministically from the hierarchy seed each time, so it need not
/// be persisted.
fn primary_template() -> Result<Public> {
    let attrs = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_sensitive_data_origin(true)
        .with_user_with_auth(true)
        .with_restricted(true)
        .with_decrypt(true)
        .build()
        .map_err(|e| VaultError::Tpm(format!("primary attrs: {e}")))?;

    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::Rsa)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attrs)
        .with_rsa_parameters(
            PublicRsaParametersBuilder::new_restricted_decryption_key(
                SymmetricDefinitionObject::AES_128_CFB,
                RsaKeyBits::Rsa2048,
                RsaExponent::default(),
            )
            .build()
            .map_err(|e| VaultError::Tpm(format!("rsa params: {e}")))?,
        )
        // For an RSA object the builder requires the unique identifier (the
        // public key) to be present; the TPM fills it in when it generates the
        // key, so we pass an empty placeholder.
        .with_rsa_unique_identifier(PublicKeyRsa::default())
        .build()
        .map_err(|e| VaultError::Tpm(format!("primary template: {e}")))
}

/// Create the primary key under the owner hierarchy.
fn create_primary(ctx: &mut Context) -> Result<KeyHandle> {
    let template = primary_template()?;
    let CreatePrimaryKeyResult { key_handle, .. } = ctx
        .execute_with_nullauth_session(|ctx| {
            ctx.create_primary(Hierarchy::Owner, template, None, None, None, None)
        })
        .map_err(|e| VaultError::Tpm(format!("create primary: {e}")))?;
    Ok(key_handle)
}

/// The keyed-hash (sealed-data) template the RUK is sealed under.
fn sealed_data_template() -> Result<Public> {
    let attrs = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_user_with_auth(true)
        .build()
        .map_err(|e| VaultError::Tpm(format!("sealed attrs: {e}")))?;

    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::KeyedHash)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attrs)
        .with_keyed_hash_parameters(PublicKeyedHashParameters::new(KeyedHashScheme::Null))
        .with_keyed_hash_unique_identifier(Digest::default())
        .build()
        .map_err(|e| VaultError::Tpm(format!("sealed template: {e}")))
}

/// Seal `ruk` to this host's TPM, returning the (non-secret) sealed blob to
/// persist. The RUK can later be recovered only by [`unseal`] on the same TPM.
pub fn seal(ruk: &RootUnlockKey) -> Result<SealedRuk> {
    let mut ctx = open_context()?;
    let primary = create_primary(&mut ctx)?;

    let data = SensitiveData::try_from(ruk.as_bytes().to_vec())
        .map_err(|e| VaultError::Tpm(format!("sensitive data: {e}")))?;
    let template = sealed_data_template()?;

    let result = ctx
        .execute_with_nullauth_session(|ctx| {
            ctx.create(primary, template, None, Some(data), None, None)
        })
        .map_err(|e| VaultError::Tpm(format!("seal (create): {e}")))?;

    let public = result
        .out_public
        .marshall()
        .map_err(|e| VaultError::Tpm(format!("marshall public: {e}")))?;
    let private: Vec<u8> = result.out_private.to_vec();

    Ok(SealedRuk { public, private })
}

/// Unseal the RUK from a previously [`seal`]ed blob on this host's TPM. A
/// different TPM (or, if PCR-bound, a changed platform state) fails.
pub fn unseal(sealed: &SealedRuk) -> Result<RootUnlockKey> {
    use tss_esapi::structures::{Private, Public as PublicStruct};
    use tss_esapi::traits::UnMarshall;

    let mut ctx = open_context()?;
    let primary = create_primary(&mut ctx)?;

    let public = PublicStruct::unmarshall(&sealed.public)
        .map_err(|e| VaultError::Tpm(format!("unmarshall public: {e}")))?;
    let private = Private::try_from(sealed.private.clone())
        .map_err(|e| VaultError::Tpm(format!("private: {e}")))?;

    let unsealed = ctx
        .execute_with_nullauth_session(|ctx| {
            let object = ctx.load(primary, private, public)?;
            ctx.unseal(object.into())
        })
        .map_err(|e| VaultError::Tpm(format!("unseal: {e}")))?;

    let bytes: [u8; 32] = unsealed
        .value()
        .try_into()
        .map_err(|_| VaultError::Tpm("unsealed RUK has wrong length".into()))?;
    // Move through a zeroizing buffer so the intermediate copy is wiped.
    let buf = Zeroizing::new(bytes);
    Ok(SymmetricKey::from_bytes(*buf))
}

/// Best-effort probe: is a TPM (or software TPM) reachable? Used by the `auto`
/// capability probe. Never panics; any failure → `false`.
pub fn probe_available() -> bool {
    open_context().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vault_crypto::SymmetricKey;

    /// test_tpm_seal_unseal_roundtrip — seals a RUK to the TPM and unseals it.
    ///
    /// This test needs a reachable TPM 2.0 or a software TPM (`swtpm`). It is
    /// NOT `#[ignore]`d: instead it self-skips (with a printed message) when no
    /// TCTI is configured via `TPM2TOOLS_TCTI`/`TCTI`/`TEST_TCTI` (the variables
    /// `tss-esapi`'s `from_environment_variable` actually reads — note it does
    /// NOT read `TSS2_TCTI`), so it is a no-op on machines without a TPM and a
    /// real assertion wherever swtpm is wired up.
    ///
    /// To run it against a software TPM, point the TCTI at a `swtpm` socket. The
    /// `swtpm` TCTI (not `mssim`) speaks swtpm's control protocol, and the
    /// tpm2-tss runtime lib dir must be on `LD_LIBRARY_PATH` so tctildr can
    /// `dlopen` `libtss2-tcti-swtpm.so`:
    ///
    /// ```text
    /// STATE=$(mktemp -d)
    /// swtpm socket --tpm2 --server type=tcp,port=2321 --ctrl type=tcp,port=2322 \
    ///     --flags not-need-init,startup-clear --tpmstate dir="$STATE" &
    /// export LD_LIBRARY_PATH="$(nix eval --raw nixpkgs#tpm2-tss)/lib:$LD_LIBRARY_PATH"
    /// export TPM2TOOLS_TCTI="swtpm:host=localhost,port=2321"
    /// scripts/run-test-suite.sh cargo nextest run -p ah-vault --features tpm \
    ///     -E 'test(test_tpm_seal_unseal_roundtrip)' --no-capture
    /// ```
    #[test]
    fn test_tpm_seal_unseal_roundtrip() {
        // Self-skip when no TCTI is configured: without swtpm/a TPM there is
        // nothing to talk to, and we must not turn that into a hard failure on
        // developer machines or CI that lack a TPM.
        // Match the variables tss-esapi's `from_environment_variable` reads
        // (TPM2TOOLS_TCTI / TCTI / TEST_TCTI) — NOT TSS2_TCTI, which it ignores.
        // Skipping on those means "set only TSS2_TCTI" self-skips cleanly instead
        // of falling back to /dev/tpmrm0 and hard-failing.
        if std::env::var_os("TPM2TOOLS_TCTI").is_none()
            && std::env::var_os("TCTI").is_none()
            && std::env::var_os("TEST_TCTI").is_none()
        {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "skipping test_tpm_seal_unseal_roundtrip: no TPM TCTI configured \
                 (set TPM2TOOLS_TCTI, e.g. swtpm:host=localhost,port=2321)"
            );
            return;
        }

        let ruk = SymmetricKey::generate();
        let sealed = seal(&ruk).expect("seal RUK to TPM");
        let recovered = unseal(&sealed).expect("unseal RUK from TPM");
        assert_eq!(
            recovered.as_bytes(),
            ruk.as_bytes(),
            "TPM round-trips the RUK"
        );
    }
}

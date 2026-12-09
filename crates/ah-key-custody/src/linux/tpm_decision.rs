// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The TPM 2.0 backend of the decision service ([`crate::decision`],
//! `specs/Interactive-Login-Requests.md` APR-AREQ13 and APR-AREQ14), through
//! `tss-esapi` and the TPM resource manager.
//!
//! A decision key is an ECC P-256 signing key (ECDSA, SHA-256) created under
//! the owner hierarchy's storage primary, which is recreated from the
//! hierarchy seed each time and never persisted (the template `ah-vault`'s
//! TPM unlock uses). The key is `fixedTPM` and `fixedParent`, so its private
//! area loads on this TPM alone, and `userWithAuth` with a random 32-byte auth
//! value that only the broker's key file holds.
//!
//! The transport is read from `TPM2TOOLS_TCTI` (or `TCTI`, `TEST_TCTI`), as
//! `ah-vault` does, and is otherwise `device:/dev/tpmrm0`.

use std::sync::Mutex;

use tss_esapi::attributes::ObjectAttributesBuilder;
use tss_esapi::constants::tss::{TPM2_RH_NULL, TPM2_ST_HASHCHECK};
use tss_esapi::handles::KeyHandle;
use tss_esapi::interface_types::algorithm::{HashingAlgorithm, PublicAlgorithm};
use tss_esapi::interface_types::ecc::EccCurve;
use tss_esapi::interface_types::key_bits::RsaKeyBits;
use tss_esapi::interface_types::resource_handles::Hierarchy;
use tss_esapi::structures::{
    Auth, CreatePrimaryKeyResult, Digest, EccPoint, EccScheme, HashScheme, HashcheckTicket,
    KeyDerivationFunctionScheme, Private, Public, PublicBuilder, PublicEccParametersBuilder,
    PublicKeyRsa, PublicRsaParametersBuilder, RsaExponent, Signature, SignatureScheme,
    SymmetricDefinitionObject,
};
use tss_esapi::traits::{Marshall as _, UnMarshall as _};
use tss_esapi::tss2_esys::TPMT_TK_HASHCHECK;
use tss_esapi::{Context, TctiNameConf};
use zeroize::Zeroizing;

use crate::decision::{DecisionTpm, StoredDecisionKey};
use crate::protocol::{Refusal, RefusalCode};

/// The TPM a decision service uses: one context, behind a mutex, since the
/// broker may serve connections on more than one thread.
pub struct TpmDecisionKeys {
    context: Mutex<Context>,
}

fn no_tpm(what: &str, error: impl std::fmt::Display) -> Refusal {
    Refusal::new(RefusalCode::NoTpm, format!("{what}: {error}"))
}

impl TpmDecisionKeys {
    /// Open the TPM named by the environment, or `/dev/tpmrm0`. Refused
    /// `no-tpm` when it cannot be opened (no TPM, or no access to it: the
    /// `tss` group of APR-AREQ13).
    pub fn open() -> Result<Self, Refusal> {
        let tcti = match TctiNameConf::from_environment_variable() {
            Ok(conf) => conf,
            Err(_) => "device:/dev/tpmrm0"
                .parse::<TctiNameConf>()
                .map_err(|error| no_tpm("no usable TPM transport", error))?,
        };
        let context = Context::new(tcti).map_err(|error| {
            no_tpm(
                "cannot open the TPM (no TPM, or no access to /dev/tpmrm0 through the tss group)",
                error,
            )
        })?;
        Ok(Self {
            context: Mutex::new(context),
        })
    }
}

/// The storage primary's template: owner hierarchy, restricted decryption,
/// RSA-2048, as `ah-vault`'s TPM unlock.
fn primary_template() -> Result<Public, Refusal> {
    let attributes = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_sensitive_data_origin(true)
        .with_user_with_auth(true)
        .with_restricted(true)
        .with_decrypt(true)
        .build()
        .map_err(|error| no_tpm("primary attributes", error))?;
    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::Rsa)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attributes)
        .with_rsa_parameters(
            PublicRsaParametersBuilder::new_restricted_decryption_key(
                SymmetricDefinitionObject::AES_128_CFB,
                RsaKeyBits::Rsa2048,
                RsaExponent::default(),
            )
            .build()
            .map_err(|error| no_tpm("primary parameters", error))?,
        )
        .with_rsa_unique_identifier(PublicKeyRsa::default())
        .build()
        .map_err(|error| no_tpm("primary template", error))
}

/// A decision key's template: ECC P-256, ECDSA with SHA-256, unrestricted
/// signing, bound to this TPM and parent, used with its auth value.
fn decision_key_template() -> Result<Public, Refusal> {
    let attributes = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_sensitive_data_origin(true)
        .with_user_with_auth(true)
        .with_sign_encrypt(true)
        .build()
        .map_err(|error| no_tpm("key attributes", error))?;
    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::Ecc)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attributes)
        .with_ecc_parameters(
            PublicEccParametersBuilder::new()
                .with_ecc_scheme(EccScheme::EcDsa(HashScheme::new(HashingAlgorithm::Sha256)))
                .with_curve(EccCurve::NistP256)
                .with_is_signing_key(true)
                .with_is_decryption_key(false)
                .with_restricted(false)
                .with_key_derivation_function_scheme(KeyDerivationFunctionScheme::Null)
                .build()
                .map_err(|error| no_tpm("key parameters", error))?,
        )
        .with_ecc_unique_identifier(EccPoint::default())
        .build()
        .map_err(|error| no_tpm("key template", error))
}

fn create_primary(context: &mut Context) -> Result<KeyHandle, Refusal> {
    let template = primary_template()?;
    let CreatePrimaryKeyResult { key_handle, .. } = context
        .execute_with_nullauth_session(|context| {
            context.create_primary(Hierarchy::Owner, template, None, None, None, None)
        })
        .map_err(|error| no_tpm("create the storage primary", error))?;
    Ok(key_handle)
}

/// A big-endian coordinate or scalar, left-padded to 32 bytes.
fn pad32(bytes: &[u8]) -> Result<[u8; 32], Refusal> {
    if bytes.len() > 32 {
        return Err(no_tpm("a P-256 value", "longer than 32 bytes"));
    }
    let mut out = [0u8; 32];
    out[32 - bytes.len()..].copy_from_slice(bytes);
    Ok(out)
}

impl DecisionTpm for TpmDecisionKeys {
    fn create(&self) -> Result<StoredDecisionKey, Refusal> {
        let mut context = self.context.lock().map_err(|_| no_tpm("the TPM", "poisoned"))?;
        let primary = create_primary(&mut context)?;
        let mut auth = Zeroizing::new(vec![0u8; 32]);
        getrandom::fill(auth.as_mut_slice()).map_err(|error| no_tpm("random auth value", error))?;
        let auth_value =
            Auth::try_from(auth.to_vec()).map_err(|error| no_tpm("auth value", error))?;
        let template = decision_key_template()?;
        let created = context.execute_with_nullauth_session(|context| {
            context.create(primary, template, Some(auth_value), None, None, None)
        });
        let _ = context.flush_context(primary.into());
        let created = created.map_err(|error| no_tpm("create the decision key", error))?;
        let Public::Ecc { unique, .. } = &created.out_public else {
            return Err(no_tpm("the created key", "is not an ECC key"));
        };
        let mut public_key = Vec::with_capacity(65);
        public_key.push(0x04);
        public_key.extend_from_slice(&pad32(unique.x().value())?);
        public_key.extend_from_slice(&pad32(unique.y().value())?);
        let tpm_public = created
            .out_public
            .marshall()
            .map_err(|error| no_tpm("marshall the key's public area", error))?;
        Ok(StoredDecisionKey::new(
            public_key,
            tpm_public,
            created.out_private.to_vec(),
            auth.to_vec(),
        ))
    }

    fn sign(&self, key: &StoredDecisionKey, digest: &[u8; 32]) -> Result<[u8; 64], Refusal> {
        let mut context = self.context.lock().map_err(|_| no_tpm("the TPM", "poisoned"))?;
        let public = Public::unmarshall(key.tpm_public())
            .map_err(|error| no_tpm("the key's public area", error))?;
        let private = Private::try_from(key.tpm_private().to_vec())
            .map_err(|error| no_tpm("the key's private area", error))?;
        let primary = create_primary(&mut context)?;
        let loaded =
            context.execute_with_nullauth_session(|context| context.load(primary, private, public));
        let _ = context.flush_context(primary.into());
        let handle = loaded.map_err(|error| no_tpm("load the decision key", error))?;
        let signed = (|| {
            let auth = Auth::try_from(key.auth().to_vec())
                .map_err(|error| no_tpm("the key's auth value", error))?;
            context
                .tr_set_auth(handle.into(), auth)
                .map_err(|error| no_tpm("set the key's auth value", error))?;
            let digest =
                Digest::try_from(digest.to_vec()).map_err(|error| no_tpm("the digest", error))?;
            let validation = HashcheckTicket::try_from(TPMT_TK_HASHCHECK {
                tag: TPM2_ST_HASHCHECK,
                hierarchy: TPM2_RH_NULL,
                digest: Default::default(),
            })
            .map_err(|error| no_tpm("the hash-check ticket", error))?;
            context
                .execute_with_nullauth_session(|context| {
                    context.sign(handle, digest, SignatureScheme::Null, validation)
                })
                .map_err(|error| no_tpm("sign with the decision key", error))
        })();
        let _ = context.flush_context(handle.into());
        let Signature::EcDsa(signature) = signed? else {
            return Err(no_tpm("the signature", "is not ECDSA"));
        };
        let mut out = [0u8; 64];
        out[..32].copy_from_slice(&pad32(signature.signature_r().value())?);
        out[32..].copy_from_slice(&pad32(signature.signature_s().value())?);
        Ok(out)
    }
}

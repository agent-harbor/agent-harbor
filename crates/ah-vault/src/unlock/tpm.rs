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
//! 2. Compute an **authorization policy digest** over a set of **PCRs** in a
//!    trial session (`TPM2_PolicyPCR` + `TPM2_PolicyGetDigest`), and
//! 3. **Seal** the 32-byte RUK as a TPM *keyed-hash* object whose `sensitive`
//!    data is the RUK, whose `authPolicy` is that digest and whose
//!    `userWithAuth` attribute is **CLEAR**, so the policy is the *only* way to
//!    satisfy the object's USER-role authorization. `Create` returns the
//!    public/private parts; the private part is encrypted to the primary key
//!    and only that TPM can decrypt it.
//! 4. **Unseal**: reload the primary, `Load` the sealed object under a null-auth
//!    session (the parent's own auth is the empty owner auth), then `Unseal` it
//!    under a **real policy session** that replays `TPM2_PolicyPCR` over the
//!    recorded selection. A different TPM fails at `Load`; a changed platform
//!    state fails at `Unseal` with `tpm:session(1):a policy check failed`
//!    (`TPM_RC_POLICY_FAIL`, ESAPI `0x99D`) and zero bytes recovered.
//!
//! The sealed public+private blobs are non-secret (they only decrypt inside this
//! TPM) and are persisted by the caller in the unlock config, together with the
//! [`PcrBinding`] they were sealed under — a blob that does not record its own
//! PCR selection cannot be unsealed, because the policy digest is opaque and
//! replaying it needs the selection.
//!
//! ## Environment / TCTI
//!
//! The transport (TCTI) is resolved by [`TctiNameConf::from_environment_variable`],
//! which reads **`TPM2TOOLS_TCTI`**, then `TCTI`, then `TEST_TCTI`. It does
//! **not** read `TSS2_TCTI`. Usable values here are `device:/dev/tpmrm0` and —
//! for a software TPM — `swtpm:host=localhost,port=2321`; `mssim:` speaks the
//! Microsoft reference simulator's protocol rather than `swtpm`'s and is not the
//! scheme this tree's tests use. If none of the three variables is set we fall
//! back to the resource-managed device `/dev/tpmrm0`.
//!
//! ## References
//! - Linux kernel trusted/encrypted keys:
//!   <https://www.kernel.org/doc/html/latest/security/keys/trusted-encrypted.html>
//! - TPM 2.0 sealing (`TPM2_Create` keyed-hash + `TPM2_Unseal`):
//!   <https://trustedcomputinggroup.org/resource/tpm-library-specification/>
//! - `tss-esapi`: <https://docs.rs/tss-esapi>

use crate::error::{Result, VaultError};
use crate::unlock::{PcrBank, PcrBinding, RootUnlockKey};
use ah_vault_crypto::SymmetricKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use tss_esapi::{
    Context, TctiNameConf,
    attributes::ObjectAttributesBuilder,
    constants::SessionType,
    handles::KeyHandle,
    interface_types::{
        algorithm::{HashingAlgorithm, PublicAlgorithm},
        key_bits::RsaKeyBits,
        resource_handles::Hierarchy,
        session_handles::{AuthSession, PolicySession},
    },
    structures::{
        CreatePrimaryKeyResult, Digest, KeyedHashScheme, PcrSelectionList, PcrSelectionListBuilder,
        PcrSlot, Public, PublicBuilder, PublicKeyRsa, PublicKeyedHashParameters,
        PublicRsaParametersBuilder, RsaExponent, SensitiveData, SymmetricDefinition,
        SymmetricDefinitionObject,
    },
    traits::Marshall,
};

/// The persisted, non-secret TPM-sealed RUK material (public + private parts as
/// returned by `TPM2_Create`, plus the PCR set the authorization policy was
/// computed over). Only this host's TPM, in that platform state, can unseal it.
///
/// ### Compatibility with blobs sealed before the PCR binding existed
///
/// `pcrs` is **required**: it deliberately carries no `#[serde(default)]`, so a
/// serialized `SealedRuk` written before this field existed fails to
/// deserialize with serde's `missing field \`pcrs\`` rather than being admitted
/// with an invented selection. That is the intended behaviour. Such a blob was
/// sealed with `userWithAuth` SET and **no** `authPolicy` — it is bound to the
/// TPM and to no platform state at all — so any selection this crate could
/// default to would be a false statement about what the blob is bound to, and
/// replaying a policy against it does not even work (an object with an empty
/// `authPolicy` refuses a policy session). A refusal naming the field is
/// recoverable by re-enrollment; a silent mis-parse of a sealed blob is not.
///
/// The persisted *unlock config* takes the other half of that decision: see
/// [`crate::unlock::WrappedUnlockEntry::tpm_pcr_binding`], which is
/// `#[serde(default)]` so a pre-existing `unlock.json` still parses (and its
/// other enrolled methods keep working) while a TPM unlock attempt is refused
/// with a message that names re-enrollment.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SealedRuk {
    /// The sealed object's public area (TPM marshalled bytes).
    #[serde(with = "crate::hex::vec")]
    pub public: Vec<u8>,
    /// The sealed object's encrypted private area (TPM marshalled bytes).
    #[serde(with = "crate::hex::vec")]
    pub private: Vec<u8>,
    /// The PCR set whose values the object's `authPolicy` digest was computed
    /// over. Replayed verbatim at [`unseal`]; see the type's note above on why
    /// this field has no serde default.
    pub pcrs: PcrBinding,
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

/// The `tss-esapi` hashing algorithm for a PCR bank.
fn hashing_algorithm(bank: PcrBank) -> HashingAlgorithm {
    match bank {
        PcrBank::Sha256 => HashingAlgorithm::Sha256,
        PcrBank::Sha384 => HashingAlgorithm::Sha384,
        PcrBank::Sha512 => HashingAlgorithm::Sha512,
    }
}

/// The `tss-esapi` bit flag for one PCR index.
///
/// Only 0..=23 are accepted: 24 PCRs is what TPM 2.0 platform profiles require
/// and what both real TPMs and `swtpm` implement, so an index above that is a
/// typo rather than a configuration this code can honour. `PcrSlot` can spell
/// `Slot24`..`Slot31`, which is exactly why the refusal is here and not left to
/// the TPM.
fn pcr_slot(index: u8) -> Result<PcrSlot> {
    Ok(match index {
        0 => PcrSlot::Slot0,
        1 => PcrSlot::Slot1,
        2 => PcrSlot::Slot2,
        3 => PcrSlot::Slot3,
        4 => PcrSlot::Slot4,
        5 => PcrSlot::Slot5,
        6 => PcrSlot::Slot6,
        7 => PcrSlot::Slot7,
        8 => PcrSlot::Slot8,
        9 => PcrSlot::Slot9,
        10 => PcrSlot::Slot10,
        11 => PcrSlot::Slot11,
        12 => PcrSlot::Slot12,
        13 => PcrSlot::Slot13,
        14 => PcrSlot::Slot14,
        15 => PcrSlot::Slot15,
        16 => PcrSlot::Slot16,
        17 => PcrSlot::Slot17,
        18 => PcrSlot::Slot18,
        19 => PcrSlot::Slot19,
        20 => PcrSlot::Slot20,
        21 => PcrSlot::Slot21,
        22 => PcrSlot::Slot22,
        23 => PcrSlot::Slot23,
        other => {
            return Err(VaultError::Tpm(format!(
                "PCR index {other} is out of range: TPM 2.0 defines PCRs 0..=23"
            )));
        }
    })
}

/// The `TPML_PCR_SELECTION` for a binding.
///
/// Refuses the empty selection **here**, at the point of use, rather than
/// relying on [`PcrBinding::new`] having been the way the value was built.
/// `PcrBinding`'s fields are `pub` and it derives `Deserialize` with no
/// validating hook, so a struct literal in another crate and a
/// `{"bank":"sha256","pcrs":[]}` blob both produce a binding the constructor
/// would have refused — measured, both of them. An empty `TPML_PCR_SELECTION`
/// yields a deterministic policy digest that *every* platform state reproduces,
/// so letting one through here would seal a blob that unseals anywhere: a
/// binding in name only. The range check needs no duplicate; [`pcr_slot`]
/// refuses an index above 23 for the same reason.
fn pcr_selection_list(binding: &PcrBinding) -> Result<PcrSelectionList> {
    if binding.pcrs.is_empty() {
        return Err(VaultError::Tpm(format!(
            "a PCR binding needs at least one PCR: a policy over the empty selection is \
             reproduced by every platform state, so it binds the blob to nothing (got {})",
            binding.describe()
        )));
    }
    let slots = binding.pcrs.iter().map(|i| pcr_slot(*i)).collect::<Result<Vec<PcrSlot>>>()?;
    PcrSelectionListBuilder::new()
        .with_selection(hashing_algorithm(binding.bank), &slots)
        .build()
        .map_err(|e| VaultError::Tpm(format!("pcr selection ({}): {e}", binding.describe())))
}

/// Start a policy session of `session_type` and return it both as the session
/// the context executes under and as the `PolicySession` the `TPM2_Policy*`
/// commands take.
fn start_policy_session(
    ctx: &mut Context,
    session_type: SessionType,
) -> Result<(AuthSession, PolicySession)> {
    let session = ctx
        .start_auth_session(
            None,
            None,
            None,
            session_type,
            SymmetricDefinition::AES_128_CFB,
            HashingAlgorithm::Sha256,
        )
        .map_err(|e| VaultError::Tpm(format!("start {session_type:?} session: {e}")))?
        .ok_or_else(|| {
            VaultError::Tpm(format!(
                "start {session_type:?} session: the TPM returned no session handle"
            ))
        })?;
    let policy_session = PolicySession::try_from(session).map_err(|e| {
        VaultError::Tpm(format!(
            "a {session_type:?} session is not usable as a policy session: {e}"
        ))
    })?;
    Ok((session, policy_session))
}

/// Compute the authorization-policy digest for `binding` in a **trial** session.
///
/// A trial session computes the digest `TPM2_PolicyPCR` would produce without
/// authorizing anything, which is what makes it safe to run at seal time: the
/// digest is a statement about the PCR values as they are *now*, and the TPM
/// will only reproduce it later from the same values.
fn pcr_policy_digest(ctx: &mut Context, binding: &PcrBinding) -> Result<Digest> {
    let selection = pcr_selection_list(binding)?;
    let (_session, policy_session) = start_policy_session(ctx, SessionType::Trial)?;
    ctx.policy_pcr(policy_session, Digest::default(), selection).map_err(|e| {
        VaultError::Tpm(format!(
            "policy_pcr in trial session ({}): {e}",
            binding.describe()
        ))
    })?;
    ctx.policy_get_digest(policy_session)
        .map_err(|e| VaultError::Tpm(format!("policy_get_digest: {e}")))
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

/// The keyed-hash (sealed-data) template the RUK is sealed under, bound to
/// `auth_policy`.
///
/// `userWithAuth` is **CLEAR**. That is the load-bearing choice: `TPM2_Unseal`
/// needs USER-role authorization, and with `userWithAuth` SET the TPM accepts
/// *either* the object's `authValue` — empty here, so any null-auth/HMAC
/// session satisfies it — *or* the policy. A binding an empty password also
/// satisfies is decorative, which is precisely the state this template was in
/// before: `user_with_auth(true)` and no `auth_policy` at all. With it CLEAR the
/// policy session is the only path, so a PCR mismatch is a refusal rather than a
/// fallback.
fn sealed_data_template(auth_policy: Digest) -> Result<Public> {
    let attrs = ObjectAttributesBuilder::new()
        .with_fixed_tpm(true)
        .with_fixed_parent(true)
        .with_user_with_auth(false)
        .build()
        .map_err(|e| VaultError::Tpm(format!("sealed attrs: {e}")))?;

    PublicBuilder::new()
        .with_public_algorithm(PublicAlgorithm::KeyedHash)
        .with_name_hashing_algorithm(HashingAlgorithm::Sha256)
        .with_object_attributes(attrs)
        .with_auth_policy(auth_policy)
        .with_keyed_hash_parameters(PublicKeyedHashParameters::new(KeyedHashScheme::Null))
        .with_keyed_hash_unique_identifier(Digest::default())
        .build()
        .map_err(|e| VaultError::Tpm(format!("sealed template: {e}")))
}

/// Seal `ruk` to this host's TPM under [`PcrBinding::measured_boot`], returning
/// the (non-secret) sealed blob to persist. The RUK can later be recovered only
/// by [`unseal`] on the same TPM **in the same measured platform state**.
pub fn seal(ruk: &RootUnlockKey) -> Result<SealedRuk> {
    seal_to_pcrs(ruk, &PcrBinding::measured_boot())
}

/// Seal `ruk` to this host's TPM under an explicit PCR selection.
///
/// Exists so a caller with its own platform model — and the seal/unseal
/// integration tests, which drive a resettable PCR on a software TPM — can name
/// the selection instead of inheriting the measured-boot default.
pub fn seal_to_pcrs(ruk: &RootUnlockKey, binding: &PcrBinding) -> Result<SealedRuk> {
    let mut ctx = open_context()?;
    let primary = create_primary(&mut ctx)?;

    let policy = pcr_policy_digest(&mut ctx, binding)?;

    let data = SensitiveData::try_from(ruk.as_bytes().to_vec())
        .map_err(|e| VaultError::Tpm(format!("sensitive data: {e}")))?;
    let template = sealed_data_template(policy)?;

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

    Ok(SealedRuk {
        public,
        private,
        pcrs: binding.clone(),
    })
}

/// Unseal the RUK from a previously [`seal`]ed blob on this host's TPM.
///
/// A different TPM fails at `Load`, and a platform state whose PCRs differ from
/// the ones recorded in `sealed.pcrs` fails at `Unseal`: the object's
/// `userWithAuth` is CLEAR, so its only USER-role authorization is the policy
/// session this function replays, and a mismatch is
/// `tpm:session(1):a policy check failed` with no bytes recovered.
pub fn unseal(sealed: &SealedRuk) -> Result<RootUnlockKey> {
    use tss_esapi::structures::{Private, Public as PublicStruct};
    use tss_esapi::traits::UnMarshall;

    let mut ctx = open_context()?;
    let primary = create_primary(&mut ctx)?;

    let public = PublicStruct::unmarshall(&sealed.public)
        .map_err(|e| VaultError::Tpm(format!("unmarshall public: {e}")))?;
    let private = Private::try_from(sealed.private.clone())
        .map_err(|e| VaultError::Tpm(format!("private: {e}")))?;

    // `Load` is authorized by the PARENT (the owner-hierarchy primary, whose
    // auth is empty), so it goes through a null-auth session. `Unseal` is
    // authorized by the sealed object itself and does not.
    let object = ctx
        .execute_with_nullauth_session(|ctx| ctx.load(primary, private, public))
        .map_err(|e| VaultError::Tpm(format!("load sealed object: {e}")))?;

    let selection = pcr_selection_list(&sealed.pcrs)?;
    let (session, policy_session) = start_policy_session(&mut ctx, SessionType::Policy)?;
    ctx.policy_pcr(policy_session, Digest::default(), selection)
        .map_err(|e| VaultError::Tpm(format!("policy_pcr ({}): {e}", sealed.pcrs.describe())))?;

    let unsealed = ctx
        .execute_with_session(Some(session), |ctx| ctx.unseal(object.into()))
        .map_err(|e| {
            VaultError::Tpm(format!(
                "unseal under the {} policy: {e}",
                sealed.pcrs.describe()
            ))
        })?;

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

    /// test_tpm_seal_unseal_roundtrip — seals a RUK to the TPM under the
    /// measured-boot PCR selection and unseals it at the same platform state.
    ///
    /// This test needs a reachable TPM 2.0 or a software TPM (`swtpm`). It is
    /// NOT `#[ignore]`d: instead it self-skips (with a printed message) when no
    /// TCTI is configured via `TPM2TOOLS_TCTI`/`TCTI`/`TEST_TCTI` (the variables
    /// `tss-esapi`'s `from_environment_variable` actually reads — note it does
    /// NOT read `TSS2_TCTI`), so it is a no-op on machines without a TPM and a
    /// real assertion wherever swtpm is wired up.
    ///
    /// It is the **positive** half only: the PCR mismatch this scheme exists for
    /// is asserted, with its one-variable control and a hard refusal instead of
    /// a skip, by `tests/tpwi_m23_tpm_pcr_binding.rs`.
    ///
    /// To run it against a software TPM, point the TCTI at a `swtpm` socket. The
    /// `swtpm` TCTI (not `mssim`) speaks swtpm's protocol. This comment used to
    /// say the tpm2-tss runtime lib dir also had to be prepended to
    /// `LD_LIBRARY_PATH` so tctildr could `dlopen libtss2-tcti-swtpm.so`; that
    /// was **measured false** on this toolchain (swtpm 0.10.1, tpm2-tools 5.7,
    /// tpm2-tss 4.2.0) — both this test and `tpm2_pcrread` reach the simulator
    /// with `LD_LIBRARY_PATH` untouched — so the step was removed rather than
    /// left in as a cargo-cult prerequisite:
    ///
    /// ```text
    /// STATE=$(mktemp -d)
    /// swtpm socket --tpm2 --server type=tcp,port=2321 --ctrl type=tcp,port=2322 \
    ///     --flags not-need-init,startup-clear --tpmstate dir="$STATE" &
    /// export TPM2TOOLS_TCTI="swtpm:host=localhost,port=2321"
    /// just test-rust-package-focused ah-vault --locked --features tpm \
    ///     -E 'test(test_tpm_seal_unseal_roundtrip)' --no-capture
    /// ```
    ///
    /// `tests/tpwi_m23_tpm_pcr_binding.rs` needs none of that: it starts its own
    /// `swtpm` and refuses rather than skipping.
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
        assert_eq!(
            sealed.pcrs,
            PcrBinding::measured_boot(),
            "`seal` records the selection it bound the blob to"
        );
        let recovered = unseal(&sealed).expect("unseal RUK from TPM");
        assert_eq!(
            recovered.as_bytes(),
            ruk.as_bytes(),
            "TPM round-trips the RUK"
        );
    }

    /// An empty PCR selection is refused at construction, so neither `seal` nor
    /// `unseal` can build the "policy over nothing" list — a digest every
    /// platform state reproduces, which is a binding in name only. No TPM
    /// needed: the refusal is in the constructor.
    #[test]
    fn test_empty_pcr_selection_is_refused() {
        let err = PcrBinding::new(PcrBank::Sha256, &[]).expect_err("an empty selection is refused");
        assert!(
            format!("{err}").contains("at least one PCR"),
            "the refusal says what is missing, got: {err}"
        );
    }
}

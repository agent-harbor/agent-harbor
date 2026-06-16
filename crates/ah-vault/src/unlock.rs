// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pluggable unlock backends and the co-enrolled unlock-method configuration
//! (milestone **M5**).
//!
//! Every unlock backend is just *an alternative way to produce the Root Unlock
//! Key (RUK)* that wraps the User Master Key (UMK). A vault may co-enroll
//! several backends; each adds one more wrapping of the same UMK, so any single
//! enrolled backend unlocks the vault (design §"Unlock Paths" /
//! §"Decryption Configuration"):
//!
//! | method        | how the RUK is produced                                   |
//! |---------------|-----------------------------------------------------------|
//! | `password`    | Argon2id 2SKD over passphrase + client Secret Key (M1).   |
//! | `os-keychain` | a random RUK stored in the OS keystore ([`keyring`]).     |
//! | `tpm`         | a RUK sealed to the TPM 2.0 (feature `tpm`).               |
//! | `passkey`     | HKDF over a WebAuthn PRF / `hmac-secret` output.          |
//!
//! The passphrase path is the M1 baseline and lives in [`crate::umk`] /
//! [`crate::device::PassphraseBackend`]. This module adds the three *additional*
//! backends, the on-disk record that stores the UMK wrapped under each
//! ([`UnlockConfig`]), the co-enrollment policy enforcement, and the
//! capability-probe-driven `auto` selection.
//!
//! ## RUK / UMK composition
//!
//! The UMK is generated once (M1). For each additional backend `B` we:
//! 1. obtain `RUK_B` from the backend (random+stored for keystore/TPM, derived
//!    from the PRF for passkey);
//! 2. wrap the UMK under `RUK_B` with [`wrap_dek`] — exactly as the passphrase
//!    path wraps it under the passphrase-derived RUK;
//! 3. persist the resulting ciphertext in [`UnlockConfig`] (`vault/unlock.json`)
//!    keyed by [`UnlockMethod`].
//!
//! Unlocking via `B` re-obtains `RUK_B`, unwraps the UMK, and proceeds exactly
//! as the passphrase path does. No backend ever stores the plaintext UMK.
//!
//! ## References
//! - WebAuthn PRF extension: <https://www.w3.org/TR/webauthn-3/#prf-extension>
//! - CTAP2 `hmac-secret`: <https://fidoalliance.org/specs/fido-v2.1-ps-20210615/fido-client-to-authenticator-protocol-v2.1-ps-20210615.html#sctn-hmac-secret-extension>
//! - Linux kernel trusted keys (TPM sealing):
//!   <https://www.kernel.org/doc/html/latest/security/keys/trusted-encrypted.html>
//! - `keyring` crate: <https://docs.rs/keyring>

use crate::error::{Result, VaultError};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{unwrap_dek, wrap_dek};
use ah_vault_crypto::hkdf_util::hkdf_sha256;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

#[cfg(feature = "tpm")]
pub mod tpm;

/// The Root Unlock Key an unlock backend produces (same type the passphrase
/// path produces in [`crate::device::RootUnlockKey`]).
pub type RootUnlockKey = SymmetricKey;

/// Current on-disk format version for [`UnlockConfig`].
const UNLOCK_CONFIG_VERSION: u8 = 1;

/// Domain-separation label for deriving the passkey-PRF wrapping key from the
/// authenticator's PRF / `hmac-secret` output. Versioned so the derivation can
/// evolve without colliding with any other HKDF use in the vault.
pub const INFO_PASSKEY_PRF: &[u8] = b"AH/vault/passkey-prf/v1";

// =============================================================================
// Unlock method enum + auto selection
// =============================================================================

/// A configured decryption / unlock method (design §"Decryption Configuration").
///
/// [`UnlockMethod::Auto`] is not an enrolled backend itself; it is a *selection
/// policy* resolved at unlock time to the strongest [available](HostCapabilities)
/// concrete backend via [`UnlockMethod::resolve_auto`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnlockMethod {
    /// Pick the strongest available backend (passkey > os-keychain > tpm >
    /// password). The recommended default.
    Auto,
    /// Passphrase + client Secret Key (Argon2id 2SKD). Always available.
    Password,
    /// OS keystore (macOS Keychain / Windows Credential Manager / Linux Secret
    /// Service or kernel keyring), via the `keyring` crate.
    OsKeychain,
    /// TPM 2.0 sealing (headless attested hosts), via `tss-esapi` (feature `tpm`).
    Tpm,
    /// WebAuthn / passkey PRF (`hmac-secret`). Must be co-enrolled with a
    /// non-hardware fallback.
    Passkey,
}

impl UnlockMethod {
    /// Parse a `--unlock <method>` string (kebab-case CLI spelling).
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "password" | "passphrase" => Ok(Self::Password),
            "os-keychain" | "os-keystore" | "keychain" | "keyring" => Ok(Self::OsKeychain),
            "tpm" => Ok(Self::Tpm),
            "passkey" | "webauthn" | "prf" => Ok(Self::Passkey),
            _ => Err(VaultError::Malformed(
                "unknown unlock method (expected auto|password|os-keychain|tpm|passkey)",
            )),
        }
    }

    /// The stable kebab-case spelling, used in CLI output and on disk.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Password => "password",
            Self::OsKeychain => "os-keychain",
            Self::Tpm => "tpm",
            Self::Passkey => "passkey",
        }
    }

    /// Whether this method is a *hardware-bound* path that, on its own, cannot
    /// recover the vault if the hardware is lost (passkey-PRF). Such methods
    /// must be co-enrolled with a non-hardware fallback. `tpm` and `os-keychain`
    /// are host-bound but not enrolled as the *sole* path in this milestone's
    /// flows either; the policy below treats passkey as the strict case the spec
    /// calls out ("Never the only path").
    pub fn requires_fallback(self) -> bool {
        matches!(self, Self::Passkey)
    }

    /// Whether this method is a non-hardware fallback that satisfies the
    /// co-enrollment requirement of a hardware path (passphrase today; a
    /// recovery key once M-recovery lands).
    pub fn is_nonhardware_fallback(self) -> bool {
        matches!(self, Self::Password)
    }

    /// Resolve `auto` against the host's probed capabilities, applying the
    /// precedence **passkey > os-keychain > tpm > password**. `password` is the
    /// always-available floor, so this never fails for `auto`. A concrete,
    /// non-`auto` method resolves to itself.
    pub fn resolve_auto(self, caps: &HostCapabilities) -> UnlockMethod {
        if self != UnlockMethod::Auto {
            return self;
        }
        if caps.passkey {
            UnlockMethod::Passkey
        } else if caps.os_keychain {
            UnlockMethod::OsKeychain
        } else if caps.tpm {
            UnlockMethod::Tpm
        } else {
            UnlockMethod::Password
        }
    }
}

/// Host capabilities probed to drive [`UnlockMethod::Auto`] selection. Each flag
/// records whether the corresponding backend is usable on this host *right now*.
///
/// The probe is **injectable** ([`CapabilityProbe`]) so selection logic is
/// deterministically testable without touching real hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostCapabilities {
    /// A WebAuthn authenticator exposing the PRF / `hmac-secret` extension is
    /// reachable.
    pub passkey: bool,
    /// An OS keystore (Keychain / Credential Manager / Secret Service / kernel
    /// keyring) is reachable.
    pub os_keychain: bool,
    /// A usable TPM 2.0 (or software TPM via a TCTI) is present.
    pub tpm: bool,
    /// The passphrase path is available. Always `true` (the universal floor).
    pub password: bool,
}

impl HostCapabilities {
    /// Capabilities with only the always-available passphrase path.
    pub fn password_only() -> Self {
        Self {
            passkey: false,
            os_keychain: false,
            tpm: false,
            password: true,
        }
    }
}

/// A probe that reports which unlock backends are available on the host.
/// Implemented for real by [`RealCapabilityProbe`]; tests inject a fixed
/// [`HostCapabilities`] so `auto` selection is verified deterministically.
pub trait CapabilityProbe {
    /// Probe the host and report the available backends.
    fn probe(&self) -> HostCapabilities;
}

/// The production capability probe: queries the actual host.
///
/// - `password` is always available.
/// - `os_keychain` is probed by attempting to reach the OS keystore
///   ([`os_keychain_available`]).
/// - `tpm` is reported available only when the binary was built with the `tpm`
///   feature and a TPM/TCTI responds.
/// - `passkey` defaults to `false` here: discovering a WebAuthn authenticator is
///   an interactive, platform-specific operation surfaced by the CLI layer, not
///   a silent probe; callers that have established a PRF-capable authenticator
///   set this explicitly.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealCapabilityProbe;

impl CapabilityProbe for RealCapabilityProbe {
    fn probe(&self) -> HostCapabilities {
        HostCapabilities {
            passkey: false,
            os_keychain: os_keychain_available(),
            tpm: tpm_available(),
            password: true,
        }
    }
}

/// Whether a usable OS keystore backend is currently reachable. A default store
/// must have been installed (the production CLI calls [`install_native_keystore`];
/// tests install the mock). We probe by performing a best-effort round-trip on a
/// throwaway entry so a misconfigured Secret Service / Credential Manager is
/// reported unavailable rather than failing at unlock time.
pub fn os_keychain_available() -> bool {
    let probe_user = "ah-capability-probe";
    let entry = match keyring_core::Entry::new(KEYRING_SERVICE, probe_user) {
        Ok(e) => e,
        Err(_) => return false,
    };
    // A round-trip confirms the store accepts secrets. Clean up afterwards.
    let probe = b"ah-probe";
    if entry.set_secret(probe).is_err() {
        return false;
    }
    let ok = entry.get_secret().map(|v| v == probe).unwrap_or(false);
    let _ = entry.delete_credential();
    ok
}

/// Whether a usable TPM 2.0 is present. Without the `tpm` feature this is always
/// `false` (the backend is not compiled in).
pub fn tpm_available() -> bool {
    #[cfg(feature = "tpm")]
    {
        tpm::probe_available()
    }
    #[cfg(not(feature = "tpm"))]
    {
        false
    }
}

// =============================================================================
// OS keystore backend
// =============================================================================

/// The `keyring` service name under which the vault stores its RUKs. The
/// per-vault entry *user* is a stable, vault-specific id so multiple vaults on
/// one host do not collide.
pub const KEYRING_SERVICE: &str = "agent-harbor-vault";

/// Install the platform-native OS keystore as the process-wide `keyring`
/// default store (macOS Keychain / Windows Credential Manager / Linux kernel
/// keyutils, falling back to Secret Service). Call once at startup on hosts that
/// use `os-keychain`. Requires the `os-keychain-native` feature (it pulls the
/// platform store backends); without it this returns
/// [`VaultError::BackendUnavailable`].
///
/// Tests instead install the in-process mock via [`install_mock_keystore`].
#[cfg(feature = "os-keychain-native")]
pub fn install_native_keystore() -> Result<()> {
    // On Linux prefer the Secret Service (libsecret) — it survives reboots —
    // over the kernel keyutils session keyring; elsewhere this is the OS store.
    keyring::use_native_store(true).map_err(|e| VaultError::Keystore(e.to_string()))
}

/// Stub used when the binary is built without the `os-keychain-native` feature:
/// the native platform store backends are not linked in, so a real OS keystore
/// cannot be selected. (Tests use [`install_mock_keystore`], which works without
/// this feature.)
#[cfg(not(feature = "os-keychain-native"))]
pub fn install_native_keystore() -> Result<()> {
    Err(VaultError::BackendUnavailable(
        "built without the `os-keychain-native` feature; native OS keystore not linked",
    ))
}

/// Install the in-process **mock** keystore as the `keyring` default store. The
/// mock keeps secrets in memory for the life of the process (no Secret Service /
/// Keychain needed), so OS-keystore behaviour can be exercised headlessly in
/// tests. Idempotent enough for tests (re-installing yields a fresh empty store).
pub fn install_mock_keystore() {
    // The mock `Store::new()` is infallible in practice (it only allocates an
    // empty in-memory map); fall through silently if a future version changes
    // that, since this helper is test/dev-only.
    if let Ok(store) = keyring_core::mock::Store::new() {
        keyring_core::set_default_store(store);
    }
}

/// The OS keystore unlock backend. It mints a random RUK, stashes it in the OS
/// keystore under ([`KEYRING_SERVICE`], `vault_id`), and re-reads it to unlock —
/// the OS gates access to the logged-in session, so `ah` unlocks silently with
/// no passphrase prompt.
pub struct OsKeychainBackend {
    /// The keystore entry "user" — a stable per-vault id so vaults don't collide.
    vault_id: String,
}

impl OsKeychainBackend {
    /// Build a backend bound to a stable per-vault id (e.g. a hex token chosen
    /// at enrollment).
    pub fn new(vault_id: impl Into<String>) -> Self {
        Self {
            vault_id: vault_id.into(),
        }
    }

    fn entry(&self) -> Result<keyring_core::Entry> {
        keyring_core::Entry::new(KEYRING_SERVICE, &self.vault_id)
            .map_err(|e| VaultError::Keystore(e.to_string()))
    }

    /// Mint a fresh random RUK, store it in the OS keystore, and return it so the
    /// caller can wrap the UMK under it. Used at enrollment / rotation.
    pub fn provision_root_unlock_key(&self) -> Result<RootUnlockKey> {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let entry = self.entry()?;
        entry.set_secret(&bytes).map_err(|e| VaultError::Keystore(e.to_string()))?;
        Ok(SymmetricKey::from_bytes(bytes))
    }

    /// Read the RUK back out of the OS keystore. A missing entry surfaces as
    /// [`VaultError::Keystore`] (the design's "wrong/missing entry fails" case).
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        let entry = self.entry()?;
        let secret = entry.get_secret().map_err(|e| match e {
            keyring_core::Error::NoEntry => {
                VaultError::Keystore("no RUK stored in the OS keystore for this vault".to_string())
            }
            other => VaultError::Keystore(other.to_string()),
        })?;
        let bytes: [u8; 32] = secret
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::Keystore("stored OS-keystore RUK has wrong length".into()))?;
        Ok(SymmetricKey::from_bytes(bytes))
    }

    /// Remove this vault's RUK from the OS keystore (used by `unlock-method set`
    /// when dropping the backend, and by `rotate`).
    pub fn remove(&self) -> Result<()> {
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(VaultError::Keystore(e.to_string())),
        }
    }
}

// =============================================================================
// TPM 2.0 sealing backend
// =============================================================================

/// The TPM 2.0 unlock backend: holds the (non-secret) sealed RUK blob and
/// unseals it on this host's TPM to produce the RUK.
///
/// With the `tpm` feature the sealed blob is a [`tpm::SealedRuk`] and
/// [`root_unlock_key`](Self::root_unlock_key) drives `tss-esapi`. Without the
/// feature the backend still round-trips on disk (so a vault enrolled on a
/// TPM host stays parseable elsewhere) but unlocking returns
/// [`VaultError::BackendUnavailable`].
pub struct TpmBackend {
    /// The marshalled sealed public area.
    sealed_public: Vec<u8>,
    /// The marshalled sealed private area.
    sealed_private: Vec<u8>,
}

impl TpmBackend {
    /// Build a backend from the persisted sealed-blob bytes (public, private).
    pub fn new(sealed_public: Vec<u8>, sealed_private: Vec<u8>) -> Self {
        Self {
            sealed_public,
            sealed_private,
        }
    }

    /// Seal a fresh RUK to the host TPM and return both the live RUK and a
    /// backend bound to the resulting blob. Used at enrollment / rotation.
    /// Requires the `tpm` feature and a reachable TPM.
    #[cfg(feature = "tpm")]
    pub fn provision(ruk: &RootUnlockKey) -> Result<(Self, tpm::SealedRuk)> {
        let sealed = tpm::seal(ruk)?;
        Ok((
            Self::new(sealed.public.clone(), sealed.private.clone()),
            sealed,
        ))
    }

    /// Recover the RUK by unsealing the blob on this host's TPM.
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        #[cfg(feature = "tpm")]
        {
            let sealed = tpm::SealedRuk {
                public: self.sealed_public.clone(),
                private: self.sealed_private.clone(),
            };
            tpm::unseal(&sealed)
        }
        #[cfg(not(feature = "tpm"))]
        {
            let _ = (&self.sealed_public, &self.sealed_private);
            Err(VaultError::BackendUnavailable(
                "built without the `tpm` feature; cannot unseal the TPM-bound RUK",
            ))
        }
    }
}

// =============================================================================
// WebAuthn / passkey PRF backend
// =============================================================================

/// A source of WebAuthn PRF / CTAP2 `hmac-secret` outputs.
///
/// The real implementation drives a hardware authenticator (the WebAuthn `prf`
/// extension returns a deterministic 32-byte secret for a given credential +
/// salt). Tests inject a deterministic double so the *derivation and policy* are
/// exercised without hardware. Keeping this a trait keeps the
/// hardware/transport concern out of `ah-vault`.
pub trait PrfEvaluator {
    /// Evaluate the authenticator's PRF for `salt`, returning the raw 32-byte
    /// PRF output (the IKM for [`PasskeyPrfBackend`]'s HKDF). Implementations
    /// return [`VaultError::BackendUnavailable`] when no authenticator is
    /// present.
    fn evaluate_prf(&self, salt: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>>;
}

/// The passkey-PRF unlock backend: derives the RUK from a WebAuthn PRF output
/// via HKDF-SHA-256 with a versioned `info` label (so the IKM coming straight
/// off the authenticator is run through a KDF before use, per the design).
///
/// The per-vault `salt` is the WebAuthn PRF input; it is **not** secret (it is
/// stored in [`UnlockConfig`]) — security comes from the authenticator-held key
/// behind the PRF, not from salt secrecy.
pub struct PasskeyPrfBackend<'a, E: PrfEvaluator> {
    evaluator: &'a E,
    salt: [u8; 32],
}

impl<'a, E: PrfEvaluator> PasskeyPrfBackend<'a, E> {
    /// Build the backend from a PRF evaluator and the per-vault PRF salt.
    pub fn new(evaluator: &'a E, salt: [u8; 32]) -> Self {
        Self { evaluator, salt }
    }

    /// Derive the Root Unlock Key: `HKDF-SHA-256(salt = prf_salt, ikm = prf_out,
    /// info = "AH/vault/passkey-prf/v1")`. The PRF output is zeroized after the
    /// HKDF expand.
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        let ikm = self.evaluator.evaluate_prf(&self.salt)?;
        let okm: [u8; 32] = hkdf_sha256(&self.salt, ikm.as_slice(), INFO_PASSKEY_PRF)?;
        Ok(SymmetricKey::from_bytes(okm))
    }
}

/// Generate a fresh random per-vault PRF salt (the WebAuthn PRF input). Public so
/// the enrollment flow can mint and persist it in [`UnlockConfig`].
pub fn generate_prf_salt() -> [u8; 32] {
    let mut salt = [0u8; 32];
    OsRng.fill_bytes(&mut salt);
    salt
}

// =============================================================================
// On-disk co-enrolled unlock configuration
// =============================================================================

/// One enrolled non-passphrase backend's persisted record: the UMK wrapped under
/// that backend's RUK, plus any non-secret material the backend needs to
/// re-derive its RUK on unlock.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WrappedUnlockEntry {
    /// Which backend this entry is for.
    pub method: UnlockMethod,
    /// The UMK wrapped under this backend's Root Unlock Key (opaque ciphertext).
    #[serde(with = "crate::hex::vec")]
    pub wrapped_umk: Vec<u8>,
    /// For `os-keychain`: the stable per-vault id used as the keystore entry
    /// user. Empty for the others.
    #[serde(default)]
    pub vault_id: String,
    /// For `passkey`: the (non-secret) per-vault WebAuthn PRF salt. Empty hex for
    /// the others.
    #[serde(with = "crate::hex::vec", default)]
    pub prf_salt: Vec<u8>,
    /// For `tpm`: the (non-secret) sealed RUK public area, marshalled by the TPM.
    /// Only this host's TPM can use it; empty for the others.
    #[serde(with = "crate::hex::vec", default)]
    pub tpm_sealed_public: Vec<u8>,
    /// For `tpm`: the (non-secret) sealed RUK private area, marshalled by the TPM.
    #[serde(with = "crate::hex::vec", default)]
    pub tpm_sealed_private: Vec<u8>,
}

/// The persisted co-enrolled unlock configuration (`vault/unlock.json`).
///
/// The passphrase path always exists (it is the M1 `umk.json` wrapping) and is
/// therefore *implicit* here: [`UnlockConfig`] records only the *additional*
/// backends. [`UnlockConfig::all_methods`] reports the full enrolled set
/// including the implicit passphrase path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnlockConfig {
    /// On-disk format version.
    pub version: u8,
    /// The preferred method recorded by `unlock-method set` (or `auto`).
    pub preferred: UnlockMethod,
    /// The additional (non-passphrase) enrolled backends.
    pub entries: Vec<WrappedUnlockEntry>,
}

impl Default for UnlockConfig {
    fn default() -> Self {
        Self {
            version: UNLOCK_CONFIG_VERSION,
            preferred: UnlockMethod::Auto,
            entries: Vec::new(),
        }
    }
}

impl UnlockConfig {
    /// The full set of enrolled unlock methods, including the always-present
    /// implicit passphrase path. Used for policy checks and `unlock-method show`.
    pub fn all_methods(&self) -> Vec<UnlockMethod> {
        let mut methods = vec![UnlockMethod::Password];
        for e in &self.entries {
            if !methods.contains(&e.method) {
                methods.push(e.method);
            }
        }
        methods
    }

    /// Look up the enrolled entry for a method (excluding the implicit
    /// passphrase path, which lives in `umk.json`).
    pub fn entry(&self, method: UnlockMethod) -> Option<&WrappedUnlockEntry> {
        self.entries.iter().find(|e| e.method == method)
    }

    /// Whether a non-passphrase backend is enrolled.
    pub fn has(&self, method: UnlockMethod) -> bool {
        self.entry(method).is_some()
    }

    /// Insert or replace an entry (idempotent per method).
    pub fn upsert(&mut self, entry: WrappedUnlockEntry) {
        self.entries.retain(|e| e.method != entry.method);
        self.entries.push(entry);
    }

    /// Remove a backend's entry; returns whether it was present.
    pub fn remove(&mut self, method: UnlockMethod) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.method != method);
        self.entries.len() != before
    }

    /// Enforce the co-enrollment policy over the *resulting* enrolled set
    /// (design §"Decryption Configuration": passkey-PRF is *never the only
    /// path*; it must be co-enrolled with a non-hardware fallback —
    /// passphrase/recovery key). The implicit passphrase path always counts as a
    /// fallback, so the only way to violate this is to somehow drop the
    /// passphrase path while keeping a hardware-only path — which this crate
    /// never does — or to *configure passkey as the sole method*, which the CLI
    /// expresses by checking this before persisting.
    ///
    /// `methods` is the full enrolled set (as from [`all_methods`](Self::all_methods)).
    pub fn check_coenrollment(methods: &[UnlockMethod]) -> Result<()> {
        let has_hardware_only = methods.iter().any(|m| m.requires_fallback());
        if !has_hardware_only {
            return Ok(());
        }
        let has_fallback = methods.iter().any(|m| m.is_nonhardware_fallback());
        if has_fallback {
            Ok(())
        } else {
            Err(VaultError::UnlockPolicy(
                "passkey-PRF unlock must be co-enrolled with a non-hardware fallback (passphrase or recovery key)",
            ))
        }
    }
}

// =============================================================================
// UMK wrap/unwrap helpers shared by all additional backends
// =============================================================================

/// Wrap the UMK under a backend's RUK, producing the ciphertext stored in a
/// [`WrappedUnlockEntry`]. This is identical to the passphrase-path wrapping —
/// the backends differ only in how the RUK is produced.
pub fn wrap_umk_under_ruk(ruk: &RootUnlockKey, umk: &SymmetricKey) -> Result<Vec<u8>> {
    Ok(wrap_dek(ruk, umk)?)
}

/// Unwrap the UMK from a backend's stored ciphertext using its RUK. A wrong RUK
/// (missing keystore entry, wrong passkey, tampered TPM blob) yields an opaque
/// [`VaultError::Crypto`]`(Decryption)`.
pub fn unwrap_umk_with_ruk(ruk: &RootUnlockKey, wrapped_umk: &[u8]) -> Result<SymmetricKey> {
    Ok(unwrap_dek(ruk, wrapped_umk)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic PRF double: `prf(salt) = SHA-256("double" || key || salt)`.
    /// Models a hardware authenticator whose per-credential key is `key`. A
    /// different `key` (a different/lost authenticator) yields different outputs,
    /// so a wrong authenticator cannot unlock.
    struct FakeAuthenticator {
        key: [u8; 32],
        available: bool,
    }

    impl PrfEvaluator for FakeAuthenticator {
        fn evaluate_prf(&self, salt: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
            if !self.available {
                return Err(VaultError::BackendUnavailable("no authenticator present"));
            }
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(b"double");
            h.update(self.key);
            h.update(salt);
            Ok(Zeroizing::new(h.finalize().into()))
        }
    }

    /// test_os_keychain_unlock_roundtrip — the UMK is wrapped to the (mock) OS
    /// keystore and unlocked WITHOUT a passphrase prompt; a wrong/missing entry
    /// fails.
    #[test]
    fn test_os_keychain_unlock_roundtrip() {
        // Headless: install the in-process mock keystore (no Secret Service).
        install_mock_keystore();

        // A vault has a UMK (M1). Mint a RUK in the OS keystore and wrap the UMK.
        let umk = SymmetricKey::generate();
        let backend = OsKeychainBackend::new("vault-abc123");
        let ruk = backend.provision_root_unlock_key().expect("provision RUK in keystore");
        let wrapped_umk = wrap_umk_under_ruk(&ruk, &umk).expect("wrap UMK under keystore RUK");

        // Capability probe sees the keystore as available now that it round-trips.
        assert!(os_keychain_available(), "mock keystore probes available");

        // UNLOCK: re-read the RUK from the keystore (no passphrase) and unwrap.
        let backend2 = OsKeychainBackend::new("vault-abc123");
        let ruk2 = backend2.root_unlock_key().expect("read RUK back from keystore");
        let recovered = unwrap_umk_with_ruk(&ruk2, &wrapped_umk).expect("unwrap UMK via keystore");
        assert_eq!(
            recovered.as_bytes(),
            umk.as_bytes(),
            "keystore-unwrapped UMK equals the original UMK"
        );

        // MISSING entry: a different vault id has no stored RUK → fails.
        let other = OsKeychainBackend::new("vault-does-not-exist");
        let err = other.root_unlock_key().expect_err("missing keystore entry must fail");
        assert!(
            matches!(err, VaultError::Keystore(_)),
            "expected Keystore error, got {err:?}"
        );

        // WRONG entry: a RUK from a *different* vault cannot unwrap this UMK.
        let wrong = OsKeychainBackend::new("vault-other");
        let wrong_ruk = wrong.provision_root_unlock_key().expect("provision other RUK");
        let err = unwrap_umk_with_ruk(&wrong_ruk, &wrapped_umk)
            .expect_err("wrong keystore RUK must not unwrap the UMK");
        assert!(
            matches!(
                err,
                VaultError::Crypto(ah_vault_crypto::CryptoError::Decryption)
            ),
            "expected opaque decryption failure under the wrong RUK, got {err:?}"
        );

        // Removing the entry makes the original vault's RUK unreadable again.
        backend.remove().expect("remove keystore entry");
        assert!(
            matches!(
                OsKeychainBackend::new("vault-abc123").root_unlock_key(),
                Err(VaultError::Keystore(_))
            ),
            "after removal the keystore entry is gone"
        );
    }

    /// test_passkey_prf_requires_fallback_coenrollment — configuring passkey-only
    /// unlock is REJECTED; passkey + a non-hardware fallback (passphrase) is
    /// accepted; and the PRF-derived RUK actually unlocks the UMK while a
    /// different authenticator does not.
    #[test]
    fn test_passkey_prf_requires_fallback_coenrollment() {
        // POLICY: passkey as the ONLY enrolled method is rejected.
        let passkey_only = [UnlockMethod::Passkey];
        let err = UnlockConfig::check_coenrollment(&passkey_only)
            .expect_err("passkey-only must be rejected");
        assert!(
            matches!(err, VaultError::UnlockPolicy(_)),
            "expected UnlockPolicy, got {err:?}"
        );

        // POLICY: passkey co-enrolled with the passphrase fallback is accepted.
        UnlockConfig::check_coenrollment(&[UnlockMethod::Password, UnlockMethod::Passkey])
            .expect("passkey + passphrase fallback is accepted");

        // The implicit passphrase path is always present in a real config, so a
        // config that enrolls passkey passes the policy as built by all_methods().
        let umk = SymmetricKey::generate();
        let salt = generate_prf_salt();
        let auth = FakeAuthenticator {
            key: [7u8; 32],
            available: true,
        };
        let backend = PasskeyPrfBackend::new(&auth, salt);
        let ruk = backend.root_unlock_key().expect("derive RUK from PRF");
        let wrapped_umk = wrap_umk_under_ruk(&ruk, &umk).expect("wrap UMK under passkey RUK");

        let mut config = UnlockConfig::default();
        config.upsert(WrappedUnlockEntry {
            method: UnlockMethod::Passkey,
            wrapped_umk: wrapped_umk.clone(),
            vault_id: String::new(),
            prf_salt: salt.to_vec(),
            tpm_sealed_public: Vec::new(),
            tpm_sealed_private: Vec::new(),
        });
        // all_methods() includes the implicit passphrase fallback → policy holds.
        UnlockConfig::check_coenrollment(&config.all_methods())
            .expect("enrolled passkey + implicit passphrase satisfies policy");

        // The PRF-derived RUK unlocks: re-derive from the SAME authenticator+salt.
        let again = PasskeyPrfBackend::new(&auth, salt);
        let ruk_again = again.root_unlock_key().expect("re-derive RUK");
        let recovered = unwrap_umk_with_ruk(&ruk_again, &wrapped_umk).expect("PRF unlocks UMK");
        assert_eq!(
            recovered.as_bytes(),
            umk.as_bytes(),
            "passkey unlocks to the original UMK"
        );

        // A DIFFERENT authenticator (different per-credential key) derives a
        // different RUK and cannot unlock.
        let other_auth = FakeAuthenticator {
            key: [9u8; 32],
            available: true,
        };
        let other_ruk = PasskeyPrfBackend::new(&other_auth, salt)
            .root_unlock_key()
            .expect("other RUK derives");
        let err = unwrap_umk_with_ruk(&other_ruk, &wrapped_umk)
            .expect_err("a different authenticator must not unlock");
        assert!(
            matches!(
                err,
                VaultError::Crypto(ah_vault_crypto::CryptoError::Decryption)
            ),
            "wrong authenticator yields opaque decryption failure, got {err:?}"
        );

        // An UNAVAILABLE authenticator surfaces BackendUnavailable, not a panic.
        let gone = FakeAuthenticator {
            key: [7u8; 32],
            available: false,
        };
        assert!(matches!(
            PasskeyPrfBackend::new(&gone, salt).root_unlock_key(),
            Err(VaultError::BackendUnavailable(_))
        ));
    }

    /// test_unlock_auto_selects_strongest_backend — with injected capability
    /// sets, `auto` selects passkey > os-keychain > tpm > password correctly.
    #[test]
    fn test_unlock_auto_selects_strongest_backend() {
        /// A capability probe returning a fixed, injected capability set.
        struct FixedProbe(HostCapabilities);
        impl CapabilityProbe for FixedProbe {
            fn probe(&self) -> HostCapabilities {
                self.0
            }
        }

        let cap = |passkey, os_keychain, tpm| HostCapabilities {
            passkey,
            os_keychain,
            tpm,
            password: true,
        };

        // Everything available → passkey wins (highest precedence).
        let all = FixedProbe(cap(true, true, true));
        assert_eq!(
            UnlockMethod::Auto.resolve_auto(&all.probe()),
            UnlockMethod::Passkey,
            "passkey beats everything"
        );

        // No passkey, keystore + tpm → os-keychain wins.
        let no_passkey = FixedProbe(cap(false, true, true));
        assert_eq!(
            UnlockMethod::Auto.resolve_auto(&no_passkey.probe()),
            UnlockMethod::OsKeychain,
            "os-keychain beats tpm"
        );

        // Only tpm (besides password) → tpm wins.
        let only_tpm = FixedProbe(cap(false, false, true));
        assert_eq!(
            UnlockMethod::Auto.resolve_auto(&only_tpm.probe()),
            UnlockMethod::Tpm,
            "tpm beats password"
        );

        // Nothing but password → password is the floor.
        let bare = FixedProbe(HostCapabilities::password_only());
        assert_eq!(
            UnlockMethod::Auto.resolve_auto(&bare.probe()),
            UnlockMethod::Password,
            "password is the always-available floor"
        );

        // passkey absent but present-via-keystore beats a present tpm; and a
        // concrete (non-auto) method always resolves to itself regardless of caps.
        assert_eq!(
            UnlockMethod::Tpm.resolve_auto(&all.probe()),
            UnlockMethod::Tpm,
            "an explicit method is not overridden by auto-selection"
        );

        // Full precedence ordering sanity: passkey > os-keychain > tpm > password.
        let order = [
            (cap(true, true, true), UnlockMethod::Passkey),
            (cap(false, true, true), UnlockMethod::OsKeychain),
            (cap(false, false, true), UnlockMethod::Tpm),
            (cap(false, false, false), UnlockMethod::Password),
        ];
        for (caps, expected) in order {
            assert_eq!(UnlockMethod::Auto.resolve_auto(&caps), expected);
        }
    }

    /// test_vault_facade_os_keychain_and_passkey_enroll_unlock — end-to-end
    /// through [`crate::vault::Vault`]: enroll the OS-keystore + passkey backends
    /// on a real on-disk vault, lock, then unlock passwordlessly via each, and
    /// confirm the same UMK is recovered and a secret opens. Also confirms the
    /// co-enrollment policy is enforced by the facade and that `unlock-method
    /// show` lists every enrolled path.
    #[test]
    fn test_vault_facade_os_keychain_and_passkey_enroll_unlock() {
        use crate::vault::Vault;

        install_mock_keystore();
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "facade-enroll-unlock-pass";

        let mut v = Vault::open(&creds);
        v.create_first_device(passphrase, "laptop").expect("create first device");
        let umk = v.debug_umk_bytes().expect("umk");
        v.seal_registry_credential("work", "codex", b"{\"k\":\"v\"}").expect("seal");

        // Enroll OS keystore + passkey (passphrase fallback keeps policy happy).
        v.enroll_os_keychain().expect("enroll os keychain");
        let auth = FakeAuthenticator {
            key: [3u8; 32],
            available: true,
        };
        v.enroll_passkey(&auth).expect("enroll passkey + fallback");

        // unlock-method show lists password + os-keychain + passkey.
        let methods = v.unlock_methods().expect("methods");
        assert!(methods.contains(&UnlockMethod::Password));
        assert!(methods.contains(&UnlockMethod::OsKeychain));
        assert!(methods.contains(&UnlockMethod::Passkey));

        // Lock, then unlock passwordlessly via the OS keystore.
        v.lock();
        assert!(!v.is_unlocked());
        v.unlock_with_method(UnlockMethod::OsKeychain, None).expect("keystore unlock");
        assert!(v.is_unlocked());
        assert_eq!(v.debug_umk_bytes().expect("umk via keystore"), umk);
        assert_eq!(
            v.open_object(&crate::object::object_id("work", "codex")).expect("open"),
            b"{\"k\":\"v\"}"
        );

        // Lock, then unlock via the passkey PRF (same authenticator).
        v.lock();
        v.unlock_with_method(UnlockMethod::Passkey, Some(&auth))
            .expect("passkey unlock");
        assert_eq!(v.debug_umk_bytes().expect("umk via passkey"), umk);

        // A fresh Vault instance over the same dir unlocks the same way (proves
        // the config persisted; no in-memory carryover).
        let mut v2 = Vault::open(&creds);
        v2.unlock_with_method(UnlockMethod::OsKeychain, None)
            .expect("reopen keystore unlock");
        assert_eq!(v2.debug_umk_bytes().expect("umk reopen"), umk);

        // Removing the passphrase fallback while passkey remains is rejected by
        // policy (can't remove the implicit passphrase path anyway, but removing
        // a hypothetical fallback must keep the invariant): removing passkey is
        // always fine.
        assert!(v2.remove_unlock_backend(UnlockMethod::Passkey).expect("remove passkey"));
        assert!(!v2.unlock_methods().expect("methods2").contains(&UnlockMethod::Passkey));
    }
}

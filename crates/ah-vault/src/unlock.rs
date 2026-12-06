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
//! | `passkey`     | HKDF over a WebAuthn PRF output **‖ `local_device_secret`**. |
//!
//! The passphrase path is the M1 baseline and lives in [`crate::umk`] /
//! [`crate::device::PassphraseBackend`]. This module adds the three *additional*
//! backends, the on-disk record that stores the UMK wrapped under each
//! ([`UnlockConfig`]), the co-enrollment policy enforcement, and the
//! capability-probe-driven `auto` selection.
//!
//! ## The passkey path is M9's, and it is two-factor
//!
//! M5 shipped the passkey path as `HKDF(PRF_output, "…/v1")` — **one factor**,
//! under the ordinary RP ID. TPWI M9 corrects that shipped invariant, and the
//! correction spans four submodules:
//!
//! - [`rp_id`] — the vault-unlock credential lives under
//!   `vault.agent-harbor.com`, an RP ID the web application origins cannot
//!   assert, and is a **different passkey** from the authorization credential
//!   under `agent-harbor.com`.
//! - [`client_root`] — whether the code asking for key material runs somewhere
//!   AH can silently replace. Every AH-served HTTPS origin is replaceable,
//!   including the vault RP ID itself.
//! - [`device_secret`] — the `local_device_secret` seam **M23** implements, and
//!   the invariants M9 applies to it regardless of the mechanism.
//! - [`prf`] — `RUK = HKDF(PRF_output ‖ local_device_secret, "…/v2")`.
//! - [`operator_private`] — where the path is disabled for operator-private
//!   BYOS, the post-unlock gate, and the migration reporting for vaults already
//!   enrolled under the single-factor derivation.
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
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

pub mod client_root;
pub mod device_secret;
pub mod operator_private;
pub mod prf;
pub mod rp_id;
#[cfg(tpm_backend)]
pub mod tpm;

pub use client_root::ClientRoot;
pub use device_secret::{
    DeviceSecretRequest, LOCAL_DEVICE_SECRET_LEN, LocalDeviceSecretSource,
    WebOriginDeviceSecretSource, release_local_device_secret,
};
pub use operator_private::{
    AppBoundPrfGuarantee, NON_REPLACEABLE_FALLBACK_METHODS, OperatorPrivacyDefect,
    POST_UNLOCK_OPERATION, PrfDerivation, PrfUnlockDisposition, REENROLL_REMEDY,
    deliver_unlocked_key, passkey_prf_disposition,
};
pub use prf::{
    CeremonyPurpose, INFO_PASSKEY_PRF_V1, INFO_PASSKEY_PRF_V2, PRF_OUTPUT_LEN, PasskeyPrfBackend,
    PasskeyUnlockContext, PrfEvaluator, PrfOutput, PrfRequest, VAULT_PRF_LABEL, generate_prf_salt,
    legacy_single_factor_root_unlock_key,
};
pub use rp_id::{
    AUTHORIZATION_RP_ID, CredentialRegistry, CredentialRole, RegisteredCredential, RpId,
    VAULT_RP_ID, WEB_APPLICATION_HOSTS,
};

/// The Root Unlock Key an unlock backend produces (same type the passphrase
/// path produces in [`crate::device::RootUnlockKey`]).
pub type RootUnlockKey = SymmetricKey;

/// Current on-disk format version for [`UnlockConfig`].
///
/// Still `1`: every field M9 adds to [`WrappedUnlockEntry`] is `#[serde(default)]`,
/// so a pre-M9 `unlock.json` parses unchanged — and parses as
/// [`PrfDerivation::SingleFactorV1`] with no RP ID, which is exactly what such a
/// vault *is*. Bumping the version would refuse to read the very files the
/// migration path exists to rescue.
const UNLOCK_CONFIG_VERSION: u8 = 1;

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
    #[cfg(tpm_backend)]
    {
        tpm::probe_available()
    }
    #[cfg(not(tpm_backend))]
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

/// Whether this build links a platform-native OS keystore backend, i.e. whether
/// [`install_native_keystore`] can succeed at all. Always `true` on macOS
/// (Keychain) and Windows (Credential Manager); elsewhere only with the
/// `os-keychain-native` feature (Secret Service / kernel keyutils).
pub const NATIVE_KEYSTORE_LINKED: bool = cfg!(native_keystore);

/// Install the platform-native OS keystore as the process-wide `keyring`
/// default store: the macOS login Keychain, the Windows Credential Manager, or
/// (Linux, with the `os-keychain-native` feature) the Secret Service. When no
/// native backend is linked (see [`NATIVE_KEYSTORE_LINKED`]) this returns
/// [`VaultError::BackendUnavailable`].
///
/// This unconditionally *replaces* the current default store. Callers that may
/// run after a test installed the mock (or after an earlier install) should use
/// [`ensure_keystore_installed`] instead.
///
/// Tests instead install the in-process mock via [`install_mock_keystore`].
///
/// Under a test run the native store is refused ([`os_keyring_refusal`]): the
/// call fails with the refusal, so a caller with a file store falls back to it
/// and one without fails loudly, rather than reaching the developer's keyring.
pub fn install_native_keystore() -> Result<()> {
    if let Some(refusal) = os_keyring_refusal() {
        return Err(VaultError::Keystore(refusal));
    }
    #[cfg(target_os = "macos")]
    {
        // The same store `keyring::use_native_store` selects on macOS (the
        // "legacy" file-based login keychain, which unsigned CLI binaries can
        // use; the Data Protection keychain needs a provisioning profile).
        let store = apple_native_keyring_store::keychain::Store::new()
            .map_err(|e| VaultError::Keystore(e.to_string()))?;
        keyring_core::set_default_store(store);
        Ok(())
    }
    #[cfg(windows)]
    {
        let store = windows_native_keyring_store::Store::new()
            .map_err(|e| VaultError::Keystore(e.to_string()))?;
        keyring_core::set_default_store(store);
        Ok(())
    }
    #[cfg(all(native_keystore, not(any(target_os = "macos", windows))))]
    {
        // On Linux and FreeBSD use the Secret Service (libsecret) — it survives
        // reboots, unlike the kernel keyutils session keyring. This is the store
        // `keyring::use_native_store(true)` selects there, constructed directly
        // (see the `os-keychain-native` comment in Cargo.toml for why).
        let store = dbus_secret_service_keyring_store::Store::new()
            .map_err(|e| VaultError::Keystore(e.to_string()))?;
        keyring_core::set_default_store(store);
        Ok(())
    }
    #[cfg(not(native_keystore))]
    {
        Err(VaultError::BackendUnavailable(
            "this build does not link a native OS keystore (on Linux, build ah with the \
             `vault-os-keychain` feature)",
        ))
    }
}

/// Why this process must not touch the OS keyring, or `None` when it may.
///
/// This is `ah_domain_types::test_harness::os_keyring_refusal_with`, which this
/// crate cannot depend on (`ah-vault` is in the `platform` workspace's lock,
/// and that crate would bring its whole dependency set there); a test in
/// `ah-local-db`, which depends on both, holds the two equal. Under a test run
/// (`NEXTEST` or `AH_TEST_HARNESS` set and not `0`, or a non-empty
/// `AH_TEST_SUITE_RUN_ID`) the keyring is refused unless `AH_TEST_OS_KEYRING`
/// is `1`, `true`, `yes` or `on`, or the harness gave the process a private
/// store (`AH_TEST_ISOLATED_OS_STORE=1`) (`specs/Credentials-Management.md`
/// §"Under a test run").
pub fn os_keyring_refusal_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<String> {
    let marker = |name: &str| env(name).is_some_and(|value| !value.is_empty() && value != "0");
    let under_test_run = marker("NEXTEST")
        || marker("AH_TEST_HARNESS")
        || env("AH_TEST_SUITE_RUN_ID").is_some_and(|value| !value.is_empty());
    if !under_test_run {
        return None;
    }
    let opted_in = env("AH_TEST_OS_KEYRING").is_some_and(|value| {
        matches!(
            value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) || env("AH_TEST_ISOLATED_OS_STORE").is_some_and(|value| value == "1");
    (!opted_in).then(|| {
        "refused under a test run: the OS keyring is the developer's own; use the file store \
         under AH_HOME, or set AH_TEST_OS_KEYRING=1 in a test that exercises the keyring"
            .to_string()
    })
}

/// [`os_keyring_refusal_with`] read from the process environment.
pub fn os_keyring_refusal() -> Option<String> {
    os_keyring_refusal_with(|name| std::env::var_os(name))
}

/// Make sure *some* `keyring` default store is installed, installing the native
/// OS keystore only when none is set yet. Idempotent and cheap to call before
/// every keystore use: an already-installed store (the native one from an
/// earlier call, or the mock a test installed) is left untouched.
pub fn ensure_keystore_installed() -> Result<()> {
    if keyring_core::get_default_store().is_some() {
        return Ok(());
    }
    install_native_keystore()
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

/// A PCR bank: the hash algorithm of the Platform Configuration Register values
/// an authorization policy is computed over.
///
/// A TPM keeps one bank per supported algorithm, and the *same* PCR index holds
/// a different value in each, so a selection that does not name its bank does
/// not name a platform state. Deliberately **no `Default`**: a bank is a
/// measured fact about how a blob was sealed, and the one place a default would
/// be consulted — a legacy record that recorded nothing — is the place that must
/// be refused rather than guessed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PcrBank {
    /// SHA-256. The bank every TPM 2.0 platform profile requires and the one
    /// UEFI measured boot populates.
    Sha256,
    /// SHA-384.
    Sha384,
    /// SHA-512.
    Sha512,
}

impl PcrBank {
    /// The bank's name as `tpm2-tools` spells it (`sha256`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }
}

/// The PCR set a TPM-sealed blob's authorization policy was computed over.
///
/// Persisted **beside** the sealed blob, because the policy digest inside the
/// blob's public area is opaque: replaying `TPM2_PolicyPCR` at unseal time needs
/// the selection, and a blob that does not record its own selection cannot be
/// checked against the platform it claims to be bound to. See
/// [`crate::unlock::tpm::SealedRuk`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PcrBinding {
    /// Which bank the selected PCR values are read from.
    pub bank: PcrBank,
    /// The selected PCR indices, ascending and de-duplicated, each `0..=23`.
    pub pcrs: Vec<u8>,
}

impl PcrBinding {
    /// The measured-boot selection a headless executor seals under by default:
    /// SHA-256 PCRs **0, 2, 4 and 7**.
    ///
    /// | PCR | what UEFI measures into it            |
    /// |-----|---------------------------------------|
    /// | 0   | firmware code (the SRTM)              |
    /// | 2   | option-ROM / add-in adapter code      |
    /// | 4   | boot-manager and bootloader code      |
    /// | 7   | Secure Boot policy and its key stores |
    ///
    /// Chosen over the two tempting alternatives for stated reasons rather than
    /// taste. **PCR 16 is excluded**: it is the debug PCR, resettable with
    /// `TPM2_PCR_Reset` from locality 0 by any process that can reach the TPM,
    /// so a blob bound to it is bound to a value an attacker can reproduce — it
    /// is the right choice *only* for a test that needs to move a PCR and move
    /// it back, which is what `tests/tpwi_m23_tpm_pcr_binding.rs` uses it for,
    /// through [`crate::unlock::tpm::seal_to_pcrs`]. **PCRs 8..=10 are
    /// excluded** because what lands in them is bootloader- and
    /// distribution-specific (GRUB's command line, the IMA log), which would
    /// make an ordinary kernel update an unlock failure rather than a detection.
    pub fn measured_boot() -> Self {
        Self {
            bank: PcrBank::Sha256,
            pcrs: vec![0, 2, 4, 7],
        }
    }

    /// A validated binding: at least one PCR, every index `0..=23`, sorted and
    /// de-duplicated so two spellings of the same selection are one value.
    ///
    /// The empty selection is **refused** rather than normalised. An empty
    /// `TPML_PCR_SELECTION` still yields a well-formed, deterministic policy
    /// digest — one that every platform state reproduces — so it would seal
    /// successfully and unseal everywhere, which is a binding in name only and
    /// indistinguishable from the state this code was in before it had one.
    pub fn new(bank: PcrBank, pcrs: &[u8]) -> Result<Self> {
        if pcrs.is_empty() {
            return Err(VaultError::Tpm(
                "a PCR binding needs at least one PCR: a policy over the empty selection is \
                 reproduced by every platform state, so it binds the blob to nothing"
                    .to_string(),
            ));
        }
        if let Some(bad) = pcrs.iter().find(|i| **i > 23) {
            return Err(VaultError::Tpm(format!(
                "PCR index {bad} is out of range: TPM 2.0 defines PCRs 0..=23"
            )));
        }
        let mut pcrs = pcrs.to_vec();
        pcrs.sort_unstable();
        pcrs.dedup();
        Ok(Self { bank, pcrs })
    }

    /// The selection as `tpm2-tools` spells it, e.g. `sha256:0,2,4,7`. Used in
    /// refusal messages so the operator can re-read the same PCRs by hand.
    pub fn describe(&self) -> String {
        let indices: Vec<String> = self.pcrs.iter().map(|i| i.to_string()).collect();
        format!("{}:{}", self.bank.as_str(), indices.join(","))
    }
}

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
    /// The PCR set the blob's authorization policy was computed over, or `None`
    /// for an entry recorded before the blob was bound to a platform state at
    /// all. `None` is not a usable binding: see
    /// [`root_unlock_key`](Self::root_unlock_key).
    pcrs: Option<PcrBinding>,
}

impl TpmBackend {
    /// Build a backend from the persisted sealed-blob bytes and the PCR set they
    /// were sealed under.
    ///
    /// `pcrs` is a third **required** parameter rather than a field some call
    /// sites set later, because a blob and the selection its policy was computed
    /// over are one fact: with the selection missing the blob cannot be unsealed
    /// at all, and with the wrong selection it cannot be unsealed either. Making
    /// it an argument means every construction site has to decide.
    pub fn new(sealed_public: Vec<u8>, sealed_private: Vec<u8>, pcrs: Option<PcrBinding>) -> Self {
        Self {
            sealed_public,
            sealed_private,
            pcrs,
        }
    }

    /// Seal a fresh RUK to the host TPM under [`PcrBinding::measured_boot`] and
    /// return both the live RUK and a backend bound to the resulting blob. Used
    /// at enrollment / rotation. Requires the `tpm` feature and a reachable TPM.
    #[cfg(tpm_backend)]
    pub fn provision(ruk: &RootUnlockKey) -> Result<(Self, tpm::SealedRuk)> {
        let sealed = tpm::seal(ruk)?;
        Ok((
            Self::new(
                sealed.public.clone(),
                sealed.private.clone(),
                Some(sealed.pcrs.clone()),
            ),
            sealed,
        ))
    }

    /// Recover the RUK by unsealing the blob on this host's TPM.
    pub fn root_unlock_key(&self) -> Result<RootUnlockKey> {
        #[cfg(tpm_backend)]
        {
            // A blob with no recorded PCR selection is REFUSED rather than
            // unsealed under a guessed one. Such an entry was written by a build
            // whose sealed template carried `userWithAuth` SET and no
            // `authPolicy`: the blob is bound to this TPM and to no platform
            // state, so there is no selection to invent that would be a true
            // statement about it, and replaying a policy against an object with
            // an empty `authPolicy` does not work in any case. The operator's
            // remedy is re-enrollment, which the message names.
            let pcrs = self.pcrs.clone().ok_or(VaultError::Malformed(
                "this TPM unlock entry records no PCR binding: it was sealed by a build that \
                 bound the blob to the TPM but to no measured platform state, so unsealing it \
                 cannot be checked against the platform. Re-enroll the TPM unlock method.",
            ))?;
            let sealed = tpm::SealedRuk {
                public: self.sealed_public.clone(),
                private: self.sealed_private.clone(),
                pcrs,
            };
            tpm::unseal(&sealed)
        }
        #[cfg(not(tpm_backend))]
        {
            let _ = (&self.sealed_public, &self.sealed_private, &self.pcrs);
            Err(VaultError::BackendUnavailable(
                "built without the `tpm` feature; cannot unseal the TPM-bound RUK",
            ))
        }
    }
}

// =============================================================================
// WebAuthn / passkey PRF backend
// =============================================================================

// The WebAuthn / passkey PRF backend now lives in [`prf`], because M9 turned it
// from a one-line HKDF into a two-factor derivation with an RP-ID-scoped
// provenance check and a non-replaceable-root gate. It is re-exported above, so
// `crate::unlock::PasskeyPrfBackend` still resolves.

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
    /// For `passkey`: which derivation produced the RUK this entry's `wrapped_umk`
    /// is sealed under (M9).
    ///
    /// `#[serde(default)]` resolves an absent field to
    /// [`PrfDerivation::SingleFactorV1`] — the value a pre-M9 `unlock.json`
    /// actually represents. Defaulting to the *safe-looking* variant would make
    /// every legacy vault silently claim to be operator-private.
    #[serde(default)]
    pub prf_derivation: PrfDerivation,
    /// For `passkey`: the RP ID the vault-unlock credential is registered under
    /// (M9). `vault.agent-harbor.com` for anything enrolled after M9; **empty**
    /// for a pre-M9 entry, which is reported as
    /// [`OperatorPrivacyDefect::PasskeyWithoutVaultRpId`].
    #[serde(default)]
    pub rp_id: String,
    /// For `passkey`: the vault-unlock credential id the PRF is scoped to (M9).
    /// Empty for a pre-M9 entry.
    #[serde(default)]
    pub credential_id: String,
    /// For `tpm`: the (non-secret) sealed RUK public area, marshalled by the TPM.
    /// Only this host's TPM can use it; empty for the others.
    #[serde(with = "crate::hex::vec", default)]
    pub tpm_sealed_public: Vec<u8>,
    /// For `tpm`: the (non-secret) sealed RUK private area, marshalled by the TPM.
    #[serde(with = "crate::hex::vec", default)]
    pub tpm_sealed_private: Vec<u8>,
    /// For `tpm`: the PCR set the sealed blob's authorization policy was
    /// computed over.
    ///
    /// `#[serde(default)]`, so an `unlock.json` written before the blob was
    /// bound to a platform state still **parses** — and every other method
    /// enrolled in that file keeps working, which is the half a hard
    /// deserialization error would break for no gain. The refusal lands where it
    /// belongs instead: [`TpmBackend::root_unlock_key`] turns `None` into a
    /// named error rather than unsealing under a guessed selection. Resolving an
    /// absent field to [`PcrBinding::measured_boot`] would make every legacy
    /// entry silently *claim* to be bound to measured boot, which is the mistake
    /// [`prf_derivation`](Self::prf_derivation) above documents one field over.
    #[serde(default)]
    pub tpm_pcr_binding: Option<PcrBinding>,
}

impl WrappedUnlockEntry {
    /// An entry for `method` carrying only the wrapped UMK; every
    /// backend-specific field is empty.
    ///
    /// Exists so the four construction sites do not each have to spell out every
    /// field of every *other* backend — which is how a new field silently gets
    /// the wrong value at one site and the right one at the other three.
    pub fn new(method: UnlockMethod, wrapped_umk: Vec<u8>) -> Self {
        Self {
            method,
            wrapped_umk,
            vault_id: String::new(),
            prf_salt: Vec::new(),
            prf_derivation: PrfDerivation::default(),
            rp_id: String::new(),
            credential_id: String::new(),
            tpm_sealed_public: Vec::new(),
            tpm_sealed_private: Vec::new(),
            tpm_pcr_binding: None,
        }
    }

    /// Attach the OS-keystore per-vault id.
    pub fn with_vault_id(mut self, vault_id: impl Into<String>) -> Self {
        self.vault_id = vault_id.into();
        self
    }

    /// Attach the TPM sealed blob **and** the PCR set its authorization policy
    /// was computed over.
    ///
    /// The three travel together for the same reason the M9 passkey material
    /// does: a blob whose selection was recorded by a separate setter is a blob
    /// that can be persisted without one, and that entry is unusable.
    pub fn with_tpm_blob(mut self, public: Vec<u8>, private: Vec<u8>, pcrs: PcrBinding) -> Self {
        self.tpm_sealed_public = public;
        self.tpm_sealed_private = private;
        self.tpm_pcr_binding = Some(pcrs);
        self
    }

    /// Attach the M9 two-factor passkey material: the PRF salt, the vault RP ID
    /// and the vault-unlock credential id, marked
    /// [`PrfDerivation::TwoFactorV2`].
    ///
    /// There is no setter that records [`PrfDerivation::TwoFactorV2`] *without*
    /// the RP ID and credential id, and none that records the vault RP ID on a
    /// single-factor entry: the three facts travel together because they are one
    /// fact.
    pub fn with_two_factor_passkey(
        mut self,
        credential: &RegisteredCredential,
        prf_salt: &[u8],
    ) -> Self {
        self.prf_salt = prf_salt.to_vec();
        self.prf_derivation = PrfDerivation::TwoFactorV2;
        self.rp_id = credential.rp_id.as_str().to_string();
        self.credential_id = credential.credential_id.clone();
        self
    }

    /// The operator-privacy defects this entry carries, if any.
    ///
    /// Only `passkey` entries can carry one: the passphrase path's secrets never
    /// leave the user, the TPM path is hardware-bound, and the OS-keystore path
    /// is reported by the *disposition* rather than per entry because its status
    /// depends on the running client root, not on what is on disk.
    pub fn operator_privacy_defects(&self) -> Vec<OperatorPrivacyDefect> {
        if self.method != UnlockMethod::Passkey {
            return Vec::new();
        }
        let mut defects = Vec::new();
        if !self.prf_derivation.is_operator_private() {
            defects.push(OperatorPrivacyDefect::SingleFactorPasskeyPrf {
                remedy: REENROLL_REMEDY,
            });
        }
        if self.rp_id != VAULT_RP_ID {
            defects.push(OperatorPrivacyDefect::PasskeyWithoutVaultRpId {
                recorded_rp_id: self.rp_id.clone(),
            });
        }
        defects
    }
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

    /// Every operator-privacy defect across **every** enrolled entry (M9,
    /// deliverable 6). Empty means every enrolled non-passphrase path is on the
    /// M9 derivation under the vault RP ID.
    ///
    /// This is what `ah credentials unlock-method show` renders — see
    /// `ah-cli`'s `run_unlock_method_command`, whose `Show` arm prints one line
    /// per defect and exposes them as `operator_privacy_defects` in the JSON
    /// form — and what the consent surface consults before showing
    /// `local_native_operator_private` copy: an enrolled-but-legacy passkey path
    /// makes the *vault* not operator-private, because that path still unlocks
    /// it.
    ///
    /// **Every entry, not the first.** The sweep is over the whole `entries`
    /// vector on purpose and is asserted to be
    /// (`operator_privacy_defects_sweep_every_entry_not_just_the_first`). A
    /// defective passkey entry is routinely *not* first — `os-keychain` is
    /// enrolled before `passkey` in the ordinary flow — so a report that stopped
    /// at the first entry would call such a vault operator-private, which is the
    /// exact claim [`Self::is_operator_private`] gates the consent copy on.
    pub fn operator_privacy_defects(&self) -> Vec<OperatorPrivacyDefect> {
        self.entries.iter().flat_map(|e| e.operator_privacy_defects()).collect()
    }

    /// Whether every enrolled path can support an operator-private claim.
    ///
    /// This is the predicate the `local_native_operator_private` consent copy is
    /// gated on, so a `true` it should not have returned is a *false claim shown
    /// to a user*, not merely a reporting gap.
    pub fn is_operator_private(&self) -> bool {
        self.operator_privacy_defects().is_empty()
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

    use crate::unlock::device_secret::tests::FixedDeviceSecretSource;
    use crate::unlock::prf::tests::{FakeAuthenticator, vault_credential};

    /// `ensure_keystore_installed` must keep an already-installed store: the CLI
    /// calls it before every keystore use, and replacing the store (e.g. the
    /// mock a test installed, or the native store from an earlier call) would
    /// silently lose the RUKs it holds.
    #[test]
    fn test_ensure_keystore_installed_keeps_existing_store() {
        install_mock_keystore();
        let backend = OsKeychainBackend::new("vault-ensure-keeps");
        let ruk = backend.provision_root_unlock_key().expect("provision RUK in mock");

        ensure_keystore_installed().expect("a store is already installed");
        ensure_keystore_installed().expect("idempotent on repeat");

        let again = backend.root_unlock_key().expect("RUK still readable after ensure");
        assert_eq!(
            again.as_bytes(),
            ruk.as_bytes(),
            "the mock store was not replaced"
        );
    }

    /// macOS (Keychain) and Windows (Credential Manager) always link a native
    /// keystore, so shipped builds can enroll `os-keychain` without a feature.
    #[test]
    fn test_native_keystore_linked_on_macos_and_windows() {
        let expected = cfg!(any(
            target_os = "macos",
            windows,
            feature = "os-keychain-native"
        ));
        assert_eq!(NATIVE_KEYSTORE_LINKED, expected);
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
        let auth = FakeAuthenticator::new([7u8; 32]);
        let device_secret = FixedDeviceSecretSource::varied(0x5c);
        let credential = vault_credential("cred-vault");
        let backend =
            PasskeyPrfBackend::new(&auth, &device_secret, "vault-1", credential.clone(), salt)
                .expect("the vault-unlock credential builds a backend");
        let ruk = backend.root_unlock_key().expect("derive RUK from PRF");
        let wrapped_umk = wrap_umk_under_ruk(&ruk, &umk).expect("wrap UMK under passkey RUK");

        let mut config = UnlockConfig::default();
        config.upsert(
            WrappedUnlockEntry::new(UnlockMethod::Passkey, wrapped_umk.clone())
                .with_two_factor_passkey(&credential, &salt),
        );
        // all_methods() includes the implicit passphrase fallback → policy holds.
        UnlockConfig::check_coenrollment(&config.all_methods())
            .expect("enrolled passkey + implicit passphrase satisfies policy");
        // An M9-enrolled entry carries no operator-privacy defect.
        assert!(
            config.is_operator_private(),
            "a two-factor entry under the vault RP ID must be clean, got {:?}",
            config.operator_privacy_defects()
        );

        // The PRF-derived RUK unlocks: re-derive from the SAME authenticator +
        // salt + device secret.
        let again =
            PasskeyPrfBackend::new(&auth, &device_secret, "vault-1", credential.clone(), salt)
                .expect("backend");
        let ruk_again = again.root_unlock_key().expect("re-derive RUK");
        let recovered = unwrap_umk_with_ruk(&ruk_again, &wrapped_umk).expect("PRF unlocks UMK");
        assert_eq!(
            recovered.as_bytes(),
            umk.as_bytes(),
            "passkey unlocks to the original UMK"
        );

        // A DIFFERENT authenticator (different per-credential key) derives a
        // different RUK and cannot unlock.
        let other_auth = FakeAuthenticator::new([9u8; 32]);
        let other_ruk = PasskeyPrfBackend::new(
            &other_auth,
            &device_secret,
            "vault-1",
            credential.clone(),
            salt,
        )
        .expect("backend")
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

        // M9: the SAME authenticator on a DIFFERENT device — same PRF output,
        // different `local_device_secret` — also cannot unlock. This is the
        // property M5 did not have, and the one the whole milestone is about.
        let other_device = FixedDeviceSecretSource::varied(0x77);
        let other_device_ruk =
            PasskeyPrfBackend::new(&auth, &other_device, "vault-1", credential.clone(), salt)
                .expect("backend")
                .root_unlock_key()
                .expect("derives");
        let err = unwrap_umk_with_ruk(&other_device_ruk, &wrapped_umk)
            .expect_err("the same passkey on another device must not unlock");
        assert!(
            matches!(
                err,
                VaultError::Crypto(ah_vault_crypto::CryptoError::Decryption)
            ),
            "got {err:?}"
        );

        // An UNAVAILABLE authenticator surfaces BackendUnavailable, not a panic.
        let gone = FakeAuthenticator {
            key: [7u8; 32],
            available: false,
        };
        assert!(matches!(
            PasskeyPrfBackend::new(&gone, &device_secret, "vault-1", credential, salt)
                .expect("backend")
                .root_unlock_key(),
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
        let auth = FakeAuthenticator::new([3u8; 32]);
        let device_secret = FixedDeviceSecretSource::varied(0x2a);
        let passkey_ctx = PasskeyUnlockContext {
            evaluator: &auth,
            device_secret: &device_secret,
            credential: vault_credential("cred-vault"),
        };
        v.enroll_passkey(&passkey_ctx).expect("enroll passkey + fallback");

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

        // Lock, then unlock via the passkey PRF (same authenticator + same
        // non-replaceable root holding the same local_device_secret).
        v.lock();
        v.unlock_with_method(UnlockMethod::Passkey, Some(&passkey_ctx))
            .expect("passkey unlock");
        assert_eq!(v.debug_umk_bytes().expect("umk via passkey"), umk);

        // M9: the persisted entry is two-factor, under the vault RP ID, and the
        // vault therefore carries no operator-privacy defect.
        assert!(
            v.operator_privacy_defects().expect("defects").is_empty(),
            "an M9-enrolled vault must be clean, got {:?}",
            v.operator_privacy_defects().expect("defects")
        );

        // M9: the same authenticator in AH-served web code cannot unlock,
        // because the second factor is not released there.
        let web = WebOriginDeviceSecretSource::new("https://vault.agent-harbor.com");
        let hostile = PasskeyUnlockContext {
            evaluator: &auth,
            device_secret: &web,
            credential: vault_credential("cred-vault"),
        };
        v.lock();
        let err = v
            .unlock_with_method(UnlockMethod::Passkey, Some(&hostile))
            .expect_err("web-origin unlock must fail");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "got {err:?}"
        );
        assert!(!v.is_unlocked());
        v.unlock_with_method(UnlockMethod::Passkey, Some(&passkey_ctx))
            .expect("the trusted root still unlocks");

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

    /// A `local_device_secret` source standing in for **M23**'s pinned native
    /// verifier, used by the migration test below.
    struct NativeRootSecret {
        byte: u8,
    }

    impl crate::unlock::LocalDeviceSecretSource for NativeRootSecret {
        fn client_root(&self) -> ClientRoot {
            ClientRoot::PinnedNativeVerifier {
                measurement: "test:/nix/store/m9-ah-native".into(),
            }
        }
        fn release(
            &self,
            _request: &DeviceSecretRequest,
        ) -> Result<zeroize::Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
            let mut secret = [self.byte; LOCAL_DEVICE_SECRET_LEN];
            // Not a constant block: `release_local_device_secret` refuses those.
            secret[0] ^= 0x01;
            Ok(zeroize::Zeroizing::new(secret))
        }
    }

    /// Deliverable 6: a vault already enrolled under the single-factor derivation
    /// still unlocks, is **reported as not operator-private**, and can be migrated —
    /// after which the old single-factor RUK no longer opens it.
    #[test]
    fn t_single_factor_passkey_entry_is_reported_and_migrated() {
        use crate::vault::Vault;

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "m9-migration-pass";

        let mut vault = Vault::open(&creds);
        vault.create_first_device(passphrase, "laptop").expect("create first device");
        vault.seal_registry_credential("work", "codex", b"{\"k\":\"v\"}").expect("seal");

        let authenticator = FakeAuthenticator::new([0x55u8; 32]);
        let native = NativeRootSecret { byte: 0x66 };
        let credential = vault_credential("cred-vault");
        let context = PasskeyUnlockContext {
            evaluator: &authenticator,
            device_secret: &native,
            credential: credential.clone(),
        };

        // Write the *legacy* `vault/unlock.json` byte-for-byte as M5 wrote it: no
        // `prf_derivation`, no `rp_id`, no `credential_id`. Writing the real file
        // rather than constructing an in-memory entry is the point — it proves the
        // `#[serde(default)]` fields resolve a genuine pre-M9 document to
        // `SingleFactorV1` with no RP ID, which is what such a vault *is*.
        let legacy_salt = generate_prf_salt();
        let legacy_prf = authenticator
            .evaluate_prf(&PrfRequest::vault_unlock("cred-vault", legacy_salt))
            .expect("prf");
        let legacy_ruk =
            legacy_single_factor_root_unlock_key(&legacy_prf, &legacy_salt).expect("legacy RUK");
        let umk_bytes = vault.debug_umk_bytes().expect("umk");
        let legacy_wrapped = wrap_umk_under_ruk(
            &legacy_ruk,
            &SymmetricKey::from_bytes(umk_bytes.as_slice().try_into().expect("a UMK is 32 bytes")),
        )
        .expect("wrap under the legacy RUK");
        let legacy_json = format!(
            r#"{{"version":1,"preferred":"auto","entries":[{{"method":"passkey","wrapped_umk":"{}","vault_id":"vault-legacy","prf_salt":"{}","tpm_sealed_public":"","tpm_sealed_private":""}}]}}"#,
            crate::hex::encode(&legacy_wrapped),
            crate::hex::encode(&legacy_salt),
        );
        let unlock_json = crate::paths::VaultPaths::new(&creds).unlock_config_file();
        std::fs::write(&unlock_json, legacy_json).expect("write the pre-M9 unlock.json");

        // Sanity: the pre-M9 document parses, and parses as what it is.
        let parsed = vault.read_unlock_config().expect("parse legacy config");
        let entry = parsed.entry(UnlockMethod::Passkey).expect("the legacy entry is present");
        assert_eq!(
            entry.prf_derivation,
            PrfDerivation::SingleFactorV1,
            "an absent `prf_derivation` must resolve to the legacy value, never the safe-looking one"
        );
        assert!(entry.rp_id.is_empty(), "a pre-M9 entry records no RP ID");
        assert!(entry.credential_id.is_empty());

        // It is reported: both defects, because a pre-M9 entry has neither the
        // derivation nor the RP ID.
        let defects: Vec<OperatorPrivacyDefect> =
            vault.operator_privacy_defects().expect("defects");
        assert_eq!(defects.len(), 2, "got {defects:?}");
        assert!(
            defects
                .iter()
                .any(|d| matches!(d, OperatorPrivacyDefect::SingleFactorPasskeyPrf { .. })),
            "got {defects:?}"
        );
        assert!(
            defects.iter().any(|d| matches!(
                d,
                OperatorPrivacyDefect::PasskeyWithoutVaultRpId { recorded_rp_id } if recorded_rp_id.is_empty()
            )),
            "got {defects:?}"
        );
        for d in &defects {
            assert!(
                d.to_string().contains("NOT operator-private"),
                "every defect must say so plainly, got: {d}"
            );
        }

        // It still unlocks — otherwise migration would be impossible and the fix
        // would be a lockout.
        vault.lock();
        vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect("a legacy entry still unlocks");
        assert_eq!(vault.debug_umk_bytes().expect("umk"), umk_bytes);

        // Migrate.
        assert!(
            vault.migrate_passkey_to_two_factor(&context).expect("migrate"),
            "a legacy entry must report as migrated"
        );
        assert!(
            vault.operator_privacy_defects().expect("defects").is_empty(),
            "after migration the vault carries no operator-privacy defect"
        );
        // Idempotent: a second run has nothing to do.
        assert!(
            !vault.migrate_passkey_to_two_factor(&context).expect("migrate again"),
            "migration must be idempotent"
        );

        // The migrated vault unlocks from the non-replaceable root...
        vault.lock();
        vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect("the migrated entry unlocks");
        assert_eq!(
            vault.open_object(&crate::object::object_id("work", "codex")).expect("open"),
            b"{\"k\":\"v\"}"
        );

        // ...and the OLD single-factor RUK no longer opens it. The legacy entry was
        // replaced, not kept alongside — leaving it would leave the vault unlockable
        // by the PRF output alone, which is the entire defect.
        let migrated = vault.read_unlock_config().expect("config");
        let entry = migrated.entry(UnlockMethod::Passkey).expect("the migrated entry is present");
        assert_eq!(
            migrated.all_methods().len(),
            2,
            "password + passkey, and no second passkey entry"
        );
        let err = unwrap_umk_with_ruk(&legacy_ruk, &entry.wrapped_umk)
            .expect_err("the old single-factor RUK must no longer unwrap");
        assert!(
            matches!(
                err,
                VaultError::Crypto(ah_vault_crypto::CryptoError::Decryption)
            ),
            "got {err:?}"
        );

        // And the persisted entry says what it is.
        assert_eq!(entry.prf_derivation, PrfDerivation::TwoFactorV2);
        assert_eq!(entry.rp_id, VAULT_RP_ID);
        assert_eq!(entry.credential_id, "cred-vault");
    }

    /// The bindings between a **persisted** two-factor entry and the ceremony
    /// presented at unlock.
    ///
    /// Neither the RP ID nor the credential id is taken from the caller's
    /// context: a context that could choose them is a context that could
    /// substitute a credential, which is the whole point of enrolling one. These
    /// are separate refusals from the ones inside
    /// [`prf::PasskeyPrfBackend::new`] — the backend checks the *credential the
    /// caller presents*, and these check that it is the credential this vault
    /// was enrolled to.
    #[test]
    fn a_persisted_two_factor_entry_pins_its_rp_id_and_its_credential() {
        use crate::vault::Vault;

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let mut vault = Vault::open(&creds);
        vault
            .create_first_device("m9-entry-binding-pass", "laptop")
            .expect("create first device");

        let auth = FakeAuthenticator::new([0x4du8; 32]);
        let device_secret = FixedDeviceSecretSource::varied(0x4e);
        let context = PasskeyUnlockContext {
            evaluator: &auth,
            device_secret: &device_secret,
            credential: vault_credential("cred-vault"),
        };
        vault.enroll_passkey(&context).expect("enroll");

        // Baseline: the honest ceremony unlocks. Without this, every refusal
        // below could be an unlock that is simply broken.
        vault.lock();
        vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect("the enrolled ceremony unlocks");

        let path = crate::paths::VaultPaths::new(&creds).unlock_config_file();
        let rewrite = |mutate: &dyn Fn(&mut WrappedUnlockEntry)| {
            let mut config: UnlockConfig =
                serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("parse");
            let mut entry = config.entry(UnlockMethod::Passkey).expect("enrolled").clone();
            mutate(&mut entry);
            config.upsert(entry);
            std::fs::write(&path, serde_json::to_vec(&config).expect("ser")).expect("write");
        };

        // The entry names an RP ID that is not the vault RP ID. Only the
        // entry-side check can refuse this: the context's credential is still
        // the correct vault-unlock credential, so the backend is happy.
        rewrite(&|e| e.rp_id = AUTHORIZATION_RP_ID.to_string());
        vault.lock();
        let err = vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect_err("a two-factor entry under a non-vault RP ID must be refused");
        assert!(matches!(err, VaultError::RpIdSeparation(_)), "got {err:?}");
        assert!(
            err.to_string().contains("records RP ID") && err.to_string().contains(VAULT_RP_ID),
            "got: {err}"
        );
        // ...and it is reported as an operator-privacy defect, and migration
        // says there is work to do — a two-factor entry under the wrong RP ID
        // is NOT "already migrated".
        assert!(
            vault
                .operator_privacy_defects()
                .expect("defects")
                .iter()
                .any(|d| matches!(d, OperatorPrivacyDefect::PasskeyWithoutVaultRpId { .. })),
            "got {:?}",
            vault.operator_privacy_defects().expect("defects")
        );
        // Migration re-wraps the live UMK, so the user unlocks by another
        // enrolled path first — which is exactly the situation a mis-recorded
        // entry leaves them in.
        vault
            .unlock("m9-entry-binding-pass")
            .expect("the passphrase fallback still works");
        assert!(
            vault.migrate_passkey_to_two_factor(&context).expect("migrate"),
            "a TwoFactorV2 entry under a non-vault RP ID still needs migration"
        );
        // Migration repaired it.
        vault.lock();
        vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect("the repaired entry unlocks");
        assert!(
            !vault.migrate_passkey_to_two_factor(&context).expect("migrate again"),
            "and now there is nothing left to do"
        );

        // The entry names a different credential than the ceremony presents.
        rewrite(&|e| e.credential_id = "cred-somebody-elses".to_string());
        vault.lock();
        let err = vault
            .unlock_with_method(UnlockMethod::Passkey, Some(&context))
            .expect_err("a substituted credential must be refused");
        assert!(matches!(err, VaultError::PrfProvenance(_)), "got {err:?}");
        assert!(
            err.to_string().contains("cred-somebody-elses")
                && err.to_string().contains("cred-vault"),
            "the refusal must name both the enrolled and the presented credential, got: {err}"
        );
    }

    /// [`UnlockConfig::operator_privacy_defects`] sweeps **every** enrolled
    /// entry, in any order — not the first, not the last.
    ///
    /// # Why this is not a coverage nicety
    ///
    /// [`UnlockConfig::is_operator_private`] is the predicate the
    /// `local_native_operator_private` consent copy is gated on. A sweep that
    /// stopped at the first entry would report a vault holding a **legacy
    /// single-factor passkey entry** as operator-private whenever any other
    /// backend happened to be enrolled first — and `os-keychain` before
    /// `passkey` is the ordinary enrollment order, not a contrived one. The
    /// failure mode is therefore "AH tells a user it cannot exfiltrate their
    /// vault, while a PRF output AH-served JavaScript can harvest still unwraps
    /// it", which is the precise claim M9 exists to make true.
    ///
    /// Every pre-existing fixture had the passkey entry **alone** or **clean**,
    /// which is why a first-entry-only sweep survived the M9 census.
    #[test]
    fn operator_privacy_defects_sweep_every_entry_not_just_the_first() {
        /// A legacy passkey entry: the M5 single-factor derivation and no RP ID
        /// — exactly what a genuine pre-M9 `vault/unlock.json` parses to. Two
        /// defects.
        fn legacy_passkey() -> WrappedUnlockEntry {
            WrappedUnlockEntry::new(UnlockMethod::Passkey, vec![0xAA; 48])
        }
        /// A clean non-passkey entry. Carries no defect of its own, which is
        /// exactly what makes it a mask for a truncated sweep.
        fn clean_keystore() -> WrappedUnlockEntry {
            WrappedUnlockEntry::new(UnlockMethod::OsKeychain, vec![0xBB; 48])
                .with_vault_id("vault-1")
        }

        // The per-entry reports, pinned first, so the config-level assertions
        // below are anchored to something independently checked.
        assert_eq!(
            legacy_passkey().operator_privacy_defects().len(),
            2,
            "a pre-M9 passkey entry is on the single-factor derivation AND names no RP ID"
        );
        assert!(
            clean_keystore().operator_privacy_defects().is_empty(),
            "only passkey entries can carry an operator-privacy defect"
        );

        // Both orderings, because a truncated sweep can be truncated from
        // either end and one ordering cannot rule out the other.
        for (label, entries) in [
            (
                "clean entry FIRST",
                vec![clean_keystore(), legacy_passkey()],
            ),
            ("clean entry LAST", vec![legacy_passkey(), clean_keystore()]),
        ] {
            let config = UnlockConfig {
                entries,
                ..Default::default()
            };
            assert_eq!(config.entries.len(), 2, "{label}: fixture");

            // Row count: the config-level sweep must be exactly the
            // concatenation of the per-entry reports — every entry visited,
            // none visited twice.
            let per_entry: usize =
                config.entries.iter().map(|e| e.operator_privacy_defects().len()).sum();
            let defects = config.operator_privacy_defects();
            assert_eq!(
                defects.len(),
                per_entry,
                "{label}: the sweep visited {} of {} entries' worth of defects; got {defects:?}",
                defects.len(),
                per_entry
            );
            assert_eq!(defects.len(), 2, "{label}: got {defects:?}");
            assert!(
                defects
                    .iter()
                    .any(|d| matches!(d, OperatorPrivacyDefect::SingleFactorPasskeyPrf { .. })),
                "{label}: got {defects:?}"
            );
            assert!(
                defects
                    .iter()
                    .any(|d| matches!(d, OperatorPrivacyDefect::PasskeyWithoutVaultRpId { .. })),
                "{label}: got {defects:?}"
            );

            // The consequence that matters: the consent-copy gate says NO.
            assert!(
                !config.is_operator_private(),
                "{label}: a vault a harvested PRF output alone unwraps must never be reported \
                 operator-private"
            );
        }

        // Positive control: the same two methods, with the passkey entry on the
        // M9 derivation under the vault RP ID, is clean — so the refusals above
        // are selective rather than "any two-entry config is defective".
        let salt = generate_prf_salt();
        let credential = crate::unlock::prf::tests::vault_credential("cred-vault");
        let config = UnlockConfig {
            entries: vec![
                clean_keystore(),
                WrappedUnlockEntry::new(UnlockMethod::Passkey, vec![0xCC; 48])
                    .with_two_factor_passkey(&credential, &salt),
            ],
            ..Default::default()
        };
        assert!(
            config.is_operator_private(),
            "got {:?}",
            config.operator_privacy_defects()
        );
    }
}

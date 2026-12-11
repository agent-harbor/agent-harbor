// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enrolling the passkey-PRF unlock path (`Vault::enroll_passkey`, TPWI M9).
//! The entry is bound to one stable per-vault id, the id its
//! `local_device_secret` is released for: re-enrolling keeps it, and with the
//! OS keystore enrolled the passkey takes the keystore entry's id, so a host
//! has one vault identity rather than one per backend. AH-served web code
//! names the origin it is served from and is refused the device secret, the
//! vault's own origin included, so enrolling from it writes nothing.
//!
//! The authenticator and the non-replaceable root are deterministic doubles,
//! as the traits intend; the vault, its unlock configuration and the
//! derivation are real. Every secret here is a fake test value.

use std::cell::RefCell;
use std::path::PathBuf;

use ah_vault::{
    ClientRoot, CredentialRole, DeviceSecretRequest, LOCAL_DEVICE_SECRET_LEN,
    LocalDeviceSecretSource, PasskeyUnlockContext, PrfEvaluator, PrfOutput, PrfRequest,
    RegisteredCredential, RpId, UnlockMethod, Vault, VaultError, WebOriginDeviceSecretSource,
};
use zeroize::Zeroizing;

const PASSPHRASE: &str = "passkey-enrollment-test-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-passkey-enrollment-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// An authenticator double: it answers under the RP ID, credential and
/// purpose it was asked for, with an output derived from the salt.
struct FakeAuthenticator;

impl PrfEvaluator for FakeAuthenticator {
    fn evaluate_prf(&self, request: &PrfRequest) -> ah_vault::Result<PrfOutput> {
        let mut secret = request.salt;
        for (index, byte) in secret.iter_mut().enumerate() {
            *byte ^= 0x5a_u8.wrapping_add(index as u8);
        }
        Ok(PrfOutput::new(
            request.rp_id.clone(),
            request.credential_id.clone(),
            request.purpose,
            Zeroizing::new(secret),
        ))
    }
}

/// A measured native root double that records the vault id of each release.
#[derive(Default)]
struct NativeRoot {
    released_for: RefCell<Vec<String>>,
}

impl LocalDeviceSecretSource for NativeRoot {
    fn client_root(&self) -> ClientRoot {
        ClientRoot::PinnedNativeVerifier {
            measurement: "fake-measured-binary".into(),
        }
    }

    fn release(
        &self,
        request: &DeviceSecretRequest,
    ) -> ah_vault::Result<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
        self.released_for.borrow_mut().push(request.vault_id.clone());
        let mut secret = [0u8; LOCAL_DEVICE_SECRET_LEN];
        for (index, byte) in secret.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(7) ^ 0xa5;
        }
        Ok(Zeroizing::new(secret))
    }
}

fn vault_unlock_credential() -> RegisteredCredential {
    RegisteredCredential {
        role: CredentialRole::VaultUnlock,
        rp_id: RpId::vault(),
        credential_id: "fake-vault-credential".into(),
    }
}

fn new_vault(dir: &tempfile::TempDir, name: &str) -> Vault {
    let mut vault = Vault::open(dir.path().join(name));
    vault.create(PASSPHRASE).expect("create");
    vault
}

fn enrolled_id(vault: &Vault, method: UnlockMethod) -> String {
    let config = vault.read_unlock_config().expect("unlock config");
    config.entry(method).expect("enrolled").vault_id.clone()
}

#[test]
fn a_passkey_keeps_one_vault_id_and_takes_the_keystores() {
    let log = log_file("a_passkey_keeps_one_vault_id_and_takes_the_keystores");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = NativeRoot::default();
    let context = PasskeyUnlockContext {
        evaluator: &FakeAuthenticator,
        device_secret: &root,
        credential: vault_unlock_credential(),
    };

    let mut vault = new_vault(&dir, "first");
    vault.enroll_passkey(&context).expect("enroll");
    let first = enrolled_id(&vault, UnlockMethod::Passkey);
    assert_eq!(first.len(), 32, "a 128-bit hex token: {first:?}");
    assert!(first.chars().all(|c| c.is_ascii_hexdigit()), "{first:?}");
    vault.enroll_passkey(&context).expect("re-enroll");
    assert_eq!(
        enrolled_id(&vault, UnlockMethod::Passkey),
        first,
        "re-enrolling keeps the id"
    );
    let released = root.released_for.borrow().clone();
    assert!(!released.is_empty(), "the device secret was released");
    assert!(
        released.iter().all(|id| *id == first),
        "the device secret is released for that id: {released:?}"
    );

    ah_vault::unlock::install_mock_keystore();
    let mut keystore_first = new_vault(&dir, "second");
    keystore_first.enroll_os_keychain().expect("keystore");
    let keystore_id = enrolled_id(&keystore_first, UnlockMethod::OsKeychain);
    keystore_first.enroll_passkey(&context).expect("enroll");
    assert_eq!(
        enrolled_id(&keystore_first, UnlockMethod::Passkey),
        keystore_id,
        "one vault identity per host"
    );
    assert_ne!(keystore_id, first);
    std::fs::write(&log, format!("{first}\n{keystore_id}\n")).expect("log");
}

#[test]
fn web_code_is_refused_the_device_secret_and_enrolls_nothing() {
    let log = log_file("web_code_is_refused_the_device_secret_and_enrolls_nothing");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir, "credentials");
    let mut record = String::new();
    for origin in ["https://vault.agent-harbor.com", "https://agent-harbor.com"] {
        let web = WebOriginDeviceSecretSource::new(origin);
        assert_eq!(web.origin(), origin);
        let context = PasskeyUnlockContext {
            evaluator: &FakeAuthenticator,
            device_secret: &web,
            credential: vault_unlock_credential(),
        };
        match vault.enroll_passkey(&context) {
            Err(VaultError::ReplaceableClientRoot(reason)) => {
                assert!(reason.contains(origin), "{origin}: {reason}");
                record.push_str(&format!("{reason}\n"));
            }
            other => panic!("{origin}: web code must be refused, got {other:?}"),
        }
        let config = vault.read_unlock_config().expect("unlock config");
        assert!(
            config.entry(UnlockMethod::Passkey).is_none(),
            "{origin}: nothing was enrolled"
        );
    }
    std::fs::write(&log, record).expect("log");
}

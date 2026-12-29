// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-vault
//!
//! The **local single-user vault** (milestone M1 of *Platform Login and
//! Credential Sync*). It layers an end-to-end-encrypted vault model over the
//! existing [`ah-credentials`](https://docs.rs/ah-credentials) registry, using
//! only the pure primitives from [`ah_vault_crypto`] (M0) — this crate adds no
//! new cryptography.
//!
//! ## What it provides
//!
//! - [`umk`] — **UMK lifecycle**: create a random User Master Key, wrap it under
//!   the Argon2id Two-Secret-Key-Derivation passphrase path (RUK), and unwrap it;
//!   generate the user's X25519 + Ed25519 identity keypairs and wrap their
//!   private keys under the UMK.
//! - [`object`] — **registry → sealed objects**: seal a registry credential
//!   payload under a fresh per-secret DEK (the DEK wrapped under the UMK), plus
//!   the [`object::SyncState`] ledger tracking each object's version + epoch.
//! - [`session`] — an **in-memory unlock cache** with a bounded TTL and an
//!   explicit zeroizing [`session::SessionCache::lock`], mirroring the
//!   `ah-credentials` per-account key-cache pattern.
//! - [`vault::Vault`] — the on-disk facade tying it together. **No network/sync**
//!   (that is M4); everything is local under `{credentials_dir}/vault/`.
//!
//! ## Backwards compatibility (logged out == unchanged)
//!
//! The vault is purely additive. When [`vault::Vault::is_initialized`] is
//! `false` (no `vault/umk.json`), nothing under `accounts.toml` / `keys/` /
//! `temp/` is read or written, so the `ah-credentials` registry behaves exactly
//! as before. Construction alone never creates the `vault/` directory.
//!
//! See `specs/Platform-Login-and-Credential-Sync.md` ("Cryptographic
//! Architecture", "Storage Layout and Configuration").

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod device;
pub mod environment;
pub mod error;
pub mod hex;
pub mod keystore_prompt;
pub mod object;
pub mod passphrase_change;
pub mod paths;
pub mod provenance;
pub mod recovery;
pub mod scaling;
pub mod session;
pub mod team;
pub mod umk;
pub mod unlock;
pub mod vault;

pub use device::{
    DeviceKeypair, DeviceRecord, DeviceRoster, ENROLLMENT_GRANT_FORMAT, EnrollmentGrant,
    EnrollmentRequest, EnrollmentUpload, Fingerprint, GeneratedDevice, InvitedDeviceKeys,
    PassphraseBackend, PendingDeviceEnrollment, ThisDevice, UnlockBackend, generate_device,
    identity_signed_all, new_enrollment_request, sign_device_invite, verify_device_invite,
};
pub use environment::{
    EnvironmentPassphraseSource, VAULT_PASSPHRASE_ENV, VAULT_PASSPHRASE_FILE_ENV,
    passphrase_from_environment, passphrase_from_environment_with_source, passphrase_or_reason,
    require_passphrase_from_environment,
};
pub use error::{Result, VaultError};
pub use object::{
    CREDENTIAL_PREFIX, CREDENTIAL_STATUS_PREFIX, HANDOVER_PREFIX, ObjectState,
    PAYMENT_METHOD_PREFIX, PAYMENT_METHOD_SUFFIX, SealedObject, ServiceCredentialKind, SyncState,
    credential_object_id, credential_status_object_id, handover_account_object_id,
    handover_object_id, handover_target, object_id, payment_method_object_id, projection_object_id,
    secret_id, service_payload_belongs_to, session_credential_object_id, svc_object_id,
    svc_secret_id, validate_object_id,
};
pub use passphrase_change::{
    ChangeFailed, ChangeLock, ChangeStage, Committed, Recovery, StagedItem,
    recover_interrupted_change,
};
pub use paths::VaultPaths;
pub use provenance::{RefresherDesignation, SharedProvenance};
pub use recovery::{
    CustodianShare, EmergencyKit, OrgEscrowEntry, RECOVERY_KEY_LEN, RecoveryAuditEvent,
    RecoveryAuditKind, RecoveryConfig, RecoveryKey, ShardPolicy, open_custodian_share,
    reconstruct_recovery_key,
};
// Re-export the M0 Ed25519 provenance signer/verifier so downstream crates can
// produce/verify shared-credential provenance without a direct dependency on
// `ah-vault-crypto`.
pub use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
pub use scaling::{MLS_GRADUATION_THRESHOLD_MEMBERS, RewrapCost, measure_removal_rewrap};
pub use session::SessionCache;
pub use team::{
    MemberRecord, RemovalOutcome, RotatedTeamKeys, SharedObject, TeamKey, TeamState,
    sanitize_team_id, validate_team_id,
};
pub use umk::{UnlockedVault, WrappedVault};
pub use unlock::{
    AUTHORIZATION_RP_ID, AppBoundPrfGuarantee, CapabilityProbe, CeremonyPurpose, ClientRoot,
    CredentialRegistry, CredentialRole, DeviceSecretRequest, HostCapabilities,
    LOCAL_DEVICE_SECRET_LEN, LocalDeviceSecretSource, NATIVE_KEYSTORE_LINKED,
    OperatorPrivacyDefect, OsKeychainBackend, PasskeyPrfBackend, PasskeyUnlockContext, PcrBank,
    PcrBinding, PrfDerivation, PrfEvaluator, PrfOutput, PrfRequest, PrfUnlockDisposition,
    REENROLL_REMEDY, RealCapabilityProbe, RegisteredCredential, RpId, TpmBackend, UnlockConfig,
    UnlockMethod, VAULT_RP_ID, WEB_APPLICATION_HOSTS, WebOriginDeviceSecretSource,
    WrappedUnlockEntry, deliver_unlocked_key, ensure_keystore_installed, install_native_keystore,
    os_keychain_available, os_keyring_refusal, os_keyring_refusal_with, passkey_prf_disposition,
    release_local_device_secret, tpm_available,
};
pub use vault::{LocalObject, Vault};

#[cfg(test)]
mod tests {
    use super::*;
    use ah_vault_crypto::CryptoError;

    /// A realistic `keys/{account}/{agent}.json` payload (an unencrypted
    /// OpenAI/Codex-style subscription token credential), serialized to the exact
    /// bytes `ah-credentials` would store on disk.
    fn realistic_registry_payload() -> Vec<u8> {
        let value = serde_json::json!({
            "agent": "codex",
            "account": "work",
            "auth": {
                "type": "oauth",
                "access_token": "sk-proj-AbCdEf0123456789-xyz",
                "refresh_token": "rt_9f8e7d6c5b4a322110ffee",
                "id_token": "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.payload.sig",
                "token_type": "Bearer"
            },
            "expiresAt": "2026-12-31T23:59:59Z",
            "last_refresh": "2026-06-15T08:00:00Z",
            "scopes": ["model.request", "model.read"]
        });
        serde_json::to_vec(&value).expect("payload serializes")
    }

    /// test_vault_umk_wrap_unwrap_passphrase — UMK created, wrapped under the
    /// passphrase path, and unwrapped correctly; a wrong passphrase fails.
    ///
    /// Exercised end-to-end through the on-disk [`Vault`] so the wrapped UMK is
    /// persisted to `vault/umk.json`, then re-read and unwrapped by a fresh
    /// `Vault` instance (no shared in-memory state).
    #[test]
    fn test_vault_umk_wrap_unwrap_passphrase() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "correct horse battery staple";

        // Create + persist the wrapped UMK.
        let mut v = Vault::open(&creds);
        assert!(!v.is_initialized(), "no vault before create");
        v.create(passphrase).expect("create vault");
        assert!(v.is_initialized(), "vault initialized after create");
        assert!(v.is_unlocked(), "session unlocked right after create");

        // The on-disk blob must hold only ciphertext + public keys + params,
        // never the plaintext UMK or private keys.
        let wrapped = v.read_wrapped().expect("read wrapped");
        assert_eq!(wrapped.version, 1);
        assert!(!wrapped.wrapped_umk.is_empty());
        assert!(!wrapped.wrapped_x25519_secret.is_empty());
        assert!(!wrapped.wrapped_ed25519_seed.is_empty());

        // The X25519 public key derived from the unwrapped private key matches
        // the published one only when unwrapping succeeds — verified inside
        // `unlock`. Capture the unlocked identity public keys for comparison.
        let unlocked = wrapped.unlock(passphrase).expect("unwrap with right pass");
        assert_eq!(
            unlocked.x25519.public().to_bytes(),
            wrapped.x25519_public,
            "unwrapped X25519 private regenerates published public"
        );
        assert_eq!(
            unlocked.ed25519.verifying_key().to_bytes(),
            wrapped.ed25519_public,
            "unwrapped Ed25519 seed regenerates published public"
        );

        // A wrong passphrase fails to unwrap the UMK (opaque decryption error).
        let err = wrapped.unlock("wrong passphrase").expect_err("wrong passphrase must fail");
        assert!(
            matches!(err, VaultError::Crypto(CryptoError::Decryption)),
            "expected opaque decryption failure, got {err:?}"
        );

        // A fresh Vault instance over the same dir unlocks with the right pass
        // and fails with the wrong one (proves persistence + statelessness).
        let mut v2 = Vault::open(&creds);
        assert!(v2.is_initialized());
        v2.unlock(passphrase).expect("re-open unlocks");
        assert!(v2.is_unlocked());

        let mut v3 = Vault::open(&creds);
        let err = v3.unlock("nope").expect_err("wrong pass on reopen fails");
        assert!(matches!(err, VaultError::Crypto(CryptoError::Decryption)));
    }

    /// test_registry_object_roundtrip_local — a realistic registry credential is
    /// sealed into a vault object and re-opens to BYTE-IDENTICAL plaintext; the
    /// wrong UMK fails; the sync-state ledger records version/epoch.
    #[test]
    fn test_registry_object_roundtrip_local() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "s3cret-passphrase-for-roundtrip";
        let payload = realistic_registry_payload();

        let mut v = Vault::open(&creds);
        v.create(passphrase).expect("create vault");

        // Seal the credential into a vault object.
        let id = v.seal_registry_credential("work", "codex", &payload).expect("seal credential");
        assert_eq!(id, object_id("work", "codex"));

        // The object file exists and contains opaque ciphertext, not plaintext:
        // none of the secret token substrings may appear in the stored bytes.
        let obj_path = v.paths().object_file(&id);
        assert!(obj_path.is_file(), "sealed object written to disk");
        let raw = std::fs::read(&obj_path).expect("read object file");
        for needle in [
            b"sk-proj-AbCdEf".as_slice(),
            b"rt_9f8e7d6c".as_slice(),
            b"model.request".as_slice(),
        ] {
            assert!(
                !contains_subslice(&raw, needle),
                "stored object must not contain plaintext secret bytes"
            );
        }

        // Re-open under the correct UMK and assert BYTE-IDENTICAL plaintext.
        let opened = v.open_object(&id).expect("open sealed object");
        assert_eq!(opened, payload, "round-trip is byte-identical");

        // sync-state records version 1 / epoch 1 for the new object.
        let state = v.read_sync_state().expect("read sync state");
        let os = state.get(&id).expect("object recorded in sync-state");
        assert_eq!(os.version, 1, "fresh object is version 1");
        assert_eq!(os.epoch, 1, "fresh object is epoch 1");

        // Re-sealing the same object bumps the version (optimistic concurrency).
        v.seal_registry_credential("work", "codex", &payload).expect("re-seal");
        let state2 = v.read_sync_state().expect("read sync state again");
        assert_eq!(state2.get(&id).expect("still recorded").version, 2);

        // The WRONG UMK cannot open the object: build a second, independent
        // vault (different UMK) in another dir, then try to open the first
        // vault's sealed bytes under the second vault's UMK.
        let dir2 = tempfile::tempdir().expect("tempdir2");
        let creds2 = dir2.path().join("credentials");
        let mut other = Vault::open(&creds2);
        other.create("a totally different passphrase").expect("create other");

        let sealed_bytes = std::fs::read(&obj_path).expect("reread object");
        let sealed: SealedObject =
            serde_json::from_slice(&sealed_bytes).expect("parse sealed object");
        let other_wrapped = other.read_wrapped().expect("other wrapped");
        let other_unlocked =
            other_wrapped.unlock("a totally different passphrase").expect("unlock other");
        let err = sealed
            .open(&other_unlocked.umk)
            .expect_err("wrong UMK must not open the object");
        assert!(
            matches!(err, VaultError::Crypto(CryptoError::Decryption)),
            "expected opaque decryption failure under wrong UMK, got {err:?}"
        );

        // And opening while locked is refused.
        v.lock();
        assert!(!v.is_unlocked());
        let err = v.open_object(&id).expect_err("locked vault refuses open");
        assert!(matches!(err, VaultError::Locked));
    }

    /// test_local_only_behavior_unchanged_when_logged_out — with no vault
    /// present, the vault code is inert: the `vault/` tree is never created, the
    /// existing registry layout/outputs are untouched, and every vault read
    /// surfaces the `NoVault`/`Locked` sentinels rather than engaging.
    #[test]
    fn test_local_only_behavior_unchanged_when_logged_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");

        // Simulate the existing local registry state on disk: accounts.toml and
        // a keys/{account}/{agent}.json payload, exactly as `ah-credentials`
        // writes them. Capture their bytes so we can prove they're untouched.
        std::fs::create_dir_all(creds.join("keys").join("work")).expect("mkdir keys");
        let accounts_toml =
            b"# accounts registry\n[[accounts]]\nname = \"work\"\nagent = \"codex\"\n";
        let key_path = creds.join("keys").join("work").join("codex.json");
        let key_bytes = realistic_registry_payload();
        std::fs::write(creds.join("accounts.toml"), accounts_toml).expect("write accounts");
        std::fs::write(&key_path, &key_bytes).expect("write key");

        let before = snapshot(&creds);

        // Open the vault over the SAME credentials dir. Logged out: not
        // initialized, not unlocked, and every operation is a no-op sentinel.
        let mut v = Vault::open(&creds);
        assert!(!v.is_initialized(), "no vault => logged out");
        assert!(!v.is_unlocked(), "no session when logged out");

        // Reading the wrapped UMK reports NoVault (the logged-out sentinel).
        assert!(matches!(v.read_wrapped(), Err(VaultError::NoVault)));

        // Sealing/opening without an unlocked session is refused (Locked),
        // never silently engaging the vault path.
        assert!(matches!(
            v.seal_registry_credential("work", "codex", &key_bytes),
            Err(VaultError::Locked)
        ));
        // No object exists and no session is unlocked — either sentinel proves
        // the vault path did not engage (it must never succeed).
        assert!(matches!(
            v.open_object(&object_id("work", "codex")),
            Err(VaultError::ObjectNotFound(_)) | Err(VaultError::Locked)
        ));

        // sync-state defaults to empty (no file created by a read).
        let state = v.read_sync_state().expect("empty sync state");
        assert!(state.objects.is_empty());

        // CRITICAL: the vault/ directory was never created, and the existing
        // registry files are byte-for-byte unchanged.
        assert!(
            !creds.join("vault").exists(),
            "logged-out vault must not create vault/ dir"
        );
        let after = snapshot(&creds);
        assert_eq!(before, after, "registry on-disk layout/bytes unchanged");

        // Sanity: the original key bytes still read back exactly.
        assert_eq!(std::fs::read(&key_path).expect("reread key"), key_bytes);
    }

    /// A realistic `figma-pat` **service-credential** payload (a Figma personal
    /// access token, classed as a `bearer_token`), serialized to the exact bytes
    /// the vault would seal — the first credential type beyond agent logins.
    fn figma_pat_payload(token: &str) -> Vec<u8> {
        let value = serde_json::json!({
            "name": "figma-pat",
            "service": "figma",
            "kind": ServiceCredentialKind::BearerToken.as_str(),
            "token": token,
        });
        serde_json::to_vec(&value).expect("payload serializes")
    }

    /// verify_service_credential_roundtrips_through_vault — a named service
    /// credential (`figma-pat`) is added, sealed with its own DEK under the
    /// existing envelope (NO new crypto), retrieved byte-identically, and rotated
    /// — reusing the exact registry-credential sealing path, only under the
    /// parallel `svc/…` id namespace. The sealed on-disk object never contains
    /// the plaintext token, and a wrong UMK cannot open it.
    #[test]
    fn verify_service_credential_roundtrips_through_vault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "s3cret-passphrase-for-svc-roundtrip";

        // The figma-pat is a `bearer_token`, the same vocabulary as the
        // registered `AuthMode` / `CredentialKind` classes — the vault adds no
        // new kind and no new crypto.
        assert_eq!(ServiceCredentialKind::BearerToken.as_str(), "bearer_token");
        assert_eq!(
            ServiceCredentialKind::parse("bearer_token"),
            Some(ServiceCredentialKind::BearerToken)
        );
        assert_eq!(ServiceCredentialKind::parse("not_a_kind"), None);

        let token_v1 = "figd_FIGMA-pat-SECRET-abc123XYZ";
        let payload = figma_pat_payload(token_v1);

        let mut v = Vault::open(&creds);
        v.create(passphrase).expect("create vault");

        // Add (seal) the named service credential under (name, service).
        let id = v.seal_service_credential("figma-pat", "figma", &payload).expect("seal service");
        assert_eq!(id, svc_object_id("figma-pat", "figma"));
        // The service namespace never collides with an agent-login object.
        assert_ne!(id, object_id("figma-pat", "figma"));

        // The object file exists and holds only opaque ciphertext — the plaintext
        // token must not appear anywhere in the stored bytes.
        let obj_path = v.paths().object_file(&id);
        assert!(obj_path.is_file(), "sealed service object written to disk");
        let raw = std::fs::read(&obj_path).expect("read object file");
        assert!(
            !contains_subslice(&raw, token_v1.as_bytes()),
            "stored service object must not contain the plaintext token"
        );

        // A single DEK seals the secret (parsed sealed object has exactly one
        // wrapped DEK + one sealed-secret blob).
        let sealed: SealedObject = serde_json::from_slice(&raw).expect("parse sealed object");
        assert!(
            !sealed.wrapped_dek.is_empty(),
            "one DEK wrapped under the UMK"
        );
        assert!(
            !sealed.sealed_secret.is_empty(),
            "secret sealed under that DEK"
        );

        // Retrieve for the launch-time injector: byte-identical plaintext.
        let opened = v.open_service_credential("figma-pat", "figma").expect("open service");
        assert_eq!(opened, payload, "round-trip is byte-identical");

        // sync-state records version 1 / epoch 1 for the fresh object.
        let state = v.read_sync_state().expect("read sync state");
        let os = state.get(&id).expect("object recorded");
        assert_eq!(os.version, 1);
        assert_eq!(os.epoch, 1);

        // ROTATE: re-seal a fresh token. It reuses the same envelope (fresh DEK),
        // bumps the version, and the new plaintext is likewise absent on disk.
        let token_v2 = "figd_FIGMA-pat-ROTATED-def456UVW";
        let rotated = figma_pat_payload(token_v2);
        v.seal_service_credential("figma-pat", "figma", &rotated)
            .expect("rotate service");
        let raw2 = std::fs::read(&obj_path).expect("reread object");
        assert!(
            !contains_subslice(&raw2, token_v2.as_bytes()),
            "rotated service object must not contain the plaintext token"
        );
        let opened2 = v.open_service_credential("figma-pat", "figma").expect("open rotated");
        assert_eq!(opened2, rotated, "rotated round-trip is byte-identical");
        let state2 = v.read_sync_state().expect("read sync state again");
        assert_eq!(state2.get(&id).expect("still recorded").version, 2);

        // WRONG UMK: an independent vault's UMK cannot open the sealed object.
        let dir2 = tempfile::tempdir().expect("tempdir2");
        let creds2 = dir2.path().join("credentials");
        let mut other = Vault::open(&creds2);
        other.create("a totally different passphrase").expect("create other");
        let sealed_bytes = std::fs::read(&obj_path).expect("reread object bytes");
        let sealed2: SealedObject =
            serde_json::from_slice(&sealed_bytes).expect("parse sealed object");
        let other_wrapped = other.read_wrapped().expect("other wrapped");
        let other_unlocked =
            other_wrapped.unlock("a totally different passphrase").expect("unlock other");
        let err = sealed2
            .open(&other_unlocked.umk)
            .expect_err("wrong UMK must not open the service object");
        assert!(
            matches!(err, VaultError::Crypto(CryptoError::Decryption)),
            "expected opaque decryption failure under wrong UMK, got {err:?}"
        );

        // Opening while locked is refused (never silently engaging the vault).
        v.lock();
        let err = v.open_service_credential("figma-pat", "figma").expect_err("locked refuses");
        assert!(matches!(err, VaultError::Locked));
    }

    /// The `aws-provisioner` kind (AWC-AREQ2): both spellings parse, its secret
    /// is for the minting process alone, and the readers that serve injectors
    /// and brokers never return it, while a credential of another kind with
    /// the same name still is returned.
    #[test]
    fn aws_provisioner_kind_is_not_injectable_and_is_skipped_by_secret_readers() {
        assert_eq!(
            ServiceCredentialKind::AwsProvisioner.as_str(),
            "aws_provisioner"
        );
        assert_eq!(
            ServiceCredentialKind::parse("aws-provisioner"),
            Some(ServiceCredentialKind::AwsProvisioner)
        );
        assert_eq!(
            ServiceCredentialKind::parse("aws_provisioner"),
            Some(ServiceCredentialKind::AwsProvisioner)
        );
        assert!(!ServiceCredentialKind::AwsProvisioner.is_injectable());
        assert!(ServiceCredentialKind::BearerToken.is_injectable());

        let dir = tempfile::tempdir().expect("tempdir");
        let mut v = Vault::open(dir.path().join("credentials"));
        v.create("aws-kind-test-passphrase").expect("create vault");
        let aws = serde_json::json!({
            "name": "shared-name", "service": "aws",
            "kind": ServiceCredentialKind::AwsProvisioner.as_str(),
            "secret": "AWS-SECRET-HALF",
        });
        let other = serde_json::json!({
            "name": "shared-name", "service": "figma",
            "kind": ServiceCredentialKind::BearerToken.as_str(),
            "secret": "FIGMA-TOKEN",
        });
        v.seal_service_credential("shared-name", "aws", aws.to_string().as_bytes())
            .unwrap();
        v.seal_service_credential("shared-name", "figma", other.to_string().as_bytes())
            .unwrap();
        let secrets: Vec<String> = v
            .service_secrets_named("shared-name")
            .unwrap()
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            secrets,
            vec!["FIGMA-TOKEN".to_string()],
            "the AWS secret is never returned"
        );
    }

    /// A service credential is handed out only when the name and service sealed in it are the ones asked
    /// for, and the refusal names the id only.
    #[test]
    fn a_service_credential_that_is_another_one_is_refused() {
        let payload = |name: &str, service: &str| {
            serde_json::json!({
                "name": name, "service": service, "kind": "api_key", "secret": "FAKE-SECRET-VALUE",
            })
            .to_string()
            .into_bytes()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut v = Vault::open(dir.path().join("credentials"));
        v.create("service-identity-passphrase").expect("create vault");
        let refused = |v: &mut Vault, name: &str, service: &str| {
            let error = v.open_service_credential(name, service).expect_err("refused");
            assert!(
                matches!(&error, VaultError::ServiceCredentialMismatch(id)
                    if *id == svc_object_id(name, service)),
                "{error}"
            );
            let text = error.to_string();
            assert!(text.contains("ah credentials add"), "{text}");
            assert!(
                !text.contains("FAKE-SECRET-VALUE") && !text.contains("other"),
                "{text}"
            );
        };

        // Another credential's payload, and payloads without a name, without a service, or not JSON.
        for bytes in [
            payload("other", "stripe"),
            payload("key", "other"),
            br#"{"service":"stripe","secret":"FAKE-SECRET-VALUE"}"#.to_vec(),
            br#"{"name":"key","secret":"FAKE-SECRET-VALUE"}"#.to_vec(),
            b"FAKE-SECRET-VALUE".to_vec(),
        ] {
            v.seal_service_credential("key", "stripe", &bytes).expect("seal");
            refused(&mut v, "key", "stripe");
        }

        // Two pairs can have the same id: only the one that was sealed opens.
        assert_eq!(svc_object_id("a_b", "c"), svc_object_id("a", "b_c"));
        assert_eq!(svc_object_id("a/b", "c"), svc_object_id("a_b", "c"));
        v.seal_service_credential("a_b", "c", &payload("a_b", "c")).expect("seal");
        v.open_service_credential("a_b", "c").expect("the sealed pair opens");
        refused(&mut v, "a", "b_c");
        refused(&mut v, "a/b", "c");

        // By name: an object that holds this name under another credential's id is refused; one that holds
        // another name is passed over.
        v.seal_service_credential("key", "stripe", &payload("key", "stripe"))
            .expect("seal");
        assert_eq!(v.service_secrets_named("key").expect("one").len(), 1);
        v.seal_service_credential("else", "stripe", &payload("key", "stripe"))
            .expect("seal");
        assert!(matches!(
            v.service_secrets_named("key"),
            Err(VaultError::ServiceCredentialMismatch(id)) if id == svc_object_id("else", "stripe")
        ));
    }

    /// Recursively snapshot a directory tree as a sorted (relative-path, bytes)
    /// list so two snapshots can be compared for byte-for-byte equality.
    fn snapshot(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
        fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .expect("read_dir")
                .map(|e| e.expect("entry").path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    let rel = path
                        .strip_prefix(base)
                        .expect("strip prefix")
                        .to_string_lossy()
                        .into_owned();
                    out.push((rel, std::fs::read(&path).expect("read file")));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() || needle.len() > haystack.len() {
            return false;
        }
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// The chat history bundle facades (HBR4): a key wrapped to the identity
    /// X25519 public key in `umk.json` unwraps on any device holding that
    /// `umk.json` (here a second `Vault` over a copy), not under another
    /// vault's identity; the bundle signature verifies under the published
    /// identity Ed25519 key only; and both need an unlocked session.
    #[test]
    fn test_chat_history_bundle_identity_facades() {
        use ah_vault_crypto::sign::ProvenanceVerifier;
        use ah_vault_crypto::wrap::{RecipientPublicKey, wrap_to_recipient};

        let dir = tempfile::tempdir().expect("tempdir");
        let passphrase = "bundle facade passphrase";
        let mut device_a = Vault::open(dir.path().join("a"));
        device_a.create(passphrase).expect("create vault");

        // Device B of the same vault: the same `umk.json`, as enrollment gives it.
        let b_dir = dir.path().join("b");
        std::fs::create_dir_all(b_dir.join("vault")).expect("mkdir");
        std::fs::copy(
            device_a.paths().umk_file(),
            b_dir.join("vault").join("umk.json"),
        )
        .expect("copy umk.json");
        let mut device_b = Vault::open(&b_dir);
        assert!(matches!(
            device_b.unwrap_with_identity(&[0u8; 64]),
            Err(VaultError::Locked)
        ));
        assert!(matches!(
            device_b.sign_chat_history_bundle(&[0u8; 32]),
            Err(VaultError::Locked)
        ));
        device_b.unlock(passphrase).expect("unlock device B");

        let wrapped_public = device_a.read_wrapped().expect("read umk.json");
        let data_key = ah_vault_crypto::SymmetricKey::generate();
        let wrapped = wrap_to_recipient(
            &RecipientPublicKey::from_bytes(wrapped_public.x25519_public),
            &data_key,
        )
        .expect("wrap");
        let unwrapped = device_b.unwrap_with_identity(&wrapped).expect("unwrap on B");
        assert_eq!(unwrapped.as_bytes(), data_key.as_bytes());

        let mut other_vault = Vault::open(dir.path().join("other"));
        other_vault.create(passphrase).expect("create other vault");
        assert!(matches!(
            other_vault.unwrap_with_identity(&wrapped),
            Err(VaultError::Crypto(_))
        ));

        let digest = [0x42u8; 32];
        let signature = device_a.sign_chat_history_bundle(&digest).expect("sign on A");
        let verifier = ProvenanceVerifier::from_bytes(
            device_b.identity_ed25519_public().expect("identity key"),
        )
        .expect("verifier");
        verifier
            .verify_chat_history_bundle(&digest, &signature)
            .expect("A's signature verifies under the shared identity key");
        let foreign = other_vault.sign_chat_history_bundle(&digest).expect("sign");
        assert!(verifier.verify_chat_history_bundle(&digest, &foreign).is_err());
    }
}

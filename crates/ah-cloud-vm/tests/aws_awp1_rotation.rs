// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: rotation of the `aws-provisioner` static key creates a replacement
//! through the key's own IAM permission, verifies it with STS, replaces the
//! vault entry and only then deletes the old key; a failed verification keeps
//! the old key in the vault and deletes the new one.
//! `specs/Cloud-VM-AWS-Account-Contract.md` (AWC-AREQ2, "Self-rotation
//! permission").
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for IAM or STS, so both are
//! recording endpoints (`support::aws_fakes`). They verify every request's
//! SigV4 signature against the secrets they issued, enforce IAM's limit of
//! two access keys per user, accept only keys the user holds, and make a key
//! unusable on demand (the "verification made to fail"). The vault is a real
//! `ah_vault::Vault` on a temp directory, opened and sealed through the
//! production `VaultProvisionerStore`; the one wrapper around it only
//! appends to the shared event log (so the order of vault writes against the
//! endpoints' calls is observable) or, in the last case, refuses the write.
//!
//! Vacuity guard: in the success case the log shows the old key's deletion
//! after the replacement's verification (and after the vault write). Negative
//! control: a vault entry already newer than the request is a no-op that
//! calls nothing. Falsifying mutation (performed by hand, recorded in the
//! milestone file): deleting the old key before verifying the new one, in
//! `aws_rotation.rs`, turns the failure case red.

mod support;

use std::sync::Arc;

use ah_cloud_vm::aws_credentials::AwsEnvironment;
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerError, ProvisionerMaterial, ProvisionerMetadata,
    ProvisionerStore, Secret, VaultProvisionerStore,
};
use ah_cloud_vm::aws_rotation::{
    RotationError, RotationOptions, RotationOutcome, rotate_static_key,
};
use ah_vault::Vault;
use chrono::{DateTime, Duration, Utc};
use support::TestLog;
use support::aws_fakes::{
    EventLog, IamFake, KeyRecord, KeyStore, StsFake, event_log, key_store, push_event,
};

const ACCOUNT: &str = "123456789012";
const USER_ARN: &str = "arn:aws:iam::123456789012:user/ah-provisioner";
const OLD_KEY_ID: &str = "AKIAAWPROTATEOLD0001";
const OLD_SECRET: &str = "awp1RotationOldSecretKeyValue0123456789a";
const PASSPHRASE: &str = "awp1-rotation-vault-passphrase";

fn created_at() -> DateTime<Utc> {
    "2026-11-25T10:00:00Z".parse().unwrap()
}

fn credential() -> AwsProvisionerCredential {
    AwsProvisionerCredential {
        name: "aws-provisioner".into(),
        metadata: ProvisionerMetadata {
            account_id: ACCOUNT.into(),
            role_arn: "arn:aws:iam::123456789012:role/ah-provisioner".into(),
            region: "us-east-1".into(),
            key_id: OLD_KEY_ID.into(),
            created_at: created_at(),
            rotated_at: None,
        },
        material: ProvisionerMaterial::StaticKey {
            access_key_id: OLD_KEY_ID.into(),
            secret_access_key: Secret::new(OLD_SECRET),
        },
    }
}

/// The real vault store, with every call noted in the shared log. When
/// `refuse_replace` is set the write is refused (a vault that cannot write).
struct LoggingStore {
    inner: Arc<VaultProvisionerStore>,
    events: EventLog,
    refuse_replace: bool,
}

impl ProvisionerStore for LoggingStore {
    fn load(&self, name: &str) -> Result<AwsProvisionerCredential, ProvisionerError> {
        self.inner.load(name)
    }

    // Rotation never enumerates the store; delegated so the wrapper is a
    // complete store (AWP2 added the method for finding the credential by
    // kind).
    fn names_of_kind(&self) -> Result<Vec<String>, ProvisionerError> {
        self.inner.names_of_kind()
    }

    fn replace(&self, credential: &AwsProvisionerCredential) -> Result<(), ProvisionerError> {
        push_event(
            &self.events,
            format!("vault:replace:{}", credential.metadata.key_id),
        );
        if self.refuse_replace {
            return Err(ProvisionerError::Vault("the vault is read-only".into()));
        }
        self.inner.replace(credential)
    }
}

struct World {
    keys: KeyStore,
    events: EventLog,
    sts: StsFake,
    iam: IamFake,
    store: LoggingStore,
    env: AwsEnvironment,
    _dir: tempfile::TempDir,
}

impl World {
    fn new(initial_keys: &[&str], refuse_replace: bool) -> Self {
        let keys = key_store();
        let events = event_log();
        for id in initial_keys {
            let secret = if *id == OLD_KEY_ID {
                OLD_SECRET
            } else {
                "otherKeyOfTheSameUser0123456789abcdefgh"
            };
            keys.lock().unwrap().insert(
                id.to_string(),
                KeyRecord {
                    secret: secret.into(),
                    token: None,
                    arn: USER_ARN.into(),
                },
            );
        }
        let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
        let iam = IamFake::start(keys.clone(), events.clone(), USER_ARN, initial_keys);
        let dir = tempfile::tempdir().unwrap();
        let mut vault = Vault::open(dir.path());
        vault.create(PASSPHRASE).unwrap();
        let inner = Arc::new(VaultProvisionerStore::new(vault));
        inner.put(&credential()).unwrap();
        let env = AwsEnvironment {
            endpoint_sts: Some(sts.url().to_string()),
            endpoint_iam: Some(iam.url().to_string()),
            ..AwsEnvironment::default()
        };
        let store = LoggingStore {
            inner,
            events: events.clone(),
            refuse_replace,
        };
        Self {
            keys,
            events,
            sts,
            iam,
            store,
            env,
            _dir: dir,
        }
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn rotate(&self, request_time: DateTime<Utc>) -> Result<RotationOutcome, RotationError> {
        rotate_static_key(
            &self.store,
            "aws-provisioner",
            request_time,
            &self.env,
            // Propagation is instant here, so a failed verification is not
            // retried with real pauses.
            &RotationOptions {
                verify_attempts: 3,
                verify_delay: std::time::Duration::ZERO,
            },
        )
    }

    fn vault_key_id(&self) -> String {
        self.store.load("aws-provisioner").unwrap().metadata.key_id
    }
}

fn position(events: &[String], needle: &str) -> usize {
    events
        .iter()
        .position(|e| e == needle)
        .unwrap_or_else(|| panic!("`{needle}` not in {events:?}"))
}

#[test]
fn aws_provisioner_rotation_keeps_the_old_key_on_failure() {
    let log = TestLog::new("aws_provisioner_rotation_keeps_the_old_key_on_failure");

    // ---- Failure: the replacement does not verify; the old key stays, the new one is deleted. ----
    {
        let world = World::new(&[OLD_KEY_ID], false);
        let new_id = world.iam.next_key_id();
        world.sts.refuse_identity_of(&new_id);
        let err = world.rotate(created_at() + Duration::days(1)).expect_err("verification fails");
        let events = world.events();
        log.line(format!("failure events: {events:?} / {err}"));
        assert!(
            matches!(&err, RotationError::VerifyFailed { new_key_id, new_key_deleted: true, .. } if *new_key_id == new_id),
            "{err:?}"
        );
        assert!(
            !err.to_string().contains(OLD_SECRET),
            "no secret in the diagnostic"
        );
        // The old key is still in the vault, unchanged, and still valid at IAM.
        let held = world.store.load("aws-provisioner").unwrap();
        assert_eq!(held.metadata.key_id, OLD_KEY_ID);
        assert_eq!(held.metadata.rotated_at, None);
        assert_eq!(
            world.iam.user_keys(),
            vec![OLD_KEY_ID.to_string()],
            "the new key is gone, the old key is kept"
        );
        assert!(world.keys.lock().unwrap().contains_key(OLD_KEY_ID));
        assert!(
            !events.contains(&format!("iam:DeleteAccessKey:{OLD_KEY_ID}")),
            "{events:?}"
        );
        assert!(
            events.contains(&format!("iam:DeleteAccessKey:{new_id}")),
            "{events:?}"
        );
        assert!(
            !events.iter().any(|e| e.starts_with("vault:replace")),
            "the vault was never written: {events:?}"
        );
        // The verification was tried the configured number of times.
        let verifies = events.iter().filter(|e| *e == "sts:GetCallerIdentity").count();
        assert_eq!(
            verifies,
            1 + 3,
            "one check of the old key and three tries of the new: {events:?}"
        );
        log.line("failure: ok");
    }

    // ---- Success: create, verify, replace the vault entry, delete the old key, in that order. ----
    {
        let world = World::new(&[OLD_KEY_ID], false);
        let new_id = world.iam.next_key_id();
        let outcome = world.rotate(created_at() + Duration::days(1)).expect("rotation succeeds");
        let events = world.events();
        log.line(format!("success events: {events:?}"));
        assert_eq!(
            outcome,
            RotationOutcome::Rotated {
                old_key_id: OLD_KEY_ID.into(),
                new_key_id: new_id.clone(),
                old_key_deleted: true,
                cleanup_error: None,
            }
        );
        // The order of the whole sequence.
        let create = position(&events, &format!("iam:CreateAccessKey:{new_id}"));
        let list = position(&events, "iam:ListAccessKeys");
        let replace = position(&events, &format!("vault:replace:{new_id}"));
        let delete_old = position(&events, &format!("iam:DeleteAccessKey:{OLD_KEY_ID}"));
        // The second STS GetCallerIdentity is the replacement's verification.
        let identities: Vec<usize> = events
            .iter()
            .enumerate()
            .filter(|(_, e)| *e == "sts:GetCallerIdentity")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            identities.len(),
            2,
            "old key checked once, replacement verified once: {events:?}"
        );
        let verify = identities[1];
        assert!(
            identities[0] < list && list < create && create < verify,
            "{events:?}"
        );
        assert!(
            verify < replace,
            "the vault is written only after the verification: {events:?}"
        );
        // Vacuity guard: the delete call comes after the verify call.
        assert!(
            replace < delete_old && verify < delete_old,
            "delete after verify: {events:?}"
        );
        // The vault holds the new key; IAM holds only the new key.
        let now = world.store.load("aws-provisioner").unwrap();
        assert_eq!(now.metadata.key_id, new_id);
        assert!(now.metadata.rotated_at.is_some());
        let ProvisionerMaterial::StaticKey {
            secret_access_key, ..
        } = &now.material
        else {
            panic!("static key expected");
        };
        let issued_secret = world.keys.lock().unwrap().get(&new_id).unwrap().secret.clone();
        assert_eq!(secret_access_key.expose(), issued_secret);
        assert_eq!(world.iam.user_keys(), vec![new_id.clone()]);
        assert!(world.iam.refused().is_empty(), "{:?}", world.iam.refused());
        log.line("success: ok");
    }

    // ---- The vault refuses the new key: the old key stays, the new one is deleted. ----
    {
        let world = World::new(&[OLD_KEY_ID], true);
        let new_id = world.iam.next_key_id();
        let err = world.rotate(created_at() + Duration::days(1)).expect_err("the vault refuses");
        assert!(
            matches!(
                &err,
                RotationError::StoreFailed {
                    new_key_deleted: true,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        assert_eq!(world.iam.user_keys(), vec![OLD_KEY_ID.to_string()]);
        assert!(world.events().contains(&format!("iam:DeleteAccessKey:{new_id}")));
        log.line("vault refusal: ok");
    }

    // ---- A user that already has two keys: nothing is changed. ----
    {
        let other = "AKIAAWPROTATEOTHER01";
        let world = World::new(&[OLD_KEY_ID, other], false);
        let err = world
            .rotate(created_at() + Duration::days(1))
            .expect_err("no room for a third key");
        assert!(
            matches!(err, RotationError::NoRoomForSecondKey(2)),
            "{err:?}"
        );
        assert_eq!(
            world.iam.user_keys(),
            vec![OLD_KEY_ID.to_string(), other.to_string()]
        );
        assert!(
            !world
                .events()
                .iter()
                .any(|e| e.starts_with("iam:CreateAccessKey") || e.starts_with("iam:Delete"))
        );
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        log.line("two keys: ok");
    }

    // ---- Negative control: an entry newer than the request is left alone, and nothing is called. ----
    {
        let world = World::new(&[OLD_KEY_ID], false);
        let outcome =
            world.rotate(created_at() - Duration::days(1)).expect("a no-op is not an error");
        assert_eq!(
            outcome,
            RotationOutcome::NotNeeded {
                last_change: created_at()
            }
        );
        assert!(
            world.events().is_empty(),
            "no call of any kind: {:?}",
            world.events()
        );
        assert_eq!(
            world.sts.server.captured().len() + world.iam.server.captured().len(),
            0
        );
        assert_eq!(world.vault_key_id(), OLD_KEY_ID);
        log.line("negative control (entry newer than the request): ok");
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Format-2 **object binding**: a vault object's AEAD associated data binds its
//! vault id, object id, version and tombstone flag
//! (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding").
//!
//! The relay that stores a vault's objects holds every ciphertext the vault
//! ever pushed and labels each object it serves with an id and a version. Each
//! attack test below plays one relay trick with real ciphertexts and requires
//! the reader, which opens under the labels it was served, to refuse it:
//!
//! - a stale ciphertext relabelled with a higher version (above the floor);
//! - a ciphertext moved from another object id, and from another vault;
//! - a tombstone replayed over an object created again after it;
//! - a tombstone presented as a live object, and the reverse (the flag
//!   flipped);
//! - a stale payload spliced under the current version's DEK wrap;
//! - a blob whose `FORMAT` byte was turned to the other format, opened or
//!   re-bound.
//!
//! The controls show that honest objects still seal and open, that a version
//! or KEK change re-wraps only the DEK, that a format-1 object is called one
//! only once it opens, and that a format-1 object migrated by
//! [`migrate_object`] while its vault's migration step runs opens under its
//! binding (unless the vault refuses its payload).

mod support;

use std::fs::File;
use std::io::Write;

use ah_vault_crypto::CryptoError;
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::aead::{self, AeadAlg, DEFAULT_ALG, WireFormat, wire_format};
use ah_vault_crypto::binding::{ObjectBinding, payload_digest};
use ah_vault_crypto::envelope::{
    Migration, ObjectEnvelope, migrate_object, open_object, open_secret, rebind_object_dek,
    seal_object, seal_object_with, seal_secret_with, seal_with_envelope, unwrap_dek, wrap_dek,
};
use ah_vault_crypto::vault_format::MarkerVerdict;
use proptest::prelude::*;

/// Personal vault ids: `personal:` and the vault fingerprint in hex.
const VAULT_A: &[u8] = b"personal:4f3c1e8a6b2d9c07e5f14a3b8d6c2e9f0a7b5c3d1e9f8a6b4c2d0e7f5a3b1c9d";
const VAULT_B: &[u8] = b"personal:9a1b7c5d3e2f8061a4b9c7d5e3f1a2b8c6d4e0f9a7b5c3d1e2f4a6b8c0d9e7f5";
/// Object ids as the relay labels them (sanitized single path components).
const ACCOUNT_WORK: &[u8] = b"acct_work_claude";
const ACCOUNT_HOME: &[u8] = b"acct_home_codex";

/// A registry credential payload and a deletion tombstone of the same
/// account, as `ah-registry-credential/v1` bytes. The crypto layer treats them
/// as opaque; they are realistic so a log reads like the real thing.
const LIVE_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":false,"credential":{"api_key":"sk-work-OLD-0001"}}"#;
const RECREATED_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":false,"credential":{"api_key":"sk-work-NEW-0002"}}"#;
const TOMBSTONE_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":true,"credential":null,"deleted_at":"2026-12-10T12:00:00Z"}"#;

fn logged(name: &str, body: impl FnOnce(&mut File)) {
    support::logged("object-binding", name, body);
}

/// What a reader that was served `envelope` under `labels` gets back: the
/// plaintext, or the error that refused it.
fn served(
    kek: &SymmetricKey,
    envelope: &ObjectEnvelope,
    labels: &ObjectBinding<'_>,
) -> Result<Vec<u8>, CryptoError> {
    open_object(kek, &envelope.wrapped_dek, &envelope.sealed_secret, labels)
}

/// Assert that the reader refuses `envelope` under `labels` as a plain
/// decryption failure, and log the attempt.
fn assert_refused(
    log: &mut File,
    what: &str,
    kek: &SymmetricKey,
    envelope: &ObjectEnvelope,
    labels: &ObjectBinding<'_>,
) {
    let outcome = served(kek, envelope, labels);
    writeln!(
        log,
        "{what}: {labels:?} -> {:?}",
        outcome.as_ref().map(|p| p.len())
    )
    .unwrap();
    assert!(
        matches!(outcome, Err(CryptoError::Decryption)),
        "{what}: the reader accepted the relay's labels {labels:?}: {:?}",
        outcome.map(|plaintext| String::from_utf8_lossy(&plaintext).into_owned()),
    );
}

/// The relay serves version 3's ciphertext of an account that version 4
/// deleted, labelled 5: one above the reader's floor of 4. Before format 2 the
/// AEAD did not bind the version, so the old credential opened and the deleted
/// secret came back.
#[test]
fn object_binding_refuses_a_stale_ciphertext_relabelled_with_a_higher_version() {
    logged("stale_relabelled_version", |log| {
        let umk = SymmetricKey::generate();
        let v3 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3);
        let v4 = ObjectBinding::tombstone(VAULT_A, ACCOUNT_WORK, 4);
        let old = seal_object(&umk, LIVE_PAYLOAD, &v3).unwrap();
        let deletion = seal_object(&umk, TOMBSTONE_PAYLOAD, &v4).unwrap();

        // Control: each version opens under the labels it was written with.
        assert_eq!(served(&umk, &old, &v3).unwrap(), LIVE_PAYLOAD);
        assert_eq!(served(&umk, &deletion, &v4).unwrap(), TOMBSTONE_PAYLOAD);

        // Attack: floor + 1. The reader tries live first, then tombstone.
        assert_refused(log, "v3 relabelled v5", &umk, &old, &v3.at_version(5));
        let as_tombstone = ObjectBinding::tombstone(VAULT_A, ACCOUNT_WORK, 5);
        assert_refused(log, "v3 relabelled v5 tombstone", &umk, &old, &as_tombstone);
        // Any higher number: the version is bound exactly, not as a bound.
        assert_refused(log, "v3 relabelled v1000", &umk, &old, &v3.at_version(1000));
    });
}

/// The relay serves another account's object (same vault, same UMK, same
/// version) under this account's id, whole or with its two halves mixed.
#[test]
fn object_binding_refuses_a_ciphertext_swapped_from_another_object_id() {
    logged("swapped_object_id", |log| {
        let umk = SymmetricKey::generate();
        let work = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 2);
        let home = ObjectBinding::live(VAULT_A, ACCOUNT_HOME, 2);
        let work_object = seal_object(&umk, LIVE_PAYLOAD, &work).unwrap();
        let home_object = seal_object(&umk, RECREATED_PAYLOAD, &home).unwrap();

        // Control: each object opens under its own id.
        assert_eq!(
            served(&umk, &home_object, &home).unwrap(),
            RECREATED_PAYLOAD
        );
        assert_eq!(served(&umk, &work_object, &work).unwrap(), LIVE_PAYLOAD);

        // Attack: the home account's object served as the work account.
        assert_refused(log, "home object served as work", &umk, &home_object, &work);
        // Attack: the work object's DEK wrap with the home object's payload.
        let mixed = ObjectEnvelope {
            wrapped_dek: work_object.wrapped_dek.clone(),
            sealed_secret: home_object.sealed_secret.clone(),
        };
        assert_refused(log, "work wrap + home payload", &umk, &mixed, &work);
    });
}

/// The relay serves an object of vault B to a reader of vault A. Two vaults
/// never share a KEK by design, so this test holds the KEK fixed (a Team Key
/// reused for a second team, a UMK copied into another vault) and leaves the
/// vault id as the only thing that can refuse the swap.
#[test]
fn object_binding_refuses_a_ciphertext_swapped_from_another_vault() {
    logged("swapped_vault", |log| {
        let shared_kek = SymmetricKey::generate();
        let in_b = ObjectBinding::live(VAULT_B, ACCOUNT_WORK, 1);
        let object_b = seal_object(&shared_kek, LIVE_PAYLOAD, &in_b).unwrap();

        // Control: the object opens in its own vault.
        assert_eq!(served(&shared_kek, &object_b, &in_b).unwrap(), LIVE_PAYLOAD);

        // Attack: same id, same version, same key, another vault.
        let in_a = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 1);
        assert_refused(
            log,
            "vault B object served in vault A",
            &shared_kek,
            &object_b,
            &in_a,
        );
        // The same holds between two teams.
        let team_ops = ObjectBinding::live(b"team:ops", ACCOUNT_WORK, 1);
        let team_dev = ObjectBinding::live(b"team:dev", ACCOUNT_WORK, 1);
        let ops_object = seal_object(&shared_kek, LIVE_PAYLOAD, &team_ops).unwrap();
        assert_refused(
            log,
            "team ops object served to team dev",
            &shared_kek,
            &ops_object,
            &team_dev,
        );
    });
}

/// Version 4 deleted the account, version 5 created it again (floor 5). The
/// relay replays the version-4 tombstone above the floor, or in place of
/// version 5, to delete the account again on every device.
#[test]
fn object_binding_refuses_a_tombstone_replayed_over_a_recreated_object() {
    logged("tombstone_replayed", |log| {
        let umk = SymmetricKey::generate();
        let v4 = ObjectBinding::tombstone(VAULT_A, ACCOUNT_WORK, 4);
        let v5 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 5);
        let deletion = seal_object(&umk, TOMBSTONE_PAYLOAD, &v4).unwrap();
        let recreated = seal_object(&umk, RECREATED_PAYLOAD, &v5).unwrap();

        // Control: the history opens as written.
        assert_eq!(served(&umk, &deletion, &v4).unwrap(), TOMBSTONE_PAYLOAD);
        assert_eq!(served(&umk, &recreated, &v5).unwrap(), RECREATED_PAYLOAD);

        // Attack: the tombstone at floor + 1, as a tombstone and as live.
        assert_refused(
            log,
            "v4 tombstone replayed as v6",
            &umk,
            &deletion,
            &v4.at_version(6),
        );
        let live_6 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 6);
        assert_refused(
            log,
            "v4 tombstone replayed as live v6",
            &umk,
            &deletion,
            &live_6,
        );
        // Attack: the tombstone in place of the re-created version 5.
        assert_refused(
            log,
            "v4 tombstone served as v5",
            &umk,
            &deletion,
            &v4.at_version(5),
        );
    });
}

/// The tombstone flag flipped: a tombstone presented as a live object, and a
/// live object presented as a tombstone, at their own versions.
#[test]
fn object_binding_refuses_a_flipped_tombstone_flag() {
    logged("tombstone_flag_flipped", |log| {
        let umk = SymmetricKey::generate();
        let v4 = ObjectBinding::tombstone(VAULT_A, ACCOUNT_WORK, 4);
        let v5 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 5);
        let deletion = seal_object(&umk, TOMBSTONE_PAYLOAD, &v4).unwrap();
        let live = seal_object(&umk, RECREATED_PAYLOAD, &v5).unwrap();

        assert_refused(
            log,
            "tombstone as live",
            &umk,
            &deletion,
            &v4.with_tombstone(false),
        );
        assert_refused(
            log,
            "live as tombstone",
            &umk,
            &live,
            &v5.with_tombstone(true),
        );

        // Control: under their own flags both open.
        assert_eq!(served(&umk, &deletion, &v4).unwrap(), TOMBSTONE_PAYLOAD);
        assert_eq!(served(&umk, &live, &v5).unwrap(), RECREATED_PAYLOAD);
    });
}

/// Control: honest objects seal and open under both AEAD backends, a
/// never-synced object at version 0, and a Team Key rewrap at a new version
/// re-wraps only the DEK.
#[test]
fn object_binding_control_seal_open_and_rebind() {
    logged("control_seal_open_rebind", |log| {
        let umk = SymmetricKey::generate();
        for alg in [AeadAlg::XChaCha20Poly1305, AeadAlg::Aes256Gcm] {
            let labels = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 9);
            let object = seal_object_with(alg, &umk, LIVE_PAYLOAD, &labels).unwrap();
            writeln!(
                log,
                "{alg:?}: sealed {} + {} bytes",
                object.wrapped_dek.len(),
                object.sealed_secret.len()
            )
            .unwrap();
            assert_eq!(
                wire_format(&object.wrapped_dek).unwrap(),
                WireFormat::ObjectBound
            );
            assert_eq!(
                wire_format(&object.sealed_secret).unwrap(),
                WireFormat::ObjectBound
            );
            assert_eq!(served(&umk, &object, &labels).unwrap(), LIVE_PAYLOAD);
            // A different key never opens it.
            let other = SymmetricKey::generate();
            assert!(matches!(
                served(&other, &object, &labels),
                Err(CryptoError::Decryption)
            ));
        }

        // A session credential is never synced: version 0.
        let session = ObjectBinding::live(VAULT_A, b"session_42_llm", 0);
        let local = seal_object(&umk, b"sk-session", &session).unwrap();
        assert_eq!(served(&umk, &local, &session).unwrap(), b"sk-session");
        assert_refused(
            log,
            "local object served as v1",
            &umk,
            &local,
            &session.at_version(1),
        );

        // A Team Key rewrap after a member removal, written at the next version.
        let old_team_key = SymmetricKey::generate();
        let new_team_key = SymmetricKey::generate();
        let at_7 = ObjectBinding::live(b"team:ops", ACCOUNT_WORK, 7);
        let at_8 = at_7.at_version(8);
        let shared = seal_object(&old_team_key, LIVE_PAYLOAD, &at_7).unwrap();
        let rewrapped = ObjectEnvelope {
            wrapped_dek: rebind_object_dek(
                &old_team_key,
                &new_team_key,
                &shared.wrapped_dek,
                &shared.sealed_secret,
                &at_7,
                &at_8,
            )
            .unwrap(),
            sealed_secret: shared.sealed_secret.clone(),
        };
        assert_eq!(
            served(&new_team_key, &rewrapped, &at_8).unwrap(),
            LIVE_PAYLOAD
        );
        // The rewrap is bound to version 8 only, and the old wrap stays at 7.
        assert_refused(log, "rewrap served as v7", &new_team_key, &rewrapped, &at_7);
        assert_refused(
            log,
            "rewrap served as v9",
            &new_team_key,
            &rewrapped,
            &at_7.at_version(9),
        );
        assert_eq!(served(&old_team_key, &shared, &at_7).unwrap(), LIVE_PAYLOAD);

        // A `409` retry: same key, the version moves on, the payload stays.
        let retried = rebind_object_dek(
            &new_team_key,
            &new_team_key,
            &rewrapped.wrapped_dek,
            &rewrapped.sealed_secret,
            &at_8,
            &at_8.at_version(11),
        )
        .unwrap();
        let retried = ObjectEnvelope {
            wrapped_dek: retried,
            sealed_secret: rewrapped.sealed_secret.clone(),
        };
        assert_eq!(
            served(&new_team_key, &retried, &at_8.at_version(11)).unwrap(),
            LIVE_PAYLOAD
        );

        // A rebind cannot change what the payload binds.
        for (what, to) in [
            (
                "object id",
                ObjectBinding::live(b"team:ops", ACCOUNT_HOME, 8),
            ),
            (
                "vault id",
                ObjectBinding::live(b"team:dev", ACCOUNT_WORK, 8),
            ),
            (
                "tombstone flag",
                ObjectBinding::tombstone(b"team:ops", ACCOUNT_WORK, 8),
            ),
        ] {
            let outcome = rebind_object_dek(
                &old_team_key,
                &new_team_key,
                &shared.wrapped_dek,
                &shared.sealed_secret,
                &at_7,
                &to,
            );
            writeln!(log, "rebind changing the {what}: {outcome:?}").unwrap();
            assert!(
                matches!(outcome, Err(CryptoError::InvalidParameter(_))),
                "rebind changed the {what}"
            );
        }
        // A rebind under the wrong `from` binding cannot unwrap the DEK.
        let wrong_from = at_7.at_version(6);
        assert!(matches!(
            rebind_object_dek(
                &old_team_key,
                &new_team_key,
                &shared.wrapped_dek,
                &shared.sealed_secret,
                &wrong_from,
                &at_8
            ),
            Err(CryptoError::Decryption)
        ));
    });
}

/// Control: format-1 objects (sealed by `seal_with_envelope`, which binds
/// none of the four values) are refused by the format-2 open, are re-sealed by
/// the migration, then open under their binding; the migration is idempotent.
#[test]
fn object_binding_control_migration_reseals_legacy_objects_which_then_open() {
    logged("control_migration", |log| {
        let umk = SymmetricKey::generate();
        let (legacy_wrap, legacy_payload) = seal_with_envelope(&umk, LIVE_PAYLOAD).unwrap();
        assert_eq!(wire_format(&legacy_wrap).unwrap(), WireFormat::Generic);
        assert_eq!(wire_format(&legacy_payload).unwrap(), WireFormat::Generic);
        let at_4 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4);

        // Unmigrated, the format-2 open refuses it: this is also how a format-1
        // object from the relay is refused.
        let outcome = open_object(&umk, &legacy_wrap, &legacy_payload, &at_4);
        writeln!(
            log,
            "legacy object on the bound path: {:?}",
            outcome.as_ref().map(|p| p.len())
        )
        .unwrap();
        assert!(
            matches!(outcome, Err(CryptoError::LegacyFormat)),
            "{outcome:?}"
        );

        // Migrate at the ledger version + 1 (3 + 1).
        let mut classified = Vec::new();
        let migrated = match migrate_object(
            &umk,
            &legacy_wrap,
            &legacy_payload,
            MarkerVerdict::Migrating,
            |plaintext| {
                classified.push(plaintext.to_vec());
                Ok(at_4)
            },
        )
        .unwrap()
        {
            Migration::Resealed(envelope) => envelope,
            Migration::Current => panic!("a format-1 object was reported as current"),
        };
        assert_eq!(
            classified,
            vec![LIVE_PAYLOAD.to_vec()],
            "the classifier saw the plaintext once"
        );
        assert_eq!(
            wire_format(&migrated.wrapped_dek).unwrap(),
            WireFormat::ObjectBound
        );
        assert_eq!(
            wire_format(&migrated.sealed_secret).unwrap(),
            WireFormat::ObjectBound
        );
        assert_eq!(served(&umk, &migrated, &at_4).unwrap(), LIVE_PAYLOAD);
        assert_refused(
            log,
            "migrated object served as v5",
            &umk,
            &migrated,
            &at_4.at_version(5),
        );
        assert_refused(
            log,
            "migrated object served as another id",
            &umk,
            &migrated,
            &ObjectBinding::live(VAULT_A, ACCOUNT_HOME, 4),
        );

        // Idempotent: migrating the result again changes nothing and never
        // calls the classifier.
        let again = migrate_object(
            &umk,
            &migrated.wrapped_dek,
            &migrated.sealed_secret,
            MarkerVerdict::Migrating,
            |_| panic!("a format-2 object was opened by the migration"),
        )
        .unwrap();
        assert!(matches!(again, Migration::Current));

        // A legacy tombstone keeps its flag, and a legacy AES-256-GCM payload
        // keeps its algorithm.
        let dek = SymmetricKey::generate();
        let gcm_payload = seal_secret_with(AeadAlg::Aes256Gcm, &dek, TOMBSTONE_PAYLOAD).unwrap();
        let gcm_wrap = wrap_dek(&umk, &dek).unwrap();
        let tombstone_at_6 = ObjectBinding::tombstone(VAULT_A, ACCOUNT_HOME, 6);
        let Migration::Resealed(migrated_tombstone) = migrate_object(
            &umk,
            &gcm_wrap,
            &gcm_payload,
            MarkerVerdict::Migrating,
            |plaintext| {
                // The vault reads the flag from the payload it owns.
                let is_tombstone = plaintext.windows(16).any(|w| w == b"\"tombstone\":true");
                Ok(ObjectBinding {
                    tombstone: is_tombstone,
                    ..ObjectBinding::live(VAULT_A, ACCOUNT_HOME, 6)
                })
            },
        )
        .unwrap() else {
            panic!("a format-1 tombstone was reported as current");
        };
        assert_eq!(
            migrated_tombstone.sealed_secret[3], 0x02,
            "AES-256-GCM kept"
        );
        assert_eq!(
            served(&umk, &migrated_tombstone, &tombstone_at_6).unwrap(),
            TOMBSTONE_PAYLOAD
        );
        assert_refused(
            log,
            "migrated tombstone as live",
            &umk,
            &migrated_tombstone,
            &tombstone_at_6.with_tombstone(false),
        );

        // A wrong KEK cannot migrate (nothing is re-sealed without the key).
        let stranger = SymmetricKey::generate();
        assert!(matches!(
            migrate_object(
                &stranger,
                &legacy_wrap,
                &legacy_payload,
                MarkerVerdict::Migrating,
                |_| Ok(at_4)
            ),
            Err(CryptoError::Decryption)
        ));
        // No object is written with its halves in different formats: one that
        // has them was tampered with, in either direction.
        assert!(matches!(
            migrate_object(
                &umk,
                &migrated.wrapped_dek,
                &legacy_payload,
                MarkerVerdict::Migrating,
                |_| Ok(at_4)
            ),
            Err(CryptoError::Decryption)
        ));
        assert!(matches!(
            migrate_object(
                &umk,
                &legacy_wrap,
                &migrated.sealed_secret,
                MarkerVerdict::Migrating,
                |_| Ok(at_4)
            ),
            Err(CryptoError::Decryption)
        ));
    });
}

/// Downgrade: a format-2 object whose `FORMAT` bytes the relay turned back to
/// `0x01` is an integrity failure, not a legacy object, and opens nowhere.
#[test]
fn object_binding_refuses_a_format_2_object_downgraded_to_format_1() {
    logged("downgraded_format_byte", |log| {
        let umk = SymmetricKey::generate();
        let labels = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3);
        let object = seal_object(&umk, LIVE_PAYLOAD, &labels).unwrap();
        let mut downgraded = object.clone();
        downgraded.wrapped_dek[2] = 0x01;
        downgraded.sealed_secret[2] = 0x01;

        // Both bytes say format 1, but the object does not open as one, so the
        // reader reports a decryption failure (a relay integrity alert), not an
        // object held at a legacy format.
        assert_refused(log, "downgraded object", &umk, &downgraded, &labels);
        // The header is part of the AEAD's associated data: the downgraded DEK
        // wrap fails even under the very associated data it was sealed with.
        let header_only = aead::open(
            &umk,
            &downgraded.wrapped_dek,
            &labels.dek_wrap_ad(&payload_digest(&object.sealed_secret)).unwrap(),
        );
        writeln!(
            log,
            "downgraded wrap under its own ad: {:?}",
            header_only.as_ref().map(|p| p.len())
        )
        .unwrap();
        assert!(
            matches!(header_only, Err(CryptoError::Decryption)),
            "the FORMAT byte is not authenticated: {header_only:?}"
        );
        // The migration tries it as format 1, fails, and re-seals nothing.
        let migrated = migrate_object(
            &umk,
            &downgraded.wrapped_dek,
            &downgraded.sealed_secret,
            MarkerVerdict::Migrating,
            |_| Ok(labels),
        );
        writeln!(log, "migration: {:?}", migrated.as_ref().map(|_| ())).unwrap();
        assert!(matches!(migrated, Err(CryptoError::Decryption)));
    });
}

/// A relay turns the `FORMAT` byte of a format-2 DEK wrap back to `0x01`, and a
/// device re-binds the wrap (a Team Key rewrap, a `409` retry). The re-bind
/// fails like any other wrap that does not open: a format-1 verdict is given
/// only once a pair opens with the format-1 associated data, never on the
/// strength of an unauthenticated `FORMAT` byte.
#[test]
fn object_binding_rebind_refuses_a_downgraded_wrap() {
    logged("rebind_downgraded_wrap", |log| {
        let team_key = SymmetricKey::generate();
        let at_7 = ObjectBinding::live(b"team:ops", ACCOUNT_WORK, 7);
        let at_8 = at_7.at_version(8);
        let shared = seal_object(&team_key, LIVE_PAYLOAD, &at_7).unwrap();
        let mut downgraded_wrap = shared.wrapped_dek.clone();
        downgraded_wrap[2] = 0x01;

        let outcome = rebind_object_dek(
            &team_key,
            &team_key,
            &downgraded_wrap,
            &shared.sealed_secret,
            &at_7,
            &at_8,
        );
        writeln!(
            log,
            "rebind of a downgraded wrap: {:?}",
            outcome.as_ref().map(|_| ())
        )
        .unwrap();
        assert!(
            matches!(outcome, Err(CryptoError::Decryption)),
            "the rebind gave an unauthenticated verdict: {:?}",
            outcome.as_ref().map(|_| ())
        );
        // Control: the wrap as written re-binds, and opens at version 8.
        let rebound = ObjectEnvelope {
            wrapped_dek: rebind_object_dek(
                &team_key,
                &team_key,
                &shared.wrapped_dek,
                &shared.sealed_secret,
                &at_7,
                &at_8,
            )
            .unwrap(),
            sealed_secret: shared.sealed_secret.clone(),
        };
        assert_eq!(served(&team_key, &rebound, &at_8).unwrap(), LIVE_PAYLOAD);
    });
}

/// Upgrade: blobs sealed in the generic format with the binding encodings as
/// their associated data, whose `FORMAT` bytes are then turned to `0x02`. Only
/// the authenticated header tells them from a format-2 object, and it does.
#[test]
fn object_binding_refuses_a_format_1_blob_relabelled_as_format_2() {
    logged("upgraded_format_byte", |log| {
        let umk = SymmetricKey::generate();
        let labels = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3);
        let dek = SymmetricKey::generate();
        let payload = aead::seal(
            DEFAULT_ALG,
            &dek,
            LIVE_PAYLOAD,
            &labels.payload_ad().unwrap(),
        )
        .unwrap();
        let mut upgraded_payload = payload.clone();
        upgraded_payload[2] = 0x02;
        // The wrap binds the digest a reader computes over the payload it is
        // served, so only the authenticated header is left to refuse the pair.
        let wrap_ad = labels.dek_wrap_ad(&payload_digest(&upgraded_payload)).unwrap();
        let wrap = aead::seal(DEFAULT_ALG, &umk, dek.as_bytes(), &wrap_ad).unwrap();
        // Control: in the format they were sealed in, both open.
        assert_eq!(aead::open(&umk, &wrap, &wrap_ad).unwrap(), dek.as_bytes());
        assert_eq!(
            aead::open(&dek, &payload, &labels.payload_ad().unwrap()).unwrap(),
            LIVE_PAYLOAD
        );

        let mut upgraded = ObjectEnvelope {
            wrapped_dek: wrap,
            sealed_secret: upgraded_payload,
        };
        upgraded.wrapped_dek[2] = 0x02;
        assert_refused(
            log,
            "format-1 blobs relabelled 0x02",
            &umk,
            &upgraded,
            &labels,
        );
    });
}

/// A relay serves the current version's DEK wrap with an older version's
/// payload, or the reverse. Each DEK wrap yields its own version's DEK, so
/// neither splice opens: the version binding of the DEK wrap reaches the
/// payload only because every content write uses a fresh DEK.
#[test]
fn object_binding_refuses_a_stale_payload_under_a_current_dek_wrap() {
    logged("stale_payload_splice", |log| {
        let umk = SymmetricKey::generate();
        let v3 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3);
        let v5 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 5);
        let old = seal_object(&umk, LIVE_PAYLOAD, &v3).unwrap();
        let current = seal_object(&umk, RECREATED_PAYLOAD, &v5).unwrap();

        // Control: each version opens whole.
        assert_eq!(served(&umk, &old, &v3).unwrap(), LIVE_PAYLOAD);
        assert_eq!(served(&umk, &current, &v5).unwrap(), RECREATED_PAYLOAD);

        let stale_under_current = ObjectEnvelope {
            wrapped_dek: current.wrapped_dek.clone(),
            sealed_secret: old.sealed_secret.clone(),
        };
        assert_refused(
            log,
            "v5 wrap + v3 payload served as v5",
            &umk,
            &stale_under_current,
            &v5,
        );
        let current_under_old = ObjectEnvelope {
            wrapped_dek: old.wrapped_dek.clone(),
            sealed_secret: current.sealed_secret.clone(),
        };
        assert_refused(
            log,
            "v3 wrap + v5 payload served as v3",
            &umk,
            &current_under_old,
            &v3,
        );
    });
}

/// A format-1 object is reported as one only once it opens under the KEK; a
/// format-2 blob is refused by every format-1 path.
#[test]
fn object_binding_control_format_1_is_reported_only_once_it_opens() {
    logged("legacy_verdict", |log| {
        let umk = SymmetricKey::generate();
        let at_4 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4);
        let (legacy_wrap, legacy_payload) = seal_with_envelope(&umk, LIVE_PAYLOAD).unwrap();
        let current = seal_object(&umk, LIVE_PAYLOAD, &at_4).unwrap();

        // A genuine format-1 object of this vault: held at a legacy format.
        let legacy = ObjectEnvelope {
            wrapped_dek: legacy_wrap.clone(),
            sealed_secret: legacy_payload.clone(),
        };
        let verdict = served(&umk, &legacy, &at_4);
        writeln!(
            log,
            "genuine format 1: {:?}",
            verdict.as_ref().map(|p| p.len())
        )
        .unwrap();
        assert!(
            matches!(verdict, Err(CryptoError::LegacyFormat)),
            "{verdict:?}"
        );
        // The same object under another vault's KEK does not open as format 1
        // either: a decryption failure.
        assert_refused(
            log,
            "format 1 under another KEK",
            &SymmetricKey::generate(),
            &legacy,
            &at_4,
        );
        // A format-1 payload with another object's format-1 DEK wrap.
        let (other_wrap, _) = seal_with_envelope(&umk, RECREATED_PAYLOAD).unwrap();
        let spliced = ObjectEnvelope {
            wrapped_dek: other_wrap,
            sealed_secret: legacy_payload.clone(),
        };
        assert_refused(log, "format-1 splice", &umk, &spliced, &at_4);

        // Halves in different formats, in both directions.
        let new_wrap_old_payload = ObjectEnvelope {
            wrapped_dek: current.wrapped_dek.clone(),
            sealed_secret: legacy_payload.clone(),
        };
        assert_refused(
            log,
            "format-2 wrap + format-1 payload",
            &umk,
            &new_wrap_old_payload,
            &at_4,
        );
        let old_wrap_new_payload = ObjectEnvelope {
            wrapped_dek: legacy_wrap.clone(),
            sealed_secret: current.sealed_secret.clone(),
        };
        assert_refused(
            log,
            "format-1 wrap + format-2 payload",
            &umk,
            &old_wrap_new_payload,
            &at_4,
        );

        // The format-1 paths refuse format-2 blobs before decrypting anything.
        for (what, outcome) in [
            (
                "aead::open of a format-2 wrap",
                aead::open(
                    &umk,
                    &current.wrapped_dek,
                    &at_4.dek_wrap_ad(&payload_digest(&current.sealed_secret)).unwrap(),
                )
                .map(|_| ()),
            ),
            (
                "unwrap_dek of a format-2 wrap",
                unwrap_dek(&umk, &current.wrapped_dek).map(|_| ()),
            ),
        ] {
            writeln!(log, "{what}: {outcome:?}").unwrap();
            assert!(
                matches!(outcome, Err(CryptoError::MalformedInput(_))),
                "{what}: {outcome:?}"
            );
        }
        // Whatever DEK a format-1 path might hold, a format-2 payload is not
        // opened as format 1.
        let any_dek = SymmetricKey::generate();
        assert!(matches!(
            open_secret(&any_dek, &current.sealed_secret),
            Err(CryptoError::MalformedInput(_))
        ));
    });
}

/// The vault refuses to migrate a payload that does not belong to the object
/// (another account's payload under this id): the migration returns its error
/// and re-seals nothing. The vault decides only on authenticated plaintext.
#[test]
fn object_binding_control_migration_seals_nothing_the_vault_refuses() {
    logged("migration_refused", |log| {
        let umk = SymmetricKey::generate();
        let (legacy_wrap, legacy_payload) = seal_with_envelope(&umk, LIVE_PAYLOAD).unwrap();
        let mut seen = Vec::new();
        let outcome = migrate_object(
            &umk,
            &legacy_wrap,
            &legacy_payload,
            MarkerVerdict::Migrating,
            |plaintext| {
                seen.push(plaintext.to_vec());
                Err(CryptoError::InvalidParameter(
                    "the payload names another object",
                ))
            },
        );
        writeln!(log, "refused payload: {outcome:?}").unwrap();
        assert!(
            matches!(
                outcome,
                Err(CryptoError::InvalidParameter(
                    "the payload names another object"
                ))
            ),
            "{outcome:?}"
        );
        assert_eq!(seen, vec![LIVE_PAYLOAD.to_vec()]);

        // A tampered format-1 object never reaches the vault's check.
        let mut tampered = legacy_payload.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        let outcome = migrate_object(
            &umk,
            &legacy_wrap,
            &tampered,
            MarkerVerdict::Migrating,
            |_| panic!("the migration showed the vault a tampered payload"),
        );
        writeln!(log, "tampered payload: {:?}", outcome.as_ref().map(|_| ())).unwrap();
        assert!(matches!(outcome, Err(CryptoError::Decryption)));
    });
}

/// Known-answer vectors of the spec's encodings, and the refusal of empty ids.
#[test]
fn object_binding_known_answer_vectors() {
    logged("known_answer_vectors", |log| {
        let live = ObjectBinding::live(b"team:ops", ACCOUNT_WORK, 7);
        // SHA-256("abc"), the FIPS 180-2 example, stands in for the digest of
        // a payload blob.
        let digest = payload_digest(b"abc");
        assert_eq!(
            hex(&digest),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dek_wrap_ad = hex(&live.dek_wrap_ad(&digest).unwrap());
        let payload_ad = hex(&live.payload_ad().unwrap());
        writeln!(
            log,
            "dek_wrap_ad = {dek_wrap_ad}\npayload_ad = {payload_ad}"
        )
        .unwrap();
        assert_eq!(
            dek_wrap_ad,
            concat!(
                "41482f7661756c742f64656b2d777261702f7632",
                "0000000000000008",
                "7465616d3a6f7073",
                "0000000000000010",
                "616363745f776f726b5f636c61756465",
                "0000000000000007",
                "00",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
        );
        assert_eq!(
            payload_ad,
            concat!(
                "41482f7661756c742f7365637265742f7632",
                "0000000000000008",
                "7465616d3a6f7073",
                "0000000000000010",
                "616363745f776f726b5f636c61756465",
                "00"
            )
        );
        let tombstone = live.with_tombstone(true);
        // The tombstone byte comes just before the 32-byte (64 hex digit)
        // digest in the DEK wrap, and last in the payload.
        let (wrap_head, wrap_digest) = dek_wrap_ad.split_at(dek_wrap_ad.len() - 64);
        assert_eq!(
            hex(&tombstone.dek_wrap_ad(&digest).unwrap()),
            format!("{}01{wrap_digest}", &wrap_head[..wrap_head.len() - 2])
        );
        assert_eq!(
            hex(&tombstone.payload_ad().unwrap()),
            format!("{}01", &payload_ad[..payload_ad.len() - 2])
        );

        let umk = SymmetricKey::generate();
        for (what, empty) in [
            ("vault id", ObjectBinding::live(b"", ACCOUNT_WORK, 1)),
            ("object id", ObjectBinding::live(VAULT_A, b"", 1)),
        ] {
            let outcome = seal_object(&umk, LIVE_PAYLOAD, &empty);
            writeln!(log, "empty {what}: {:?}", outcome.as_ref().map(|_| ())).unwrap();
            assert!(
                matches!(outcome, Err(CryptoError::InvalidParameter(_))),
                "empty {what} accepted"
            );
            assert!(matches!(
                empty.dek_wrap_ad(&digest),
                Err(CryptoError::InvalidParameter(_))
            ));
        }
    });
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn binding_strategy() -> impl Strategy<Value = (Vec<u8>, Vec<u8>, u64, bool)> {
    (
        prop::collection::vec(any::<u8>(), 1..12),
        prop::collection::vec(any::<u8>(), 1..12),
        prop_oneof![Just(0u64), 1u64..8, Just(u64::MAX)],
        any::<bool>(),
    )
}

/// One change to a binding: a single field, or one byte moved across the
/// boundary between the vault id and the object id (both change, their
/// concatenation does not).
#[derive(Clone, Debug)]
enum OneChange {
    VaultId(Vec<u8>),
    ObjectId(Vec<u8>),
    Version(u64),
    Tombstone,
    BoundaryShift,
}

fn one_change_strategy() -> impl Strategy<Value = OneChange> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 1..12).prop_map(OneChange::VaultId),
        prop::collection::vec(any::<u8>(), 1..12).prop_map(OneChange::ObjectId),
        prop_oneof![Just(0u64), 1u64..10, Just(u64::MAX), any::<u64>()]
            .prop_map(OneChange::Version),
        Just(OneChange::Tombstone),
        Just(OneChange::BoundaryShift),
    ]
}

/// Apply `change` to `(vault id, object id, version, tombstone)`, or `None`
/// when it would not change anything (or leave an id empty).
fn changed(
    sealed: &(Vec<u8>, Vec<u8>, u64, bool),
    change: &OneChange,
) -> Option<(Vec<u8>, Vec<u8>, u64, bool)> {
    let mut served = sealed.clone();
    match change {
        OneChange::VaultId(id) => served.0 = id.clone(),
        OneChange::ObjectId(id) => served.1 = id.clone(),
        OneChange::Version(version) => served.2 = *version,
        OneChange::Tombstone => served.3 = !served.3,
        OneChange::BoundaryShift => {
            let byte = served.0.pop()?;
            served.1.insert(0, byte);
        }
    }
    (served != *sealed && !served.0.is_empty()).then_some(served)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// A sealed object opens under exactly the binding it was sealed with, and
    /// distinct bindings never share an encoding.
    #[test]
    fn proptest_object_binding_opens_only_under_its_own_binding(
        sealed_as in binding_strategy(),
        served_as in binding_strategy(),
        plaintext in prop::collection::vec(any::<u8>(), 0..96),
    ) {
        let sealed_binding = ObjectBinding {
            vault_id: &sealed_as.0, object_id: &sealed_as.1, version: sealed_as.2, tombstone: sealed_as.3,
        };
        let served_binding = ObjectBinding {
            vault_id: &served_as.0, object_id: &served_as.1, version: served_as.2, tombstone: served_as.3,
        };
        let kek = SymmetricKey::from_bytes([0x5a; 32]);
        let object = seal_object(&kek, &plaintext, &sealed_binding).unwrap();
        prop_assert_eq!(served(&kek, &object, &sealed_binding).unwrap(), plaintext);
        let digest = payload_digest(&object.sealed_secret);
        if sealed_as != served_as {
            prop_assert!(sealed_binding.dek_wrap_ad(&digest).unwrap() != served_binding.dek_wrap_ad(&digest).unwrap());
            prop_assert!(served(&kek, &object, &served_binding).is_err());
        }
        if (&sealed_as.0, &sealed_as.1, sealed_as.3) != (&served_as.0, &served_as.1, served_as.3) {
            prop_assert!(sealed_binding.payload_ad().unwrap() != served_binding.payload_ad().unwrap());
        }
    }

    /// Changing exactly one bound value (or moving the vault id / object id
    /// boundary) changes the encoding and refuses the object, whichever value
    /// it is.
    #[test]
    fn proptest_object_binding_refuses_any_single_changed_value(
        sealed_as in binding_strategy(),
        change in one_change_strategy(),
        plaintext in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        let served_as = changed(&sealed_as, &change);
        prop_assume!(served_as.is_some());
        let served_as = served_as.unwrap();
        let sealed_binding = ObjectBinding {
            vault_id: &sealed_as.0, object_id: &sealed_as.1, version: sealed_as.2, tombstone: sealed_as.3,
        };
        let served_binding = ObjectBinding {
            vault_id: &served_as.0, object_id: &served_as.1, version: served_as.2, tombstone: served_as.3,
        };
        let kek = SymmetricKey::from_bytes([0xa5; 32]);
        let object = seal_object(&kek, &plaintext, &sealed_binding).unwrap();
        prop_assert_eq!(served(&kek, &object, &sealed_binding).unwrap(), plaintext);
        let digest = payload_digest(&object.sealed_secret);
        prop_assert!(sealed_binding.dek_wrap_ad(&digest).unwrap() != served_binding.dek_wrap_ad(&digest).unwrap());
        if !matches!(change, OneChange::Version(_)) {
            prop_assert!(sealed_binding.payload_ad().unwrap() != served_binding.payload_ad().unwrap());
        }
        let outcome = served(&kek, &object, &served_binding);
        prop_assert!(
            matches!(outcome, Err(CryptoError::Decryption)),
            "{:?} opened under {:?}: {:?}", change, served_binding, outcome.map(|p| p.len())
        );
    }
}

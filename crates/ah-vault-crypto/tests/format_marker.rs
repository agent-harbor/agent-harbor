// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-vault **format marker** and the explicit migration step
//! (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding", "The
//! migration step").
//!
//! A device migrates a vault only when its user runs the step: it writes the
//! running marker, re-seals the format-1 objects at rest ([`migrate_object`],
//! which re-seals only while the marker is running), and then writes the
//! completed marker ([`seal_format_marker`]). Outside the running step a
//! format-1 object is never re-sealed: after the step, and wherever the device
//! fails closed, it is refused as a format downgrade, so an older release or a
//! relay cannot refill the vault with objects that a later re-seal would
//! certify.
//!
//! - a format-1 object appearing after the migration is refused, not opened,
//!   checked or re-sealed;
//! - after the migration, with the marker lost or its file unreadable, the
//!   step run again cannot start, and refuses a planted format-1 object;
//! - no marker while a format-2 object at rest opens under the version its
//!   file records fails closed;
//! - a blob whose `FORMAT` byte says format 2 but that does not open is no
//!   evidence of a migration;
//! - a marker that was altered, belongs to another vault, was sealed under
//!   another key or holds another plaintext, and a markers file that cannot be
//!   read, fail closed.
//!
//! The controls walk the step from an unmigrated vault through an interrupted
//! step to a migrated one, and show that only an explicit adoption takes a
//! format-1 object over afterwards.

mod support;

use std::cell::Cell;
use std::fs::File;
use std::io::Write;

use ah_vault_crypto::CryptoError;
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::aead::{self, DEFAULT_ALG, WireFormat, wire_format};
use ah_vault_crypto::binding::ObjectBinding;
use ah_vault_crypto::envelope::{
    Migration, ObjectEnvelope, adopt_object, migrate_object, open_object, seal_object,
    seal_with_envelope,
};
use ah_vault_crypto::vault_format::{
    FORMAT_MARKER_AD_PREFIX, MarkerRecord, MarkerVerdict, MigrationStep, ObjectAtRest, VaultFormat,
    read_format_marker, seal_format_marker,
};

/// The vault ids of two personal vaults (`personal:` + vault fingerprint).
const VAULT_A: &[u8] = b"personal:4f3c1e8a6b2d9c07e5f14a3b8d6c2e9f0a7b5c3d1e9f8a6b4c2d0e7f5a3b1c9d";
const VAULT_B: &[u8] = b"personal:9a1b7c5d3e2f8061a4b9c7d5e3f1a2b8c6d4e0f9a7b5c3d1e2f4a6b8c0d9e7f5";
const ACCOUNT_WORK: &[u8] = b"acct_work_claude";
const ACCOUNT_HOME: &[u8] = b"acct_home_claude";
const OLD_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":false,"credential":{"api_key":"sk-work-OLD-0001"}}"#;
const NEW_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":false,"credential":{"api_key":"sk-work-NEW-0002"}}"#;
const HOME_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":false,"credential":{"api_key":"sk-home-0001"}}"#;
const TOMBSTONE_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":true}"#;

fn logged(name: &str, body: impl FnOnce(&mut File)) {
    support::logged("format_marker", name, body);
}

/// A format-1 object as an older release writes it.
fn format_1_object(umk: &SymmetricKey, plaintext: &[u8]) -> ObjectEnvelope {
    let (wrapped_dek, sealed_secret) = seal_with_envelope(umk, plaintext).unwrap();
    ObjectEnvelope {
        wrapped_dek,
        sealed_secret,
    }
}

/// `"AH/vault/format-marker/v1" ‖ u64be(len(vault_id)) ‖ vault_id`, built here
/// independently of the crate so the tests can seal markers it would not.
fn marker_ad(vault_id: &[u8]) -> Vec<u8> {
    let mut ad = FORMAT_MARKER_AD_PREFIX.to_vec();
    ad.extend_from_slice(&(vault_id.len() as u64).to_be_bytes());
    ad.extend_from_slice(vault_id);
    ad
}

/// The object file of `object_id`, recording `version`, holding `object`.
fn at_rest<'a>(object_id: &'a [u8], version: u64, object: &'a ObjectEnvelope) -> ObjectAtRest<'a> {
    ObjectAtRest {
        object_id,
        version,
        wrapped_dek: &object.wrapped_dek,
        sealed_secret: &object.sealed_secret,
    }
}

/// The verdict for a personal vault, whose objects are sealed under the UMK
/// that seals its marker.
fn verdict_of(
    umk: &SymmetricKey,
    vault_id: &[u8],
    record: MarkerRecord<'_>,
    objects: &[ObjectAtRest<'_>],
) -> MarkerVerdict {
    read_format_marker(umk, vault_id, record, umk, objects.iter().copied())
}

/// The migration step as the client runs it on a vault that is not migrated:
/// the running marker, each format-1 object re-sealed under the binding the
/// vault returns for it, then the completed marker. Returns the completed
/// marker and the re-sealed objects, in order.
fn run_step(
    umk: &SymmetricKey,
    vault_id: &[u8],
    objects: &[(&ObjectEnvelope, ObjectBinding<'_>)],
) -> (Vec<u8>, Vec<ObjectEnvelope>) {
    let running = seal_format_marker(
        umk,
        vault_id,
        MigrationStep::Running,
        MarkerVerdict::NotMigrated,
    )
    .unwrap();
    let during = verdict_of(umk, vault_id, MarkerRecord::Present(&running), &[]);
    assert_eq!(during, MarkerVerdict::Migrating);
    let resealed = objects
        .iter()
        .map(|(object, binding)| {
            match migrate_object(
                umk,
                &object.wrapped_dek,
                &object.sealed_secret,
                during,
                |_| Ok(*binding),
            )
            .unwrap()
            {
                Migration::Resealed(envelope) => envelope,
                Migration::Current => panic!("the step did not re-seal a format-1 object"),
            }
        })
        .collect();
    let complete = seal_format_marker(umk, vault_id, MigrationStep::Complete, during).unwrap();
    (complete, resealed)
}

/// How a call of [`migrate_object`] on a format-1 object came out.
fn step_outcome(outcome: &ah_vault_crypto::Result<Migration>) -> &'static str {
    match outcome {
        Ok(Migration::Resealed(_)) => "re-sealed",
        Ok(Migration::Current) => "current",
        Err(CryptoError::InvalidParameter(_)) => "step not started",
        Err(CryptoError::FormatDowngrade) => "format downgrade",
        Err(_) => "other error",
    }
}

/// After the migration step, an older release on the same machine writes a
/// format-1 object over a migrated one (or installs a format-1 copy the relay
/// served it). The step, run again or run by anything that walks the objects
/// at rest, must refuse it as a format downgrade: not open it, not ask for a
/// binding, not re-seal it. Re-sealing it on sight would certify whatever
/// version the relay chose, and the vault would push it.
///
/// Only the running step re-seals a format-1 object: before the step starts
/// (it starts by writing its running marker) the re-seal is refused as a
/// misuse, and after it, or wherever the device fails closed, as a format
/// downgrade. Neither opens the object or asks for a binding.
#[test]
fn format_marker_refuses_a_format_1_object_after_migration() {
    logged("format_1_after_migration", |log| {
        let umk = SymmetricKey::generate();
        let marker = seal_format_marker(
            &umk,
            VAULT_A,
            MigrationStep::Complete,
            MarkerVerdict::Migrating,
        )
        .unwrap();
        let verdict = verdict_of(&umk, VAULT_A, MarkerRecord::Present(&marker), &[]);
        writeln!(log, "verdict with the marker: {verdict:?}").unwrap();
        assert_eq!(verdict, MarkerVerdict::Migrated);

        // An authentic format-1 object (it opens under the UMK), so only the
        // marker can stop it.
        let planted = format_1_object(&umk, OLD_PAYLOAD);
        let asked = Cell::new(false);
        let outcome = migrate_object(
            &umk,
            &planted.wrapped_dek,
            &planted.sealed_secret,
            verdict,
            |_| {
                asked.set(true);
                Ok(ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 8))
            },
        );
        writeln!(
            log,
            "migration of a format-1 object on a migrated vault: {}, binding asked: {}",
            step_outcome(&outcome),
            asked.get()
        )
        .unwrap();
        assert!(
            matches!(outcome, Err(CryptoError::FormatDowngrade)),
            "a format-1 object was accepted after the migration: {}",
            step_outcome(&outcome)
        );
        assert!(!asked.get(), "the step looked at the planted object");

        // The ordinary open reports it as format 1, which the migrated vault
        // refuses; it never opens as a current object.
        assert!(matches!(
            open_object(
                &umk,
                &planted.wrapped_dek,
                &planted.sealed_secret,
                &ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 8),
            ),
            Err(CryptoError::LegacyFormat)
        ));

        for (step_verdict, expected) in [
            (MarkerVerdict::Migrating, "re-sealed"),
            (MarkerVerdict::NotMigrated, "step not started"),
            (MarkerVerdict::Migrated, "format downgrade"),
            (MarkerVerdict::Missing, "format downgrade"),
            (MarkerVerdict::Invalid, "format downgrade"),
        ] {
            let asked = Cell::new(false);
            let outcome = migrate_object(
                &umk,
                &planted.wrapped_dek,
                &planted.sealed_secret,
                step_verdict,
                |_| {
                    asked.set(true);
                    Ok(ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 8))
                },
            );
            writeln!(
                log,
                "step under {step_verdict:?}: {}, binding asked: {}",
                step_outcome(&outcome),
                asked.get()
            )
            .unwrap();
            assert_eq!(
                step_outcome(&outcome),
                expected,
                "a format-1 object under {step_verdict:?}"
            );
            assert_eq!(
                asked.get(),
                expected == "re-sealed",
                "the binding was asked for under {step_verdict:?}"
            );
        }
    });
}

/// After the step completed, the markers file is lost or can no longer be
/// read, and an older release on the same machine writes a format-1 copy over
/// one migrated object (an older version the relay served it). The device
/// fails closed on the other object, still at rest in format 2, and the step
/// run again must neither start (a running marker would let it re-seal the
/// planted copy, certifying whatever version the relay chose) nor re-seal the
/// copy: it refuses it as a format downgrade without opening it or asking for
/// a binding. Only an adoption that names the object, logged, takes it over,
/// and the completed marker is then written again.
#[test]
fn format_marker_lost_after_migration_refuses_a_planted_format_1_object() {
    logged("lost_marker_planted_object", |log| {
        let umk = SymmetricKey::generate();
        let work = format_1_object(&umk, NEW_PAYLOAD);
        let home = format_1_object(&umk, HOME_PAYLOAD);
        // The ledger holds the work object at version 3, and not the home one.
        let work_at_4 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4);
        let home_at_0 = ObjectBinding::live(VAULT_A, ACCOUNT_HOME, 0);
        let (_complete, resealed) =
            run_step(&umk, VAULT_A, &[(&work, work_at_4), (&home, home_at_0)]);

        let planted = format_1_object(&umk, OLD_PAYLOAD);
        let objects = [
            at_rest(ACCOUNT_WORK, 4, &planted),
            at_rest(ACCOUNT_HOME, 0, &resealed[1]),
        ];
        for (what, record) in [
            ("the markers file is lost", MarkerRecord::Absent),
            ("the markers file cannot be read", MarkerRecord::Unreadable),
        ] {
            let verdict = verdict_of(&umk, VAULT_A, record, &objects);
            writeln!(log, "{what}: {verdict:?}, alert {}", verdict.is_alert()).unwrap();
            assert!(
                verdict.is_alert(),
                "{what}: the device did not fail closed: {verdict:?}"
            );
            assert_eq!(verdict.vault_format(), VaultFormat::Format2);

            let restart = seal_format_marker(&umk, VAULT_A, MigrationStep::Running, verdict);
            writeln!(
                log,
                "{what}: running marker: {:?}",
                restart.as_ref().map(|_| ())
            )
            .unwrap();
            assert!(
                matches!(restart, Err(CryptoError::InvalidParameter(_))),
                "{what}: the step started again on a device that fails closed"
            );

            let asked = Cell::new(false);
            let outcome = migrate_object(
                &umk,
                &planted.wrapped_dek,
                &planted.sealed_secret,
                verdict,
                |_| {
                    asked.set(true);
                    Ok(ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 5))
                },
            );
            writeln!(
                log,
                "{what}: the step run again on the planted copy: {}, binding asked: {}",
                step_outcome(&outcome),
                asked.get()
            )
            .unwrap();
            assert!(
                matches!(outcome, Err(CryptoError::FormatDowngrade)),
                "{what}: the step run again took the planted copy over: {}",
                step_outcome(&outcome)
            );
            assert!(!asked.get(), "{what}: the step looked at the planted copy");

            // The object the step migrated is left as it is.
            assert!(matches!(
                migrate_object(
                    &umk,
                    &resealed[1].wrapped_dek,
                    &resealed[1].sealed_secret,
                    verdict,
                    |_| -> ah_vault_crypto::Result<ObjectBinding<'static>> {
                        panic!("a format-2 object is not re-sealed")
                    },
                ),
                Ok(Migration::Current)
            ));
        }

        // The remedy: the user adopts the copy, which the client names (object
        // and version) and logs, at the ledger's version + 1, and the client
        // then writes the completed marker again.
        let failed_closed = verdict_of(&umk, VAULT_A, MarkerRecord::Absent, &objects);
        let at_5 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 5);
        let adopted = adopt_object(
            &umk,
            &planted.wrapped_dek,
            &planted.sealed_secret,
            |plaintext| {
                writeln!(
                    log,
                    "adoption confirmed: object {} at version 5",
                    String::from_utf8_lossy(ACCOUNT_WORK)
                )
                .unwrap();
                assert_eq!(plaintext, OLD_PAYLOAD);
                Ok(at_5)
            },
        )
        .unwrap();
        assert_eq!(
            open_object(&umk, &adopted.wrapped_dek, &adopted.sealed_secret, &at_5).unwrap(),
            OLD_PAYLOAD
        );
        let written_again =
            seal_format_marker(&umk, VAULT_A, MigrationStep::Complete, failed_closed).unwrap();
        assert_eq!(
            verdict_of(
                &umk,
                VAULT_A,
                MarkerRecord::Present(&written_again),
                &objects
            ),
            MarkerVerdict::Migrated
        );
    });
}

/// The marker file was deleted (or lost in a copy of the vault directory),
/// but an object of the vault at rest opens in format 2 under the version its
/// file records, live or as a tombstone. The device must treat the vault as
/// migrated and alert, never fall back to format 1.
#[test]
fn format_marker_missing_with_format_2_objects_at_rest_fails_closed() {
    logged("missing_marker", |log| {
        let umk = SymmetricKey::generate();
        let live = seal_object(
            &umk,
            OLD_PAYLOAD,
            &ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3),
        )
        .unwrap();
        let tombstone = seal_object(
            &umk,
            TOMBSTONE_PAYLOAD,
            &ObjectBinding::tombstone(VAULT_A, ACCOUNT_HOME, 5),
        )
        .unwrap();
        let legacy = format_1_object(&umk, HOME_PAYLOAD);

        for (what, objects) in [
            ("a live object", vec![at_rest(ACCOUNT_WORK, 3, &live)]),
            ("a tombstone", vec![at_rest(ACCOUNT_HOME, 5, &tombstone)]),
            (
                "a format-1 object and a format-2 one",
                vec![
                    at_rest(ACCOUNT_HOME, 2, &legacy),
                    at_rest(ACCOUNT_WORK, 3, &live),
                ],
            ),
        ] {
            let verdict = verdict_of(&umk, VAULT_A, MarkerRecord::Absent, &objects);
            writeln!(
                log,
                "no marker, {what} at rest: {verdict:?}, {:?}, alert {}",
                verdict.vault_format(),
                verdict.is_alert()
            )
            .unwrap();
            assert_eq!(verdict, MarkerVerdict::Missing, "{what}");
            assert_eq!(verdict.vault_format(), VaultFormat::Format2);
            assert!(verdict.is_alert());
        }
    });
}

/// A blob whose `FORMAT` byte (byte 2 of its header) says format 2 proves
/// nothing until it opens: anyone who can write a file can write that byte.
/// Planted at rest in a vault without a marker, such a blob must leave the
/// vault not migrated, so a planted file cannot push a device into failing
/// closed. Only an object that opens under the vault, its object id and the
/// version its file records counts.
#[test]
fn format_marker_a_format_byte_that_does_not_open_is_no_evidence() {
    logged("raw_format_byte", |log| {
        let umk = SymmetricKey::generate();
        let genuine = seal_object(
            &umk,
            OLD_PAYLOAD,
            &ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4),
        )
        .unwrap();

        let mut relabelled = format_1_object(&umk, OLD_PAYLOAD);
        relabelled.wrapped_dek[2] = 0x02;
        relabelled.sealed_secret[2] = 0x02;
        let mut garbage = genuine.clone();
        for byte in garbage.wrapped_dek[4..].iter_mut().chain(garbage.sealed_secret[4..].iter_mut())
        {
            *byte ^= 0x5a;
        }
        let other_vault = seal_object(
            &umk,
            OLD_PAYLOAD,
            &ObjectBinding::live(VAULT_B, ACCOUNT_WORK, 4),
        )
        .unwrap();
        let other_key = seal_object(
            &SymmetricKey::generate(),
            OLD_PAYLOAD,
            &ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4),
        )
        .unwrap();

        for (what, object) in [
            (
                "a format-1 object relabelled as format 2",
                at_rest(ACCOUNT_WORK, 4, &relabelled),
            ),
            (
                "garbage behind a format-2 header",
                at_rest(ACCOUNT_WORK, 4, &garbage),
            ),
            (
                "another vault's object",
                at_rest(ACCOUNT_WORK, 4, &other_vault),
            ),
            (
                "an object sealed under another key",
                at_rest(ACCOUNT_WORK, 4, &other_key),
            ),
            (
                "an object at a version its file does not record",
                at_rest(ACCOUNT_WORK, 5, &genuine),
            ),
            (
                "an object filed under another object id",
                at_rest(ACCOUNT_HOME, 4, &genuine),
            ),
        ] {
            // The raw byte says format 2 for both blobs.
            assert_eq!(
                wire_format(object.wrapped_dek).unwrap(),
                WireFormat::ObjectBound,
                "{what}"
            );
            assert_eq!(
                wire_format(object.sealed_secret).unwrap(),
                WireFormat::ObjectBound,
                "{what}"
            );
            let verdict = verdict_of(&umk, VAULT_A, MarkerRecord::Absent, &[object]);
            writeln!(log, "no marker, {what} at rest: {verdict:?}").unwrap();
            assert_eq!(
                verdict,
                MarkerVerdict::NotMigrated,
                "{what} was counted as evidence of a migration"
            );
        }

        // Control: the genuine object, filed at its version, is evidence.
        assert_eq!(
            verdict_of(
                &umk,
                VAULT_A,
                MarkerRecord::Absent,
                &[at_rest(ACCOUNT_WORK, 4, &genuine)]
            ),
            MarkerVerdict::Missing
        );
    });
}

/// A marker that does not prove the step ran on this vault under this key
/// fails closed: altered, copied from another vault, sealed under another key,
/// holding another plaintext, truncated, or read for an empty vault id. So
/// does a markers file that cannot be read: it is an invalid marker for every
/// vault, never "no marker".
#[test]
fn format_marker_tampered_or_foreign_fails_closed() {
    logged("tampered_marker", |log| {
        let umk = SymmetricKey::generate();
        let marker = seal_format_marker(
            &umk,
            VAULT_A,
            MigrationStep::Complete,
            MarkerVerdict::Migrating,
        )
        .unwrap();
        let format_2_object = seal_object(
            &umk,
            OLD_PAYLOAD,
            &ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3),
        )
        .unwrap();

        let mut flipped = marker.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        let other_vault = seal_format_marker(
            &umk,
            VAULT_B,
            MigrationStep::Complete,
            MarkerVerdict::Migrating,
        )
        .unwrap();
        let other_key = seal_format_marker(
            &SymmetricKey::generate(),
            VAULT_A,
            MigrationStep::Complete,
            MarkerVerdict::Migrating,
        )
        .unwrap();
        let other_plaintexts: Vec<(String, Vec<u8>)> = [
            vec![0x01],
            vec![0x02],
            vec![0x01, 0x01],
            vec![0x02, 0x02],
            vec![0x02, 0x01, 0x00],
            vec![],
        ]
        .into_iter()
        .map(|plaintext| {
            (
                format!("a marker holding {plaintext:02x?}"),
                aead::seal(DEFAULT_ALG, &umk, &plaintext, &marker_ad(VAULT_A)).unwrap(),
            )
        })
        .collect();
        let truncated = marker[..3].to_vec();

        let mut records: Vec<(String, MarkerRecord<'_>, &[u8])> = vec![
            (
                "a flipped byte".into(),
                MarkerRecord::Present(&flipped),
                VAULT_A,
            ),
            (
                "another vault's marker".into(),
                MarkerRecord::Present(&other_vault),
                VAULT_A,
            ),
            (
                "a marker under another key".into(),
                MarkerRecord::Present(&other_key),
                VAULT_A,
            ),
            (
                "a truncated marker".into(),
                MarkerRecord::Present(&truncated),
                VAULT_A,
            ),
            (
                "an empty vault id".into(),
                MarkerRecord::Present(&marker),
                b"".as_slice(),
            ),
            (
                "an unreadable markers file".into(),
                MarkerRecord::Unreadable,
                VAULT_A,
            ),
        ];
        for (what, blob) in &other_plaintexts {
            records.push((what.clone(), MarkerRecord::Present(blob), VAULT_A));
        }
        for (what, record, vault_id) in records {
            // Whether or not a format-2 object is at rest, the verdict is the
            // same: the marker itself is evidence of a migration.
            for objects in [vec![], vec![at_rest(ACCOUNT_WORK, 3, &format_2_object)]] {
                let verdict = verdict_of(&umk, vault_id, record, &objects);
                writeln!(
                    log,
                    "{what} (objects at rest: {}): {verdict:?}",
                    objects.len()
                )
                .unwrap();
                assert_eq!(verdict, MarkerVerdict::Invalid, "{what} was accepted");
                assert_eq!(verdict.vault_format(), VaultFormat::Format2);
                assert!(verdict.is_alert());
            }
        }
        // An empty vault id fails closed without a marker too, and seals none.
        assert_eq!(
            verdict_of(&umk, b"", MarkerRecord::Absent, &[]),
            MarkerVerdict::Invalid
        );
        assert!(matches!(
            seal_format_marker(&umk, b"", MigrationStep::Complete, MarkerVerdict::Migrating),
            Err(CryptoError::InvalidParameter(_))
        ));
    });
}

/// Control: the step from an unmigrated vault to a migrated one, interrupted
/// once. Before it, the device writes format 1; the running marker makes the
/// vault format 2 at once and lets the step re-seal, also once resumed; the
/// completed marker closes it, the re-sealed object is current, and the
/// markers record the two states in their plaintext. Re-sealing a marker in
/// its state (under a new UMK) and writing the completed marker of a new vault
/// id stay possible.
#[test]
fn format_marker_control_states_and_the_explicit_step() {
    logged("marker_step", |log| {
        let umk = SymmetricKey::generate();
        let legacy = format_1_object(&umk, OLD_PAYLOAD);
        let objects = [at_rest(ACCOUNT_WORK, 3, &legacy)];
        let before = verdict_of(&umk, VAULT_A, MarkerRecord::Absent, &objects);
        writeln!(log, "before the step: {before:?}").unwrap();
        assert_eq!(before, MarkerVerdict::NotMigrated);
        assert_eq!(before.vault_format(), VaultFormat::Format1);
        assert!(!before.is_alert());

        // The step starts: the running marker, durable before any re-seal.
        let running = seal_format_marker(&umk, VAULT_A, MigrationStep::Running, before).unwrap();
        assert_eq!(
            aead::open(&umk, &running, &marker_ad(VAULT_A)).unwrap(),
            [0x02, 0x00]
        );
        let during = verdict_of(&umk, VAULT_A, MarkerRecord::Present(&running), &objects);
        writeln!(log, "while the step runs: {during:?}").unwrap();
        assert_eq!(during, MarkerVerdict::Migrating);
        assert_eq!(during.vault_format(), VaultFormat::Format2);
        assert!(!during.is_alert());

        // Interrupted before it re-sealed anything, the step resumes on the
        // running marker and re-seals the object at the ledger version + 1.
        let resumed = verdict_of(&umk, VAULT_A, MarkerRecord::Present(&running), &objects);
        assert_eq!(resumed, MarkerVerdict::Migrating);
        let at_4 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4);
        let Migration::Resealed(resealed) = migrate_object(
            &umk,
            &legacy.wrapped_dek,
            &legacy.sealed_secret,
            resumed,
            |plaintext| {
                assert_eq!(plaintext, OLD_PAYLOAD);
                Ok(at_4)
            },
        )
        .unwrap() else {
            panic!("the step did not re-seal a format-1 object");
        };

        // The step completes: the completed marker, last.
        let complete = seal_format_marker(&umk, VAULT_A, MigrationStep::Complete, resumed).unwrap();
        assert_eq!(
            aead::open(&umk, &complete, &marker_ad(VAULT_A)).unwrap(),
            [0x02, 0x01]
        );
        let migrated = [at_rest(ACCOUNT_WORK, 4, &resealed)];
        let after = verdict_of(&umk, VAULT_A, MarkerRecord::Present(&complete), &migrated);
        writeln!(log, "after the step: {after:?}").unwrap();
        assert_eq!(after, MarkerVerdict::Migrated);
        assert_eq!(after.vault_format(), VaultFormat::Format2);
        assert!(!after.is_alert());
        // A completed marker with no object at rest (an empty vault) is still
        // a migrated vault.
        assert_eq!(
            verdict_of(&umk, VAULT_A, MarkerRecord::Present(&complete), &[]),
            MarkerVerdict::Migrated
        );

        // The re-sealed object opens under its binding, and a second run
        // leaves it as it is.
        assert_eq!(
            open_object(&umk, &resealed.wrapped_dek, &resealed.sealed_secret, &at_4).unwrap(),
            OLD_PAYLOAD
        );
        assert!(matches!(
            migrate_object(
                &umk,
                &resealed.wrapped_dek,
                &resealed.sealed_secret,
                after,
                |_| -> ah_vault_crypto::Result<ObjectBinding<'static>> {
                    panic!("a format-2 object is not re-sealed")
                },
            ),
            Ok(Migration::Current)
        ));

        // A new UMK re-seals each marker in its state; a revocation writes the
        // completed marker of the new vault id, which has none yet.
        let new_umk = SymmetricKey::generate();
        let running_again =
            seal_format_marker(&new_umk, VAULT_A, MigrationStep::Running, during).unwrap();
        assert_eq!(
            verdict_of(
                &new_umk,
                VAULT_A,
                MarkerRecord::Present(&running_again),
                &[]
            ),
            MarkerVerdict::Migrating
        );
        let complete_again =
            seal_format_marker(&new_umk, VAULT_A, MigrationStep::Complete, after).unwrap();
        assert_eq!(
            verdict_of(
                &new_umk,
                VAULT_A,
                MarkerRecord::Present(&complete_again),
                &[]
            ),
            MarkerVerdict::Migrated
        );
        let new_vault = verdict_of(&new_umk, VAULT_B, MarkerRecord::Absent, &[]);
        assert_eq!(new_vault, MarkerVerdict::NotMigrated);
        let new_vault_marker =
            seal_format_marker(&new_umk, VAULT_B, MigrationStep::Complete, new_vault).unwrap();
        assert_eq!(
            verdict_of(
                &new_umk,
                VAULT_B,
                MarkerRecord::Present(&new_vault_marker),
                &[]
            ),
            MarkerVerdict::Migrated
        );
    });
}

/// Control: on a migrated vault only an explicit adoption takes a format-1
/// object over, under the binding its user confirmed (the relay's version +
/// 1). A format-2 pair is not adopted, a pair in two formats or under another
/// key is refused, and a refusal by `binding_for` seals nothing.
#[test]
fn format_marker_control_adoption_is_explicit() {
    logged("adoption", |log| {
        let umk = SymmetricKey::generate();
        let relay_copy = format_1_object(&umk, OLD_PAYLOAD);
        let at_6 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 6);
        let adopted = adopt_object(
            &umk,
            &relay_copy.wrapped_dek,
            &relay_copy.sealed_secret,
            |plaintext| {
                assert_eq!(plaintext, OLD_PAYLOAD);
                Ok(at_6)
            },
        )
        .unwrap();
        assert_eq!(
            open_object(&umk, &adopted.wrapped_dek, &adopted.sealed_secret, &at_6).unwrap(),
            OLD_PAYLOAD
        );

        let format_2 = adopt_object(&umk, &adopted.wrapped_dek, &adopted.sealed_secret, |_| {
            Ok(at_6)
        });
        let mixed = adopt_object(
            &umk,
            &relay_copy.wrapped_dek,
            &adopted.sealed_secret,
            |_| Ok(at_6),
        );
        let other_key = adopt_object(
            &SymmetricKey::generate(),
            &relay_copy.wrapped_dek,
            &relay_copy.sealed_secret,
            |_| Ok(at_6),
        );
        let declined = adopt_object(
            &umk,
            &relay_copy.wrapped_dek,
            &relay_copy.sealed_secret,
            |_| {
                Err(CryptoError::InvalidParameter(
                    "the payload names another account",
                ))
            },
        );
        for (what, outcome) in [
            ("format-2 pair", &format_2),
            ("mixed pair", &mixed),
            ("another key", &other_key),
            ("declined", &declined),
        ] {
            writeln!(log, "adopt {what}: {:?}", outcome.as_ref().map(|_| ())).unwrap();
        }
        assert!(matches!(format_2, Err(CryptoError::InvalidParameter(_))));
        assert!(matches!(mixed, Err(CryptoError::Decryption)));
        assert!(matches!(other_key, Err(CryptoError::Decryption)));
        assert!(matches!(declined, Err(CryptoError::InvalidParameter(_))));
    });
}

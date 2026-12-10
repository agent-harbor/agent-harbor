// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-vault **format marker** and the explicit migration step
//! (`specs/Platform-Login-and-Credential-Sync.md` § "Object binding", "The
//! migration step").
//!
//! A device migrates a vault only when its user runs the step: it re-seals the
//! format-1 objects at rest ([`migrate_object`]) and then writes the marker
//! ([`seal_format_marker`]). With the marker, a format-1 object is refused as
//! a format downgrade and never re-sealed, so an older release or a relay
//! cannot refill the vault with objects it would certify. Without a marker the
//! device fails closed whenever the evidence says the vault may be migrated.
//!
//! - a format-1 object appearing after the migration is refused, not opened,
//!   checked or re-sealed;
//! - a missing marker while a format-2 object is at rest fails closed;
//! - a marker that was altered, belongs to another vault, was sealed under
//!   another key or says another format fails closed.
//!
//! The controls walk the step from an unmigrated vault to a migrated one, and
//! show that only an explicit adoption takes a format-1 object over afterwards.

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
    FORMAT_MARKER_AD_PREFIX, MarkerVerdict, VaultFormat, read_format_marker, seal_format_marker,
};

/// The vault ids of two personal vaults (`personal:` + vault fingerprint).
const VAULT_A: &[u8] = b"personal:4f3c1e8a6b2d9c07e5f14a3b8d6c2e9f0a7b5c3d1e9f8a6b4c2d0e7f5a3b1c9d";
const VAULT_B: &[u8] = b"personal:9a1b7c5d3e2f8061a4b9c7d5e3f1a2b8c6d4e0f9a7b5c3d1e2f4a6b8c0d9e7f5";
const ACCOUNT_WORK: &[u8] = b"acct_work_claude";
const OLD_PAYLOAD: &[u8] = br#"{"schema":"ah-registry-credential/v1","tombstone":false,"credential":{"api_key":"sk-work-OLD-0001"}}"#;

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

/// After the migration step, an older release on the same machine writes a
/// format-1 object over a migrated one (or installs a format-1 copy the relay
/// served it). The step, run again or run by anything that walks the objects
/// at rest, must refuse it as a format downgrade: not open it, not ask for a
/// binding, not re-seal it. Re-sealing it on sight would certify whatever
/// version the relay chose, and the vault would push it.
#[test]
fn format_marker_refuses_a_format_1_object_after_migration() {
    logged("format_1_after_migration", |log| {
        let umk = SymmetricKey::generate();
        let marker = seal_format_marker(&umk, VAULT_A).unwrap();
        let verdict = read_format_marker(&umk, VAULT_A, Some(&marker), true);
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
            "migration of a format-1 object on a migrated vault: {:?}, binding asked: {}",
            outcome.as_ref().map(|m| matches!(m, Migration::Resealed(_))),
            asked.get()
        )
        .unwrap();
        assert!(
            matches!(outcome, Err(CryptoError::FormatDowngrade)),
            "a format-1 object was accepted after the migration: {:?}",
            outcome.as_ref().map(|m| matches!(m, Migration::Resealed(_)))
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

        // Every verdict that fails closed keeps the step open, so a user can
        // finish an interrupted step; only a marker that opens closes it.
        for open_verdict in [
            MarkerVerdict::NotMigrated,
            MarkerVerdict::Missing,
            MarkerVerdict::Invalid,
        ] {
            let outcome = migrate_object(
                &umk,
                &planted.wrapped_dek,
                &planted.sealed_secret,
                open_verdict,
                |_| Ok(ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 8)),
            );
            writeln!(
                log,
                "step under {open_verdict:?}: {:?}",
                outcome.as_ref().map(|m| matches!(m, Migration::Resealed(_)))
            )
            .unwrap();
            assert!(matches!(outcome, Ok(Migration::Resealed(_))));
        }
    });
}

/// The marker file was deleted (or lost in a copy of the vault directory),
/// but objects of the vault at rest are in format 2. The device must treat the
/// vault as migrated and alert, never fall back to format 1.
#[test]
fn format_marker_missing_with_format_2_objects_at_rest_fails_closed() {
    logged("missing_marker", |log| {
        let umk = SymmetricKey::generate();
        let current = seal_object(
            &umk,
            OLD_PAYLOAD,
            &ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 3),
        )
        .unwrap();
        let holds_format_2 = wire_format(&current.wrapped_dek).unwrap() == WireFormat::ObjectBound
            && wire_format(&current.sealed_secret).unwrap() == WireFormat::ObjectBound;
        assert!(holds_format_2);

        let verdict = read_format_marker(&umk, VAULT_A, None, holds_format_2);
        writeln!(
            log,
            "no marker, format-2 object at rest: {verdict:?}, {:?}, alert {}",
            verdict.vault_format(),
            verdict.is_alert()
        )
        .unwrap();
        assert_eq!(verdict, MarkerVerdict::Missing);
        assert_eq!(verdict.vault_format(), VaultFormat::Format2);
        assert!(verdict.is_alert());
    });
}

/// A marker that does not prove the step ran on this vault under this key
/// fails closed: altered, copied from another vault, sealed under another key,
/// naming another format, truncated, or read for an empty vault id.
#[test]
fn format_marker_tampered_or_foreign_fails_closed() {
    logged("tampered_marker", |log| {
        let umk = SymmetricKey::generate();
        let marker = seal_format_marker(&umk, VAULT_A).unwrap();

        let mut flipped = marker.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        let other_vault = seal_format_marker(&umk, VAULT_B).unwrap();
        let other_key = seal_format_marker(&SymmetricKey::generate(), VAULT_A).unwrap();
        let other_format = aead::seal(DEFAULT_ALG, &umk, &[0x01], &marker_ad(VAULT_A)).unwrap();
        let truncated = marker[..3].to_vec();

        for (what, blob, vault_id) in [
            ("a flipped byte", &flipped, VAULT_A),
            ("another vault's marker", &other_vault, VAULT_A),
            ("a marker under another key", &other_key, VAULT_A),
            ("a marker naming format 1", &other_format, VAULT_A),
            ("a truncated marker", &truncated, VAULT_A),
            ("an empty vault id", &marker, b"".as_slice()),
        ] {
            // Whether or not a format-2 object is at rest, the verdict is the
            // same: the marker itself is evidence of a migration.
            for holds_format_2 in [false, true] {
                let verdict = read_format_marker(&umk, vault_id, Some(blob), holds_format_2);
                writeln!(
                    log,
                    "{what} (format 2 at rest: {holds_format_2}): {verdict:?}"
                )
                .unwrap();
                assert_eq!(verdict, MarkerVerdict::Invalid, "{what} was accepted");
                assert_eq!(verdict.vault_format(), VaultFormat::Format2);
                assert!(verdict.is_alert());
            }
        }
        // An empty vault id fails closed without a marker too.
        assert_eq!(
            read_format_marker(&umk, b"", None, false),
            MarkerVerdict::Invalid
        );
        assert!(matches!(
            seal_format_marker(&umk, b""),
            Err(CryptoError::InvalidParameter(_))
        ));
    });
}

/// Control: the step from an unmigrated vault to a migrated one. Before it,
/// the device writes format 1 and the step re-seals; after it, the marker
/// opens, the re-sealed object is current and the vault is in format 2.
#[test]
fn format_marker_control_states_and_the_explicit_step() {
    logged("marker_step", |log| {
        let umk = SymmetricKey::generate();
        let legacy = format_1_object(&umk, OLD_PAYLOAD);
        let before = read_format_marker(&umk, VAULT_A, None, false);
        writeln!(log, "before the step: {before:?}").unwrap();
        assert_eq!(before, MarkerVerdict::NotMigrated);
        assert_eq!(before.vault_format(), VaultFormat::Format1);
        assert!(!before.is_alert());

        // The step re-seals the object at the ledger version + 1, then writes
        // the marker, last.
        let at_4 = ObjectBinding::live(VAULT_A, ACCOUNT_WORK, 4);
        let Migration::Resealed(resealed) = migrate_object(
            &umk,
            &legacy.wrapped_dek,
            &legacy.sealed_secret,
            before,
            |plaintext| {
                assert_eq!(plaintext, OLD_PAYLOAD);
                Ok(at_4)
            },
        )
        .unwrap() else {
            panic!("the step did not re-seal a format-1 object");
        };
        let marker = seal_format_marker(&umk, VAULT_A).unwrap();
        let after = read_format_marker(&umk, VAULT_A, Some(&marker), true);
        writeln!(log, "after the step: {after:?}").unwrap();
        assert_eq!(after, MarkerVerdict::Migrated);
        assert_eq!(after.vault_format(), VaultFormat::Format2);
        assert!(!after.is_alert());
        // A marker with no format-2 object at rest (an empty vault) is still
        // a migrated vault.
        assert_eq!(
            read_format_marker(&umk, VAULT_A, Some(&marker), false),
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

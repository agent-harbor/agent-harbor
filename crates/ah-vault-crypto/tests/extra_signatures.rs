// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Independent wire vectors and strict-verification regressions for Extra
//! signatures. Credential provenance deliberately keeps its existing API.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicU64, Ordering};

use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};

const NAME: &str = "fixture-extra";
const VERSION: &str = "1.2.3";
const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const KEY: &str = "d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737";
// Generated independently with Node 24.13.0 node:crypto / OpenSSL 3.5.4 from
// public test seed [0x11; 32], PKCS8 prefix 302e020100300506032b657004220420.
// No Node installation is required to run these fixed cross-implementation vectors.
const V1: &str = "ad268622c7d42d819848ab6968c4fa23f050ba71564dae84edb2cffd5737d56ca720ac17b0d07b84aaf00fbc8c523fdbadfad5dda8eeb108c4974bd7c4bc3c0d";
const V2: &str = "9120687884c9a252e92ee83c233d18e7415f2fb0c4d1592f56756278a7dbe435e52abd66b07cb566b05af25f79227721ea07b607e02746bb4b6d56fb5e7a9c05";
const V2_UTF8: &str = "c86b0df07d71f4cee0b114d18bfd7c83b0be969773c6d9301a204411d0f7cd2df366c9d3fe0e91ceae479b0bc4a8fc922f879062518daf2482573f3e41da190c";

fn decode<const N: usize>(hex: &str) -> [u8; N] {
    assert_eq!(hex.len(), N * 2);
    std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
}

/// Persistent unique full-output logs without adding an I/O dependency to the
/// pure crypto crate. All test diagnostics go through this file, including panic
/// messages/backtraces; only a bounded artifact pointer is printed on failure.
fn logged(name: &str, body: impl FnOnce(&mut File)) {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let root = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
        })
        .join("test-logs/extra-signatures");
    std::fs::create_dir_all(&root).unwrap();
    let (mut file, path) = loop {
        let path = root.join(format!(
            "{name}-{}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        match OpenOptions::new().create_new(true).write(true).open(&path) {
            Ok(file) => break (file, path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("cannot create test log {}: {error}", path.display()),
        }
    };
    writeln!(file, "test: {name}").unwrap();
    let result = catch_unwind(AssertUnwindSafe(|| body(&mut file)));
    if let Err(panic) = result {
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic");
        writeln!(
            file,
            "PANIC: {message}\n{}",
            std::backtrace::Backtrace::force_capture()
        )
        .unwrap();
        file.flush().unwrap();
        let _ = writeln!(
            std::io::stderr().lock(),
            "test output: {} ({} bytes)",
            path.display(),
            file.metadata().unwrap().len(),
        );
        resume_unwind(panic);
    }
    writeln!(file, "PASS").unwrap();
    file.flush().unwrap();
}

#[test]
fn test_extra_signature_independent_v1_v2_and_utf8_vectors() {
    logged("independent_vectors", |log| {
        let signer = ProvenanceSigner::from_seed([0x11; 32]);
        let verifier = ProvenanceVerifier::from_bytes(decode(KEY)).unwrap();
        assert_eq!(signer.verifying_key().to_bytes(), decode::<32>(KEY));
        assert_eq!(signer.sign_extra(NAME, VERSION, HASH), decode::<64>(V1));
        verifier.verify_extra(NAME, VERSION, HASH, &decode(V1)).unwrap();
        for (account, expected) in [("metacraft", V2), ("métacraft", V2_UTF8)] {
            writeln!(
                log,
                "independent vector: account={account:?}, UTF-8 bytes={}",
                account.len()
            )
            .unwrap();
            assert_eq!(
                signer.sign_extra_for_account(account, NAME, VERSION, HASH),
                decode::<64>(expected)
            );
            verifier
                .verify_extra_for_account(account, NAME, VERSION, HASH, &decode(expected))
                .unwrap();
        }
    });
}

#[test]
fn test_extra_account_signature_rejects_each_field_key_and_signature_change() {
    logged("signed_fields", |log| {
        let verifier = ProvenanceVerifier::from_bytes(decode(KEY)).unwrap();
        let signature = decode(V2);
        for fields in [
            ["another-account", NAME, VERSION, HASH],
            ["metacraft", "another-extra", VERSION, HASH],
            ["metacraft", NAME, "1.2.4", HASH],
            ["metacraft", NAME, VERSION, "another-hash"],
        ] {
            writeln!(log, "reject changed tuple: {fields:?}").unwrap();
            assert!(
                verifier
                    .verify_extra_for_account(
                        fields[0], fields[1], fields[2], fields[3], &signature
                    )
                    .is_err()
            );
        }
        let other = ProvenanceSigner::from_seed([0x22; 32]).verifying_key();
        assert!(
            other
                .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &signature)
                .is_err()
        );
        let mut changed = signature;
        changed[0] ^= 1;
        assert!(
            verifier
                .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &changed)
                .is_err()
        );
        // Non-canonical scalar encodings must not become alternate signatures.
        changed = signature;
        changed[63] |= 0x80;
        assert!(
            verifier
                .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &changed)
                .is_err()
        );
        let mut legacy = decode::<64>(V1);
        legacy[63] |= 0x80;
        assert!(verifier.verify_extra(NAME, VERSION, HASH, &legacy).is_err());
        verifier
            .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &signature)
            .unwrap();
    });
}

#[test]
fn test_extra_signature_domains_and_field_boundaries_are_distinct() {
    logged("domains_and_lengths", |log| {
        let signer = ProvenanceSigner::from_seed([0x11; 32]);
        let verifier = signer.verifying_key();
        assert!(verifier.verify_extra(NAME, VERSION, HASH, &decode(V2)).is_err());
        assert!(
            verifier
                .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &decode(V1))
                .is_err()
        );
        let credential = signer.sign(NAME.as_bytes(), 1, HASH.as_bytes(), 2);
        assert!(verifier.verify_extra(NAME, VERSION, HASH, &credential).is_err());
        assert!(
            verifier
                .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &credential)
                .is_err()
        );
        assert!(verifier.verify(NAME.as_bytes(), 1, HASH.as_bytes(), 2, &decode(V2)).is_err());
        verifier.verify(NAME.as_bytes(), 1, HASH.as_bytes(), 2, &credential).unwrap();
        // Each adjacent boundary is attacked while preserving concatenation.
        let fields = ["ab", "cd", "ef", "gh"];
        let signature = signer.sign_extra_for_account(fields[0], fields[1], fields[2], fields[3]);
        for shifted in [
            ["a", "bcd", "ef", "gh"],
            ["ab", "c", "def", "gh"],
            ["ab", "cd", "e", "fgh"],
        ] {
            writeln!(log, "reject shifted boundary: {shifted:?}").unwrap();
            assert_eq!(fields.concat(), shifted.concat());
            assert!(
                verifier
                    .verify_extra_for_account(
                        shifted[0], shifted[1], shifted[2], shifted[3], &signature
                    )
                    .is_err()
            );
        }
        let legacy = signer.sign_extra("ab", "cd", "ef");
        assert!(verifier.verify_extra("a", "bcd", "ef", &legacy).is_err());
        assert!(verifier.verify_extra("ab", "c", "def", &legacy).is_err());
    });
}

#[test]
fn test_extra_weak_key_control_is_permissive_but_both_production_schemes_reject() {
    logged("weak_key_strict_verification", |log| {
        // Compressed identity A = R = 1, S = 0 satisfies ordinary Ed25519
        // verification for any message. This deterministic fixture directly
        // exercises dalek's documented weak-key difference, not only is_weak().
        let mut key = [0; 32];
        key[0] = 1;
        let mut signature = [0; 64];
        signature[0] = 1;
        let permissive = VerifyingKey::from_bytes(&key).unwrap();
        let strict = ProvenanceVerifier::from_bytes(key).unwrap();
        for (domain, fields) in [
            (b"AH/extra/publish/v1".as_slice(), vec![NAME, VERSION, HASH]),
            (
                b"AH/extra/publish/v2".as_slice(),
                vec!["metacraft", NAME, VERSION, HASH],
            ),
        ] {
            let mut message = domain.to_vec();
            for field in fields {
                message.extend_from_slice(&(field.len() as u64).to_be_bytes());
                message.extend_from_slice(field.as_bytes());
            }
            writeln!(
                log,
                "ordinary pinned dalek accepts forged {}-byte tuple",
                message.len()
            )
            .unwrap();
            permissive.verify(&message, &Signature::from_bytes(&signature)).unwrap();
            assert!(
                permissive.verify_strict(&message, &Signature::from_bytes(&signature)).is_err()
            );
        }
        assert!(strict.verify_extra(NAME, VERSION, HASH, &signature).is_err());
        assert!(
            strict
                .verify_extra_for_account("metacraft", NAME, VERSION, HASH, &signature)
                .is_err()
        );
        // A real legacy signature and a real account-bound signature still pass.
        let real = ProvenanceVerifier::from_bytes(decode(KEY)).unwrap();
        real.verify_extra(NAME, VERSION, HASH, &decode(V1)).unwrap();
        real.verify_extra_for_account("metacraft", NAME, VERSION, HASH, &decode(V2))
            .unwrap();
    });
}

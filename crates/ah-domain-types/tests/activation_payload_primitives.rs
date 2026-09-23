// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public domain primitives consumed by activation retention (§3 and §12.1).
//! This target has no process helper, optional feature, external fixture or
//! generated-file update mode. Broader domain suites are separate inventories.

use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, SupervisionStateError,
    session_obligation_payload_reference_id, session_obligation_release_authority_digest,
};
use std::io::Write;

fn logged(name: &str, test: impl FnOnce(&mut std::fs::File)) {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-domain-types/activation-payload-primitives");
    std::fs::create_dir_all(&directory).expect("create durable test-log directory");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
    let mut log = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .expect("create unique test log");
    writeln!(log, "test={name}").unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&mut log)));
    if let Err(panic) = result {
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("non-string panic payload");
        let _ = writeln!(log, "failure={message}");
        let _ = log.flush();
        let size = log.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        let _ = writeln!(
            std::io::stderr().lock(),
            "full test log: {} ({size} bytes)",
            path.display()
        );
        std::panic::resume_unwind(panic);
    }
    writeln!(log, "result=passed").unwrap();
}

/// Pin stable UTF-8 byte framing and domain separation, not just two calls to
/// the same implementation. Constants were independently computed from the
/// documented domain, NUL delimiter and big-endian u64 byte-length frames.
#[test]
fn test_payload_identity_stable_framed_vectors() {
    logged("test_payload_identity_stable_framed_vectors", |log| {
        let reference = session_obligation_payload_reference_id("session/α", "agent:λ").unwrap();
        let release = session_obligation_release_authority_digest("secret/π").unwrap();
        writeln!(log, "reference={reference}\nrelease={release}").unwrap();
        assert_eq!(
            reference,
            "session-obligation-1f0ee627c7425ad4cce5333d3c0fb00b53f24a553ab6c572c21f7736885499f5"
        );
        assert_eq!(
            release,
            "sha256:e0ae24b730dbdcc8f0f8a766742928dcd293260fd51c8064010fe4b3e18c8d18"
        );
        assert_eq!(
            reference,
            session_obligation_payload_reference_id("session/α", "agent:λ").unwrap()
        );
        assert_eq!(
            release,
            session_obligation_release_authority_digest("secret/π").unwrap()
        );
        assert_ne!(
            release,
            session_obligation_release_authority_digest("secret/π ").unwrap()
        );
    });
}

/// Concatenation, delimiter injection, field order and whitespace must not
/// alias distinct nonempty identifiers. No execution epoch participates.
#[test]
fn test_payload_identity_framing_distinguishes_ambiguous_inputs() {
    logged(
        "test_payload_identity_framing_distinguishes_ambiguous_inputs",
        |log| {
            let inputs = [
                ("ab", "c"),
                ("a", "bc"),
                ("a\0b", "c"),
                ("a", "b\0c"),
                ("session", "agent"),
                ("agent", "session"),
                (" session", "agent"),
                ("session", "agent "),
                ("session/α", "agent:λ"),
            ];
            let mut unique = std::collections::BTreeSet::new();
            for (session, component) in inputs {
                let id = session_obligation_payload_reference_id(session, component).unwrap();
                writeln!(log, "{session:?} / {component:?} => {id}").unwrap();
                let digest = id.strip_prefix("session-obligation-").unwrap();
                assert_eq!(digest.len(), 64);
                assert!(
                    digest
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                );
                assert!(
                    unique.insert(id),
                    "distinct framed identities must not alias"
                );
            }
            let left = session_obligation_release_authority_digest("a\0b").unwrap();
            let right = session_obligation_release_authority_digest("ab").unwrap();
            writeln!(log, "release delimiter pair={left}/{right}").unwrap();
            assert_ne!(left, right);
        },
    );
}

/// Every independently empty field is rejected, including Unicode whitespace.
#[test]
fn test_payload_identity_empty_inputs_fail_closed() {
    logged("test_payload_identity_empty_inputs_fail_closed", |log| {
        for empty in ["", " ", "\t\r\n", "\u{2003}"] {
            let session = session_obligation_payload_reference_id(empty, "agent");
            let component = session_obligation_payload_reference_id("session", empty);
            let authority = session_obligation_release_authority_digest(empty);
            writeln!(
                log,
                "{empty:?}: session={session:?}; component={component:?}; authority={authority:?}"
            )
            .unwrap();
            assert!(matches!(
                session,
                Err(SupervisionStateError::EmptyField("session_id"))
            ));
            assert!(matches!(
                component,
                Err(SupervisionStateError::EmptyField("payload_identity"))
            ));
            assert!(matches!(
                authority,
                Err(SupervisionStateError::EmptyField(
                    "session_obligation_release_authority"
                ))
            ));
        }
    });
}

/// Missing legacy source defaults only to activation-store ownership; explicit
/// immutable roots retain channel and GC-link identity across JSON and postcard.
#[test]
fn test_payload_identity_source_wire_compatibility() {
    logged("test_payload_identity_source_wire_compatibility", |log| {
        let legacy = serde_json::json!({"component":"agent","version":"v1","root":"/owned/v1"});
        let old: ActivationPayloadIdentity = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(old.source, ActivationPayloadSource::ActivationStoreVersion);
        for (source, wire) in [
            (
                ActivationPayloadSource::ActivationStoreVersion,
                serde_json::json!("activation_store_version"),
            ),
            (
                ActivationPayloadSource::ImmutablePackageRoot {
                    channel: "nix".into(),
                    gc_root: None,
                },
                serde_json::json!({"immutable_package_root":{"channel":"nix","gc_root":null}}),
            ),
            (
                ActivationPayloadSource::ImmutablePackageRoot {
                    channel: "nix".into(),
                    gc_root: Some("/owned/gc-link".into()),
                },
                serde_json::json!({"immutable_package_root":{"channel":"nix","gc_root":"/owned/gc-link"}}),
            ),
        ] {
            let value = ActivationPayloadIdentity {
                source,
                ..old.clone()
            };
            let encoded = serde_json::to_value(&value).unwrap();
            writeln!(log, "json={encoded}").unwrap();
            assert_eq!(encoded["source"], wire);
            assert_eq!(
                serde_json::from_value::<ActivationPayloadIdentity>(encoded).unwrap(),
                value
            );
            let binary = postcard::to_allocvec(&value).unwrap();
            assert_eq!(
                postcard::from_bytes::<ActivationPayloadIdentity>(&binary).unwrap(),
                value
            );
        }
        for malformed in [
            serde_json::Value::Null,
            serde_json::json!("unknown_source"),
            serde_json::json!({"immutable_package_root":{"gc_root":null}}),
            serde_json::json!({"immutable_package_root":{"channel":17,"gc_root":null}}),
        ] {
            let mut value = legacy.clone();
            value["source"] = malformed;
            let rejected = serde_json::from_value::<ActivationPayloadIdentity>(value.clone());
            writeln!(log, "malformed={value}; result={rejected:?}").unwrap();
            assert!(
                rejected.is_err(),
                "an explicit malformed source must not default"
            );
        }
    });
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18c account authentication at the real registry boundary. These tests
//! capture and stage actual artifacts; no VerifiedArtifact is fabricated.

mod support;

use std::fs;
use std::io::Write;
use std::path::Path;

use ah_extensions::{
    PublisherDesignation, PublisherIdentity, Registry, VersionIdentity, load_extension,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fixture(root: &Path, version: &str) -> TestResult {
    fixture_named(root, "account-fixture", version)
}

fn fixture_named(root: &Path, name: &str, version: &str) -> TestResult {
    fs::create_dir_all(root.join("skills"))?;
    fs::write(
        root.join("extra.toml"),
        format!(
            "name='{name}'\nversion='{version}'\ndescription='d'\n[[skills]]\npath='skills/help.md'\n"
        ),
    )?;
    fs::write(root.join("skills/help.md"), b"# Original signed skill\n")?;
    Ok(())
}

fn write_anchor(root: &Path, publishers: Vec<PublisherDesignation>) -> TestResult {
    let anchor = std::collections::BTreeMap::from([("publishers", publishers)]);
    fs::write(root.join("publishers.toml"), toml::to_string(&anchor)?)?;
    Ok(())
}

/// Produce the genuine historical wire layout directly, not a v2 publication
/// with its signature overwritten while retaining a mismatched v2 selector.
fn legacy_artifact(root: &Path, publisher: &PublisherIdentity) -> TestResult<VersionIdentity> {
    let artifact = root.join("account-fixture/1.0.0");
    fixture(&artifact, "1.0.0")?;
    let identity = load_extension(&artifact)?.version_identity();
    write_anchor(root, vec![publisher.designation()])?;
    fs::write(
        artifact.join("publisher.toml"),
        format!(
            "publisher_id='{}'\nname='{}'\nversion='{}'\ncontent_hash='{}'\n",
            publisher.publisher_id(),
            identity.name,
            identity.version,
            identity.content_hash,
        ),
    )?;
    fs::write(
        artifact.join("extra.sig"),
        hex::encode(publisher.sign(&identity)),
    )?;
    Ok(identity)
}

#[test]
fn test_account_signature_rejects_same_key_relabel_and_accepts_both_real_publishers() {
    support::logged("account_same_key_relabel", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        let root = temporary.path().join("market");
        let registry = Registry::new(&root);
        let a = PublisherIdentity::from_seed("publisher-a", [0x11; 32]);
        let b = PublisherIdentity::from_seed("publisher-b", a.seed());
        assert_eq!(
            a.designation().ed25519_public,
            b.designation().ed25519_public
        );
        fixture(&source, "1.0.0")?;
        let first = registry.publish(&load_extension(&source)?, &source, &a)?;
        fixture(&source, "1.1.0")?;
        // The name belongs to its first publisher: B cannot publish under it,
        // though it shares A's key, so B's real release has its own name.
        let error = registry.publish(&load_extension(&source)?, &source, &b).unwrap_err();
        writeln!(log, "second account refused for an owned name: {error:#}")?;
        assert!(error.to_string().contains("belongs to publisher 'publisher-a'"));
        let source_b = temporary.path().join("source-b");
        fixture_named(&source_b, "account-fixture-b", "1.1.0")?;
        registry.publish(&load_extension(&source_b)?, &source_b, &b)?;
        for (name, version, account) in [
            ("account-fixture", "1.0.0", "publisher-a"),
            ("account-fixture-b", "1.1.0", "publisher-b"),
        ] {
            let verified = registry.verify(name, version)?;
            assert_eq!(verified.authenticated_publisher_id(), Some(account));
            assert_eq!(verified.publisher_id(), account);
        }
        let sidecar_path = first.artifact_dir.join("publisher.toml");
        let original = fs::read_to_string(&sidecar_path)?;
        assert!(original.contains("signature_scheme = \"AH/extra/publish/v2\""));
        fs::write(
            &sidecar_path,
            original.replace("publisher-a", "publisher-b"),
        )?;
        let destination = temporary.path().join("must-not-stage");
        let error = registry.fetch_verified("account-fixture", "1.0.0", &destination).unwrap_err();
        writeln!(log, "same-key relabel refused: {error:#}")?;
        assert!(error.to_string().contains("signature verification failed"));
        assert!(!destination.exists());
        // A real B release is not collateral damage from rejecting relabeling.
        assert_eq!(
            registry.verify("account-fixture-b", "1.1.0")?.authenticated_publisher_id(),
            Some("publisher-b")
        );
        fs::write(sidecar_path, original)?;
        assert_eq!(
            registry.verify("account-fixture", "1.0.0")?.authenticated_publisher_id(),
            Some("publisher-a")
        );
        // Check the wrappers after the real registry attack, so a framing
        // regression must first cross the actual fetch/staging boundary.
        // The public legacy wrapper still covers only the tuple, intentionally.
        b.designation().verify(&first.identity, &a.sign(&first.identity))?;
        assert!(
            b.designation()
                .verify_for_account(&first.identity, &a.sign_for_account(&first.identity))
                .is_err()
        );
        a.designation()
            .verify_for_account(&first.identity, &a.sign_for_account(&first.identity))?;
        Ok(())
    });
}

#[test]
fn test_account_signature_selector_rejects_unknown_duplicate_missing_and_downgrade() {
    support::logged("account_scheme_selector", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source, "1.0.0")?;
        let registry = Registry::new(temporary.path().join("market"));
        let publisher = PublisherIdentity::from_seed("publisher-a", [0x12; 32]);
        let artifact = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        let path = artifact.artifact_dir.join("publisher.toml");
        let original = fs::read_to_string(&path)?;
        let selector = "signature_scheme = \"AH/extra/publish/v2\"\n";
        assert!(original.contains(selector));
        let without = original.replace(selector, "");
        for (label, changed, expected) in [
            (
                "removed v2 selector",
                without.clone(),
                "signature verification failed",
            ),
            (
                "explicit downgrade",
                original.replace("AH/extra/publish/v2", "AH/extra/publish/v1"),
                "signature verification failed",
            ),
            (
                "future scheme",
                original.replace("AH/extra/publish/v2", "AH/extra/publish/v3"),
                "malformed publisher sidecar",
            ),
            (
                "case variant",
                original.replace("AH/extra/publish/v2", "ah/extra/publish/v2"),
                "malformed publisher sidecar",
            ),
            (
                "empty scheme",
                original.replace("AH/extra/publish/v2", ""),
                "malformed publisher sidecar",
            ),
            (
                "numeric scheme",
                format!("{without}signature_scheme=2\n"),
                "malformed publisher sidecar",
            ),
            (
                "duplicate selector",
                format!("{original}{selector}"),
                "malformed publisher sidecar",
            ),
            (
                "duplicate account",
                format!("{original}publisher_id='publisher-b'\n"),
                "malformed publisher sidecar",
            ),
            (
                "unknown field",
                format!("{original}signature_sheme='AH/extra/publish/v1'\n"),
                "malformed publisher sidecar",
            ),
        ] {
            fs::write(&path, changed)?;
            let error = registry.verify("account-fixture", "1.0.0").unwrap_err();
            writeln!(log, "{label}: {error:#}")?;
            assert!(error.to_string().contains(expected), "{label}: {error:#}");
            fs::write(&path, &original)?;
            assert_eq!(
                registry.verify("account-fixture", "1.0.0")?.authenticated_publisher_id(),
                Some("publisher-a")
            );
        }
        // A valid legacy tuple signature cannot verify under an unchanged v2 selector.
        fs::write(
            artifact.artifact_dir.join("extra.sig"),
            hex::encode(publisher.sign(&artifact.identity)),
        )?;
        let error = registry.verify("account-fixture", "1.0.0").unwrap_err();
        writeln!(log, "legacy signature in v2 envelope: {error:#}")?;
        assert!(error.to_string().contains("signature verification failed"));
        Ok(())
    });
}

#[test]
fn test_account_signature_v2_advisory_tuple_must_match_captured_identity() {
    support::logged("account_advisory_tuple", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source, "1.0.0")?;
        let registry = Registry::new(temporary.path().join("market"));
        let publisher = PublisherIdentity::from_seed("publisher-a", [0x13; 32]);
        let artifact = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        let path = artifact.artifact_dir.join("publisher.toml");
        let original = fs::read_to_string(&path)?;
        for field in ["name", "version", "content_hash"] {
            let mut sidecar: toml::Value = toml::from_str(&original)?;
            sidecar[field] = toml::Value::String("not-the-captured-identity".into());
            fs::write(&path, toml::to_string(&sidecar)?)?;
            let destination = temporary.path().join(format!("must-not-stage-{field}"));
            let error =
                registry.fetch_verified("account-fixture", "1.0.0", &destination).unwrap_err();
            writeln!(log, "changed advisory {field}: {error:#}")?;
            assert!(error.to_string().contains("sidecar disagrees with captured identity"));
            assert!(!destination.exists());
        }
        fs::write(&path, original)?;
        registry.verify("account-fixture", "1.0.0")?;
        // Replacing both sidecar hash and payload still needs the publisher's
        // signature: advisory agreement never substitutes for byte authority.
        fs::write(artifact.artifact_dir.join("skills/help.md"), "# Tampered\n")?;
        let changed = load_extension(&artifact.artifact_dir)?.version_identity();
        let mut sidecar: toml::Value = toml::from_str(&fs::read_to_string(&path)?)?;
        sidecar["content_hash"] = toml::Value::String(changed.content_hash);
        fs::write(path, toml::to_string(&sidecar)?)?;
        let error = registry.verify("account-fixture", "1.0.0").unwrap_err();
        writeln!(log, "forged advisory hash and payload: {error:#}")?;
        assert!(error.to_string().contains("signature verification failed"));
        Ok(())
    });
}

#[test]
fn test_account_signature_legacy_wire_is_readable_but_never_account_evidence() {
    support::logged("legacy_account_not_authenticated", |log| {
        let temporary = tempfile::tempdir()?;
        let publisher = PublisherIdentity::from_seed("publisher-a", [0x14; 32]);
        let identity = legacy_artifact(temporary.path(), &publisher)?;
        let registry = Registry::new(temporary.path());
        let path = temporary.path().join("account-fixture/1.0.0/publisher.toml");
        let original = fs::read_to_string(&path)?;
        for text in [
            original.clone(),
            format!("{original}signature_scheme='AH/extra/publish/v1'\n"),
        ] {
            fs::write(&path, text)?;
            let verified = registry.verify("account-fixture", "1.0.0")?;
            assert_eq!(verified.identity(), &identity);
            assert_eq!(verified.publisher_id(), "publisher-a");
            assert_eq!(verified.authenticated_publisher_id(), None);
        }
        // v1's old advisory identity lookup remains compatible, even when it
        // differs from the recomputed identity. It cannot claim v2 authority.
        let mut advisory: toml::Value = toml::from_str(&original)?;
        for field in ["name", "version", "content_hash"] {
            advisory[field] = toml::Value::String("legacy-advisory-only".into());
        }
        fs::write(&path, toml::to_string(&advisory)?)?;
        let stage = temporary.path().join("stage");
        let verified = registry.fetch_verified("account-fixture", "1.0.0", &stage)?;
        assert_eq!(verified.identity(), &identity);
        assert_eq!(load_extension(&stage)?.version_identity(), identity);
        assert_eq!(verified.authenticated_publisher_id(), None);
        // A supported shared key lets legacy metadata select another account;
        // the immutable result explicitly refuses to authenticate that label.
        let b = PublisherIdentity::from_seed("publisher-b", publisher.seed());
        write_anchor(
            temporary.path(),
            vec![publisher.designation(), b.designation()],
        )?;
        fs::write(&path, original.replace("publisher-a", "publisher-b"))?;
        let relabeled = registry.verify("account-fixture", "1.0.0")?;
        assert_eq!(relabeled.publisher_id(), "publisher-b");
        assert_eq!(relabeled.authenticated_publisher_id(), None);
        fs::write(
            &path,
            format!("{original}signature_scheme='AH/extra/publish/v2'\n"),
        )?;
        let error = registry.verify("account-fixture", "1.0.0").unwrap_err();
        writeln!(
            log,
            "legacy cannot be promoted to account signature: {error:#}"
        )?;
        assert!(error.to_string().contains("signature verification failed"));
        Ok(())
    });
}

#[test]
fn test_account_signature_verified_evidence_and_staging_remain_immutable() {
    support::logged("account_immutable_evidence", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source, "1.0.0")?;
        let root = temporary.path().join("market");
        let registry = Registry::new(&root);
        let publisher = PublisherIdentity::from_seed("publisher-a", [0x15; 32]);
        let artifact = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        let verified = registry.verify("account-fixture", "1.0.0")?;
        let clone = verified.clone();
        fs::write(artifact.artifact_dir.join("skills/help.md"), "# Replaced\n")?;
        fs::write(artifact.artifact_dir.join("publisher.toml"), "invalid")?;
        fs::write(root.join("publishers.toml"), "invalid")?;
        for (index, evidence) in [verified, clone].into_iter().enumerate() {
            let destination = temporary.path().join(format!("stage-{index}"));
            evidence.materialize(&destination)?;
            assert_eq!(evidence.identity(), &artifact.identity);
            assert_eq!(evidence.publisher_id(), "publisher-a");
            assert_eq!(evidence.authenticated_publisher_id(), Some("publisher-a"));
            assert_eq!(
                evidence.publisher_key(),
                publisher.designation().ed25519_public
            );
            assert_eq!(
                load_extension(&destination)?.version_identity(),
                artifact.identity
            );
            assert_eq!(
                fs::read(destination.join("skills/help.md"))?,
                b"# Original signed skill\n"
            );
            assert!(!destination.join("publisher.toml").exists());
            assert!(!destination.join("extra.sig").exists());
            writeln!(
                log,
                "immutable staged generation {index}: {}",
                destination.display()
            )?;
        }
        assert!(registry.verify("account-fixture", "1.0.0").is_err());
        Ok(())
    });
}

#[test]
fn test_account_signature_registry_rejects_weak_key_forgery_in_legacy_and_v2() {
    support::logged("registry_weak_key_forgeries", |log| {
        // The crypto package's paired test proves pinned dalek ordinary verify
        // accepts these exact compressed-identity A/R and zero S bytes for both
        // domains. Here the real filesystem registry must refuse them.
        let mut weak_key = [0; 32];
        weak_key[0] = 1;
        let mut forgery = [0; 64];
        forgery[0] = 1;
        for legacy in [true, false] {
            let temporary = tempfile::tempdir()?;
            let root = temporary.path().join("market");
            let publisher = PublisherIdentity::from_seed("publisher-a", [0x16; 32]);
            let registry = Registry::new(&root);
            if legacy {
                legacy_artifact(&root, &publisher)?;
            } else {
                let source = temporary.path().join("source");
                fixture(&source, "1.0.0")?;
                registry.publish(&load_extension(&source)?, &source, &publisher)?;
            }
            let genuine = registry.verify("account-fixture", "1.0.0")?;
            assert_eq!(
                genuine.authenticated_publisher_id(),
                (!legacy).then_some("publisher-a")
            );
            let sig_path = root.join("account-fixture/1.0.0/extra.sig");
            let original_signature = fs::read(&sig_path)?;
            write_anchor(
                &root,
                vec![PublisherDesignation {
                    publisher_id: "publisher-a".into(),
                    ed25519_public: hex::encode(weak_key),
                }],
            )?;
            fs::write(&sig_path, hex::encode(forgery))?;
            let destination = temporary.path().join("must-not-stage");
            let error =
                registry.fetch_verified("account-fixture", "1.0.0", &destination).unwrap_err();
            writeln!(log, "legacy={legacy}, weak-key forgery refused: {error:#}")?;
            assert!(error.to_string().contains("signature verification failed"));
            assert!(!destination.exists());
            write_anchor(&root, vec![publisher.designation()])?;
            fs::write(sig_path, original_signature)?;
            assert_eq!(
                registry.verify("account-fixture", "1.0.0")?.identity(),
                genuine.identity()
            );
        }
        Ok(())
    });
}

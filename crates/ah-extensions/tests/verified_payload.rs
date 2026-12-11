// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real signed-artifact boundary tests. These exercise filesystem capture,
//! Ed25519 verification, and materialization, not forged verification objects.

#[cfg(unix)]
use ah_process_output::ReliableOutput;
mod support;

use std::fs;
use std::io::Write;
use std::path::Path;

use ah_extensions::{Extension, PublisherIdentity, Registry, load_extension};

const MANIFEST: &str = "name = 'mixed'\nversion = '1.0.0'\ndescription = 'mixed payload'\nreadme = 'README.md'\n[[skills]]\npath = 'skills/help.md'\n[[ui_plugins]]\npath = 'ui'\n";

fn fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(root.join("skills"))?;
    fs::create_dir_all(root.join("ui/assets/empty"))?;
    fs::write(root.join("extra.toml"), MANIFEST)?;
    fs::write(root.join("README.md"), b"# Signed readme\n")?;
    fs::write(root.join("skills/help.md"), b"# Signed skill\n")?;
    fs::write(
        root.join("ui/ah-plugin.json"),
        br#"{"id":"mixed-ui","version":"1.0.0","main":"main.js"}"#,
    )?;
    fs::write(
        root.join("ui/main.js"),
        format!(
            "require('fs').writeFileSync({}, 'bad');\n",
            serde_json::to_string(&root.join("PLUGIN_EXECUTED"))?
        ),
    )?;
    fs::write(root.join("ui/assets/icon.bin"), [0, 1, 2, 255])?;
    fs::write(
        root.join("ui/assets/help text.txt"),
        b"portable interior spaces",
    )?;
    fs::write(
        root.join("undeclared-secret.txt"),
        b"must never be published",
    )?;
    Ok(())
}

#[test]
fn snapshot_loader_preserves_typed_manifest_and_payload_errors() {
    support::logged("snapshot_typed_errors", |log| {
        let temporary = tempfile::tempdir()?;
        for source in [
            temporary.path().join("absent"),
            temporary.path().to_path_buf(),
        ] {
            let error = load_extension(source).unwrap_err();
            writeln!(log, "missing manifest: {error:#}")?;
            assert!(matches!(error, ah_extensions::ExtensionError::Io { .. }));
        }
        fs::write(temporary.path().join("extra.toml"), "not TOML")?;
        assert!(matches!(
            load_extension(temporary.path()),
            Err(ah_extensions::ExtensionError::Parse(_))
        ));
        fs::write(
            temporary.path().join("extra.toml"),
            "name='demo'\nversion='1'\ndescription='d'\n[[skills]]\npath='missing.md'",
        )?;
        assert!(matches!(
            load_extension(temporary.path()),
            Err(ah_extensions::ExtensionError::MissingPayload { .. })
        ));
        Ok(())
    });
}

#[test]
fn invalid_trust_anchor_is_not_treated_as_initial_registration() {
    support::logged("invalid_anchor_fail_closed", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let market = temporary.path().join("market");
        fs::create_dir_all(market.join("publishers.toml"))?;
        let error = Registry::new(&market)
            .publish(
                &load_extension(&source)?,
                &source,
                &PublisherIdentity::from_seed("p", [21; 32]),
            )
            .unwrap_err();
        writeln!(log, "invalid anchor: {error:#}")?;
        assert!(error.to_string().contains("failed to read publisher trust anchor"));
        assert!(
            !market.join("mixed").exists(),
            "invalid trust cannot reserve a candidate"
        );
        assert!(market.join("publishers.toml").is_dir());
        Ok(())
    });
}

#[test]
fn verify_duplicate_publisher_ids_fail_before_verification_or_publication_effects() {
    support::logged("duplicate_publisher_ids", |log| {
        for duplicate_seed in [21, 22] {
            let temporary = tempfile::tempdir()?;
            let source = temporary.path().join("source");
            fixture(&source)?;
            let market = temporary.path().join("market");
            let registry = Registry::new(&market);
            let publisher = PublisherIdentity::from_seed("publisher", [21; 32]);
            registry.publish(&load_extension(&source)?, &source, &publisher)?;
            assert_eq!(
                registry.verify("mixed", "1.0.0")?.publisher_id(),
                "publisher"
            );
            let anchor_path = market.join("publishers.toml");
            let original = fs::read_to_string(&anchor_path)?;
            let duplicate = PublisherIdentity::from_seed("publisher", [duplicate_seed; 32]);
            let anchor = format!(
                "{original}\n[[publishers]]\npublisher_id='publisher'\ned25519_public='{}'\n",
                duplicate.designation().ed25519_public
            );
            fs::write(&anchor_path, &anchor)?;
            // The first entry really verifies. Rejecting the duplicate must
            // therefore precede first-match lookup, even for identical keys.
            let error = registry.verify("mixed", "1.0.0").unwrap_err();
            writeln!(log, "seed {duplicate_seed}, verification: {error:#}")?;
            assert!(error.to_string().contains("duplicate publisher id"));
            let stage = temporary.path().join("must-not-stage");
            assert!(registry.fetch_verified("mixed", "1.0.0", &stage).is_err());
            assert!(!stage.exists());
            fs::write(
                source.join("extra.toml"),
                MANIFEST.replace("1.0.0", "1.0.1"),
            )?;
            let error =
                registry.publish(&load_extension(&source)?, &source, &publisher).unwrap_err();
            writeln!(log, "seed {duplicate_seed}, publication: {error:#}")?;
            assert!(error.to_string().contains("duplicate publisher id"));
            assert!(!market.join("mixed/1.0.1").exists());
            assert_eq!(fs::read_to_string(&anchor_path)?, anchor);
        }
        Ok(())
    });
}

#[test]
fn verify_declaration_count_is_bounded_before_overlap_work_or_payload_reads() {
    support::logged("early_declaration_count", |log| {
        let temporary = tempfile::tempdir()?;
        let mut manifest = "name='many'\nversion='1'\ndescription='d'\n".to_string();
        for n in 0..4097 {
            manifest.push_str(&format!("[[skills]]\npath='f{n}'\n"));
        }
        assert!(manifest.len() < 1024 * 1024);
        fs::write(temporary.path().join("extra.toml"), manifest)?;
        let error = load_extension(temporary.path()).unwrap_err();
        writeln!(log, "manifest-only bound: {error:#}")?;
        assert!(error.to_string().contains("declaration entry limit exceeded"));
        assert_eq!(fs::read_dir(temporary.path())?.count(), 1);
        Ok(())
    });
}

#[test]
fn verify_declaration_overlap_handles_interleaved_lexical_neighbors_in_both_orders() {
    support::logged("declaration_prefix_order", |log| {
        for paths in [
            ["a", "a-b", "a/b"],
            ["a/b", "a-b", "a"],
            ["A", "a-b", "a/b"],
            ["a/b", "a-b", "A"],
        ] {
            let temporary = tempfile::tempdir()?;
            let mut manifest = "name='overlap'\nversion='1'\ndescription='d'\n".to_string();
            for path in paths {
                manifest.push_str(&format!("[[skills]]\npath='{path}'\n"));
            }
            fs::write(temporary.path().join("extra.toml"), manifest)?;
            let error = load_extension(temporary.path()).unwrap_err();
            writeln!(log, "{paths:?}: {error:#}")?;
            assert!(error.to_string().contains("overlapping payload declarations"));
        }
        Ok(())
    });
}

#[test]
fn verify_existing_shared_publisher_seed_supports_distinct_account_designations() {
    support::logged("legacy_shared_publisher_seed", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let registry = Registry::new(temporary.path().join("market"));
        let seed_store = temporary.path().join("publisher-state");
        let first = PublisherIdentity::load_or_create(&seed_store, "first")?;
        let second = PublisherIdentity::load_or_create(&seed_store, "second")?;
        assert_eq!(
            first.designation().ed25519_public,
            second.designation().ed25519_public
        );
        // Each account publishes its own name: a name belongs to its first
        // publisher, even when the second shares its key.
        for (name, version, publisher) in
            [("mixed", "1.0.0", first), ("mixed-second", "1.0.1", second)]
        {
            fs::write(
                source.join("extra.toml"),
                MANIFEST.replace("1.0.0", version).replace("'mixed'", &format!("'{name}'")),
            )?;
            let published = registry.publish(&load_extension(&source)?, &source, &publisher)?;
            let verified = registry.verify(name, version)?;
            assert_eq!(verified.identity(), &published.identity);
            assert_eq!(verified.publisher_id(), publisher.publisher_id());
            assert_eq!(
                verified.publisher_key(),
                publisher.designation().ed25519_public
            );
            writeln!(
                log,
                "shared-seed designation {} verified",
                verified.publisher_id()
            )?;
        }
        // This preserves the reachable CLI/REST seed-store contract. A v1
        // designation account is not an independently signed account claim.
        Ok(())
    });
}

fn assert_payload_equal(
    source: &Path,
    destination: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    for path in [
        "extra.toml",
        "README.md",
        "skills/help.md",
        "ui/ah-plugin.json",
        "ui/main.js",
        "ui/assets/icon.bin",
        "ui/assets/help text.txt",
    ] {
        assert_eq!(
            fs::read(source.join(path))?,
            fs::read(destination.join(path))?,
            "{path}"
        );
    }
    assert!(destination.join("ui/assets/empty").is_dir());
    assert!(!destination.join("undeclared-secret.txt").exists());
    assert!(!destination.join("PLUGIN_EXECUTED").exists());
    Ok(())
}

#[test]
fn verify_revocation_reads_fail_closed_for_nonregular_oversized_and_malformed_lists() {
    support::logged("revocation_read_boundary", |log| {
        for kind in [
            "directory",
            "oversized",
            "hardlink",
            "malformed",
            "unknown-list",
            "unknown-entry",
        ] {
            let temporary = tempfile::tempdir()?;
            let source = temporary.path().join("source");
            fixture(&source)?;
            let market = temporary.path().join("market");
            let registry = Registry::new(&market);
            assert!(
                ah_extensions::revocation::RevocationList::load_from_root(&market)?
                    .revocations
                    .is_empty()
            );
            registry.publish(
                &load_extension(&source)?,
                &source,
                &PublisherIdentity::from_seed("p", [25; 32]),
            )?;
            registry.verify("mixed", "1.0.0")?;
            let path = market.join("revocations.toml");
            let expected = match kind {
                "directory" => {
                    fs::create_dir(&path)?;
                    "failed to read revocation list"
                }
                "oversized" => {
                    // A valid TOML comment would otherwise parse as an empty list.
                    fs::write(&path, vec![b'#'; 1024 * 1024 + 1])?;
                    "limit exceeded"
                }
                "hardlink" => {
                    let outside = temporary.path().join("outside.toml");
                    fs::write(&outside, "revocations=[]\n")?;
                    fs::hard_link(outside, &path)?;
                    "hard-linked"
                }
                "unknown-list" => {
                    fs::write(&path, "revocatoins=[]\n")?;
                    "unknown field"
                }
                "unknown-entry" => {
                    fs::write(
                        &path,
                        "[[revocations]]\nname='other'\nversion='1'\nreasno='typo'\n",
                    )?;
                    "unknown field"
                }
                _ => {
                    fs::write(&path, "invalid TOML")?;
                    "failed to parse revocation list"
                }
            };
            let error = registry.verify("mixed", "1.0.0").unwrap_err();
            writeln!(log, "{kind}: {error:#}")?;
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert!(ah_extensions::revocation::RevocationList::load(&path).is_err());
            let stage = temporary.path().join("must-not-stage");
            assert!(registry.fetch_verified("mixed", "1.0.0", &stage).is_err());
            assert!(!stage.exists());
        }
        Ok(())
    });
}

#[test]
fn verify_generated_metadata_is_bounded_after_compact_input_expands() {
    support::logged("generated_metadata_byte_limit", |log| {
        let temporary = tempfile::tempdir()?;
        fixture(temporary.path())?;
        let prefix = format!("ui/{}/", vec!["d".repeat(220); 4].join("/"));
        let mut paths = Vec::new();
        let mut compact = "schema_version=1\nexecutables=[".to_string();
        for n in 0..4096 {
            let path = format!("{prefix}f{n:04}");
            let entry = format!("{}\"{path}\"", if paths.is_empty() { "" } else { "," });
            if compact.len() + entry.len() + 2 > 1024 * 1024 {
                break;
            }
            compact.push_str(&entry);
            paths.push(path);
        }
        compact.push_str("]\n");
        let parsed: toml::Value = toml::from_str(&compact)?;
        let expanded = toml::to_string(&parsed)?.len();
        writeln!(
            log,
            "{} executable paths; compact={} expanded={expanded}",
            paths.len(),
            compact.len()
        )?;
        assert!(compact.len() <= 1024 * 1024);
        assert!(
            expanded > 1024 * 1024,
            "fixture must cross the actual serialization boundary"
        );
        assert!(paths.len() + 12 < 4096);
        fs::create_dir_all(temporary.path().join(&prefix))?;
        for path in &paths {
            fs::write(temporary.path().join(path), b"payload")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    temporary.path().join(path),
                    fs::Permissions::from_mode(0o755),
                )?;
            }
        }
        let metadata = temporary.path().join("payload-metadata.toml");
        fs::write(&metadata, compact)?;
        let error = load_extension(temporary.path()).unwrap_err();
        writeln!(log, "canonical metadata overflow: {error:#}")?;
        assert!(error.to_string().contains("generated payload metadata byte limit exceeded"));
        #[cfg(unix)]
        {
            // Also cover modes inferred directly without a supplied sidecar.
            fs::remove_file(&metadata)?;
            let error = load_extension(temporary.path()).unwrap_err();
            writeln!(log, "inferred metadata overflow: {error:#}")?;
            assert!(error.to_string().contains("generated payload metadata byte limit exceeded"));
        }
        // A neighboring valid artifact must still round-trip through the real
        // signer, verifier and captured-byte staging path on every platform.
        let removed = paths.pop().unwrap();
        fs::remove_file(temporary.path().join(removed))?;
        let mut smaller = parsed;
        smaller["executables"].as_array_mut().unwrap().pop();
        let encoded = toml::to_string(&smaller)?;
        assert!(encoded.len() <= 1024 * 1024);
        fs::write(&metadata, encoded)?;
        let extra = load_extension(temporary.path())?;
        let registry = Registry::new(temporary.path().join("market"));
        let published = registry.publish(
            &extra,
            temporary.path(),
            &PublisherIdentity::from_seed("p", [28; 32]),
        )?;
        let stage = temporary.path().join("stage");
        let verified = registry.fetch_verified("mixed", "1.0.0", &stage)?;
        assert_eq!(verified.identity(), &published.identity);
        assert_eq!(
            load_extension(&stage)?.version_identity(),
            published.identity
        );
        assert!(fs::metadata(stage.join("payload-metadata.toml"))?.len() <= 1024 * 1024);
        Ok(())
    });
}

#[cfg(windows)]
#[test]
fn windows_revocation_junction_is_rejected_before_verified_staging() {
    use ah_process_output::ReliableOutput;
    support::logged("windows_revocation_junction", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let market = temporary.path().join("market");
        let registry = Registry::new(&market);
        registry.publish(
            &load_extension(&source)?,
            &source,
            &PublisherIdentity::from_seed("p", [26; 32]),
        )?;
        registry.verify("mixed", "1.0.0")?;
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("sentinel"), b"untouched")?;
        let junction = market.join("revocations.toml");
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(junction.to_string_lossy().replace('/', "\\"))
            .arg(outside.to_string_lossy().replace('/', "\\"))
            .reliable_output()?;
        log.write_all(&output.stdout)?;
        log.write_all(&output.stderr)?;
        assert!(
            output.status.success(),
            "junction fixture must actually be created"
        );
        let verified = registry.verify("mixed", "1.0.0");
        let stage = temporary.path().join("must-not-stage");
        let fetched = registry.fetch_verified("mixed", "1.0.0", &stage);
        fs::remove_dir(junction)?;
        assert!(verified.is_err());
        assert!(fetched.is_err());
        assert!(!stage.exists());
        assert_eq!(fs::read(outside.join("sentinel"))?, b"untouched");
        Ok(())
    });
}

#[cfg(unix)]
#[test]
fn unix_revocation_symlinks_and_fifo_fail_closed_without_blocking() {
    support::logged("unix_revocation_nonregular", |log| {
        for kind in ["symlink", "broken-symlink", "fifo"] {
            let temporary = tempfile::tempdir()?;
            let source = temporary.path().join("source");
            fixture(&source)?;
            let market = temporary.path().join("market");
            let registry = Registry::new(&market);
            registry.publish(
                &load_extension(&source)?,
                &source,
                &PublisherIdentity::from_seed("p", [27; 32]),
            )?;
            registry.verify("mixed", "1.0.0")?;
            let path = market.join("revocations.toml");
            if kind == "fifo" {
                let output = std::process::Command::new("mkfifo").arg(&path).reliable_output()?;
                log.write_all(&output.stdout)?;
                log.write_all(&output.stderr)?;
                assert!(output.status.success());
            } else {
                let outside = temporary.path().join("outside.toml");
                if kind == "symlink" {
                    fs::write(&outside, "revocations=[]\n")?;
                }
                std::os::unix::fs::symlink(outside, &path)?;
            }
            let start = std::time::Instant::now();
            let error = registry.verify("mixed", "1.0.0").unwrap_err();
            writeln!(log, "{kind}: {error:#}")?;
            let stage = temporary.path().join("must-not-stage");
            assert!(registry.fetch_verified("mixed", "1.0.0", &stage).is_err());
            assert!(!stage.exists());
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
        }
        Ok(())
    });
}

#[test]
fn signed_mixed_payload_roundtrips_every_declared_byte_without_execution() {
    support::logged("signed_mixed_roundtrip", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let registry = Registry::new(temporary.path().join("market"));
        let publisher = PublisherIdentity::from_seed("publisher", [7; 32]);
        let loaded = load_extension(&source)?;
        let published = registry.publish(&loaded, &source, &publisher)?;
        assert_payload_equal(&source, &published.artifact_dir)?;
        let destination = temporary.path().join("stage");
        let verified = registry.fetch_verified("mixed", "1.0.0", &destination)?;
        writeln!(log, "verified: {verified:?}")?;
        assert_eq!(verified.identity(), &published.identity);
        assert_eq!(verified.manifest(), &loaded.manifest);
        assert_eq!(verified.publisher_id(), "publisher");
        assert_eq!(
            verified.publisher_key(),
            publisher.designation().ed25519_public
        );
        assert_payload_equal(&source, &destination)?;
        assert!(!destination.join("extra.sig").exists());
        assert!(!destination.join("publisher.toml").exists());
        assert_eq!(
            load_extension(&destination)?.version_identity(),
            published.identity
        );
        assert!(!source.join("PLUGIN_EXECUTED").exists());
        assert!(!temporary.path().join("PLUGIN_EXECUTED").exists());
        Ok(())
    });
}

#[test]
fn verified_snapshot_retains_original_bytes_and_verifying_key_after_source_changes() {
    support::logged("verified_snapshot_frozen", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let market = temporary.path().join("market");
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::from_seed("publisher", [8; 32]);
        let published = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        let verified = registry.verify("mixed", "1.0.0")?;
        fs::write(published.artifact_dir.join("ui/main.js"), b"tampered code")?;
        let error = registry.verify("mixed", "1.0.0").unwrap_err();
        writeln!(log, "code-only tamper: {error:#}")?;
        assert!(error.to_string().contains("signature verification failed"));
        fs::write(market.join("publishers.toml"), "publishers = []\n")?;
        let destination = temporary.path().join("stage");
        verified.materialize(&destination)?;
        assert_payload_equal(&source, &destination)?;
        assert_eq!(
            verified.publisher_key(),
            publisher.designation().ed25519_public
        );
        assert_eq!(verified.publisher_id(), "publisher");
        assert!(
            registry
                .verify("mixed", "1.0.0")
                .unwrap_err()
                .to_string()
                // The registry's `publishers.toml` no longer offers the key, and
                // no configured trust root pins it: nothing can verify it.
                .contains("the registry offers no key for")
        );
        Ok(())
    });
}

#[test]
fn every_ui_asset_readme_and_empty_directory_is_signed() {
    support::logged("all_payload_entries_signed", |log| {
        for changed in [
            "ui/main.js",
            "ui/assets/icon.bin",
            "README.md",
            "ui/assets/empty",
        ] {
            let temporary = tempfile::tempdir()?;
            let source = temporary.path().join("source");
            fixture(&source)?;
            let registry = Registry::new(temporary.path().join("market"));
            let publisher = PublisherIdentity::from_seed("publisher", [9; 32]);
            let published = registry.publish(&load_extension(&source)?, &source, &publisher)?;
            if changed.ends_with("empty") {
                fs::remove_dir(published.artifact_dir.join(changed))?;
            } else {
                fs::write(published.artifact_dir.join(changed), b"changed")?;
            }
            let error = registry.verify("mixed", "1.0.0").unwrap_err();
            writeln!(log, "{changed}: {error:#}")?;
            assert!(
                error.to_string().contains("signature verification failed"),
                "{changed}: {error:#}"
            );
        }
        Ok(())
    });
}

#[test]
fn stale_source_and_mutated_public_manifest_are_rejected_before_registry_effects() {
    support::logged("stale_publish_input", |log| {
        for mutation in ["source", "typed", "raw"] {
            let temporary = tempfile::tempdir()?;
            let source = temporary.path().join("source");
            fixture(&source)?;
            let mut loaded = load_extension(&source)?;
            match mutation {
                "source" => fs::write(source.join("ui/main.js"), b"different")?,
                "typed" => loaded.manifest.description = "forged typed manifest".into(),
                _ => fs::write(
                    source.join("extra.toml"),
                    format!("{MANIFEST}\n# changed raw bytes\n"),
                )?,
            }
            let market = temporary.path().join("market");
            let registry = Registry::new(&market);
            let publisher = PublisherIdentity::from_seed("publisher", [10; 32]);
            let error = registry.publish(&loaded, &source, &publisher).unwrap_err();
            writeln!(log, "{mutation}: {error:#}")?;
            assert!(error.to_string().contains("stale or modified Extension"));
            assert!(
                !market.exists(),
                "must not establish trust or reserve a version for stale input"
            );
        }
        Ok(())
    });
}

#[test]
fn published_versions_never_overwrite_bytes_signature_or_publisher_anchor() {
    support::logged("immutable_published_version", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let market = temporary.path().join("market");
        let registry = Registry::new(&market);
        let original = PublisherIdentity::from_seed("original", [11; 32]);
        let published = registry.publish(&load_extension(&source)?, &source, &original)?;
        let signature = fs::read(published.artifact_dir.join("extra.sig"))?;
        let sidecar = fs::read(published.artifact_dir.join("publisher.toml"))?;
        let anchor = fs::read(market.join("publishers.toml"))?;
        for variant in ["identical", "bytes", "account", "key"] {
            if variant == "bytes" {
                fs::write(source.join("ui/main.js"), b"new code")?;
            }
            let replacement = match variant {
                "account" => PublisherIdentity::from_seed("other", [11; 32]),
                "key" => PublisherIdentity::from_seed("original", [12; 32]),
                _ => PublisherIdentity::from_seed("original", [11; 32]),
            };
            let error =
                registry.publish(&load_extension(&source)?, &source, &replacement).unwrap_err();
            writeln!(log, "{variant}: {error:#}")?;
            let expected = match variant {
                "key" => "different key",
                // The name belongs to its first publisher: another account is
                // refused before a version could be reserved under it.
                "account" => "belongs to publisher 'original'",
                _ => "immutable Extension version",
            };
            assert!(error.to_string().contains(expected));
            assert_eq!(
                fs::read(published.artifact_dir.join("extra.sig"))?,
                signature
            );
            assert_eq!(
                fs::read(published.artifact_dir.join("publisher.toml"))?,
                sidecar
            );
            assert_eq!(fs::read(market.join("publishers.toml"))?, anchor);
            assert_eq!(
                registry.verify("mixed", "1.0.0")?.identity(),
                &published.identity
            );
        }
        Ok(())
    });
}

#[test]
fn concurrent_publishers_reserve_one_generation_without_clobber() {
    support::logged("concurrent_no_clobber", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let market = temporary.path().join("market");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (1..=4)
            .map(|seed| {
                let source = source.clone();
                let market = market.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let loaded = load_extension(&source).unwrap();
                    barrier.wait();
                    Registry::new(market)
                        .publish(
                            &loaded,
                            &source,
                            &PublisherIdentity::from_seed(format!("publisher-{seed}"), [seed; 32]),
                        )
                        .map(|artifact| artifact.publisher_id)
                        .map_err(|error| format!("{error:#}"))
                })
            })
            .collect();
        let outcomes: Vec<_> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
        writeln!(log, "publish outcomes: {outcomes:?}")?;
        let successful: Vec<_> = outcomes.iter().filter_map(|o| o.as_ref().ok()).collect();
        assert_eq!(successful.len(), 1);
        assert_eq!(
            Registry::new(market).verify("mixed", "1.0.0")?.publisher_id(),
            successful[0]
        );
        Ok(())
    });
}

#[test]
fn test_publisher_lock_failure_reports_stage_and_keeps_generation_hidden() {
    use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};

    support::logged("publisher_lock_failure_stage", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let market = temporary.path().join("market");
        let lock = market.join(".publishers.lock");
        // A real directory forces the lock-file open to fail on every host.
        // It neither mocks successful registration nor depends on a race.
        fs::create_dir_all(&lock)?;
        // Measure the host's actual error with the same no-follow filesystem
        // operation, rather than hard-coding a Unix or Windows error code.
        let control_error = {
            let root = cap_std::fs::Dir::open_ambient_dir(&market, cap_std::ambient_authority())?;
            let mut options = cap_std::fs::OpenOptions::new();
            options.read(true).write(true).create(true).follow(FollowSymlinks::No);
            root.open_with(".publishers.lock", &options).unwrap_err()
        };
        writeln!(
            log,
            "control lock error: kind={:?}; raw_os_error={:?}",
            control_error.kind(),
            control_error.raw_os_error()
        )?;
        let registry = Registry::new(&market);
        let publisher = PublisherIdentity::from_seed("publisher", [17; 32]);
        let error = registry.publish(&load_extension(&source)?, &source, &publisher).unwrap_err();
        writeln!(log, "lock open failure: {error:#}")?;
        assert_eq!(
            error.to_string(),
            "open publisher registration lock .publishers.lock"
        );
        let source_error = error
            .downcast_ref::<std::io::Error>()
            .expect("lock-open diagnostic must preserve the original I/O source");
        assert_eq!(source_error.kind(), control_error.kind());
        assert_eq!(source_error.raw_os_error(), control_error.raw_os_error());
        assert!(market.join("mixed/1.0.0").is_dir());
        assert!(!market.join("publishers.toml").exists());
        assert!(!market.join("mixed/1.0.0/extra.sig").exists());
        assert!(registry.versions("mixed").is_empty());
        assert!(registry.list_published()?.is_empty());
        assert!(registry.resolve_version("mixed", Some("1.0.0")).is_err());
        assert!(registry.verify("mixed", "1.0.0").is_err());

        // Removing only the deliberate obstruction allows a new generation;
        // the failed generation remains reserved and cannot be overwritten.
        fs::remove_dir(&lock)?;
        let error = registry.publish(&load_extension(&source)?, &source, &publisher).unwrap_err();
        writeln!(log, "failed generation remains reserved: {error:#}")?;
        assert!(error.to_string().contains("immutable Extension version"));
        fs::write(
            source.join("extra.toml"),
            MANIFEST.replace("1.0.0", "1.0.1"),
        )?;
        let published = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        let verified = registry.verify("mixed", "1.0.1")?;
        assert_eq!(verified.identity(), &published.identity);
        assert_eq!(
            verified.publisher_key(),
            publisher.designation().ed25519_public
        );
        assert_eq!(verified.authenticated_publisher_id(), Some("publisher"));
        assert_eq!(registry.versions("mixed"), vec!["1.0.1"]);
        writeln!(
            log,
            "new signed generation verifies; failed generation remains hidden"
        )?;
        Ok(())
    });
}

#[test]
fn concurrent_cross_generation_registration_never_rekeys_or_loses_publishers() {
    support::logged("concurrent_publisher_registration", |log| {
        for same_account in [true, false] {
            let temporary = tempfile::tempdir()?;
            let market = temporary.path().join("market");
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
            let mut threads = Vec::new();
            for seed in 1..=8 {
                let source = temporary.path().join(format!("source-{seed}"));
                fixture(&source)?;
                let version = format!("1.0.{seed}");
                // Distinct accounts publish distinct names: a name belongs to
                // its first publisher, so they could not all publish one.
                let name = if same_account {
                    "mixed".to_string()
                } else {
                    format!("mixed-{seed}")
                };
                fs::write(
                    source.join("extra.toml"),
                    MANIFEST.replace("1.0.0", &version).replace("'mixed'", &format!("'{name}'")),
                )?;
                let market = market.clone();
                let barrier = barrier.clone();
                threads.push(std::thread::spawn(move || {
                    let loaded = load_extension(&source).unwrap();
                    let account = if same_account {
                        "publisher".to_string()
                    } else {
                        format!("publisher-{seed}")
                    };
                    let publisher = PublisherIdentity::from_seed(account, [seed; 32]);
                    barrier.wait();
                    (
                        name,
                        version,
                        publisher.designation(),
                        Registry::new(market)
                            .publish(&loaded, &source, &publisher)
                            .map_err(|error| format!("{error:#}")),
                    )
                }));
            }
            let outcomes: Vec<_> =
                threads.into_iter().map(|thread| thread.join().unwrap()).collect();
            let registry = Registry::new(&market);
            let successes = outcomes.iter().filter(|(_, _, _, result)| result.is_ok()).count();
            writeln!(log, "same_account={same_account}; successes={successes}")?;
            // The count can fail before the per-outcome assertions. Retain all
            // full errors first and expose bounded diagnostics in CI's panic.
            let mut failures = Vec::new();
            for (_, version, _, result) in &outcomes {
                if let Err(error) = result {
                    writeln!(log, "refused {version}: {error}")?;
                    failures.push(format!("version={version}; error={error:.512}"));
                }
            }
            assert_eq!(
                successes,
                if same_account { 1 } else { 8 },
                "same_account={same_account}; failed publications: {failures:?}"
            );
            for (name, version, designation, result) in outcomes {
                match result {
                    Ok(published) => {
                        let verified = registry.verify(&name, &version)?;
                        assert_eq!(verified.identity(), &published.identity);
                        assert_eq!(verified.publisher_key(), designation.ed25519_public);
                        assert_eq!(verified.publisher_id(), designation.publisher_id);
                    }
                    Err(error) => {
                        assert!(
                            same_account && error.contains("different key"),
                            "same_account={same_account}; version={version}; unexpected publish error: {error:.512}"
                        );
                        assert!(registry.resolve_version(&name, Some(&version)).is_err());
                    }
                }
            }
        }
        Ok(())
    });
}

#[test]
fn incomplete_reserved_generations_are_not_discoverable_or_verifiable() {
    support::logged("incomplete_generation_hidden", |log| {
        let temporary = tempfile::tempdir()?;
        let market = temporary.path().join("market");
        fixture(&market.join("mixed/1.0.0"))?;
        let registry = Registry::new(&market);
        assert!(registry.versions("mixed").is_empty());
        assert!(registry.list_published()?.is_empty());
        assert!(registry.resolve_version("mixed", None).is_err());
        assert!(registry.resolve_version("mixed", Some("1.0.0")).is_err());
        let error = registry.verify("mixed", "1.0.0").unwrap_err();
        writeln!(log, "incomplete: {error:#}")?;
        // Merely creating the commit-marker filename cannot expose an in-flight
        // short write. Only a complete detached signature is discoverable.
        fs::write(market.join("mixed/1.0.0/extra.sig"), b"abcd")?;
        assert!(registry.versions("mixed").is_empty());
        assert!(registry.list_published()?.is_empty());
        Ok(())
    });
}

#[test]
fn payload_paths_and_registry_identifiers_reject_portability_and_escape_aliases() {
    support::logged("portable_payload_names", |log| {
        let temporary = tempfile::tempdir()?;
        let registry = Registry::new(temporary.path().join("market"));
        for invalid in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            "C:escape",
            "CON",
            "nul.txt",
            "a.",
            "a ",
            "a~1",
            "publisher.toml",
            "extra.sig",
        ] {
            for field in ["name", "version"] {
                let mut manifest =
                    Extension::from_str("name='demo'\nversion='1'\ndescription='d'")?.manifest;
                if field == "name" {
                    manifest.name = invalid.into();
                } else {
                    manifest.version = invalid.into();
                }
                assert!(manifest.validate().is_err(), "{field}: {invalid}");
            }
            assert!(
                registry.resolve_version(invalid, Some("1")).is_err(),
                "name {invalid}"
            );
            assert!(
                registry.resolve_version("mixed", Some(invalid)).is_err(),
                "version {invalid}"
            );
            assert!(registry.verify(invalid, "1").is_err());
            assert!(registry.verify("mixed", invalid).is_err());
            let destination = temporary.path().join("must-not-stage");
            assert!(registry.fetch_verified(invalid, "1", &destination).is_err());
            assert!(registry.fetch_verified("mixed", invalid, &destination).is_err());
            assert!(!destination.exists());
            assert!(registry.versions(invalid).is_empty());
            writeln!(log, "rejected identity spelling {invalid:?}")?;
        }
        for invalid in [
            "../escape",
            "/absolute",
            "ui/../secret",
            "ui//main",
            "ui/./main",
            "ui/main.",
            "ui/CON.js",
            "ui/x:stream",
            "extra.sig",
            ".provenance.toml",
            "é.js",
        ] {
            let raw =
                format!("name='demo'\nversion='1'\ndescription='d'\n[[skills]]\npath='{invalid}'");
            assert!(Extension::from_str(&raw).is_err(), "{invalid}");
            writeln!(log, "rejected payload spelling {invalid:?}")?;
        }
        Ok(())
    });
}

#[test]
fn overlapping_payload_declarations_and_case_aliases_are_rejected() {
    support::logged("payload_ownership_aliases", |log| {
        for extra in [
            "\n[[skills]]\npath='ui/main.js'",
            "\n[[skills]]\npath='skills/help.md'",
            "\n[[ui_plugins]]\npath='ui/assets'",
            "\n[[skills]]\npath='SKILLS/other.md'",
        ] {
            let temporary = tempfile::tempdir()?;
            fixture(temporary.path())?;
            fs::create_dir_all(temporary.path().join("SKILLS"))?;
            fs::write(temporary.path().join("SKILLS/other.md"), b"case alias")?;
            fs::write(
                temporary.path().join("extra.toml"),
                format!("{MANIFEST}{extra}"),
            )?;
            let error = load_extension(temporary.path()).unwrap_err();
            writeln!(log, "alias: {error:#}")?;
            assert!(
                error.to_string().contains("overlapping") || error.to_string().contains("alias")
            );
        }
        Ok(())
    });
}

#[test]
fn payload_links_and_malformed_plugin_manifests_are_rejected() {
    support::logged("links_and_plugin_validation", |log| {
        for broken in ["hardlink", "missing", "json", "id"] {
            let temporary = tempfile::tempdir()?;
            fixture(temporary.path())?;
            let manifest = temporary.path().join("ui/ah-plugin.json");
            match broken {
                "hardlink" => fs::hard_link(
                    temporary.path().join("ui/main.js"),
                    temporary.path().join("outside-link"),
                )?,
                "missing" => fs::remove_file(manifest)?,
                "json" => fs::write(manifest, b"not-json")?,
                _ => fs::write(manifest, br#"{"version":"1.0.0"}"#)?,
            }
            let error = load_extension(temporary.path()).unwrap_err();
            writeln!(log, "{broken}: {error:#}")?;
            let expected = match broken {
                "hardlink" => "hard-linked",
                "missing" => "missing ah-plugin.json",
                "json" => "unparseable",
                _ => "missing a string 'id'",
            };
            assert!(error.to_string().contains(expected), "{error:#}");
        }
        Ok(())
    });
}

#[test]
fn payload_depth_count_manifest_and_file_byte_limits_are_enforced() {
    support::logged("payload_resource_limits", |log| {
        for limit in ["depth", "count", "manifest", "file", "total"] {
            let temporary = tempfile::tempdir()?;
            fixture(temporary.path())?;
            match limit {
                "depth" => {
                    let deep = format!("ui/{}", (0..33).map(|_| "d").collect::<Vec<_>>().join("/"));
                    fs::create_dir_all(temporary.path().join(deep))?;
                }
                "count" => {
                    for n in 0..4096 {
                        fs::write(temporary.path().join(format!("ui/f{n}")), [])?;
                    }
                }
                "manifest" => {
                    let file = fs::OpenOptions::new()
                        .write(true)
                        .open(temporary.path().join("extra.toml"))?;
                    file.set_len(1024 * 1024 + 1)?;
                }
                "total" => {
                    for n in 0..5 {
                        let file = fs::File::create(temporary.path().join(format!("ui/large{n}")))?;
                        file.set_len(32 * 1024 * 1024)?;
                    }
                }
                _ => {
                    let file = fs::OpenOptions::new()
                        .write(true)
                        .open(temporary.path().join("ui/main.js"))?;
                    file.set_len(32 * 1024 * 1024 + 1)?;
                }
            }
            let error = load_extension(temporary.path()).unwrap_err();
            writeln!(log, "{limit}: {error:#}")?;
            assert!(error.to_string().contains("limit exceeded"), "{error:#}");
        }
        Ok(())
    });
}

/// Independent implementation of the documented old framing, used solely to
/// assert v1 compatibility and rejection of legacy incompletely signed code.
fn legacy_digest(raw: &str, mut payload: Vec<(&str, Vec<u8>)>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah.extra.manifest.v1");
    hasher.update(&(raw.len() as u64).to_le_bytes());
    hasher.update(raw.as_bytes());
    payload.sort_by_key(|(path, _)| *path);
    for (path, bytes) in payload {
        hasher.update(b"ah.extra.payload.v1");
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    hasher.finalize().to_hex().to_string()
}

#[test]
fn legacy_skill_only_hash_is_stable_but_incompletely_signed_ui_is_rejected() {
    support::logged("legacy_payload_hash_boundary", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let raw =
            "name='legacy'\nversion='1'\ndescription='d'\n[[skills]]\npath='skills/help.md'\n";
        fs::write(source.join("extra.toml"), raw)?;
        assert_eq!(
            load_extension(&source)?.content_address(),
            legacy_digest(
                raw,
                vec![("skills/help.md", fs::read(source.join("skills/help.md"))?)]
            )
        );
        fs::write(source.join("extra.toml"), MANIFEST)?;
        let registry = Registry::new(temporary.path().join("market"));
        let publisher = PublisherIdentity::from_seed("p", [15; 32]);
        let published = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        let legacy = ah_extensions::VersionIdentity {
            name: "mixed".into(),
            version: "1.0.0".into(),
            content_hash: legacy_digest(
                MANIFEST,
                vec![
                    ("skills/help.md", fs::read(source.join("skills/help.md"))?),
                    (
                        "ui/ah-plugin.json",
                        fs::read(source.join("ui/ah-plugin.json"))?,
                    ),
                ],
            ),
        };
        fs::write(
            published.artifact_dir.join("extra.sig"),
            hex::encode(publisher.sign(&legacy)),
        )?;
        // This is an actual historical tuple-only envelope, not a v1 signature
        // mislabeled with the new account-bound selector. Its failure must be
        // incomplete payload coverage, not merely a cross-domain mismatch.
        fs::write(
            published.artifact_dir.join("publisher.toml"),
            format!(
                "publisher_id='p'\nname='mixed'\nversion='1.0.0'\ncontent_hash='{}'\n",
                legacy.content_hash,
            ),
        )?;
        let error = registry.verify("mixed", "1.0.0").unwrap_err();
        writeln!(log, "legacy unsigned-code boundary: {error:#}")?;
        assert!(error.to_string().contains("signature verification failed"));
        Ok(())
    });
}

#[test]
fn materialization_never_overwrites_an_existing_destination() {
    support::logged("no_clobber_staging", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let registry = Registry::new(temporary.path().join("market"));
        registry.publish(
            &load_extension(&source)?,
            &source,
            &PublisherIdentity::from_seed("p", [3; 32]),
        )?;
        let destination = temporary.path().join("destination");
        fs::create_dir(&destination)?;
        fs::write(destination.join("keep"), b"existing bytes")?;
        let error = registry.fetch_verified("mixed", "1.0.0", &destination).unwrap_err();
        writeln!(log, "staging refusal: {error:#}")?;
        assert!(error.to_string().contains("must be empty"));
        assert_eq!(fs::read(destination.join("keep"))?, b"existing bytes");
        assert_eq!(fs::read_dir(destination)?.count(), 1);
        Ok(())
    });
}

#[cfg(windows)]
#[test]
fn windows_payload_junction_is_rejected_without_reading_its_target() {
    use ah_process_output::ReliableOutput;
    support::logged("windows_reparse_rejection", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside)?;
        fs::write(outside.join("secret"), b"outside")?;
        let junction = source.join("ui/junction");
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(junction.to_string_lossy().replace('/', "\\"))
            .arg(outside.to_string_lossy().replace('/', "\\"))
            .reliable_output()?;
        log.write_all(&output.stdout)?;
        log.write_all(&output.stderr)?;
        assert!(
            output.status.success(),
            "junction fixture creation must actually succeed"
        );
        let result = load_extension(&source);
        // Remove only the junction, never recurse through its target.
        fs::remove_dir(&junction)?;
        let error = result.unwrap_err();
        writeln!(log, "junction refused: {error:#}")?;
        assert_eq!(fs::read(outside.join("secret"))?, b"outside");
        // Registry discovery must not follow a name directory junction either.
        fixture(&outside.join("1.0.0"))?;
        fs::write(outside.join("1.0.0/extra.sig"), "00".repeat(64))?;
        let market = temporary.path().join("market");
        fs::create_dir(&market)?;
        let name_junction = market.join("mixed");
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(name_junction.to_string_lossy().replace('/', "\\"))
            .arg(outside.to_string_lossy().replace('/', "\\"))
            .reliable_output()?;
        log.write_all(&output.stdout)?;
        log.write_all(&output.stderr)?;
        assert!(output.status.success());
        let registry = Registry::new(&market);
        let versions = registry.versions("mixed");
        let resolved = registry.resolve_version("mixed", Some("1.0.0"));
        let verified = registry.verify("mixed", "1.0.0");
        fs::remove_dir(name_junction)?;
        assert!(versions.is_empty());
        assert!(resolved.is_err());
        assert!(verified.is_err());
        Ok(())
    });
}

#[test]
fn portable_executable_metadata_is_strict_and_authenticated() {
    support::logged("portable_executable_metadata", |log| {
        for (invalid, expected) in [
            ("schema_version=2\nexecutables=[]", "unknown portable"),
            (
                "schema_version=1\nexecutables=[]\nextra=true",
                "unknown field",
            ),
            (
                "schema_version=1\nexecutables=['ui/main.js','ui/main.js']",
                "duplicate executable",
            ),
            (
                "schema_version=1\nexecutables=['ui']",
                "captured payload file",
            ),
            (
                "schema_version=1\nexecutables=['outside']",
                "captured payload file",
            ),
            (
                "schema_version=1\nexecutables=['UI/main.js']",
                "captured payload file",
            ),
            ("schema_version=1\nexecutables=['../outside']", "dot path"),
        ] {
            let temporary = tempfile::tempdir()?;
            fixture(temporary.path())?;
            fs::write(temporary.path().join("payload-metadata.toml"), invalid)?;
            let error = load_extension(temporary.path()).unwrap_err();
            writeln!(log, "metadata refusal: {error:#}")?;
            assert!(error.to_string().contains(expected), "{error:#}");
        }
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        let registry = Registry::new(temporary.path().join("market"));
        let publisher = PublisherIdentity::from_seed("p", [19; 32]);
        let published = registry.publish(&load_extension(&source)?, &source, &publisher)?;
        fs::write(
            published.artifact_dir.join("payload-metadata.toml"),
            "schema_version=1\nexecutables=['ui/main.js']",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                published.artifact_dir.join("ui/main.js"),
                fs::Permissions::from_mode(0o755),
            )?;
        }
        let error = registry.verify("mixed", "1.0.0").unwrap_err();
        writeln!(log, "altered executable intent: {error:#}")?;
        assert!(error.to_string().contains("signature verification failed"));
        Ok(())
    });
}

#[cfg(unix)]
#[test]
fn unix_signed_executable_intent_survives_staging_and_rejects_mode_drift() {
    use std::os::unix::fs::PermissionsExt;
    support::logged("unix_signed_executable_modes", |log| {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("source");
        fixture(&source)?;
        fs::write(source.join("ui/helper"), b"#!/bin/sh\nexit 99\n")?;
        fs::set_permissions(source.join("ui/helper"), fs::Permissions::from_mode(0o4755))?;
        let registry = Registry::new(temporary.path().join("market"));
        let published = registry.publish(
            &load_extension(&source)?,
            &source,
            &PublisherIdentity::from_seed("p", [20; 32]),
        )?;
        assert_eq!(
            fs::metadata(published.artifact_dir.join("ui/helper"))?.permissions().mode() & 0o7777,
            0o755
        );
        let stage = temporary.path().join("stage");
        let verified = registry.fetch_verified("mixed", "1.0.0", &stage)?;
        assert_eq!(
            fs::metadata(stage.join("ui/helper"))?.permissions().mode() & 0o7777,
            0o755
        );
        assert_eq!(
            fs::metadata(stage.join("ui/main.js"))?.permissions().mode() & 0o7777,
            0o644
        );
        assert_eq!(
            load_extension(&stage)?.version_identity(),
            *verified.identity()
        );
        fs::set_permissions(
            published.artifact_dir.join("ui/helper"),
            fs::Permissions::from_mode(0o644),
        )?;
        let error = registry.verify("mixed", "1.0.0").unwrap_err();
        writeln!(log, "mode drift: {error:#}")?;
        assert!(format!("{error:#}").contains("executable metadata disagrees"));
        Ok(())
    });
}

#[cfg(unix)]
#[test]
fn unix_payload_symlink_and_fifo_are_rejected_without_following_or_blocking() {
    support::logged("unix_link_and_fifo_rejection", |log| {
        let temporary = tempfile::tempdir()?;
        fixture(temporary.path())?;
        let link = temporary.path().join("ui/link");
        std::os::unix::fs::symlink("../skills/help.md", &link)?;
        let error = load_extension(temporary.path()).unwrap_err();
        writeln!(log, "symlink: {error:#}")?;
        fs::remove_file(link)?;
        std::os::unix::fs::symlink("skills", temporary.path().join("linked"))?;
        fs::write(
            temporary.path().join("extra.toml"),
            MANIFEST.replace("skills/help.md", "linked/help.md"),
        )?;
        let error = load_extension(temporary.path()).unwrap_err();
        writeln!(log, "intermediate directory symlink: {error:#}")?;
        fs::remove_file(temporary.path().join("linked"))?;
        fs::write(temporary.path().join("extra.toml"), MANIFEST)?;
        let output = std::process::Command::new("mkfifo")
            .arg(temporary.path().join("ui/fifo"))
            .reliable_output()?;
        log.write_all(&output.stdout)?;
        log.write_all(&output.stderr)?;
        assert!(output.status.success());
        let started = std::time::Instant::now();
        let error = load_extension(temporary.path()).unwrap_err();
        writeln!(log, "fifo: {error:#}")?;
        assert!(error.to_string().contains("special file"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        Ok(())
    });
}

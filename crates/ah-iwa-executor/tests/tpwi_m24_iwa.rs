// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore canonicality disconfirming disconfirmingly IPNS ipns iwa nixbase nocapture swbn unconsented

#![allow(clippy::disallowed_methods)]
// the two-process rebuild probe communicates through stdout, so the child MUST print and the parent MUST parse; and a QUALIFIED skip prints its reason rather than passing silently

//! TPWI **M24** — `browser_iwa_operator_private`, the verifiable-client browser
//! executor.
//!
//! Three of the milestone's seven named tests live here:
//! `t_iwa_downgrade_resistance`, `t_iwa_bundle_reproducible_and_logged` and
//! `t_iwa_autoupdate_without_monitor_denied_release`.

use ah_iwa_executor::distribution::{
    ContentId, DistributionError, ReleaseRecord, release_record_for, verify_distribution,
};
use ah_iwa_executor::downgrade::{
    ConsentedIwaUpgrade, IwaUpgradeConsent, PinnedIwaRelease, ReleaseRefusal, strong_tier_origin,
};
use ah_iwa_executor::equivalence::{
    EquivalenceRefusal, EquivalenceRequirement, code_verify_fallback_profile,
    isolated_web_app_profile,
};
use ah_iwa_executor::monitor::{
    ClientVerifierBasis, MonitorIndependence, MonitorRefusal, MonitorVerdict, ReferenceMonitor,
};
use ah_iwa_executor::swbn::{self, SignedWebBundleId};
use ah_iwa_executor::test_support::{IwaFixture, fixture_root_hash};
use ah_native_root::log::LogCheckpoint;
use ah_process_output::ReliableOutput;
use ed25519_dalek::SigningKey;

/// The milestone's canonical bundle, built from fixed inputs.
///
/// Shared by the rebuild probe and the child process it spawns, so the two
/// builds really are of the same thing. A function rather than a constant
/// because the point is to run the *builder* twice.
fn canonical_bundle() -> Vec<u8> {
    let mut builder = ah_iwa_executor::bundle::WebBundleBuilder::new();
    // Deliberately pushed out of sorted order: the canonicality claim is that
    // the output is a function of the resource SET, so a probe that pushes in
    // sorted order cannot distinguish a sorting builder from a non-sorting one.
    builder.push(ah_iwa_executor::bundle::BundledResource::new(
        "/index.html",
        "text/html;charset=utf-8",
        b"<!doctype html><title>ah byos executor</title><script src=/runtime.js></script>".to_vec(),
    ));
    builder.push(ah_iwa_executor::bundle::BundledResource::new(
        "/.well-known/manifest.webmanifest",
        "application/manifest+json",
        br#"{"id":"/","name":"ah byos executor","start_url":"/index.html","display":"standalone"}"#
            .to_vec(),
    ));
    builder.push(ah_iwa_executor::bundle::BundledResource::new(
        "/runtime.js",
        "text/javascript",
        b"/* the BYOS executor runtime */\n".to_vec(),
    ));
    builder.push(ah_iwa_executor::bundle::BundledResource::new(
        "/icon.svg",
        "image/svg+xml",
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144"><rect width="144" height="144" fill="#1b1b1b"/><circle cx="72" cy="72" r="40" fill="#f0f0f0"/></svg>"##.to_vec(),
    ));
    builder.build().expect("the canonical bundle builds")
}

/// The signing key the reproducibility probe uses.
///
/// Fixed bytes, because Ed25519 is deterministic and a byte-identical rebuild of
/// a *signed* bundle requires the same key. A release key would come from the
/// signing step; the claim under test is that nothing *else* in the pipeline
/// varies.
fn probe_key() -> SigningKey {
    SigningKey::from_bytes(&[0x11; 32])
}

/// The environment variable that turns the emitting test below into the child
/// half of the two-process rebuild probe.
const EMIT_ENV: &str = "AH_IWA_M24_EMIT_BUNDLE";

/// The child half of the two-process rebuild probe. Not a test in its own right.
///
/// # Why a second PROCESS and not a second call
///
/// A same-process double build cannot detect a `HashMap` in the pipeline: Rust's
/// default hasher is seeded once per process, so two builds in one process see
/// the *same* iteration order and agree even if the order is random. Two
/// processes get two seeds. This is the one shape an in-process determinism
/// check structurally cannot see, and the deliverable is a byte-identical
/// rebuild.
#[test]
fn emit_bundle_digest_for_the_rebuild_probe() {
    if std::env::var_os(EMIT_ENV).is_none() {
        // Not the child. Assert the thing that makes the parent's comparison
        // meaningful, so this test is not a no-op when it is skipped: the
        // builder produces a non-trivial bundle.
        assert!(canonical_bundle().len() > 200);
        return;
    }
    let swbn = swbn::sign(&probe_key(), &canonical_bundle());
    println!(
        "AH_IWA_SWBN_SHA256={}",
        ah_iwa_executor::digest::hex(&ah_iwa_executor::digest::sha256(&swbn))
    );
    println!("AH_IWA_SWBN_LEN={}", swbn.len());
    println!("AH_IWA_SWBN_CID={}", ContentId::from_bytes(&swbn).as_str());
}

/// Rebuild the bundle in a **separate process** and return its reported
/// `(sha256 hex, byte length, cid)`.
fn rebuild_in_a_child_process() -> (String, usize, String) {
    let exe = std::env::current_exe().expect("the OS reports the running test binary");
    let output = std::process::Command::new(&exe)
        .args([
            "--exact",
            "emit_bundle_digest_for_the_rebuild_probe",
            "--nocapture",
        ])
        .env(EMIT_ENV, "1")
        .reliable_output()
        .expect("the test binary re-execs");
    assert!(
        output.status.success(),
        "the child build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let field = |key: &str| -> String {
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("the child did not print {key}; stdout was:\n{stdout}"))
            .trim()
            .to_string()
    };
    (
        field("AH_IWA_SWBN_SHA256="),
        field("AH_IWA_SWBN_LEN=").parse().expect("a length"),
        field("AH_IWA_SWBN_CID="),
    )
}

/// `nix store add-path` the bytes twice and return the two store paths, or
/// `None` when there is no `nix` to drive.
///
/// # Why this is the external arbiter for byte-identity
///
/// A store path is content-addressed by a NAR hash **Nix computes**, with no
/// involvement from this crate: two identical files land on one path and two
/// different files cannot. So an equality between two store paths is a second,
/// independent implementation agreeing that the two builds produced the same
/// bytes — which is exactly what *"rebuilds byte-identically"* means, and it is
/// not something this crate's own digest can establish about itself.
fn nix_store_paths(bytes: &[u8], runs: usize) -> Option<Vec<String>> {
    let nix = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("nix"))
        .find(|candidate| candidate.is_file())?;
    let mut paths = Vec::new();
    for run in 0..runs {
        let dir = tempfile::tempdir().expect("tempdir");
        // A different containing directory each time, so the store path cannot
        // be the same merely because the input path was.
        let file = dir.path().join(format!("run-{run}-ah-byos-executor.swbn"));
        std::fs::write(&file, bytes).expect("write the artifact");
        let output = std::process::Command::new(&nix)
            .args(["store", "add-path", "--name", "ah-byos-executor.swbn"])
            .arg(&file)
            .reliable_output()
            .expect("nix runs");
        if !output.status.success() {
            return None;
        }
        paths.push(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    Some(paths)
}

// ---------------------------------------------------------------------------
// t_iwa_bundle_reproducible_and_logged
// ---------------------------------------------------------------------------

/// **M24 verification:** the released `.swbn` rebuilds byte-identically and its
/// `artifact_sha256` is present in the transparency log and matches the CID's
/// bytes.
///
/// # Four independent facts, and what each one buys
///
/// 1. **A rebuild in a separate process produces the identical digest.** Two
///    processes means two hasher seeds, which is the only way to see a `HashMap`
///    in the pipeline. The length and the CID are compared as well, so a digest
///    collision is not the only thing standing between a pass and a fail.
/// 2. **`nix store add-path` twice gives one store path.** Nix's NAR hash is an
///    implementation that is not this crate, so this is the external arbiter for
///    byte-identity rather than our own digest agreeing with itself. A third run
///    over *different* bytes must give a *different* path — without that, "the
///    paths are equal" is satisfied by a store that ignores content.
/// 3. **The measurement is in the log**, verified with a real RFC 6962 inclusion
///    proof against the client's **pinned** checkpoint, and the logged
///    `artifact_hash` equals `sha256(canonical .swbn bytes)`.
/// 4. **The CID names the bytes**, checked by decoding the declared locator and
///    comparing the digest *it* carries — not by recomputing it from the digest
///    just checked, which would be one fact stated twice.
///
/// # What is QUALIFIED here
///
/// This drives the **builder**'s reproducibility and Nix's agreement about the
/// resulting bytes. It does **not** drive a `nix build` of a release derivation,
/// because no such derivation exists in this repo yet — `ah-byos-executor.swbn`
/// is not a packaging target. The deliverable's "reusing the repo's Nix tooling"
/// is therefore met for the *witness* (`nix store add-path`, the content
/// addressing) and not for the *build*; see the ledger entry's qualification.
#[test]
fn t_iwa_bundle_reproducible_and_logged() {
    let swbn = swbn::sign(&probe_key(), &canonical_bundle());
    let digest_hex = ah_iwa_executor::digest::hex(&ah_iwa_executor::digest::sha256(&swbn));
    let cid = ContentId::from_bytes(&swbn);

    // (1) A rebuild in a separate process.
    let (child_digest, child_len, child_cid) = rebuild_in_a_child_process();
    assert_eq!(
        child_digest, digest_hex,
        "a rebuild in a separate process must produce the identical digest"
    );
    assert_eq!(child_len, swbn.len(), "and the identical length");
    assert_eq!(child_cid, cid.as_str(), "and the identical locator");

    // (2) Nix's own content addressing as the external arbiter. Two runs over
    // the same bytes from two different input paths, plus a third over
    // DIFFERENT bytes as the positive control: without it, "the two paths are
    // equal" is satisfied by a store that ignores its input.
    match nix_store_paths(&swbn, 2) {
        Some(paths) => {
            assert_eq!(paths.len(), 2);
            assert_eq!(
                paths[0], paths[1],
                "`nix store add-path` must land identical bytes on one store path"
            );
            assert!(paths[0].starts_with("/nix/store/"), "{}", paths[0]);
            let mut different = swbn.clone();
            let last = different.len() - 1;
            different[last] ^= 0x01;
            let other = nix_store_paths(&different, 1).expect("nix was available a line ago");
            assert_ne!(
                other[0], paths[0],
                "one byte of difference must produce a different store path, or the equality \
                 above says nothing about the content"
            );
        }
        None => {
            // Recorded rather than silently skipped. The other three facts stand
            // on their own and this one is the external arbiter, so its absence
            // is a weakening that has to be visible in the output.
            println!(
                "QUALIFIED: no usable `nix` on PATH, so the external byte-identity arbiter did \
                 not run; facts 1, 3 and 4 still hold"
            );
        }
    }

    // (3) The measurement is in the log, against the PINNED checkpoint.
    let mut fixture = IwaFixture::new();
    let release = fixture.release("1.0.0");
    let monitor = fixture.monitor(&release);
    let bundle = release.verified_bundle();
    let verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&bundle),
            release.distribution(),
            release.log_record(fixture.log()),
        )
        .expect("the released measurement is in the pinned log");
    assert_eq!(
        verdict.measurement_hex(),
        release.distribution().measurement_hex(),
        "the logged artifact_hash must BE sha256(canonical .swbn bytes)"
    );
    assert_eq!(
        verdict.pinned_checkpoint(),
        fixture.pinned_checkpoint(),
        "the monitor verified consistency FROM the client's own checkpoint"
    );
    assert!(
        verdict.proved_in().tree_size > verdict.pinned_checkpoint().tree_size,
        "and the inclusion proof was in a LARGER history, because a log only grows"
    );
    assert_eq!(verdict.logged_version(), "1.0.0");

    // The negative on the same axis, one variable changed: the SAME release
    // presented with the record a publisher of an unlogged release can actually
    // produce — real entry bytes, the log's real checkpoint, a real consistency
    // proof, and an inclusion proof for a leaf that is not this one.
    match monitor.attest(
        ClientVerifierBasis::isolated_web_app(&bundle),
        release.distribution(),
        release.unlogged_record(fixture.log()),
    ) {
        Err(MonitorRefusal::NotInThePinnedLog(ah_native_root::log::LogRefusal::NotIncluded {
            ..
        })) => {}
        other => panic!("a release with no inclusion proof must be refused: {other:?}"),
    }

    // (4) The CID names the bytes, by the independent path.
    let record = release_record_for(&swbn, "publisher-signature", "deriv-m24");
    let distribution = verify_distribution(&record, &swbn).expect("the record verifies");
    assert_eq!(distribution.measurement_hex(), digest_hex);
    assert_eq!(distribution.cid().as_str(), cid.as_str());
    assert_eq!(
        distribution.cid().digest_hex(),
        digest_hex,
        "the digest INSIDE the locator must be the measurement"
    );
    // And the decisive negative: a record whose two fields agree with each other
    // and describe different bytes.
    let other_bytes = swbn::sign(&SigningKey::from_bytes(&[0x12; 32]), &canonical_bundle());
    let consistent_but_wrong = release_record_for(&other_bytes, "sig", "deriv-m24");
    assert!(matches!(
        verify_distribution(&consistent_but_wrong, &swbn),
        Err(DistributionError::DigestMismatch { .. })
    ));
    assert!(verify_distribution(&consistent_but_wrong, &other_bytes).is_ok());
}

// ---------------------------------------------------------------------------
// t_iwa_downgrade_resistance
// ---------------------------------------------------------------------------

/// **M24 verification:** a DNS-origin executor requesting strong-tier release, a
/// signed-but-unlogged bundle, a logged-but-unpinned upgrade, a stale pinned
/// hash, and a Code-Verify fallback lacking independent whole-app verification
/// all fail closed.
///
/// # Five cases, each asserted at its own stage, each with a positive control
///
/// The campaign's rule is that a refusal credited to the wrong stage is a false
/// claim about which check is load-bearing, so every case below asserts the
/// refusal **value** and is reached with exactly one variable changed from an
/// input that succeeds.
///
/// # And the sixth thing, which is the one the deliverable is really about
///
/// *"no AH-server-controlled decision point"* is a claim about the **signature**
/// of `PinnedIwaRelease::release`, so it is driven in the disconfirming
/// direction: every field a server or a publisher controls is varied at a fixed
/// pin, and the verdict changes only with the bytes. A claim that a check is
/// correctly placed is not evidence; an input that would reveal a
/// server-controlled override is.
#[test]
fn t_iwa_downgrade_resistance() {
    let mut fixture = IwaFixture::new();
    let pinned_release = fixture.release("1.0.0");
    let monitor = fixture.monitor(&pinned_release);
    let pin = fixture.pinned_release(&pinned_release);

    // THE POSITIVE CONTROL FOR EVERYTHING BELOW, established first so that each
    // refusal is one variable away from an acceptance rather than from nothing.
    let bundle = pinned_release.verified_bundle();
    let verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&bundle),
            pinned_release.distribution(),
            pinned_release.log_record(fixture.log()),
        )
        .expect("the pinned release attests");
    let released = pin.release(verdict, None).expect("the pinned release is cleared");
    assert_eq!(
        released.measurement(),
        pinned_release.distribution().measurement_hex()
    );
    assert_eq!(released.origin(), pinned_release.bundle_id().origin());
    assert_eq!(released.upgraded_from(), None);
    assert_eq!(released.release_version(), "1.0.0");
    // A fixture monitor's pin is a temporary directory, so the production claim
    // is correctly WITHHELD rather than granted. The fixture cannot establish
    // the strong claim on easier terms, and that is visible in the value.
    assert!(!released.may_claim_operator_non_exfiltration());
    assert!(!released.monitor_externally_pinned());

    // ---- (1) A DNS-origin executor asking for the strong tier. ----
    for dns in [
        "https://executor.ah.example",
        "https://byos-executor.example.com",
        "http://localhost:8080",
        "executor.ah.example",
        "",
    ] {
        match strong_tier_origin(dns) {
            Err(ReleaseRefusal::OriginIsNotKeyDerived {
                presented, scheme, ..
            }) => {
                assert_eq!(presented, dns);
                assert_eq!(scheme, "isolated-app");
            }
            other => panic!("`{dns}` must be refused the strong tier: {other:?}"),
        }
    }
    // The four mandatory identity shapes over the pinned origin, so "a DNS
    // origin is refused" is not satisfied by a gate that refuses everything.
    let good_origin = pinned_release.bundle_id().origin();
    assert_eq!(
        strong_tier_origin(&good_origin).expect("the pinned origin is granted"),
        *pinned_release.bundle_id()
    );
    // extension, with and without a label boundary
    for suffix in [".evil.test", "evil"] {
        assert!(matches!(
            strong_tier_origin(&format!("{good_origin}{suffix}")),
            Err(ReleaseRefusal::OriginIsNotKeyDerived { .. })
        ));
    }
    // prefix
    assert!(matches!(
        strong_tier_origin(&good_origin[..good_origin.len() - 1]),
        Err(ReleaseRefusal::OriginIsNotKeyDerived { .. })
    ));
    // a URL rather than an origin: the trailing slash is the whole difference
    assert!(matches!(
        strong_tier_origin(&format!("{good_origin}/")),
        Err(ReleaseRefusal::OriginIsNotKeyDerived { .. })
    ));
    // case variant: REFUSED, deliberately, and the reason is recorded — a
    // Signed Web Bundle ID is lowercase base32, so the uppercase spelling is not
    // in the alphabet at all rather than being a normalization question.
    assert!(matches!(
        strong_tier_origin(&good_origin.to_ascii_uppercase()),
        Err(ReleaseRefusal::OriginIsNotKeyDerived { .. })
    ));

    // A validly signed bundle from ANOTHER developer: it verifies, its origin is
    // key-derived, and it is still not this installation's origin. One variable
    // — the signing key.
    let other_key = SigningKey::from_bytes(&[0x7e; 32]);
    let foreign = fixture.release_signed_by("1.0.0", Some(&other_key));
    let foreign_monitor = fixture.monitor(&foreign);
    let foreign_bundle = foreign.verified_bundle();
    assert!(
        swbn::verify(foreign.swbn()).is_ok(),
        "the foreign bundle must really verify, or this tests the wrong thing"
    );
    let foreign_verdict = foreign_monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&foreign_bundle),
            foreign.distribution(),
            foreign.log_record(fixture.log()),
        )
        .expect("the foreign release is genuinely logged and attests");
    match pin.release(foreign_verdict, None) {
        Err(ReleaseRefusal::NotThePinnedOrigin { found, pinned }) => {
            assert_eq!(found, foreign.bundle_id().origin());
            assert_eq!(pinned, pinned_release.bundle_id().origin());
            assert_ne!(found, pinned);
        }
        other => panic!("another developer's origin must be refused: {other:?}"),
    }

    // ---- (2) A signed-but-unlogged bundle. ----
    // Built and signed by the pinned key, correctly measured, with the record a
    // publisher who never logged it can actually produce: honest entry bytes,
    // the log's real checkpoint, a real consistency proof, and an inclusion
    // proof for a leaf that is not this release's.
    match monitor.attest(
        ClientVerifierBasis::isolated_web_app(&bundle),
        pinned_release.distribution(),
        pinned_release.unlogged_record(fixture.log()),
    ) {
        Err(MonitorRefusal::NotInThePinnedLog(ah_native_root::log::LogRefusal::NotIncluded {
            ..
        })) => {}
        other => panic!("an unlogged release must be refused by the monitor: {other:?}"),
    }
    // A server-side FORK is the sharper version of the same case: the release is
    // genuinely included and the fork's own checkpoint is presented.
    let fork = fixture.forked_log();
    match monitor.attest(
        ClientVerifierBasis::isolated_web_app(&bundle),
        pinned_release.distribution(),
        pinned_release.log_record(&fork),
    ) {
        Err(MonitorRefusal::NotInThePinnedLog(_)) => {}
        other => panic!("a forked log must be refused: {other:?}"),
    }

    // ---- (3) A logged-but-unpinned upgrade. ----
    // Genuinely in the pinned log, correctly measured, honestly signed by the
    // pinned key — and nobody consented. This is the case a transparency log
    // alone would wave through.
    let upgrade = fixture.release("2.0.0");
    let upgrade_bundle = upgrade.verified_bundle();
    let upgrade_verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&upgrade_bundle),
            upgrade.distribution(),
            upgrade.log_record(fixture.log()),
        )
        .expect("the upgrade is genuinely logged, which is the point");
    match pin.release(upgrade_verdict, None) {
        Err(ReleaseRefusal::MeasurementIsNotPinned { measured, pinned }) => {
            assert_eq!(measured, upgrade.distribution().measurement_hex());
            assert_eq!(pinned, pinned_release.distribution().measurement_hex());
        }
        other => panic!("a logged but unconsented upgrade must be refused: {other:?}"),
    }
    // One variable: consent from the policy's authority. Now it clears, which
    // is what proves the refusal above was about consent and not about the
    // release.
    let upgrade_verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&upgrade_bundle),
            upgrade.distribution(),
            upgrade.log_record(fixture.log()),
        )
        .expect("the upgrade attests");
    let consented = ConsentedIwaUpgrade::record(&upgrade_verdict, &fixture.iwa_consent(&upgrade))
        .expect("the installation's own authority consents");
    assert_eq!(
        consented.measurement(),
        upgrade.distribution().measurement_hex()
    );
    let cleared = pin
        .release(upgrade_verdict, Some(consented))
        .expect("a consented upgrade clears");
    assert_eq!(
        cleared.measurement(),
        upgrade.distribution().measurement_hex()
    );
    assert_eq!(
        cleared.upgraded_from(),
        Some(pinned_release.distribution().measurement_hex().as_str()),
        "the audit record must name the pin that was superseded"
    );

    // Consent from the WRONG AUTHORITY, one variable changed and the authority
    // read from the monitor's policy rather than from the record.
    let upgrade_verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&upgrade_bundle),
            upgrade.distribution(),
            upgrade.log_record(fixture.log()),
        )
        .expect("the upgrade attests");
    let from_an_org = IwaUpgradeConsent {
        authority: ah_native_root::policy::ConsentAuthority::Org {
            mdm_policy_id: "some-mdm-policy".into(),
        },
        measurement: upgrade.distribution().measurement_hex(),
    };
    match ConsentedIwaUpgrade::record(&upgrade_verdict, &from_an_org) {
        Err(ReleaseRefusal::ConsentFromWrongAuthority {
            expected,
            presented,
        }) => {
            assert!(expected.contains("fixture-user"), "{expected}");
            assert!(presented.contains("some-mdm-policy"), "{presented}");
        }
        other => panic!("consent from another authority must be refused: {other:?}"),
    }

    // Consent naming ANOTHER RELEASE, refused while it is being recorded.
    let names_another = IwaUpgradeConsent {
        authority: fixture.iwa_consent(&upgrade).authority,
        measurement: foreign.distribution().measurement_hex(),
    };
    match ConsentedIwaUpgrade::record(&upgrade_verdict, &names_another) {
        Err(ReleaseRefusal::ConsentNamesAnotherRelease {
            consented: named,
            attested,
        }) => {
            assert_eq!(named, foreign.distribution().measurement_hex());
            assert_eq!(attested, upgrade.distribution().measurement_hex());
        }
        other => panic!("consent for another release must be refused: {other:?}"),
    }

    // And a consent RECORDED for one release, carried to another's release
    // call. Reachable because `ConsentedIwaUpgrade` is a value, which is why
    // the arm is a check and not a label.
    let foreign_verdict_for_consent = foreign_monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&foreign_bundle),
            foreign.distribution(),
            foreign.log_record(fixture.log()),
        )
        .expect("the foreign release attests");
    let consent_for_foreign =
        ConsentedIwaUpgrade::record(&foreign_verdict_for_consent, &fixture.iwa_consent(&foreign))
            .expect("the authority consents to the foreign release");
    let upgrade_verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&upgrade_bundle),
            upgrade.distribution(),
            upgrade.log_record(fixture.log()),
        )
        .expect("the upgrade attests");
    match pin.release(upgrade_verdict, Some(consent_for_foreign)) {
        Err(ReleaseRefusal::ConsentIsForAnotherArtifact {
            consented: named,
            measured,
        }) => {
            assert_eq!(named, foreign.distribution().measurement_hex());
            assert_eq!(measured, upgrade.distribution().measurement_hex());
        }
        other => panic!("a consent recorded for another release must be refused: {other:?}"),
    }

    // ---- (4) A stale pinned hash — the downgrade proper. ----
    // The installation is now pinned to 2.0.0. An attacker serves 1.0.0: older,
    // validly signed by the SAME key, genuinely in the SAME log, correctly
    // measured, reproducibly built. Every check except the pin passes.
    let pin_at_v2 = fixture.pinned_release(&upgrade);
    let monitor_at_v2 = fixture.monitor(&upgrade);
    let downgrade_verdict = monitor_at_v2
        .attest(
            ClientVerifierBasis::isolated_web_app(&bundle),
            pinned_release.distribution(),
            pinned_release.log_record(fixture.log()),
        )
        .expect("the OLD release is still in the log and still attests, which is the trap");
    assert_eq!(downgrade_verdict.logged_version(), "1.0.0");
    match pin_at_v2.release(downgrade_verdict, None) {
        Err(ReleaseRefusal::MeasurementIsNotPinned { measured, pinned }) => {
            assert_eq!(measured, pinned_release.distribution().measurement_hex());
            assert_eq!(pinned, upgrade.distribution().measurement_hex());
        }
        other => panic!("a downgrade to an older logged release must be refused: {other:?}"),
    }
    // The positive control on the same axis with ONE variable changed — which
    // release is served — so the refusal is about the pin and not about 1.0.0.
    let current_verdict = monitor_at_v2
        .attest(
            ClientVerifierBasis::isolated_web_app(&upgrade_bundle),
            upgrade.distribution(),
            upgrade.log_record(fixture.log()),
        )
        .expect("2.0.0 attests");
    assert!(pin_at_v2.release(current_verdict, None).is_ok());
    // THE VERSION IS NOT THE CHECK, asserted rather than implied: 1.0.0 is
    // refused against a 2.0.0 pin, and 2.0.0 is equally refused against a 1.0.0
    // pin. A version comparison would accept the second.
    let newer_verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&upgrade_bundle),
            upgrade.distribution(),
            upgrade.log_record(fixture.log()),
        )
        .expect("2.0.0 attests against the 1.0.0 monitor too");
    assert!(matches!(
        pin.release(newer_verdict, None),
        Err(ReleaseRefusal::MeasurementIsNotPinned { .. })
    ));

    // A pin naming ANOTHER LOG: the monitor is working correctly and verified
    // against its own pinned checkpoint, but this pin names a different
    // history. Exactly one variable changes — the checkpoint's ROOT, with the
    // tree size held — so the refusal cannot be about a size mismatch.
    let pin_on_another_log = PinnedIwaRelease {
        pinned_checkpoint: LogCheckpoint {
            tree_size: fixture.pinned_checkpoint().tree_size,
            root: fixture_root_hash(0xab),
        },
        ..pin.clone()
    };
    assert_ne!(
        pin_on_another_log.pinned_checkpoint.root,
        fixture.pinned_checkpoint().root
    );
    assert_eq!(
        pin_on_another_log.pinned_checkpoint.tree_size,
        fixture.pinned_checkpoint().tree_size
    );
    let verdict = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&bundle),
            pinned_release.distribution(),
            pinned_release.log_record(fixture.log()),
        )
        .expect("attests");
    match pin_on_another_log.release(verdict, None) {
        Err(ReleaseRefusal::VerdictIsAgainstAnotherLog {
            verdict_tree_size,
            verdict_root,
            pinned_tree_size,
            pinned_root,
        }) => {
            assert_eq!(verdict_tree_size, fixture.pinned_checkpoint().tree_size);
            assert_eq!(pinned_tree_size, fixture.pinned_checkpoint().tree_size);
            assert_eq!(verdict_root, fixture.pinned_checkpoint().root.to_vec());
            assert_eq!(pinned_root, fixture_root_hash(0xab).to_vec());
        }
        other => panic!("a verdict against another log must be refused: {other:?}"),
    }

    // A third-party monitor whose independence was established against a
    // DIFFERENT subject. `MonitorVerdict::record` is public so an external
    // monitor can be honest; this is the defence against a dishonest one, and it
    // is reachable only through that public route — which is why the arm is a
    // check and not a label.
    let independence_for_another = MonitorIndependence::establish(
        monitor.verifier(),
        &upgrade.distribution().measurement_hex(),
    )
    .expect("establishes against the other subject");
    let logged = ah_native_root::log::verify_release_in_log(
        &monitor.pinned_checkpoint(),
        pinned_release.log_record(fixture.log()),
    )
    .expect("the pinned release is logged");
    let crooked = MonitorVerdict::record(
        independence_for_another,
        ClientVerifierBasis::isolated_web_app(&bundle),
        monitor.pinned_checkpoint(),
        monitor.verifier().policy().policy().consent_authority.clone(),
        logged,
        pinned_release.distribution(),
    )
    .expect("the monitor's own join still passes; the mismatch is in the independence");
    match pin.release(crooked, None) {
        Err(ReleaseRefusal::VerdictSubjectIsNotTheRelease {
            subject, measured, ..
        }) => {
            assert_eq!(subject, upgrade.distribution().measurement_hex());
            assert_eq!(measured, pinned_release.distribution().measurement_hex());
        }
        other => panic!("a verdict whose subject is another artifact must be refused: {other:?}"),
    }

    // ---- (5) A Code-Verify fallback lacking independent whole-app verification. ----
    let code_verify = code_verify_fallback_profile().reviewed_by("an external reviewer");
    match code_verify.certify() {
        Err(EquivalenceRefusal::RequirementsNotMet { missing, .. }) => {
            assert_eq!(
                missing,
                vec![
                    EquivalenceRequirement::IndependentRootOfTrust,
                    EquivalenceRequirement::WholeAppImmutableMeasurement,
                ],
                "the two clauses Code Verify misses are the deliverable's parenthesis"
            );
        }
        other => panic!("Code Verify must not be certified: {other:?}"),
    }
    assert!(code_verify.tier().falls_back_to_local_native());
    // There is therefore no `EquivalentVerifier` basis to build, which is the
    // structural half: the refusal is the absence of a value, not a flag.
    // The positive control: a profile meeting all seven AND reviewed certifies,
    // and that certificate does produce a basis.
    let equivalent = isolated_web_app_profile()
        .reviewed_by("an external reviewer")
        .certify()
        .expect("a fully compliant reviewed verifier certifies");
    let basis = ClientVerifierBasis::equivalent(equivalent);
    assert!(basis.describe().contains("an external reviewer"));

    // ---- (6) No AH-server-controlled decision point, driven disconfirmingly. ----
    // Vary every field a publisher or a server controls, at a FIXED pin, and
    // require the verdict to be a function of the bytes alone.
    let mut accepted_without_the_right_bytes = Vec::new();
    for (label, record) in server_controlled_variations(pinned_release.record()) {
        // The record is the publisher's claim. A record that does not describe
        // the bytes must not verify, whatever else it says.
        if verify_distribution(&record, pinned_release.swbn()).is_ok()
            && record.artifact_sha256 != pinned_release.distribution().measurement_hex()
        {
            accepted_without_the_right_bytes.push(label);
        }
    }
    assert!(
        accepted_without_the_right_bytes.is_empty(),
        "these publisher-controlled variations changed nothing about the bytes and were still \
         accepted: {accepted_without_the_right_bytes:?}"
    );
    // And the signature field — the one thing a publisher fully controls and
    // which this crate deliberately treats as opaque — cannot change a verdict
    // in either direction.
    let mut any_signature = pinned_release.record().clone();
    any_signature.signature = "a signature nobody checked".into();
    assert!(
        verify_distribution(&any_signature, pinned_release.swbn()).is_ok(),
        "the publisher's manifest signature is audit material; treating it as an authorization \
         would be a second root of trust nobody pinned"
    );
    let mut empty_signature = pinned_release.record().clone();
    empty_signature.signature = String::new();
    assert!(verify_distribution(&empty_signature, pinned_release.swbn()).is_ok());
}

/// Every field of a release record a publisher or an AH server controls, varied
/// one at a time.
///
/// Returned as `(label, record)` so a failure names the field, which is the
/// difference between a finding and "something was accepted".
fn server_controlled_variations(base: &ReleaseRecord) -> Vec<(&'static str, ReleaseRecord)> {
    let mut out = Vec::new();
    let other = ContentId::from_bytes(b"some other release");
    let mut digest = base.clone();
    digest.artifact_sha256 = other.digest_hex();
    out.push(("artifact_sha256", digest));
    let mut cid = base.clone();
    cid.cid = other.as_str().to_string();
    out.push(("cid", cid));
    let mut ipns = base.clone();
    ipns.cid = format!("/ipns/{}", base.cid);
    out.push(("cid as an IPNS name", ipns));
    let mut derivation = base.clone();
    derivation.build_derivation_hash = "a derivation that did not build this".into();
    out.push(("build_derivation_hash", derivation));
    let mut both = base.clone();
    both.artifact_sha256 = other.digest_hex();
    both.cid = other.as_str().to_string();
    out.push(("artifact_sha256 AND cid, consistently", both));
    out
}

// ---------------------------------------------------------------------------
// t_iwa_autoupdate_without_monitor_denied_release
// ---------------------------------------------------------------------------

/// **M24 verification (M23 residual 6):** a validly-signed IWA update that is
/// not gated by the external reference monitor obtains no credential material.
///
/// # This is the milestone's own trap, driven
///
/// Chromium auto-updates an IWA on the **developer's signature alone**, and a
/// validly-signed update preserves the `isolated-app://` origin — so it inherits
/// the origin-bound PRF and the IndexedDB of the release the user pinned. The
/// update below is the real thing: same signing key, same origin, a signature
/// that `verify_strict` accepts, a canonical bundle, a correct distribution
/// record. Everything a developer can produce on their own.
///
/// And it obtains nothing, because the one thing it cannot produce is a
/// `MonitorVerdict`. That is **M23 residual 6 closed for the updater that
/// actually exists**: residual 6 observed that nothing forces a future updater
/// through the gate because there is no `ah` self-updater — but Chromium's IWA
/// updater is a live updater, and this is the constraint on it.
///
/// # What "obtains nothing" is asserted as
///
/// Not as a verdict. `ReleasedCredentialMaterial` has one producer, so the
/// assertion is that the only route to it requires a value the update cannot
/// assemble — checked three ways, the third of which is the one that matters:
///
/// 1. the update verifies as a Signed Web Bundle and preserves the origin, so it
///    is genuinely what Chromium would install;
/// 2. its measurement is not the pinned one, so the pin refuses it even *with* a
///    monitor's verdict;
/// 3. **there is no route from a signature to a verdict**: the signature
///    establishes a `VerifiedSignedBundle`, and the next stage consumes a
///    `MonitorVerdict`, whose producer needs a `LoggedRelease` — so the gap is a
///    value the developer does not have rather than a check anybody could delete.
#[test]
fn t_iwa_autoupdate_without_monitor_denied_release() {
    let mut fixture = IwaFixture::new();
    let pinned_release = fixture.release("1.0.0");
    let pin = fixture.pinned_release(&pinned_release);
    let monitor = fixture.monitor(&pinned_release);

    // The developer's auto-update: the SAME key, so the SAME origin, validly
    // signed, canonically built, with an honest distribution record. This is
    // exactly what Chromium accepts on the signature alone.
    let update = fixture.release_signed_by("1.0.1", None);
    let update_bundle = swbn::verify(update.swbn())
        .expect("a developer-signed update verifies — that is the whole problem");
    assert_eq!(
        update_bundle.id(),
        pinned_release.bundle_id(),
        "the update preserves the origin, which is why it inherits the PRF and the IndexedDB"
    );
    assert_eq!(
        update_bundle.signing_key().as_bytes(),
        pinned_release.verified_bundle().signing_key().as_bytes(),
        "and it is the same signing key"
    );
    assert!(
        verify_distribution(update.record(), update.swbn()).is_ok(),
        "and its distribution record is honest"
    );
    assert_ne!(
        update.distribution().measurement_hex(),
        pinned_release.distribution().measurement_hex(),
        "but it is different bytes, which is what an update is"
    );

    // (2) Even granting it a monitor's verdict — which is MORE than Chromium's
    // signature check gives it — the pin refuses, and the refusal names both
    // measurements. The verdict is obtained through the production monitor, not
    // constructed, because there is no constructor that would let it be.
    let attested = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&update_bundle),
            update.distribution(),
            update.log_record(fixture.log()),
        )
        .expect("the update is even genuinely logged");
    match pin.release(attested, None) {
        Err(ReleaseRefusal::MeasurementIsNotPinned { measured, pinned }) => {
            assert_eq!(measured, update.distribution().measurement_hex());
            assert_eq!(pinned, pinned_release.distribution().measurement_hex());
        }
        other => panic!("an unconsented auto-update must obtain nothing: {other:?}"),
    }

    // (3) The structural half, stated as what a developer can hold. A signature
    // gives a `VerifiedSignedBundle`; the release entry point consumes a
    // `MonitorVerdict`. The only producer of a verdict needs a `LoggedRelease`,
    // whose only producer verifies an inclusion proof against the client's
    // pinned checkpoint — which a developer cannot fabricate without the log.
    //
    // Driven rather than reasoned about: a record for the update from a log the
    // client never pinned is refused, even though the update is genuinely
    // included in THAT log and the proof is valid against its checkpoint.
    let fork = fixture.forked_log();
    match monitor.attest(
        ClientVerifierBasis::isolated_web_app(&update_bundle),
        update.distribution(),
        update.log_record(&fork),
    ) {
        Err(MonitorRefusal::NotInThePinnedLog(_)) => {}
        other => panic!("a developer-chosen log must not produce a verdict: {other:?}"),
    }

    // The positive control, with exactly one variable changed: consent from the
    // policy's authority. The identical update then clears — so the refusals
    // above are about consent and the monitor, not about the update.
    //
    // M23's whole native chain is driven at the same instant, because the pin
    // this milestone writes down is the one M23's chain authorizes: the
    // authorization's new policy must name the update's native artifact and
    // must NOT re-pin the verifier. That is the premise the monitor's
    // independence rests on, asserted here rather than cited.
    let authorization = fixture.consent_to(&pinned_release, &update);
    assert_eq!(
        authorization.new_policy().pinned_app_hash,
        fixture.store_hash_for(&update),
        "M23's chain pins the native artifact, in the native namespace"
    );
    assert_eq!(
        authorization.new_policy().pinned_verifier_hash,
        fixture.pin_policy(&pinned_release).pinned_verifier_hash,
        "and it does not re-pin the monitor"
    );
    let attested = monitor
        .attest(
            ClientVerifierBasis::isolated_web_app(&update_bundle),
            update.distribution(),
            update.log_record(fixture.log()),
        )
        .expect("attests");
    let consented = ConsentedIwaUpgrade::record(&attested, &fixture.iwa_consent(&update))
        .expect("the installation's own authority consents to this release");
    let released = pin.release(attested, Some(consented)).expect("a consented update clears");
    assert_eq!(
        released.measurement(),
        update.distribution().measurement_hex()
    );
    assert_eq!(
        released.upgraded_from(),
        Some(pinned_release.distribution().measurement_hex().as_str())
    );
}

/// The origin is the key, and two keys are two origins — the property the whole
/// mode rests on, asserted over a set rather than over one pair.
#[test]
fn two_signing_keys_are_two_origins() {
    let mut origins = std::collections::BTreeSet::new();
    for byte in 1u8..=32 {
        let key = SigningKey::from_bytes(&[byte; 32]);
        let id = SignedWebBundleId::from_public_key(&key.verifying_key());
        assert_eq!(id.as_str().len(), 56);
        assert!(origins.insert(id.origin()), "byte {byte} collided");
    }
    assert_eq!(origins.len(), 32);
    // And every origin is `isolated-app://` with no trailing slash.
    for origin in &origins {
        assert!(origin.starts_with("isolated-app://"));
        assert!(!origin.ends_with('/'));
        assert_eq!(
            strong_tier_origin(origin)
                .expect("a key-derived origin is granted the strong tier")
                .origin(),
            *origin
        );
    }
}

// ---------------------------------------------------------------------------
// M26 unit 9 -- M24 residual 1: there is still no release derivation, and the
// absence is now BOUND rather than merely disclosed
// ---------------------------------------------------------------------------

/// **M26 unit 9, M24 residual 1.** No Nix derivation packages
/// `ah-byos-executor.swbn`, nothing shipped assembles one, and both facts are
/// asserted so that CLOSING the residual turns this test red instead of leaving
/// its caveat standing beside the new derivation.
///
/// # Which half of the release work this row owns
///
/// **M13 residual 1 owns the pipeline.** Its deliverable is a job that runs
/// `yarn build` in `js-libs/embed`, feeds the resulting `dist/` through
/// `BundleBuilder::conforming`, publishes the signed manifest and the
/// transparency-log entry, writes the record the deployment plan reads, and
/// exposes a signed tree head an auditor can fetch. Different artifact (the
/// embed SDK bundle), different mechanism (a CI job plus a served log).
///
/// **This row owns the derivation.** One `nix build` target whose output is
/// `ah-byos-executor.swbn`, plus the claim its Verification actually asks for:
/// that the output *store path* is stable across two `nix build --rebuild`
/// runs. That is a claim about the **derivation**;
/// [`t_iwa_bundle_reproducible_and_logged`] above already establishes the
/// corresponding claim about the **builder**, with `nix store add-path`'s
/// content addressing as an external arbiter.
///
/// # Three measured reasons it is not built here
///
/// 1. **Nothing packages it.** The nix expression set names no `.swbn` target.
/// 2. **There is nothing for a derivation to invoke.** This crate has no
///    `[[bin]]`, no `src/main.rs` and no `src/bin/`, and the only shipped site
///    that assembles a bundle at all is `test_support.rs` -- a `pub` module
///    whose job is fixtures. A derivation would have to call a producer that
///    does not exist.
/// 3. **The signature needs key custody, which is M13 residual 1's half.**
///    `swbn::sign` takes a `SigningKey`. A pure derivation has no secrets, so a
///    `nix build` can produce the deterministic *web bundle* but not the signed
///    `.swbn` the row's Verification names. Signing with a test key inside the
///    derivation would produce an artifact that is reproducible and is not the
///    release, which is the wrong half of the claim.
///
/// # A negative search is not evidence until the search is shown to work
///
/// Every zero below is paired with a name the same scan DOES find. "The nix
/// expressions do not mention it" is otherwise indistinguishable from "the scan
/// read the wrong files", which is how a verifier of this campaign once
/// reported a linter as not covering a file it had walked.
#[test]
fn t_no_release_derivation_packages_the_swbn_and_nothing_shipped_assembles_one() {
    let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = crate_dir
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the crate lives two levels under the repository root");

    // ---- (1) the nix expression set ---------------------------------------
    let mut nix_text = std::fs::read_to_string(repo.join("flake.nix")).expect("read flake.nix");
    let mut nix_files = 1_usize;
    let mut queue = vec![repo.join("nix")];
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the nix expression tree") {
            let path = entry.expect("a readable entry").path();
            if path.is_dir() {
                queue.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "nix") {
                continue;
            }
            nix_text.push_str(&std::fs::read_to_string(&path).expect("read a nix file"));
            nix_files += 1;
        }
    }

    // THE POSITIVE CONTROL, before any zero is believed.
    assert!(
        nix_files >= 20,
        "the scan read {nix_files} nix files, which is too few to be about this tree"
    );
    for present in [
        "ah-binary-unwrapped",
        "sandbox-tools",
        "devShells",
        "mkShell",
    ] {
        assert!(
            nix_text.contains(present),
            "the nix scan cannot find `{present}`, which IS there, so every absence below would \
             be a fact about the scanner rather than about the tree"
        );
    }

    for absent in [
        "swbn",
        "byos-executor",
        "byos_executor",
        "iwa-executor",
        "iwa_executor",
    ] {
        assert!(
            !nix_text.contains(absent),
            "`{absent}` now appears in the nix expression set, so M24 residual 1 is being \
             CLOSED. Give the derivation a `nix build --rebuild` store-path-stability test and \
             withdraw the residual's caveat -- do not relax this list"
        );
    }

    // ---- (2) nothing a derivation could invoke ----------------------------
    assert!(
        !crate_dir.join("src/main.rs").exists(),
        "a `src/main.rs` appeared: this crate now has an entry point a derivation could run, \
         which is the first half of M24 residual 1"
    );
    assert!(
        !crate_dir.join("src/bin").exists(),
        "a `src/bin/` appeared: this crate now has an entry point a derivation could run"
    );
    let manifest = std::fs::read_to_string(crate_dir.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(
        !manifest.contains("[[bin]]"),
        "a `[[bin]]` target appeared, so the derivation has something to invoke"
    );

    // ---- (3) the bundle is assembled only by test support -----------------
    //
    // Counted with the `#[cfg(test)]` boundary respected: `#[cfg(test)]` code
    // lives in `src/` too, and a path-based filter counting a unit test as
    // shipped code is the false positive this campaign has recorded five
    // instances of.
    let (shipped, test_side, shipped_where) =
        swbn_producer_sites(&crate_dir.join("src"), "WebBundleBuilder::new(");
    assert!(
        test_side > 0,
        "`WebBundleBuilder::new(` has no occurrence on either side of the `#[cfg(test)]` \
         boundary, so the scan is broken rather than the tree empty"
    );
    assert_eq!(
        shipped, 1,
        "the shipped sites that assemble a web bundle moved: {shipped_where:?}. Exactly one is \
         expected and it is `test_support.rs`; a second one is a production producer, which is \
         what M24 residual 1 needs and what closes it"
    );
    assert!(
        shipped_where[0].ends_with("test_support.rs"),
        "the one shipped assembler must be the fixture module, not production code: \
         {shipped_where:?}"
    );
}

/// Occurrences of `needle` under `root`, split at each file's first
/// `#[cfg(test)]`, with the shipped ones' paths returned so a count that moves
/// says WHERE.
fn swbn_producer_sites(root: &std::path::Path, needle: &str) -> (usize, usize, Vec<String>) {
    let mut shipped = Vec::new();
    let mut test_side = 0_usize;
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the source tree") {
            let path = entry.expect("a readable entry").path();
            if path.is_dir() {
                queue.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let cut = text.find("#[cfg(test)]").unwrap_or(text.len());
            let mut from = 0;
            while let Some(hit) = text[from..].find(needle) {
                let at = from + hit;
                if at < cut {
                    shipped.push(path.display().to_string());
                } else {
                    test_side += 1;
                }
                from = at + needle.len();
            }
        }
    }
    shipped.sort();
    (shipped.len(), test_side, shipped)
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore constexpr dbus iwa nixbase nogpu rodata swbn unrun unwrapped webbundle

#![allow(clippy::disallowed_methods)]
// a browser probe's stdout IS its evidence: the flags passed and what Chromium said are printed so a reader of the test output can check the claim, which is the convention M14 established and platform's tpwi_m22_provider_policy.rs follows

//! TPWI **M24** — **Chromium as the arbiter** for the Signed Web Bundle format.
//!
//! # Why this file exists and what it may and may not claim
//!
//! Everything in [`ah_iwa_executor::swbn`] and [`ah_iwa_executor::bundle`] was
//! implemented from a specification and a reference implementation. The
//! campaign's rule is that an implementation is arbitrated by something that is
//! not itself, and for a *browser* format the decisive arbiter is the browser:
//! Chromium either accepts the bytes or it does not.
//!
//! So this file does two different kinds of thing, and they are kept apart
//! because one is a measurement and the other is an attempt:
//!
//! 1. **A byte probe over the shipped Chromium binary**, with a calibrated
//!    control. Deterministic, cheap, and it settles a real ambiguity: the
//!    integrity block's magic is `🖋📦`, and a plausible misreading of the pen
//!    emoji gives `f0 9f 96 8a` instead of `f0 9f 96 8b`. Searching the binary
//!    for both answers it — *provided the instrument is known to work first*,
//!    which is what the control is for. An ad-hoc grep is wrong by default.
//! 2. **An install attempt**, with `--install-isolated-web-app-from-file` and
//!    `--enable-features=IsolatedWebApps`. Browser behaviour this crate did not
//!    observe is not asserted: whatever happens is printed with the flags that
//!    were passed, and the deliverable is marked QUALIFIED in the ledger if the
//!    shell's Chromium will not complete an install.
//!
//! The install attempt is made **differentially** where it runs at all: a valid
//! bundle and a bundle with one bit flipped are both offered, and the
//! interesting result is that Chromium treats them *differently*. "Chromium
//! accepted our bundle" is a much weaker fact than "Chromium accepted ours and
//! refused a corrupted one", because the first is satisfied by a path that
//! accepts anything.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_iwa_executor::bundle::{
    BundledResource, HEADER_MAGIC_B2, VERSION_MAGIC_B2, WebBundleBuilder,
};
use ah_iwa_executor::swbn::{self, INTEGRITY_BLOCK_MAGIC, SignedWebBundleId};
use ed25519_dalek::SigningKey;

/// A 144×144 icon, as SVG.
///
/// SVG rather than PNG because an SVG is **text**: a PNG would need a deflate
/// stream, which means either a compression dependency or a binary blob
/// transcribed into this file, and a blob is a constant nobody can check by
/// reading. Chromium's installability rule names SVG explicitly — *"PNG, SVG or
/// WebP format of at least 144px"* — and the dimensions are in the markup where
/// a reader can see them agree with the manifest's `sizes`.
const ICON_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="144" height="144" viewBox="0 0 144 144"><rect width="144" height="144" fill="#1b1b1b"/><circle cx="72" cy="72" r="40" fill="#f0f0f0"/></svg>"##;

/// The milestone's bundle, signed.
///
/// # Why there is an icon in it
///
/// Because Chromium's **installability** check is a stage past the format, and
/// reaching it is the point: *"App is not installable: Manifest does not contain
/// a suitable icon — PNG, SVG or WebP format of at least 144px is required"* was
/// the browser's third and last objection, after the integrity-block version and
/// the CBOR map ordering. Each one was a stage further in, and a bundle that
/// stops at the second tells you nothing about the third.
fn signed_bundle() -> (Vec<u8>, SignedWebBundleId) {
    let key = SigningKey::from_bytes(&[0x33; 32]);
    let mut builder = WebBundleBuilder::new();
    builder.push(BundledResource::new(
        "/index.html",
        "text/html;charset=utf-8",
        b"<!doctype html><html><head><title>ah byos executor</title><link rel=manifest href=/.well-known/manifest.webmanifest></head><body></body></html>"
            .to_vec(),
    ));
    builder.push(BundledResource::new(
        "/.well-known/manifest.webmanifest",
        "application/manifest+json",
        br#"{"id":"/","name":"ah byos executor","short_name":"ah","start_url":"/index.html","display":"standalone","version":"1.0.0","icons":[{"src":"/icon.svg","sizes":"144x144","type":"image/svg+xml","purpose":"any"}]}"#
            .to_vec(),
    ));
    builder.push(BundledResource::new(
        "/icon.svg",
        "image/svg+xml",
        ICON_SVG.to_vec(),
    ));
    let web_bundle = builder.build().expect("the bundle builds");
    let swbn = swbn::sign(&key, &web_bundle);
    let id = SignedWebBundleId::from_public_key(&key.verifying_key());
    (swbn, id)
}

/// The `chromium` launcher on `PATH`, if any.
fn chromium_launcher() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .flat_map(|dir| {
            [
                dir.join("chromium"),
                dir.join("chromium-browser"),
                dir.join("google-chrome-stable"),
            ]
        })
        .find(|candidate| candidate.is_file())
}

/// The real Chromium ELF behind a launcher, for the byte probe.
///
/// On this host `bin/chromium` is a `bash` wrapper, so grepping *it* for the
/// magic finds nothing — and "nothing" from a mis-aimed instrument reads
/// exactly like "the magic is wrong". So the wrapper is read as text and the
/// store path it execs is extracted, with a size floor as the sanity check: the
/// browser is hundreds of megabytes and a wrapper is a few kilobytes.
fn chromium_binary(launcher: &Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(launcher).ok()?;
    if metadata.len() > 50 * 1024 * 1024 {
        return Some(launcher.to_path_buf());
    }
    let text = std::fs::read_to_string(launcher).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for token in text.split(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        let candidate = Path::new(token.trim_end_matches([';', ')']));
        if !candidate.is_absolute() {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(candidate) {
            if meta.is_file() && meta.len() > 50 * 1024 * 1024 {
                let size = meta.len();
                if best.as_ref().is_none_or(|(best_size, _)| size > *best_size) {
                    best = Some((size, candidate.to_path_buf()));
                }
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Whether `needle` occurs in `haystack`'s bytes.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// **Chromium as the arbiter for the integrity block's constants**, with the
/// instrument calibrated before its answer is believed.
///
/// # What is being settled
///
/// `🖋📦` is `f0 9f 96 8b f0 9f 93 a6`. A plausible misreading of the pen emoji
/// gives `f0 9f 96 8a` — U+1F58A, a different pen — and a bundle carrying it
/// would be refused by every browser with a signature error that names nothing
/// useful. Searching the shipped browser for both settles which is right, and it
/// is the kind of claim no amount of reading the spec confirms.
///
/// # The calibration, which is the part that makes this a measurement
///
/// *"A measuring instrument cannot be validated by another measurement; it is
/// validated against a value whose answer you already know independently."* So
/// the probe first establishes that it can find strings this binary certainly
/// contains — `--enable-features`, which is a Chromium flag, and
/// `IsolatedWebApps`, which is the feature name the install flag belongs to. If
/// the control is not found, the probe refuses to report anything about the
/// magic: a clean bill from a mis-aimed grep is the more corrosive failure.
#[test]
fn chromium_arbitrates_the_integrity_block_constants() {
    let Some(launcher) = chromium_launcher() else {
        println!("QUALIFIED: no chromium on PATH; the browser arbiter did not run");
        return;
    };
    let Some(binary) = chromium_binary(&launcher) else {
        println!(
            "QUALIFIED: could not resolve the Chromium ELF behind `{}`; the byte probe did not \
             run rather than reporting an answer from a mis-aimed instrument",
            launcher.display()
        );
        return;
    };
    println!("chromium launcher: {}", launcher.display());
    println!("chromium binary:   {}", binary.display());
    let bytes = std::fs::read(&binary).expect("the browser binary is readable");
    println!("chromium binary size: {} bytes", bytes.len());

    // ---- CALIBRATION FIRST ----
    let controls: [&[u8]; 2] = [b"--enable-features", b"IsolatedWebApps"];
    for control in controls {
        assert!(
            contains(&bytes, control),
            "the instrument must find `{}`, which this binary certainly contains; without that \
             any answer below is a fact about the grep",
            String::from_utf8_lossy(control)
        );
    }
    println!("calibration: both controls found");

    // ---- The magic, and the plausible wrong answer ----
    assert!(
        contains(&bytes, &INTEGRITY_BLOCK_MAGIC),
        "the integrity block magic {INTEGRITY_BLOCK_MAGIC:02x?} must appear in the browser that \
         has to accept it"
    );
    let plausible_misreading: [u8; 8] = {
        let mut wrong = INTEGRITY_BLOCK_MAGIC;
        wrong[3] = 0x8a; // U+1F58A rather than U+1F58B
        wrong
    };
    assert_ne!(plausible_misreading, INTEGRITY_BLOCK_MAGIC);
    assert!(
        !contains(&bytes, &plausible_misreading),
        "the misread magic {plausible_misreading:02x?} must NOT appear; if both are present the \
         probe distinguishes nothing"
    );
    println!(
        "integrity block magic: {:02x?} found, {:02x?} absent",
        INTEGRITY_BLOCK_MAGIC, plausible_misreading
    );

    // ---- The attribute keys and the v1 deprecation, same instrument ----
    for needle in [
        b"webBundleId".as_slice(),
        b"ed25519PublicKey".as_slice(),
        b"Integrity Block V1 has been deprecated".as_slice(),
    ] {
        assert!(
            contains(&bytes, needle),
            "`{}` must appear in the browser",
            String::from_utf8_lossy(needle)
        );
    }
    println!(
        "attribute keys and the V1 deprecation string: found, which is why there is no v1 arm"
    );

    // ---- What the probe does NOT settle, said rather than implied ----
    //
    // The `b2` *bundle* header magic (🌐📦) is not found by this instrument, and
    // that is reported as an absence of evidence rather than as evidence of
    // absence: a `constexpr uint8_t[]` initializer need not be contiguous in
    // `.rodata`, whereas a string literal is. The control above establishes that
    // the instrument finds string literals; it establishes nothing about array
    // initializers, so the honest statement is that this probe cannot see them.
    let b2_magic_in_binary = contains(&bytes, &HEADER_MAGIC_B2[2..]);
    println!(
        "b2 header magic (the emoji alone, without the CBOR heads) present in the binary: \
         {b2_magic_in_binary} -- NOT asserted either way; see this test's body for why"
    );
    // The constants themselves are pinned against the reference implementation
    // in `bundle.rs`; what is asserted here is only their internal shape.
    assert_eq!(HEADER_MAGIC_B2[0], 0x85, "a CBOR array of five");
    assert_eq!(HEADER_MAGIC_B2[1], 0x48, "a CBOR byte string of eight");
    assert_eq!(&VERSION_MAGIC_B2[1..], b"b2\0\0");
}

/// **The install attempt.** Whatever happens is recorded with the flags that
/// were passed; browser behaviour this crate did not observe is not asserted.
///
/// # The differential, and why a bare success would be weak
///
/// Two bundles are offered: the one [`swbn::sign`] produced, and the identical
/// bytes with one bit flipped inside the web bundle. "Chromium accepted ours" is
/// satisfied by a code path that accepts anything; "Chromium accepted ours and
/// refused the corrupted one" is not. So the result worth having is the
/// *difference*, and the test reports the pair.
///
/// # What is and is not conditional
///
/// The **absence of a browser** is conditional: with no `chromium` on `PATH`
/// this test prints its reason and returns, because a silent skip would turn an
/// unrun test into a passing one. Everything else is asserted. In particular the
/// decisive pair at the end of the body is not softened to a print, because it
/// found three real defects during this milestone and a regression in any of
/// them would otherwise be silent — the CBOR stays valid, the signature still
/// verifies, and `sign`/`verify` go on agreeing with each other.
///
/// The noise this generates on a build host — D-Bus, GCM, GPU, `update-desktop-
/// database` — is all *after* the install decision and none of it is read by
/// any assertion. The one string every refusal on this path goes through is
/// `Isolated Web App command line installation failed`, and that is what the
/// pair is over.
#[test]
fn chromium_install_attempt_is_recorded_with_its_evidence() {
    let Some(chromium) = chromium_launcher() else {
        println!("QUALIFIED: no chromium on PATH; no install was attempted");
        return;
    };
    let (good, id) = signed_bundle();
    let mut corrupt = good.clone();
    // One bit, inside the web bundle rather than in the integrity block, so the
    // bundle still *looks* like a signed bundle and the signature is what fails.
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0x01;
    assert!(
        swbn::verify(&good).is_ok(),
        "our own verifier must accept the good bundle"
    );
    assert!(
        swbn::verify(&corrupt).is_err(),
        "our own verifier must reject the corrupted one"
    );

    let scratch = tempfile::tempdir().expect("tempdir");
    let mut outcomes = Vec::new();
    for (label, bytes) in [("valid", &good), ("one-bit-flipped", &corrupt)] {
        let bundle_path = scratch.path().join(format!("{label}.swbn"));
        std::fs::write(&bundle_path, bytes).expect("write the bundle");
        let profile = scratch.path().join(format!("profile-{label}"));
        std::fs::create_dir_all(&profile).expect("profile dir");
        let flags = vec![
            format!("--user-data-dir={}", profile.display()),
            "--headless=new".to_string(),
            "--no-sandbox".to_string(),
            "--disable-gpu".to_string(),
            "--disable-dev-shm-usage".to_string(),
            "--no-first-run".to_string(),
            "--enable-features=IsolatedWebApps,IsolatedWebAppDevMode".to_string(),
            format!(
                "--install-isolated-web-app-from-file={}",
                bundle_path.display()
            ),
            "--dump-dom".to_string(),
            "about:blank".to_string(),
        ];
        println!("--- {label}: {} {}", chromium.display(), flags.join(" "));
        let output = Command::new(&chromium)
            .args(&flags)
            .env("HOME", scratch.path())
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .reliable_output();
        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                println!("    exit: {:?}", output.status.code());
                for line in stderr.lines().take(40) {
                    println!("    stderr: {line}");
                }
                for line in stdout.lines().take(10) {
                    println!("    stdout: {line}");
                }
                outcomes.push((label, output.status.code(), stdout, stderr));
            }
            Err(error) => {
                println!("    QUALIFIED: chromium could not be spawned: {error}");
                return;
            }
        }
    }

    // What the browser said about each. The strings are Chromium's own, quoted
    // from the binary probed by the test above, so a match is the browser naming
    // a stage rather than this test guessing one.
    let signature_complaint = |text: &str| {
        text.contains("Integrity Block")
            || text.contains("signature")
            || text.contains("Signed Web Bundle")
            || text.contains("Web Bundle ID")
    };
    let valid = &outcomes[0];
    let flipped = &outcomes[1];
    println!(
        "install attempt outcomes: valid exit {:?}, flipped exit {:?}",
        valid.1, flipped.1
    );
    let valid_complained = signature_complaint(&valid.3);
    let flipped_complained = signature_complaint(&flipped.3);
    println!("format complaint: valid={valid_complained} flipped={flipped_complained}");

    // ---- THE ONE BROWSER ASSERTION, and it is a regression guard ----------
    //
    // `INTEGRITY_BLOCK_VERSION_V2` was first written `"2\0\0\0"` and Chromium
    // refused with *"Unexpected version bytes: expected `2b\0\0` (for v2)"*.
    // Every other arbiter in this crate passed that defect — the CBOR was
    // valid, the signature verified, and `sign`/`verify` agreed because they
    // share the constant. So this is asserted rather than printed: it is
    // browser behaviour observed on this host, and the alternative is a
    // self-consistent pair of wrong functions that nothing notices.
    // Each of these is a stage Chromium refused the bundle at during this
    // milestone, named by its own words. They are asserted rather than printed
    // because each was a REAL defect in this crate that no other arbiter saw,
    // and a regression would be silent: the CBOR stays valid, the signature
    // still verifies, and `sign`/`verify` still agree with each other.
    for message in [
        // `INTEGRITY_BLOCK_VERSION_V2` was `2\0\0\0`; Chromium wants `2b\0\0`.
        "Unexpected version bytes",
        "Failed to read the integrity block",
        // The index and header maps were in plain lexical key order.
        "Map keys must be strictly monotonically increasing",
        "Failed to parse metadata",
        // The signature must verify over the right subject.
        "Failed to verify signatures",
        "is not a valid Signed Web Bundle ID",
        // The manifest's own content requirements, which are a stage PAST the
        // format: a 144px icon and `id: "/"`. Reaching them at all is what
        // establishes that the format was accepted.
        "App is not installable",
        "Manifest `id` must be",
    ] {
        assert!(
            !valid.3.contains(message),
            "Chromium must not say `{message}` about the bundle this crate signed. \
             Its stderr was:\n{}",
            valid.3
        );
    }
    // ---- THE DECISIVE PAIR, and it is asserted ----------------------------
    //
    // Chromium reports every refusal on this path through one line:
    // `Isolated Web App command line installation failed: <reason>`. So the
    // whole claim is a pair over that one string — absent for the bundle this
    // crate signed, present for the one-bit-flipped copy.
    //
    // The negative half alone would be satisfied by a browser that never read a
    // bundle (a missing flag, a failed profile, a build without IWA support).
    // The positive half alone would be satisfied by a browser that refuses
    // everything. Together they are the browser arbitrating the format, and the
    // three defects this pair found during the milestone — the integrity-block
    // version, the CBOR map ordering, and the manifest's `id` — are each a
    // reason to assert it rather than print it.
    const FAILURE_LINE: &str = "Isolated Web App command line installation failed";
    assert!(
        !valid.3.contains(FAILURE_LINE),
        "Chromium must install the bundle this crate signed. Its stderr was:\n{}",
        valid.3
    );
    assert!(
        flipped.3.contains(FAILURE_LINE),
        "Chromium must REFUSE the one-bit-flipped copy; without that, the assertion above is \
         satisfied by a browser that never read a bundle. flipped stderr:\n{}",
        flipped.3
    );
    assert!(
        flipped.3.contains("Failed to verify signatures"),
        "and it must refuse it at the SIGNATURE stage, which is where a flipped web-bundle byte \
         belongs — a refusal credited to the wrong stage is a false claim about which check is \
         load-bearing. flipped stderr:\n{}",
        flipped.3
    );

    if !valid_complained && flipped_complained {
        // The decisive outcome. Chromium accepted the bundle this crate produced
        // and named a format problem in the corrupted one, which is the browser
        // arbitrating the format.
        println!(
            "ARBITRATED: Chromium accepted the bundle for origin `{}` and complained about the \
             one-bit-flipped copy",
            id.origin()
        );
    } else {
        // Recorded, not asserted. The ledger carries this verbatim.
        println!(
            "QUALIFIED: the shell's Chromium did not produce a distinguishing outcome for the \
             valid and corrupted bundles. Flags passed are printed above. valid: exit {:?}; \
             flipped: exit {:?}. The format's other arbiters stand: the byte probe over this \
             same binary, RFC 8949 Appendix A for the CBOR, RFC 4648 section 10 for the base32, \
             RFC 8032 section 7.1 for Ed25519, and the reference implementation's own header \
             constants.",
            valid.1, flipped.1
        );
    }

    // The one thing this test asserts unconditionally, because it is about this
    // crate and not about the browser: the bundle offered to Chromium is the
    // bundle our verifier accepts, and its origin is the signing key's.
    let verified = swbn::verify(&good).expect("verifies");
    assert_eq!(verified.id(), &id);
    assert!(id.origin().starts_with("isolated-app://"));
}

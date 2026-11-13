// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore abcdfghijklmnpqrsvwxyz nixbase

//! TPWI **M24** — closing **M23 residual 8**: the fixture surface is not in a
//! default build, asserted from a **build** rather than from a run.
//!
//! # Why a build and not a test
//!
//! The property is the **absence** of a `pub fn` taking a caller-chosen hash
//! string and returning an `ExternalMeasurement`. No runtime assertion can
//! express that: a test that calls the function proves it exists, and a test
//! that does not call it proves nothing. M23 could only *contain* the route —
//! behind the `fixture` stamp plus three deletable cross-checks — and a build is
//! the only thing that can remove it.
//!
//! So this test drives `cargo` twice over the same source file
//! (`crates/ah-native-root-gate-probe/src/main.rs`), with exactly one variable
//! changed: whether `ah-native-root/test-support` is on.
//!
//! # The positive control is mandatory here, and it is the whole design
//!
//! *"A compile-fail assertion is satisfied by a crate that fails to build for
//! any reason at all"* — a typo, a dropped import, an unrelated workspace
//! error. Two things answer that:
//!
//! 1. **The same source compiles with the feature on**, and the resulting
//!    binary is **run**, printing a measurement derived from a caller-chosen
//!    string. So the negative case is not "this file is broken"; it is "this
//!    file's one dependency does not export what it names".
//! 2. **The failure's reason is asserted.** The compiler must name
//!    `test_support` as the thing it could not find. A build that failed for
//!    another reason is a MANGLED probe, not a verdict, and the campaign has
//!    already come within one report of publishing a broken probe as the
//!    strongest result available.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe crate.
const PROBE: &str = "ah-native-root-gate-probe";

/// The workspace root, derived from this crate's manifest directory rather than
/// from the current directory — a test's cwd is its package, and a `cd` is the
/// trap this campaign has walked into four times.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<pkg> has a grandparent")
        .to_path_buf()
}

/// The `cargo` that is running this test.
///
/// From the `CARGO` environment variable, which cargo sets for every test
/// binary, rather than from `PATH`: a different `cargo` on `PATH` would resolve
/// a different toolchain and the two builds would differ in more than one
/// variable.
fn cargo() -> PathBuf {
    PathBuf::from(std::env::var_os("CARGO").expect("cargo sets CARGO for test binaries"))
}

/// Build the probe with `features`, returning `(success, combined output)`.
///
/// # Which target directory, and why it does not affect the verdict
///
/// The workspace's own, because cargo keys an artifact by its resolved feature
/// set: the default-feature build and the `test-support` build have different
/// metadata hashes and cannot be mistaken for one another, so sharing the cache
/// cannot make one verdict answer for the other. A private target directory
/// would compile `ah-native-root`'s whole dependency closure from scratch
/// twice, which turns a sub-second check into a many-minute one for no added
/// evidence.
fn build_probe(features: &str) -> (bool, String, Option<PathBuf>) {
    let output = Command::new(cargo())
        .current_dir(workspace_root())
        .args([
            "build",
            "-p",
            PROBE,
            "--bin",
            PROBE,
            "--no-default-features",
            "--message-format=json-render-diagnostics",
            "--features",
        ])
        .arg(features)
        // `--offline` is deliberately absent: the workspace is already
        // vendored/locked, and forcing offline would turn a registry state into
        // a verdict about the feature gate.
        .reliable_output()
        .expect("cargo runs");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let mut combined = stdout.clone();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.success(), combined, executable_from(&stdout))
}

/// The binary cargo says it produced, from its own JSON output.
///
/// # Why not `target/debug/<name>`
///
/// Because that path is wrong here, and silently: this workspace sets
/// `CARGO_TARGET_DIR` to a shared cache under `~/.cache/ah/cargo-target/<hash>`,
/// so the first version of this test built the probe successfully and then
/// asserted on a path that does not exist. The resulting failure *looked* like
/// the gate not working.
///
/// Cargo already prints the answer — `{"reason":"compiler-artifact",
/// "executable":"/…"}` — which is the campaign's "check what your tools already
/// print before designing a measurement" rule applied to a path instead of a
/// count. Parsed by substring rather than with a JSON dependency, because the
/// field is one quoted string and a parser would be the heavier thing to get
/// wrong.
fn executable_from(stdout: &str) -> Option<PathBuf> {
    for line in stdout.lines().rev() {
        if !line.contains("\"compiler-artifact\"") {
            continue;
        }
        let Some(rest) = line.split("\"executable\":").nth(1) else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(quoted) = rest.strip_prefix('"') {
            if let Some(end) = quoted.find('"') {
                return Some(PathBuf::from(&quoted[..end]));
            }
        }
    }
    None
}

/// **M24 verification (M23 residual 8):** with `ah-native-root`'s `test_support`
/// module behind a `test-support` feature and `tempfile` optional, a dependent
/// crate compiled against DEFAULT features and naming
/// `ah_native_root::test_support::NativeRootFixture` FAILS TO BUILD, while the
/// same crate with the feature enabled builds and the fixture measures.
///
/// One variable changed, and the positive control is mandatory because a
/// compile-fail assertion is satisfied by a crate that fails to build for any
/// reason at all.
#[test]
fn t_the_native_root_fixture_is_not_in_a_default_build() {
    // ---- The negative: default features. ----
    let (ok, output, produced) = build_probe("name-the-fixture");
    // A failed build must also have produced NO executable, which is a second
    // fact about the same event: cargo reports failure through its exit status,
    // and the positive control below is keyed on a path, so a path left behind
    // would let a stale artifact stand in for a build that never happened.
    assert_eq!(
        produced, None,
        "a failed default-feature build must not have produced an executable"
    );
    assert!(
        !ok,
        "a DEFAULT-feature dependent naming `ah_native_root::test_support::NativeRootFixture` \
         must fail to build; it built. Output:\n{output}"
    );
    // THE REASON IS ASSERTED, not just the exit status. A build that failed for
    // an unrelated reason would be a MANGLED probe masquerading as the
    // strongest verdict available.
    assert!(
        output.contains("test_support"),
        "the failure must name `test_support` as the thing that is absent, or this is a build \
         that failed for some other reason. Output:\n{output}"
    );
    assert!(
        output.contains("E0433") || output.contains("could not find"),
        "the failure must be a name-resolution failure against `ah_native_root`. Output:\n{output}"
    );
    // And it must NOT be a failure about the probe crate's own source: the
    // single error is the module that is not there.
    assert!(
        !output.contains("unresolved import `tempfile`"),
        "the probe must not fail because `tempfile` went missing from its own manifest; the \
         property is about `ah-native-root`'s surface. Output:\n{output}"
    );

    // ---- The positive control: the same source, one variable changed. ----
    let (ok, output, binary) = build_probe("name-the-fixture,with-test-support");
    assert!(
        ok,
        "the SAME source must build with `ah-native-root/test-support` on; without this the \
         failure above is consistent with a broken file. Output:\n{output}"
    );

    // ---- And it must RUN, so the route is shown to exist in that build. ----
    let binary = binary.unwrap_or_else(|| {
        panic!("the feature-enabled build must report an executable. Output:\n{output}")
    });
    assert!(
        binary.is_file(),
        "cargo named {} as the executable it produced",
        binary.display()
    );
    // A caller-chosen hash string, in the nixbase32 alphabet so the measurement
    // parser is not what refuses it. This is the exact route residual 8 is
    // about: an arbitrary string in, an `ExternalMeasurement` out.
    let chosen = "abcdfghijklmnpqrsvwxyz0123456789";
    assert_eq!(chosen.len(), 32, "a nixbase32 store hash is 32 characters");
    let run = Command::new(&binary)
        .arg(chosen)
        .reliable_output()
        .expect("the probe binary runs");
    let stdout = String::from_utf8_lossy(&run.stdout).to_string();
    assert!(
        run.status.success(),
        "the probe must run: {}\n{stdout}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        stdout.contains(&format!("store_hash={chosen}")),
        "the measurement must carry the CALLER'S string, which is the route the residual is \
         about. stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("is_fixture=true"),
        "and it must be stamped as a fixture, which is what M23's three cross-checks keyed on. \
         stdout:\n{stdout}"
    );

    // ---- The claim the pair establishes, stated. ----
    // The negative build is the ABSENCE of the symbol; the positive build plus
    // the run is the proof that the same source reaches it when the feature is
    // on. Together they say: in the build that ships as `ah`, there is no
    // caller-chosen-string-to-ExternalMeasurement route at all.
}

/// The things `test-support` gates, enumerated — because gating `test_support`
/// alone would **not** have delivered the property.
///
/// `StoreRoot::for_fixture` plus three lines of `mkdir` reaches the same place:
/// a fixture store root stamps every measurement it produces, so the
/// constructor that *stamps* has to be gated too, and with it the only producer
/// of a fixture-provenance policy. This test is the enumeration, driven: with
/// the feature ON, each of the three is nameable; the companion assertion that
/// they are absent with the feature OFF is the build above, which fails on the
/// first one.
///
/// Why this matters as a separate test: a reader of the build test cannot tell
/// *how much* was gated. An enumeration can be checked.
#[test]
fn the_feature_gates_all_three_routes_to_a_fixture_measurement() {
    // (1) The module.
    let fixture = ah_native_root::test_support::NativeRootFixture::new();
    // (2) The stamping constructor, reached directly rather than through the
    // module, which is the route gating only `test_support` would have left.
    let root = ah_native_root::measurement::StoreRoot::for_fixture(
        fixture.store_root().path().to_path_buf(),
    );
    assert!(
        root.path().exists(),
        "the fixture store root is a real directory, so `mkdir` plus this constructor really is \
         an alternative route"
    );
    let hash = ah_native_root::test_support::fixture_hash("a");
    let installed = fixture.install(&hash);
    let measured = ah_native_root::measurement::measure_store_path(&root, installed)
        .expect("the fixture store measures");
    assert!(
        measured.is_fixture(),
        "`for_fixture` is the only producer of a fixture-stamped measurement"
    );
    assert_eq!(measured.store_hash(), hash);

    // (3) The only producer of a fixture-provenance policy, which is the other
    // half of the pair `PinnedVerifier::load` cross-checks.
    let store =
        ah_native_root::policy::FixturePinStore::new(ah_native_root::test_support::fixture_policy(
            &hash,
            &hash,
            ah_native_root::log::LogCheckpoint {
                tree_size: 1,
                root: [0u8; 32],
            },
        ));
    let loaded = ah_native_root::policy::PinPolicyStore::load(&store).expect("the policy loads");
    assert!(loaded.is_fixture());
    assert_eq!(
        loaded.provenance(),
        &ah_native_root::policy::StoreProvenance::Fixture
    );
}

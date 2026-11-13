// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore newuidmap subuid subuids subgid unwritable userns

//! TPWI **M28** — closing **M23 residual 2**: census row `P04`'s
//! distinguishing input, which the campaign carried as needing privilege.
//!
//! # What row `P04` is, and why it survived
//!
//! [`ExternalFilePinStore::provenance`] requires the policy file **and** its
//! parent directory to be external, because *a file this process cannot write
//! inside a directory it can is replaceable by `rename`* — a rewrite with extra
//! steps. Row `P04` forces the **parent's** classification to external, which is
//! monotone toward **acceptance**: it turns a
//! [`StoreProvenance::DeploymentWritablePath`] into a
//! [`StoreProvenance::ExternallyOwnedPath`] and a refusal into a load. Per the
//! campaign standard's bound-direction rule, a loosening is visible only if some
//! test presents an input the real check refuses and the loosened one admits.
//!
//! M23 could drive only the **mirror** (`P05`): `/dev/null`, a foreign-owned
//! *writable* file inside foreign-owned *unwritable* `/dev`. The `P04`
//! direction needs the other pairing — a foreign-owned **unwritable** file
//! inside a directory this process **can** write — and M23 recorded that as
//! unconstructible by an unprivileged uid.
//!
//! # It needs no privilege. The ledger's premise was wrong, and this is the
//! # measurement that retires it
//!
//! The classifier compares the file's owner against
//! `ah_native_root::current_uid()` and asks the kernel whether this process can
//! write it. **Nothing in it is about uid 0** — "root-owned" was a sufficient
//! spelling of "foreign-owned", not a necessary one. Any uid this process is
//! not and cannot become will do, and a **user namespace** with a `subuid`
//! range supplies one for free:
//!
//! ```text
//! $ unshare -r --map-auto --fork cat /proc/self/uid_map
//!          0       1007          1      <- this user, as inner root
//!          1     362144      65536      <- the /etc/subuid range
//! ```
//!
//! So a one-shot `unshare -r --map-auto -- chown 1:1 …` stamps the fixture with
//! outer uid 362144, a uid the test process does not own and cannot become —
//! and then **the classification runs in the ordinary test process**, with no
//! namespace, no capabilities and no `sudo`. That matters for more than
//! convenience: a test that needs `sudo` is skipped forever, and a classifier
//! run as namespace-root would hold `CAP_DAC_OVERRIDE` over the very file whose
//! unwritability is the subject.
//!
//! # The one-variable discipline
//!
//! All three fixtures carry **byte-identical, valid policy JSON**, and the file
//! itself is `0444` and foreign-owned in all three. The only variable is the
//! parent directory:
//!
//! | fixture    | parent                      | parent classification     | verdict  |
//! |------------|-----------------------------|---------------------------|----------|
//! | hazard A   | ours, mode `1777`           | `OwnedByThisUser`         | REFUSED  |
//! | hazard B   | foreign, mode `1777`        | `ForeignOwnedButWritable` | REFUSED  |
//! | control    | foreign, mode `0555`        | `ForeignOwnedAndUnwritable` | ACCEPTED |
//!
//! Hazard B is the ledger's exact spelling (a world-writable `1777` directory);
//! hazard A is the second non-external parent arm, kept because `P04` forces
//! the parent external whatever its real answer was and a single arm would
//! leave the other one unprobed. The **control is the half that makes this a
//! test rather than a refusal of everything**: with one variable changed the
//! same bytes at the same mode load successfully.
//!
//! # Why this is not a silent skip
//!
//! The campaign standard's sharpest instrument defect is a test that degrades
//! to a no-op when its dependency is missing and still reports success. So this
//! file **asserts the dependency rather than counting a skip**: if `unshare`,
//! `newuidmap` or an `/etc/subuid` range is absent, the premise assertions fail
//! and name the missing piece. There is no early `return` anywhere in it.

#![cfg(target_os = "linux")]

use ah_native_root::log::LogCheckpoint;
use ah_native_root::policy::{
    ExternalFilePinStore, PathOwnership, PinPolicyStore, PinnedPolicy, PolicyRefusal,
    StoreProvenance,
};
use ah_native_root::test_support::{fixture_hash, fixture_policy};
use ah_process_output::ReliableOutput;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;

/// The uid, **inside** the namespace, that the fixture's foreign files are
/// chowned to. Inner `1` is the first entry of this user's `/etc/subuid` range.
const FOREIGN_INNER_UID: &str = "1";

/// This process's real uid, read the way the crate under test reads it:
/// the FIRST field of `/proc/self/status`'s `Uid:` line.
///
/// Deliberately the same source as `ah_native_root::current_uid` (which is
/// `pub(crate)`), so "foreign-owned" here means foreign to the same number the
/// classifier compares against. A second reading of a different field would be
/// two chances to disagree about which uid is the real one.
fn my_uid() -> u32 {
    let status = fs::read_to_string("/proc/self/status").expect("/proc/self/status is readable");
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:")?.split_whitespace().next()?.parse().ok())
        .expect("`Uid:` is present in /proc/self/status")
}

/// Run `argv` as **inner root** in a `--map-auto` user namespace.
///
/// Returns the command's own output so a failure can be attributed rather than
/// guessed at. `--fork` is required: `--map-auto` installs the map through
/// `newuidmap` on a child, and without the fork the mapping races the exec.
fn as_namespace_root(argv: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("unshare");
    cmd.args(["-r", "--map-auto", "--fork", "--"]);
    cmd.args(argv);
    cmd.reliable_output().unwrap_or_else(|err| {
        panic!(
            "`unshare -r --map-auto` must be runnable for this fixture; running {argv:?} failed \
             with {err}. This test does not skip: it needs a user namespace with a second \
             mapped uid, which is `unshare` from util-linux plus a setuid `newuidmap` plus an \
             /etc/subuid range for this user."
        )
    })
}

/// The fixture tree, with a cleanup path whose preconditions are as explicit as
/// the operation.
///
/// Two of the three directories end up owned by a uid this process is not, so
/// `TempDir`'s own cleanup cannot remove them. `Drop` therefore hands ownership
/// back **inside the namespace** before the `TempDir` field is dropped (a
/// struct's `Drop::drop` body runs before its fields). It is written to be
/// harmless when the fixture was never built: `chown -R`/`chmod -R` over a
/// directory that is already ours is a no-op, and the status is deliberately
/// ignored, because a cleanup that fails must not mask the assertion that
/// failed first.
struct NamespaceFixture {
    dir: tempfile::TempDir,
}

impl NamespaceFixture {
    /// Build the three fixtures. Every mode change happens while this process
    /// still owns everything; only the `chown`s need the namespace.
    fn build(policy_bytes: &[u8]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path();
        // The base must be traversable by nobody but us, and it is: no other
        // uid ever reads this tree. The 0700 tempdir default stands.
        for name in ["hazard_a", "hazard_b", "control"] {
            let d = base.join(name);
            fs::create_dir(&d).expect("fixture directory");
            let f = d.join("policy.json");
            fs::write(&f, policy_bytes).expect("fixture policy");
            // 0444: readable, so the CONTROL reaches the parse, and unwritable,
            // so the file half of every fixture is `ForeignOwnedAndUnwritable`.
            fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).expect("chmod file");
        }
        // Sticky + world-writable, the ledger's spelling, on both hazards.
        for name in ["hazard_a", "hazard_b"] {
            fs::set_permissions(base.join(name), fs::Permissions::from_mode(0o1777))
                .expect("chmod 1777");
        }
        // The control's parent must be unwritable by this process.
        fs::set_permissions(base.join("control"), fs::Permissions::from_mode(0o555))
            .expect("chmod 0555");

        // One namespace entry, all four chowns. The directories of hazard_b and
        // control move too; hazard_a's parent deliberately stays ours.
        let paths: Vec<String> = [
            "hazard_a/policy.json",
            "hazard_b/policy.json",
            "hazard_b",
            "control/policy.json",
            "control",
        ]
        .iter()
        .map(|p| base.join(p).to_string_lossy().into_owned())
        .collect();
        let mut argv: Vec<&str> = vec!["chown", FOREIGN_INNER_UID];
        let owned: Vec<&str> = paths.iter().map(String::as_str).collect();
        argv.extend_from_slice(&owned);
        let out = as_namespace_root(&argv);
        assert!(
            out.status.success(),
            "the namespace chown must succeed; status {:?}\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Self { dir }
    }

    fn path(&self, fixture: &str) -> PathBuf {
        self.dir.path().join(fixture).join("policy.json")
    }

    fn parent(&self, fixture: &str) -> PathBuf {
        self.dir.path().join(fixture)
    }
}

impl Drop for NamespaceFixture {
    fn drop(&mut self) {
        let base = self.dir.path().to_string_lossy().into_owned();
        // `chown -R` back to inner root (= this user), then make everything
        // removable. Status ignored on purpose: see the type's doc comment.
        let _ = as_namespace_root(&["chown", "-R", "0:0", &base]);
        let _ = as_namespace_root(&["chmod", "-R", "u+rwX", &base]);
    }
}

/// The policy all three fixtures carry, byte-identically.
fn fixture_bytes() -> (PinnedPolicy, Vec<u8>) {
    // The tags carry no `-`, `e`, `o`, `u` or `t`: `fixture_hash` checks them
    // against the nixbase32 alphabet so a fixture cannot be refused by the
    // measurement parser rather than by the check under test. The first draft
    // of this file used `m28-p04` and was refused for exactly that reason,
    // which is the assertion doing its job.
    let hash = fixture_hash("m28p04");
    let policy = fixture_policy(
        &hash,
        &fixture_hash("m28p04v"),
        LogCheckpoint {
            tree_size: 1,
            root: [7u8; 32],
        },
    );
    let bytes = serde_json::to_vec(&policy).expect("the fixture policy serializes");
    (policy, bytes)
}

/// The premise for one fixture, asserted rather than assumed.
///
/// Without these the test could pass for the wrong reason on a host where the
/// namespace did not take effect — and the failure mode would be a refusal
/// attributed to the rename hazard that was really an unclassifiable path.
fn assert_premise(
    fx: &NamespaceFixture,
    name: &str,
    expected_file: PathOwnership,
    expected_parent: PathOwnership,
    expected_bytes: &[u8],
) {
    let file = fx.path(name);
    let parent = fx.parent(name);
    let meta = fs::metadata(&file).expect("the fixture file stats");
    assert_eq!(
        meta.permissions().mode() & 0o7777,
        0o444,
        "{name}: the FILE's mode is held fixed across all three fixtures"
    );
    assert_ne!(
        meta.uid(),
        my_uid(),
        "{name}: the fixture file must be owned by a uid this process is not — the namespace \
         chown did not take effect, so there is no `P04` input here"
    );
    assert_eq!(
        fs::read(&file).expect("the fixture file reads"),
        expected_bytes,
        "{name}: all three fixtures must carry byte-identical policy bytes, or the verdict \
         below is attributable to the content rather than to the location"
    );
    assert_eq!(
        PathOwnership::classify(&file),
        Some(expected_file),
        "{name}: the FILE's classification is the first half of the pairing"
    );
    assert_eq!(
        PathOwnership::classify(&parent),
        Some(expected_parent),
        "{name}: the PARENT's classification is the variable this test moves"
    );
}

/// M23 residual 2 / census row `P04` — the rename hazard's distinguishing
/// input, built with **no privilege**, plus the one-variable accepted control.
///
/// Named `t_a_namespace_fixture_closes_the_pin_store_rename_hazard` rather than
/// M28's assigned `t_a_privileged_fixture_…`: the fixture turned out to need no
/// privilege, and a test name that says otherwise is the claim-outruns-the-code
/// defect. The rename is recorded in M28's Verification block and in M23
/// residual 2's own bullet, which are the two places a later reader looks.
#[test]
fn t_a_namespace_fixture_closes_the_pin_store_rename_hazard() {
    let (policy, bytes) = fixture_bytes();
    let fx = NamespaceFixture::build(&bytes);

    // The namespace really did give us a second uid, and it is NOT uid 0 —
    // which is the evidence that "root-owned" was a sufficient spelling of
    // "foreign-owned" and not a necessary one.
    let foreign_uid = fs::metadata(fx.path("control")).expect("stats").uid();
    assert_ne!(foreign_uid, my_uid(), "the fixture's owner must be foreign");
    assert_ne!(
        foreign_uid, 0,
        "the fixture owner is a subuid, not root: the classifier has no uid-0 case, so the \
         privileged environment M28 was waiting for was never required"
    );

    // ---- hazard A: foreign unwritable file, parent OURS and mode 1777 ----
    assert_premise(
        &fx,
        "hazard_a",
        PathOwnership::ForeignOwnedAndUnwritable,
        PathOwnership::OwnedByThisUser,
        &bytes,
    );
    let store_a = ExternalFilePinStore::at(fx.path("hazard_a"));
    match store_a.provenance() {
        StoreProvenance::DeploymentWritablePath { path, ownership } => {
            assert_eq!(path, fx.path("hazard_a"));
            assert_eq!(
                ownership,
                PathOwnership::OwnedByThisUser,
                "the weaker of the two answers must be the one reported"
            );
        }
        other => panic!("a writable parent must defeat an unwritable file; got {other:?}"),
    }
    assert!(store_a.provenance().deployment_rewritable());
    match store_a.load() {
        Err(PolicyRefusal::StoreIsDeploymentRewritable { provenance }) => {
            assert!(provenance.deployment_rewritable());
            assert!(provenance.describe().contains("policy.json"));
        }
        other => panic!("hazard A must be refused on its LOCATION; got {other:?}"),
    }

    // ---- hazard B: the ledger's spelling — foreign parent, mode 1777 ----
    assert_premise(
        &fx,
        "hazard_b",
        PathOwnership::ForeignOwnedAndUnwritable,
        PathOwnership::ForeignOwnedButWritable,
        &bytes,
    );
    let store_b = ExternalFilePinStore::at(fx.path("hazard_b"));
    match store_b.provenance() {
        StoreProvenance::DeploymentWritablePath { path, ownership } => {
            assert_eq!(path, fx.path("hazard_b"));
            assert_eq!(
                ownership,
                PathOwnership::ForeignOwnedButWritable,
                "a world-writable directory is the arm a mode-bit check gets wrong, and it is \
                 the arm the ledger's fixture names"
            );
        }
        other => panic!("a 1777 parent must defeat an unwritable file; got {other:?}"),
    }
    assert!(store_b.provenance().deployment_rewritable());
    assert!(matches!(
        store_b.load(),
        Err(PolicyRefusal::StoreIsDeploymentRewritable { .. })
    ));

    // ---- the control: ONE variable changed, and it must be ACCEPTED ------
    //
    // Same bytes, same file mode, same foreign owner. Only the parent's mode
    // and ownership differ. Without this, both refusals above are equally
    // consistent with a store that refuses every external path.
    assert_premise(
        &fx,
        "control",
        PathOwnership::ForeignOwnedAndUnwritable,
        PathOwnership::ForeignOwnedAndUnwritable,
        &bytes,
    );
    let store_c = ExternalFilePinStore::at(fx.path("control"));
    match store_c.provenance() {
        StoreProvenance::ExternallyOwnedPath { path, owner_uid } => {
            assert_eq!(path, fx.path("control"));
            assert_eq!(
                owner_uid, foreign_uid,
                "the accepted arm records the owning uid it found"
            );
        }
        other => panic!("an external file in an external parent is external; got {other:?}"),
    }
    assert!(!store_c.provenance().deployment_rewritable());
    let loaded = store_c
        .load()
        .expect("the control must LOAD: the location check accepted it and the parse ran");
    assert!(!loaded.is_fixture(), "a real file is not a fixture store");
    assert_eq!(
        loaded.policy(),
        &policy,
        "and the bytes that came back are the bytes that went in, so the accepted path \
         really reached the parse"
    );

    // ---- what the pair establishes, stated -------------------------------
    //
    // Row `P04` forces the PARENT's classification to external. Hazard A and
    // hazard B are inputs the shipped code refuses and the mutant would admit;
    // the control is the input both admit. So the mutation is now
    // distinguishable in the only direction it moves, and the row is no longer
    // a gap that an unprivileged test cannot reach.
}

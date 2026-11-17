// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore abcdfghijklmnpqrsvwxyz mispinned nixbase unrun unwritable

#![allow(clippy::disallowed_methods)]
// a QUALIFIED skip prints the reason it did not run, because a silent skip turns an unrun test into a passing one

//! TPWI **M24** — closing **M23 residual 1**: the native gate driven **end to
//! end**, from a binary that really is in the Nix store.
//!
//! # What M23 left, in its own words
//!
//! > The native gate's presence on the launch path rests on a **compiled call
//! > site**, not a test. `ah_native_root::launch::native_client_root()` is
//! > called from `crates/ah-cli/src/agent/start.rs:7698` … But the success
//! > branch needs the **running** binary to be the pinned artifact, and a cargo
//! > test binary under the build directory is not — so "a measured native launch
//! > declares a non-replaceable post-unlock root and the vault unlocks under it"
//! > is never driven end to end.
//!
//! # Why this can be driven now, and what makes it honest
//!
//! A cargo test binary cannot be the pinned artifact. A binary put into the Nix
//! store can, and `nix store add-path` is the way to put one there: the daemon
//! owns the destination, the result is root-owned on a read-only mount, and the
//! path's name carries a hash **Nix computed from the bytes** rather than one
//! this test chose. So:
//!
//! * the **app** artifact is the launch probe's own binary, in the store;
//! * the **verifier** artifact is a separate file in the store, with its own
//!   hash — a different artifact, because "replace the app and the verifier in
//!   one step fails closed" requires them to be two;
//! * the **policy** is itself in the store, which is what lets
//!   `ExternalFilePinStore::load` accept it: it refuses any location this
//!   process can rewrite, and `/nix/store` is a read-only mount.
//!
//! **Nothing in this file supplies a hash to anything.** The three hashes come
//! out of the three store paths Nix produced; the test parses them from the path
//! names, and the probe measures the one it is running from by asking the
//! kernel. The two sources are independent, which is the whole point of the
//! milestone, and the assertion is that they agree.
//!
//! # And the assertion is taken from the VAULT, not from the launcher
//!
//! The residual's test says so explicitly: *"asserted from the VAULT's side
//! rather than the launcher's, because the launcher already believes it declared
//! one"*. The probe prints both, under two different keys, and this file asserts
//! on `VAULT_MEASUREMENT` — the value read back out of `Vault` after
//! `store_unlocked` applied M9's deliverable-5 gate. `LAUNCHER_BELIEVES` is
//! asserted to **agree**, which is a cross-check rather than the claim.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_native_root::log::LogCheckpoint;
use ah_native_root::measurement::STORE_HASH_LEN;
use ah_native_root::policy::{ConsentAuthority, PinnedPolicy};

/// The crate carrying the launch probe.
const PROBE_PACKAGE: &str = "ah-native-root-gate-probe";

/// The probe binary's name.
const PROBE_BIN: &str = "ah-native-root-launch-probe";

/// The workspace root, from this crate's manifest directory rather than from the
/// current directory — a `cd` in a command that launches a subprocess is the
/// trap this campaign has walked into four times.
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<pkg> has a grandparent")
        .to_path_buf()
}

/// The binary cargo says it produced, from its own JSON output.
///
/// See the sibling comment in `tpwi_m24_fixture_gating.rs`: `target/debug/<name>`
/// is the wrong path in this workspace and wrong silently.
fn executable_from(stdout: &str) -> Option<PathBuf> {
    for line in stdout.lines().rev() {
        if !line.contains("\"compiler-artifact\"") {
            continue;
        }
        let Some(rest) = line.split("\"executable\":").nth(1) else {
            continue;
        };
        if let Some(quoted) = rest.trim_start().strip_prefix('"') {
            if let Some(end) = quoted.find('"') {
                return Some(PathBuf::from(&quoted[..end]));
            }
        }
    }
    None
}

/// The `nix` this host has, or `None`.
fn nix_binary() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("nix"))
        .find(|candidate| candidate.is_file())
}

/// `nix store add-path` `source` under `name`, returning the store path.
fn add_to_store(nix: &Path, source: &Path, name: &str) -> Option<PathBuf> {
    let output = Command::new(nix)
        .args(["store", "add-path", "--name", name])
        .arg(source)
        .reliable_output()
        .expect("nix runs");
    if !output.status.success() {
        eprintln!(
            "nix store add-path failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_string());
    if path.as_os_str().is_empty() {
        return None;
    }
    Some(path)
}

/// The nixbase32 hash in a store path's final component.
///
/// Parsed from the path **Nix produced**, which is the external source every
/// assertion in this file is against. A literal here would be the
/// self-attestation the milestone exists to refuse, one level out.
fn store_hash_of(path: &Path) -> String {
    let component = path
        .file_name()
        .expect("a store path has a final component")
        .to_string_lossy()
        .to_string();
    assert!(
        component.len() > STORE_HASH_LEN && component.as_bytes()[STORE_HASH_LEN] == b'-',
        "`{component}` is not a store entry name"
    );
    component[..STORE_HASH_LEN].to_string()
}

/// One field of the probe's output.
fn field(stdout: &str, key: &str) -> Option<String> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .map(|value| value.trim().to_string())
}

/// What one probe run produced.
struct ProbeRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    credentials_dir: tempfile::TempDir,
}

impl ProbeRun {
    /// Whether the countable credential artefact exists.
    ///
    /// The artefact rather than the exit code, because a verdict alone cannot
    /// distinguish "refused before releasing credential material" from
    /// "released it, then refused".
    fn credential_artifact_exists(&self) -> bool {
        self.credentials_dir.path().join("credential-released").is_file()
    }

    /// Every file under the credentials directory, so a fail-closed run can be
    /// shown to have produced nothing rather than merely not the artefact.
    fn credentials_tree(&self) -> Vec<String> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
                if entry.path().is_dir() {
                    walk(&entry.path(), &format!("{name}/"), out);
                } else {
                    out.push(name);
                }
            }
        }
        let mut out = Vec::new();
        walk(self.credentials_dir.path(), "", &mut out);
        out.sort();
        out
    }
}

/// Run `binary` with `policy` installed through [`POLICY_PATH_ENV`].
fn run_probe(binary: &Path, policy: &Path) -> ProbeRun {
    let credentials_dir = tempfile::tempdir().expect("tempdir for the credentials directory");
    let output = Command::new(binary)
        .arg(credentials_dir.path())
        .arg("a-passphrase-long-enough-for-the-vault")
        .env(ah_native_root::launch::POLICY_PATH_ENV, policy.as_os_str())
        .reliable_output()
        .expect("the probe runs");
    ProbeRun {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        credentials_dir,
    }
}

/// **M24 verification (M23 residual 1):** an `ah agent start`-shaped launch
/// **from a Nix store path**, with a pin policy naming that store path, unlocks
/// the device vault with `Vault::post_unlock_root()` reporting
/// `Some(PinnedNativeVerifier)` carrying that store path — asserted from the
/// **vault's** side rather than the launcher's — and the same binary copied
/// **out** of the store to an otherwise identical path fails closed, with the
/// launch producing no credential artifact, counted rather than inferred from
/// the exit code.
///
/// # QUALIFIED where it is qualified
///
/// The process this drives is the **launch probe**, not `ah agent start`
/// itself. `ah` is a very large binary and putting it in the store is a
/// packaging step this milestone does not own; what residual 1 asked for is that
/// the *gate* be driven end to end from a pinned artifact, and the probe calls
/// the identical production function — `ah_native_root::launch::native_client_root`
/// — and declares its result on a real `Vault` exactly as
/// `inject_launch_credentials` does. That substitution is recorded in the ledger
/// entry rather than left for a reader to discover.
///
/// Skipped with its reason printed when there is no usable `nix`: a silent skip
/// would turn an unrun test into a passing one, which is the fabricated-green
/// shape the campaign's preflight rule exists to prevent.
#[test]
fn t_native_measured_launch_declares_the_root_end_to_end() {
    let Some(nix) = nix_binary() else {
        println!(
            "QUALIFIED: no `nix` on PATH, so a binary cannot be put into the store and M23 \
             residual 1 cannot be driven on this host"
        );
        return;
    };

    // ---- Build the probe, into the workspace target directory -------------
    //
    // Shared rather than private: `nix store add-path` content-addresses the
    // result, so the hash this test anchors everything on is a function of the
    // bytes and not of where they were built. A private target directory would
    // compile `ah-vault`'s whole closure from scratch for no added evidence.
    let scratch = tempfile::tempdir().expect("tempdir for the probe's inputs");
    let cargo = PathBuf::from(std::env::var_os("CARGO").expect("cargo sets CARGO"));
    let build = Command::new(&cargo)
        .current_dir(workspace_root())
        .args([
            "build",
            "-p",
            PROBE_PACKAGE,
            "--bin",
            PROBE_BIN,
            "--message-format=json-render-diagnostics",
            "--features",
            "launch-probe",
        ])
        .reliable_output()
        .expect("cargo runs");
    assert!(
        build.status.success(),
        "the launch probe must build: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    // The path comes from cargo's own JSON rather than from `target/debug`:
    // this workspace sets `CARGO_TARGET_DIR` to a shared cache, so the obvious
    // path is wrong and wrong *silently* — the first version of this test built
    // the probe and then failed on a path that does not exist, which looked like
    // the gate not working.
    let built = executable_from(&String::from_utf8_lossy(&build.stdout))
        .unwrap_or_else(|| panic!("cargo must name the executable it produced"));
    assert!(built.is_file(), "{} must exist", built.display());

    // ---- Put the app, the verifier and the policy into the store -----------
    let Some(app_path) = add_to_store(&nix, &built, PROBE_BIN) else {
        println!("QUALIFIED: `nix store add-path` refused the probe binary; not driven");
        return;
    };
    assert!(
        app_path.starts_with("/nix/store/"),
        "{}",
        app_path.display()
    );
    let app_hash = store_hash_of(&app_path);

    // A SEPARATE artifact for the verifier, because the gate's whole point is
    // that the application and its checker are two independently pinned things.
    let verifier_source = scratch.path().join("verifier-artifact");
    std::fs::write(
        &verifier_source,
        format!("the M24 verifier artifact for app {app_hash}"),
    )
    .expect("write");
    let verifier_path =
        add_to_store(&nix, &verifier_source, "ah-native-root-verifier").expect("nix add-path");
    let verifier_hash = store_hash_of(&verifier_path);
    assert_ne!(
        app_hash, verifier_hash,
        "the app and the verifier must be two artifacts, or the gate is checking one thing twice"
    );

    let policy = PinnedPolicy {
        pinned_app_hash: app_hash.clone(),
        pinned_verifier_hash: verifier_hash.clone(),
        verifier_path: verifier_path.clone(),
        log_checkpoint: LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
        consent_authority: ConsentAuthority::User {
            account: "m24-user".into(),
        },
        required_signing_identity: None,
    };
    let policy_source = scratch.path().join("policy.json");
    std::fs::write(
        &policy_source,
        serde_json::to_vec_pretty(&policy).expect("serialize"),
    )
    .expect("write");
    let policy_path =
        add_to_store(&nix, &policy_source, "ah-native-root-policy.json").expect("nix add-path");

    // The policy's own resistance, answered by ATTEMPTING a write rather than by
    // reasoning about permissions — and it is the premise `ExternalFilePinStore`
    // rests on, so it is asserted rather than assumed.
    assert!(
        std::fs::OpenOptions::new().append(true).open(&policy_path).is_err(),
        "the policy in the store must not be writable by this process"
    );

    // ---- THE SUCCESS PATH, from the store ----------------------------------
    let run = run_probe(&app_path, &policy_path);
    assert_eq!(
        run.code,
        Some(0),
        "the measured launch must clear.\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    // The OS-reported executable is the store path. Printed by the probe from
    // `current_exe()`, which the kernel answers from the mapping it made.
    assert_eq!(
        field(&run.stdout, "EXE=").as_deref(),
        Some(app_path.to_string_lossy().as_ref()),
        "stdout:\n{}",
        run.stdout
    );
    // THE ASSERTION, from the VAULT's side.
    assert_eq!(
        field(&run.stdout, "VAULT_ROOT=").as_deref(),
        Some("PinnedNativeVerifier"),
        "stdout:\n{}",
        run.stdout
    );
    let vault_measurement = field(&run.stdout, "VAULT_MEASUREMENT=")
        .unwrap_or_else(|| panic!("the vault must report a measurement.\n{}", run.stdout));
    // It names the STORE PATH Nix produced — a value this test got from Nix and
    // the probe got from the kernel, by two independent routes.
    assert!(
        vault_measurement.ends_with(&app_path.to_string_lossy().to_string()),
        "the vault's measurement `{vault_measurement}` must name the store path `{}`",
        app_path.display()
    );
    assert!(
        vault_measurement.contains(&app_hash),
        "and it must carry the hash Nix assigned: `{app_hash}`"
    );
    assert!(
        !vault_measurement.contains("fixture"),
        "a store measurement must not be stamped as a fixture: `{vault_measurement}`"
    );
    // The launcher's belief AGREES, which is a cross-check and not the claim.
    assert_eq!(
        field(&run.stdout, "LAUNCHER_BELIEVES=").as_deref(),
        Some(vault_measurement.as_str()),
        "stdout:\n{}",
        run.stdout
    );
    assert_eq!(
        field(&run.stdout, "VAULT_UNLOCKED=").as_deref(),
        Some("true")
    );
    // THE ARTEFACT IS COUNTED.
    assert!(
        run.credential_artifact_exists(),
        "the cleared launch must have released credential material; tree was {:?}",
        run.credentials_tree()
    );

    // ---- THE FAIL-CLOSED PATH: the same bytes, outside the store ------------
    //
    // ONE VARIABLE: the directory. The copy keeps the **identical basename**, so
    // the refusal cannot be about the file's name — which is what proves the
    // measurement is a property of the store root rather than of a string that
    // looks like a store entry.
    let outside_dir = tempfile::tempdir().expect("tempdir");
    let outside = outside_dir.path().join(app_path.file_name().expect("a basename"));
    std::fs::copy(&app_path, &outside).expect("copy the binary out of the store");
    // `mut` is used only by the Unix `set_mode` below.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut permissions = std::fs::metadata(&outside).expect("metadata").permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
    }
    std::fs::set_permissions(&outside, permissions).expect("make it executable");
    assert_eq!(
        std::fs::read(&outside).expect("read"),
        std::fs::read(&app_path).expect("read"),
        "the copy must be byte-identical, or the refusal could be about the bytes"
    );
    assert_eq!(
        outside.file_name(),
        app_path.file_name(),
        "the basename must be identical, or the refusal could be about the name"
    );

    let refused = run_probe(&outside, &policy_path);
    assert_eq!(
        refused.code,
        Some(5),
        "a launch from outside the store must fail closed at the gate.\nstdout:\n{}\nstderr:\n{}",
        refused.stdout,
        refused.stderr
    );
    let refusal = field(&refused.stdout, "GATE_REFUSED=")
        .unwrap_or_else(|| panic!("the gate must say why.\n{}", refused.stdout));
    assert!(
        refusal.contains(&outside.to_string_lossy().to_string()),
        "the refusal must name the path the OS reported: `{refusal}`"
    );
    assert!(
        refusal.contains("/nix/store"),
        "and the store root it was measured against: `{refusal}`"
    );
    // NO CREDENTIAL ARTIFACT, and nothing else either — counted, not inferred.
    assert!(
        !refused.credential_artifact_exists(),
        "a fail-closed launch must release no credential material"
    );
    assert_eq!(
        refused.credentials_tree(),
        Vec::<String>::new(),
        "a fail-closed launch must leave the credentials directory untouched"
    );
    // It must NOT have printed the vault's root either: the refusal happened
    // before a vault existed.
    assert_eq!(field(&refused.stdout, "VAULT_ROOT="), None);
    assert_eq!(field(&refused.stdout, "LAUNCHER_BELIEVES="), None);

    // ---- A third case, because two cases cannot distinguish two causes -----
    //
    // The store binary with a policy pinning a DIFFERENT app hash. Same binary,
    // same store, same verifier — one variable, the pinned hash — so the
    // refusal above is shown to be about the *store root* and this one about the
    // *pin*, rather than one mechanism answering both.
    let mut wrong_pin = policy.clone();
    wrong_pin.pinned_app_hash = "abcdfghijklmnpqrsvwxyz0123456789".to_string();
    assert_ne!(wrong_pin.pinned_app_hash, app_hash);
    assert_eq!(wrong_pin.pinned_app_hash.len(), STORE_HASH_LEN);
    let wrong_source = scratch.path().join("wrong-pin.json");
    std::fs::write(
        &wrong_source,
        serde_json::to_vec_pretty(&wrong_pin).expect("serialize"),
    )
    .expect("write");
    let wrong_path =
        add_to_store(&nix, &wrong_source, "ah-native-root-policy.json").expect("nix add-path");
    let mispinned = run_probe(&app_path, &wrong_path);
    assert_eq!(
        mispinned.code,
        Some(5),
        "stdout:\n{}\nstderr:\n{}",
        mispinned.stdout,
        mispinned.stderr
    );
    let refusal = field(&mispinned.stdout, "GATE_REFUSED=").expect("a reason");
    assert!(
        refusal.contains(&app_hash) && refusal.contains(&wrong_pin.pinned_app_hash),
        "the refusal must name both the measured and the pinned hash: `{refusal}`"
    );
    assert!(!mispinned.credential_artifact_exists());

    // ---- And the unconfigured case, which withholds rather than grants -----
    let credentials_dir = tempfile::tempdir().expect("tempdir");
    let unconfigured = Command::new(&app_path)
        .arg(credentials_dir.path())
        .arg("a-passphrase-long-enough-for-the-vault")
        .env_remove(ah_native_root::launch::POLICY_PATH_ENV)
        .reliable_output()
        .expect("the probe runs");
    assert_eq!(
        unconfigured.status.code(),
        Some(3),
        "an unconfigured installation declares no root: {}",
        String::from_utf8_lossy(&unconfigured.stdout)
    );
    assert!(
        String::from_utf8_lossy(&unconfigured.stdout).contains("GATE=unconfigured"),
        "{}",
        String::from_utf8_lossy(&unconfigured.stdout)
    );
}

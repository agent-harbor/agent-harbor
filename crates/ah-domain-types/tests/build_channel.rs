// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DBISO-M1: the build channel compiled in by `build.rs`
//! ([Local-State-Channels.md § Build channels](../../../specs/Local-State-Channels.md#build-channels)).
//!
//! `build_channel_defaults_to_dev_without_packaging_variable` checks the
//! constants this very test binary was built with, and then runs the real
//! build script through a real `cargo check` with invalid values of
//! `AH_BUILD_CHANNEL` to prove it fails the build. No mocks: the nested
//! Cargo uses the workspace's own manifest and lock file, offline, with a
//! private target directory, so it neither touches the shared target
//! directory nor needs a network.
//!
//! Each test writes its full output to its own log file and prints only the
//! log's path and size, on failure.

use ah_process_output::ReliableOutput;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_domain_types::build_channel::inputs::{
    CHANNEL_VARIABLE, CHECKOUT_ID_HEX_DIGITS, CHECKOUT_REVISION_VARIABLE, checkout_id_of,
};
use ah_domain_types::{BUILD_CHANNEL, BuildChannel, BuildIdentity, CHECKOUT_ID};
use sha2::{Digest, Sha256};

/// A per-test log file whose path and size are reported if the test panics.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-domain-types-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let file = File::create(&path).expect("create test log file");
        TestLog { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/ah-domain-types sits two levels below the workspace root")
        .to_path_buf()
}

/// The checkout id this test binary must carry, computed independently of
/// the build script's own helpers: from the packaging revision when the
/// build was given one, else from the canonical workspace root.
fn expected_dev_checkout_id() -> String {
    let source: Vec<u8> = match option_env!("AH_BUILD_CHECKOUT_REVISION") {
        Some(revision) => revision.as_bytes().to_vec(),
        None => std::fs::canonicalize(workspace_root())
            .expect("canonicalize the workspace root")
            .into_os_string()
            .into_encoded_bytes(),
    };
    let hex: String = Sha256::digest(&source).iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..CHECKOUT_ID_HEX_DIGITS].to_owned()
}

/// Run the real build script of `ah-domain-types` through `cargo check` with
/// `AH_BUILD_CHANNEL=value`, in `target_dir`.
fn cargo_check_with_channel(
    log: &mut TestLog,
    target_dir: &Path,
    value: &str,
) -> std::process::Output {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(&cargo);
    command
        .current_dir(workspace_root())
        .args([
            "check",
            "--offline",
            "--locked",
            "--package",
            "ah-domain-types",
            "--lib",
            "--jobs",
            "4",
            "--target-dir",
        ])
        .arg(target_dir)
        .env(CHANNEL_VARIABLE, value)
        .env_remove(CHECKOUT_REVISION_VARIABLE)
        // A colour-free, untruncated failure report for the log.
        .env("CARGO_TERM_COLOR", "never");
    log.record(format!("$ {command:?}"));
    let output = command
        .reliable_output()
        .unwrap_or_else(|error| panic!("could not run {cargo}: {error}"));
    log.record(format!("exit: {:?}", output.status));
    log.record(format!(
        "--- stdout\n{}\n--- stderr\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    output
}

#[test]
fn build_channel_defaults_to_dev_without_packaging_variable() {
    let mut log = TestLog::new("build_channel_defaults_to_dev_without_packaging_variable");

    // Part 1: this binary was built by the workspace's ordinary test build.
    // Without the packaging variable it is a dev build carrying a checkout
    // id. (Were the tests themselves built with the variable set, the
    // constants must reflect that value instead.)
    let packaging = option_env!("AH_BUILD_CHANNEL");
    log.record(format!(
        "compiled with {CHANNEL_VARIABLE}={packaging:?}; BUILD_CHANNEL={BUILD_CHANNEL}; CHECKOUT_ID={CHECKOUT_ID:?}"
    ));
    match packaging {
        None => {
            assert_eq!(
                BUILD_CHANNEL,
                BuildChannel::Dev,
                "see {}",
                log.path.display()
            );
            assert_eq!(
                CHECKOUT_ID,
                Some(expected_dev_checkout_id().as_str()),
                "a dev build's checkout id is derived from its checkout"
            );
            assert_eq!(
                BuildIdentity::current().to_string(),
                format!("channel dev, checkout {}", expected_dev_checkout_id())
            );
        }
        Some(value) => {
            assert_eq!(
                Some(BUILD_CHANNEL),
                BuildChannel::from_name(value),
                "the compiled channel must be the packaging variable's"
            );
        }
    }
    if let Some(id) = CHECKOUT_ID {
        assert_eq!(id.len(), CHECKOUT_ID_HEX_DIGITS);
        assert_ne!(
            id,
            checkout_id_of(b""),
            "the checkout id must not be the digest of an empty source"
        );
    }

    // Part 2: the build script refuses any other value. `integration` is the
    // name a third channel would have had; the spec keeps test builds `dev`.
    // The same private target directory is reused, so only the first run
    // compiles the build script; the later ones only rerun it.
    let target = tempfile::Builder::new()
        .prefix("ah-domain-types-build-channel-")
        .tempdir()
        .expect("create a private target directory");
    for invalid in ["integration", "Release", ""] {
        let output = cargo_check_with_channel(&mut log, target.path(), invalid);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "{CHANNEL_VARIABLE}={invalid:?} must fail the build script; see {}",
            log.path.display()
        );
        assert!(
            stderr.contains("failed to run custom build command for `ah-domain-types"),
            "{CHANNEL_VARIABLE}={invalid:?} must fail in ah-domain-types' build script, \
             not elsewhere; see {}",
            log.path.display()
        );
        assert!(
            stderr.contains(&format!(
                "{CHANNEL_VARIABLE}={invalid:?} is not a build channel"
            )),
            "the failure must name the variable and the refused value; see {}",
            log.path.display()
        );
    }
}

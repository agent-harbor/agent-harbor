// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared harness for the two TPWI M18 tests whose subject is the **operating
//! system**: `t_broker_not_colocated_with_agent` and
//! `t_credential_sentinel_never_escapes_broker`.
//!
//! # How real UID separation is obtained without privilege
//!
//! Separate UIDs normally need privilege, and the brief's governing constraint is that
//! resolving that *must not* be allowed to degrade into a false green. The resolution
//! used here is a **user namespace with a multi-UID mapping**:
//!
//! ```text
//! unshare -U --map-root-user --map-users=auto --map-groups=auto
//! ```
//!
//! `--map-users=auto` (util-linux ≥ 2.38) reads the invoking user's `/etc/subuid`
//! range and installs it through the setuid `newuidmap` helper, so inside the
//! namespace uid 0 is the invoking user and uids 1..N are distinct, unprivileged,
//! **real** kernel identities. `ptrace_may_access` and the `/proc` permission checks
//! are then decided by the kernel exactly as they would be between two service
//! accounts on a host. Nothing here is mocked: no `is_root()` early exit, no injected
//! UID, no `#[ignore]`.
//!
//! # What happens where the capability is absent
//!
//! [`require_uid_isolation`] mirrors `AH_REQUIRE_GOSTI_FIXTURE=1` in this repo's
//! `Justfile`: with [`REQUIRE_UID_ISOLATION_ENV`] set to `1` a missing capability is a
//! **panic**, not a recorded skip — and `just test-tpwi-m18-credential-isolation` sets
//! it, which is what CI runs. Without it the skip is recorded through
//! `ci_skip_tracker` so it shows up in the skip report rather than vanishing.

// Unix only, like the two test targets that `mod` this in: it imports
// `ah_credential_broker::REQUIRE_UID_ISOLATION_ENV`, which exists only on unix because
// the library is `#![cfg(unix)]`, and it drives the unix-only isolation probe binary
// through `unshare -U` (a Linux user namespace).
#![cfg(unix)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use ah_credential_broker::REQUIRE_UID_ISOLATION_ENV;

/// The uid the probe runs its broker as, inside the namespace.
pub const BROKER_UID: u32 = 4001;
/// The uid the probe runs its agent as, inside the namespace.
pub const AGENT_UID: u32 = 4002;

/// The parsed `KEY=VALUE` output of one probe run.
#[derive(Debug, Default)]
pub struct ProbeReport {
    /// Every observation, keyed by the probe's own key.
    pub observations: BTreeMap<String, String>,
    /// The sentinel this run used. **Generated at run time**, see [`fresh_sentinel`].
    pub sentinel: String,
    /// The probe's whole stdout, for the test log.
    pub stdout: String,
    /// The probe's stderr, for the test log.
    pub stderr: String,
    /// The `unshare` wrapper's exit code.
    pub exit: i32,
}

/// A sentinel that exists nowhere until this run creates it.
///
/// # Why not the compiled-in constant
///
/// `escape::DEFAULT_SENTINEL` is a `&'static str`, so it is **inside every binary that
/// mentions it** — including the probe binary the orchestrator stages into the scratch
/// tree and the test binary itself. A filesystem sweep for it would then report a hit on
/// the probe's own `.rodata` and the red-team assertion would fail for a reason that has
/// nothing to do with the credential; worse, a sweep written to tolerate that hit would
/// tolerate the real one too.
///
/// This is the census standard's scanner rule applied to the *input* rather than the
/// detector: the instrument has to be able to tell a leak from its own reflection. A
/// run-time value cannot appear in any compiled artifact, so every hit is a real one.
pub fn fresh_sentinel() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "AH-M18-RUNTIME-SENTINEL-{:032x}-{}",
        nanos,
        std::process::id()
    )
}

impl ProbeReport {
    /// One observation, or a panic naming the key — a missing observation is a broken
    /// probe, and reading it as `false` would turn a broken probe into a pass.
    pub fn get(&self, key: &str) -> &str {
        self.observations.get(key).map(String::as_str).unwrap_or_else(|| {
            panic!(
                "the probe produced no `{key}` observation; every assertion below would \
                 otherwise be made against an absent value.\nstdout:\n{}\nstderr:\n{}",
                self.stdout, self.stderr
            )
        })
    }

    /// Whether an observation is present at all.
    pub fn has(&self, key: &str) -> bool {
        self.observations.contains_key(key)
    }
}

/// Why the two-UID walk cannot run here.
#[derive(Debug)]
pub struct MissingCapability {
    /// The human-readable reason, which is also the skip reason and the panic text.
    pub reason: String,
}

/// Locate `unshare` and confirm the kernel and `/etc/subuid` actually grant a
/// multi-UID user namespace.
///
/// The decisive check is not a feature probe but **doing it**: run `unshare` with the
/// exact flags the walk uses and require it to succeed. A capability inferred from a
/// version string is a claim; a capability exercised is an observation.
pub fn uid_isolation_capability() -> Result<PathBuf, MissingCapability> {
    if !cfg!(target_os = "linux") {
        return Err(MissingCapability {
            reason: "the two-UID walk uses Linux user namespaces; macOS and Windows need \
                     their own profile (TPWI M19 owns the per-platform conformance artifacts)"
                .to_string(),
        });
    }
    let unshare = which("unshare").ok_or_else(|| MissingCapability {
        reason: "`unshare` (util-linux) is not on PATH".to_string(),
    })?;
    if which("newuidmap").is_none() || which("newgidmap").is_none() {
        return Err(MissingCapability {
            reason: "`newuidmap`/`newgidmap` (the setuid shadow helpers) are not on PATH, so a \
                     multi-UID mapping cannot be installed"
                .to_string(),
        });
    }
    let probe = Command::new(&unshare)
        .args([
            "-U",
            "--map-root-user",
            "--map-users=auto",
            "--map-groups=auto",
            "--",
            "true",
        ])
        .output();
    match probe {
        Ok(out) if out.status.success() => Ok(unshare),
        Ok(out) => Err(MissingCapability {
            reason: format!(
                "`unshare -U --map-root-user --map-users=auto --map-groups=auto` exited {:?}: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        }),
        Err(err) => Err(MissingCapability {
            reason: format!("could not run `unshare`: {err}"),
        }),
    }
}

/// The capability, or a recorded skip — **or a panic** when the require-gate is set.
///
/// The three outcomes are deliberately not two: a skip that cannot be turned into a
/// failure is a gate that silently disappears, and a hard failure everywhere makes the
/// suite unrunnable on a developer's macOS laptop. The gate variable is what lets CI
/// have the strict behaviour and a laptop have the honest one.
pub fn require_uid_isolation(test: &str) -> Option<PathBuf> {
    match uid_isolation_capability() {
        Ok(unshare) => Some(unshare),
        Err(missing) => {
            let reason = missing.reason;
            if std::env::var(REQUIRE_UID_ISOLATION_ENV).as_deref() == Ok("1") {
                panic!("{REQUIRE_UID_ISOLATION_ENV}=1 but {reason}");
            }
            ci_skip_tracker::record_skipped_test(test, &reason);
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!(
                    "SKIP {test}: {reason}\n  set {REQUIRE_UID_ISOLATION_ENV}=1 (or run \
                     `just test-tpwi-m18-credential-isolation`) to make this a failure."
                );
            }
            None
        }
    }
}

/// Run the two-UID probe once and parse its observations.
///
/// The sentinel is generated here rather than passed in, so no caller can accidentally
/// hand it a value that is compiled into a binary — see [`fresh_sentinel`].
pub fn run_probe(unshare: &std::path::Path) -> ProbeReport {
    let sentinel = fresh_sentinel();
    let sentinel = sentinel.as_str();
    let scratch = traversable_scratch();
    let probe_bin = env!("CARGO_BIN_EXE_ah-credential-broker-isolation-probe");
    let out = Command::new(unshare)
        .args([
            "-U",
            "--map-root-user",
            "--map-users=auto",
            "--map-groups=auto",
            "--",
        ])
        .arg(probe_bin)
        .arg("orchestrate")
        .arg("--scratch")
        .arg(scratch.path())
        .arg("--sentinel")
        .arg(sentinel)
        .arg("--broker-uid")
        .arg(BROKER_UID.to_string())
        .arg("--agent-uid")
        .arg(AGENT_UID.to_string())
        .output()
        .expect("run the isolation probe");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let mut observations = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once('=') {
            observations.insert(key.to_string(), value.to_string());
        }
    }
    ProbeReport {
        observations,
        sentinel: sentinel.to_string(),
        stdout,
        stderr,
        exit: out.status.code().unwrap_or(-1),
    }
}

/// A scratch directory on a path **every uid can traverse**.
///
/// # Why not `tempfile::tempdir()`
///
/// This is the constraint that decides whether the walk can run at all, and it cost a
/// round to find. `Command::uid()` calls `setuid` in the child *before* `exec`, so the
/// broker and the agent must be able to traverse every component of the binary's path
/// **as their own uid**. `tempfile::tempdir()` honours `TMPDIR`, and this repository's
/// test harness points `TMPDIR` at a per-run directory under `$HOME` — which is mode
/// 0700 on any sensibly configured machine. The spawn then fails with `EACCES` before
/// anything is measured, and the failure looks like a permission bug in the probe rather
/// than what it is.
///
/// So the directory is created under the **system** temporary directory explicitly, whose
/// mode is 1777, and the orchestrator chmods the directory itself to 0755. The
/// orchestrator also emits `scratch.traversable`, so a host on which this assumption
/// fails reports that fact rather than a bare `EACCES`.
fn traversable_scratch() -> tempfile::TempDir {
    // Not `std::env::temp_dir()`: that is the variable whose override caused the
    // problem. `/tmp` on Linux, `/private/tmp` on macOS — both 1777.
    let base = if std::path::Path::new("/tmp").is_dir() {
        std::path::PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    tempfile::Builder::new()
        .prefix("ah-m18-probe-")
        .tempdir_in(&base)
        .expect("probe scratch dir on a traversable path")
}

/// `which`, without a dependency.
fn which(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

/// Per-test log file (AGENTS.md: every test writes a unique log; on failure the path
/// and size are printed rather than the contents).
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    /// Create the log for `test`.
    pub fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-m18-broker-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    /// Append a line.
    pub fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    /// Append a whole probe report.
    pub fn report(&mut self, report: &ProbeReport) {
        self.line(format!("probe exit {}", report.exit));
        self.line("--- probe stdout ---");
        self.line(&report.stdout);
        self.line("--- probe stderr ---");
        self.line(&report.stderr);
    }

    /// Print the path and size, never the contents.
    pub fn announce(&self) {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("log: {} ({size} bytes)", self.path.display());
        }
    }
}

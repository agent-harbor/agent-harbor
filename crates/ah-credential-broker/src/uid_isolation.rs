// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared **harness** for every TPWI test whose subject is the operating
//! system rather than a type.
//!
//! # Why this is in the library and not in `tests/support/`
//!
//! It started in `tests/support/mod.rs`, serving M18's two tests. TPWI **M20**
//! needs the same capability detection, the same two uids and the same
//! `KEY=VALUE` parsing from a test in **`llm-api-proxy`**, because that is where
//! the broker *process* and the launcher's isolation gate live — and a second copy
//! of a capability probe is a second thing that can drift from the probe binary it
//! is supposed to drive. The standard's rule is *"do not write a second
//! instrument"*, so the first one moved here where both callers can reach it.
//!
//! What stays in each crate's `tests/support/` is the part that cannot move: the
//! `env!("CARGO_BIN_EXE_…")` lookup of a binary (resolvable only inside its own
//! package's test targets) and the `ci_skip_tracker` skip recording (a
//! dev-dependency).
//!
//! # How real UID separation is obtained without privilege
//!
//! ```text
//! unshare -U --map-root-user --map-users=auto --map-groups=auto
//! ```
//!
//! `--map-users=auto` (util-linux ≥ 2.38) reads the invoking user's `/etc/subuid`
//! range and installs it through the setuid `newuidmap` helper, so inside the
//! namespace uid 0 is the invoking user and uids 1..N are distinct, unprivileged,
//! **real** kernel identities. `ptrace_may_access` and the `/proc` permission
//! checks are then decided by the kernel exactly as they would be between two
//! service accounts. Nothing here is mocked: no `is_root()` early exit, no
//! injected UID, no `#[ignore]`.
//!
//! Note it is a **user** namespace and nothing else. The network namespace is
//! shared, so `127.0.0.1` inside is `127.0.0.1` outside — which is what lets M20's
//! fixture run its TLS stub provider in the *test* process and have the brokered
//! request reach it from inside.
//!
//! # The probe must not spawn a watchdog thread before `unshare`
//!
//! `unshare(CLONE_NEWUSER)` returns `EINVAL` in a multi-threaded process, and TPWI
//! M19 lost three test cycles to exactly that. The `unshare` here is performed by
//! the **`unshare(1)` binary**, before it `exec`s anything of ours, so no Rust
//! process in this harness ever calls it — and a role that runs *inside* the
//! namespace may use threads freely. Stated because the obvious "simplification"
//! is to call `libc::unshare` from Rust, and it does not work.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

/// The uid the probe runs its broker as, inside the namespace.
pub const BROKER_UID: u32 = 4001;
/// The uid the probe runs its agent as, inside the namespace.
pub const AGENT_UID: u32 = 4002;

/// The environment variable the `agent` role's **positive control** reads.
///
/// The agent reads its own `/proc/self/environ` and looks for a value *it placed*
/// rather than whatever the harness happened to export, so "the read worked" is a
/// statement about this probe and not about the ambient environment. Named here
/// rather than in the probe binary because TPWI M20's fixture also spawns that role
/// and has to set the same variable — and two literals is how two spawners end up
/// disagreeing about which marker the control looks for.
pub const AGENT_OWN_MARKER_ENV: &str = "AH_AGENT_OWN_MARKER";

/// The value [`AGENT_OWN_MARKER_ENV`] carries.
pub const AGENT_OWN_MARKER: &str = "AH-AGENT-OWN-MARKER";

/// Why a two-UID walk cannot run here.
#[derive(Debug)]
pub struct MissingCapability {
    /// The human-readable reason, which is also the skip reason and the panic
    /// text.
    pub reason: String,
}

/// Locate `unshare` and confirm the kernel and `/etc/subuid` actually grant a
/// multi-UID user namespace.
///
/// The decisive check is not a feature probe but **doing it**: run `unshare` with
/// the exact flags the walk uses and require it to succeed. A capability inferred
/// from a version string is a claim; a capability exercised is an observation.
pub fn uid_isolation_capability() -> Result<PathBuf, MissingCapability> {
    if !cfg!(target_os = "linux") {
        return Err(MissingCapability {
            reason: "the two-UID walk uses Linux user namespaces; macOS and Windows need their \
                     own profile (TPWI M19 owns the per-platform conformance artifacts)"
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
    let probe = Command::new(&unshare).args(UNSHARE_ARGS).arg("true").reliable_output();
    match probe {
        Ok(out) if out.status.success() => Ok(unshare),
        Ok(out) => Err(MissingCapability {
            reason: format!(
                "`unshare {}` exited {:?}: {}",
                UNSHARE_ARGS.join(" "),
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        }),
        Err(err) => Err(MissingCapability {
            reason: format!("could not run `unshare`: {err}"),
        }),
    }
}

/// The exact `unshare` arguments every caller uses, including the capability
/// probe.
///
/// One list, because a capability probe that exercises *different* flags from the
/// walk is a capability probe about a different capability.
pub const UNSHARE_ARGS: &[&str] = &[
    "-U",
    "--map-root-user",
    "--map-users=auto",
    "--map-groups=auto",
    "--",
];

/// A sentinel that exists nowhere until this run creates it.
///
/// # Why not a compiled-in constant
///
/// [`crate::DEFAULT_SENTINEL`] is a `&'static str`, so it is **inside every binary
/// that mentions it** — including the probe binary a fixture stages into its
/// scratch tree and the test binary itself. A filesystem sweep for it would then
/// report a hit on the probe's own `.rodata`, and the red-team assertion would fail
/// for a reason that has nothing to do with the credential; worse, a sweep written
/// to tolerate that hit would tolerate the real one too.
///
/// This is the census standard's scanner rule applied to the *input* rather than to
/// the detector: the instrument has to be able to tell a leak from its own
/// reflection. A run-time value cannot appear in any compiled artifact, so every
/// hit is a real one.
///
/// `tag` names the fixture, so two fixtures running concurrently cannot sweep for
/// each other's value — and it is only a *prefix*: the entropy is the nanosecond
/// clock plus the pid, neither of which is in any binary.
pub fn fresh_sentinel(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "AH-RUNTIME-SENTINEL-{tag}-{:032x}-{}",
        nanos,
        std::process::id()
    )
}

/// The parsed `KEY=VALUE` output of one probe run.
#[derive(Debug, Default)]
pub struct ProbeReport {
    /// Every observation, keyed by the probe's own key.
    pub observations: BTreeMap<String, String>,
    /// The sentinel this run used. **Generated at run time**, see
    /// [`fresh_sentinel`].
    pub sentinel: String,
    /// The probe's whole stdout, for the test log.
    pub stdout: String,
    /// The probe's stderr, for the test log.
    pub stderr: String,
    /// The wrapper's exit code.
    pub exit: i32,
}

impl ProbeReport {
    /// Parse one run's output.
    ///
    /// A line with no `=` is **ignored** rather than treated as a key with an empty
    /// value: the probe's stdout is its event stream by contract, and inventing an
    /// observation from a stray line would make [`Self::get`] return a value for a
    /// key nothing emitted.
    pub fn parse(output: &std::process::Output, sentinel: &str) -> Self {
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let mut observations = BTreeMap::new();
        for line in stdout.lines() {
            if let Some((key, value)) = line.split_once('=') {
                observations.insert(key.to_string(), value.to_string());
            }
        }
        Self {
            observations,
            sentinel: sentinel.to_string(),
            stdout,
            stderr,
            exit: output.status.code().unwrap_or(-1),
        }
    }

    /// One observation, or a panic naming the key — a missing observation is a
    /// broken probe, and reading it as `false` would turn a broken probe into a
    /// pass.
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

/// A base directory **every uid can traverse**.
///
/// # Why not `std::env::temp_dir()`
///
/// This is the constraint that decides whether a two-uid walk can run at all, and
/// it cost M18 a round to find. `Command::uid()` calls `setuid` in the child
/// *before* `exec`, so a spawned role must be able to traverse every component of
/// the binary's path **as its own uid**. `tempfile::tempdir()` honours `TMPDIR`, and
/// this repository's test harness points `TMPDIR` at a per-run directory under
/// `$HOME` — mode 0700 on any sensibly configured machine. The spawn then fails
/// with `EACCES` before anything is measured, and the failure looks like a
/// permission bug in the probe rather than what it is.
///
/// So the scratch tree goes under the **system** temporary directory explicitly,
/// whose mode is 1777.
pub fn traversable_temp_base() -> PathBuf {
    if std::path::Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// `which`, without a dependency.
pub fn which(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two uids are different and neither is root, which is what
    /// `CredentialIsolationProfile::establish` requires before it will yield a
    /// witness. Asserted here so the harness's own constants cannot drift into a
    /// pair the profile would refuse — a fixture that cannot establish would make
    /// every denial in the walk a denial against a launch that never happened.
    #[test]
    fn the_harness_uids_are_distinct_and_unprivileged() {
        assert_ne!(BROKER_UID, AGENT_UID);
        assert_ne!(BROKER_UID, 0);
        assert_ne!(AGENT_UID, 0);
        let profile = crate::isolation::CredentialIsolationProfile {
            broker_uid: crate::Uid(BROKER_UID),
            agent_uid: crate::Uid(AGENT_UID),
            storage_mode: ah_config_types::credential_storage::CredentialStorageMode::BrokerOnly,
            core_dumps_disabled: true,
            broker_dumpable: false,
            admin_socket_dir: None,
            admin_socket_readers: vec![crate::Uid(BROKER_UID)],
        };
        profile.establish().expect("the harness's own uid pair must establish");
    }

    /// A runtime sentinel is not a compiled-in one, and two of them differ.
    ///
    /// The first assertion is the load-bearing one: if the sentinel were static, a
    /// filesystem sweep would hit the test binary's own `.rodata` and a sweep
    /// written to tolerate that would tolerate a real leak.
    #[test]
    fn a_fresh_sentinel_is_not_in_this_binary() {
        let first = fresh_sentinel("m20");
        let second = fresh_sentinel("m20");
        assert_ne!(first, second, "two sentinels from one run must differ");
        assert!(first.contains("m20"), "{first}");
        assert!(
            first.len() >= 24,
            "a sentinel must be long enough that a windowed search cannot match it in random \
             bytes: {first}"
        );
        // The compiled-in default must NOT be a prefix of a fresh one: a sweep for
        // a fresh sentinel would otherwise match wherever the default appears.
        assert!(!first.starts_with(crate::DEFAULT_SENTINEL));
        assert!(!crate::contains_sentinel(
            first.as_bytes(),
            crate::DEFAULT_SENTINEL
        ));
    }

    /// The parser ignores a line with no `=`, and `get` panics for a key nothing
    /// emitted rather than returning an empty string.
    #[test]
    fn the_report_parser_models_an_event_stream() {
        use std::os::unix::process::ExitStatusExt;
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"a=1\nnot an observation\nb=denied:PermissionDenied\nc=\n".to_vec(),
            stderr: Vec::new(),
        };
        let report = ProbeReport::parse(&output, "sentinel");
        assert_eq!(report.get("a"), "1");
        assert_eq!(report.get("b"), "denied:PermissionDenied");
        // An empty VALUE is a real observation and is kept; a line with no `=` is
        // not an observation at all.
        assert_eq!(report.get("c"), "");
        assert!(!report.has("not an observation"));
        assert_eq!(report.observations.len(), 3);
        assert_eq!(report.exit, 0);

        let panicked = std::panic::catch_unwind(|| report.get("absent")).is_err();
        assert!(
            panicked,
            "reading an absent observation must panic, not return a default"
        );
    }

    /// The capability probe and the walk use the SAME `unshare` flags. A probe that
    /// exercised different flags would be a probe about a different capability.
    #[test]
    fn the_unshare_arguments_are_one_list() {
        assert_eq!(
            UNSHARE_ARGS,
            &[
                "-U",
                "--map-root-user",
                "--map-users=auto",
                "--map-groups=auto",
                "--",
            ]
        );
        // The `--` terminator must be last, or the command that follows is parsed
        // as `unshare`'s own options.
        assert_eq!(UNSHARE_ARGS.last(), Some(&"--"));
    }
}

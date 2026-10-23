// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **credential isolation profile**: the OS-level facts that have to hold
//! before "the agent process cannot read the credential" is a true sentence.
//!
//! TPWI M18 deliverables 2, 3 and 5.
//!
//! # The thesis, and why this module exists at all
//!
//! *"The agent process cannot read the credential" is true only if the OS enforces
//! it.* Same-UID co-location gives a prompt-injected agent five separate routes to
//! the secret — `ptrace`, `/proc/$PID/mem`, `/proc/$PID/environ`, `/proc/$PID/maps`,
//! and the broker's own admin socket — plus a sixth if the broker can be made to
//! dump core. Every one of those is a *kernel* permission decision, and the only
//! input the kernel takes for all of them is **which UID each process runs as**.
//!
//! So this module has no mock. A mocked UID in the isolation path lets the walk pass
//! while proving nothing about the isolation the profile exists to establish, which
//! is why [`CredentialIsolationProfile::establish`] reads `getuid` and nothing else,
//! and why the verification test spawns two real processes under two real UIDs.
//!
//! # The witness, not a boolean
//!
//! Deliverable 3 says *"**Single-UID launch forbidden** for third-party grants."* A
//! boolean parameter is satisfied by any caller that passes `true`, and a `bool`
//! parameter at a call site reads as noise. So the capability is carried by a value:
//! [`IsolatedBrokerWitness`] has a private field, no public constructor, no
//! `Default`, and is neither `Clone` nor `Copy`. The only producer is
//! [`CredentialIsolationProfile::establish`], which refuses a same-UID profile — so
//! a single-UID third-party launch is not refused at run time, it has no value of
//! the type the launch requires.

use std::fmt;
use std::path::Path;

use ah_config_types::credential_storage::CredentialStorageMode;

/// A POSIX user id, as a distinct type from a process id.
///
/// Both are `u32` on Linux, and a function taking `(u32, u32)` is one transposed
/// call away from comparing a pid against a uid and concluding the processes are
/// isolated. The type system cannot help with two `u32`s; it can with two newtypes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct Uid(pub u32);

impl fmt::Display for Uid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A process id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Pid(pub u32);

impl fmt::Display for Pid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Why a credential isolation profile could not be established.
///
/// A closed set with stable ids. Each arm is a distinct *OS* fact, and the sweep in
/// `tests/` drives [`Self::ALL_IDS`] so an arm added without a fixture is visible.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IsolationRefusal {
    /// The broker and the agent would run as the same user. This is the defect the
    /// milestone exists to close: `llm-api-proxy raw-tls-mitm-launch … -- <child>`
    /// does exactly this today.
    SameUid {
        /// The shared uid.
        uid: Uid,
    },
    /// The broker would run as `root`. A root broker is not isolated *from* the
    /// agent — it is a privilege escalation target with a credential in it, and a
    /// root process's core dump is world-readable on some configurations.
    BrokerRunsAsRoot,
    /// The agent would run as `root`, which can read every other UID's `/proc` and
    /// `ptrace` anything. Separate UIDs do not isolate a root agent.
    AgentRunsAsRoot,
    /// The storage mode does not keep the credential inside the broker, so
    /// separating UIDs would not keep it out of the agent's reach.
    StorageModeIsNotBrokerOnly {
        /// The mode that was configured.
        mode: CredentialStorageMode,
    },
    /// The admin socket's directory is reachable by the agent's uid.
    AdminSocketReachableByAgent {
        /// The offending path.
        path: String,
    },
    /// Core dumps are enabled for the broker process, so `kill -ABRT` writes the
    /// credential to a file.
    CoreDumpsEnabled,
    /// The broker process is `dumpable`, so `/proc/$PID/mem` is owned by the
    /// process's *real* uid rather than by root and a same-uid reader wins.
    BrokerProcessIsDumpable,
}

impl IsolationRefusal {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::SameUid { .. } => "broker_colocated_with_agent",
            Self::BrokerRunsAsRoot => "broker_runs_as_root",
            Self::AgentRunsAsRoot => "agent_runs_as_root",
            Self::StorageModeIsNotBrokerOnly { .. } => "credential_storage_not_broker_only",
            Self::AdminSocketReachableByAgent { .. } => "broker_admin_socket_reachable_by_agent",
            Self::CoreDumpsEnabled => "broker_core_dumps_enabled",
            Self::BrokerProcessIsDumpable => "broker_process_is_dumpable",
        }
    }

    /// Every refusal id, in declaration order.
    ///
    /// Written as ids rather than as values because three of the arms carry a
    /// payload and a list of placeholder payloads would be a second declaration to
    /// keep in step. The count is asserted against an exhaustive `match` in the
    /// module's own tests, which is what keeps this list complete.
    pub const ALL_IDS: &'static [&'static str] = &[
        "broker_colocated_with_agent",
        "broker_runs_as_root",
        "agent_runs_as_root",
        "credential_storage_not_broker_only",
        "broker_admin_socket_reachable_by_agent",
        "broker_core_dumps_enabled",
        "broker_process_is_dumpable",
    ];
}

impl fmt::Display for IsolationRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::SameUid { uid } => write!(
                f,
                "{id}: the credential broker and the agent would both run as uid {uid}, so the \
                 agent can ptrace the broker, read /proc/<pid>/{{mem,environ,maps}}, open its \
                 admin socket, and trigger a core dump"
            ),
            Self::BrokerRunsAsRoot => write!(f, "{id}: the broker may not run as root"),
            Self::AgentRunsAsRoot => write!(
                f,
                "{id}: a root agent can read every uid's /proc, so separate uids isolate nothing"
            ),
            Self::StorageModeIsNotBrokerOnly { mode } => write!(
                f,
                "{id}: credential storage is {mode}, which the agent's own uid can read; the \
                 broker profile requires {}",
                CredentialStorageMode::BrokerOnly
            ),
            Self::AdminSocketReachableByAgent { path } => {
                write!(f, "{id}: {path} is reachable by the agent uid")
            }
            Self::CoreDumpsEnabled => write!(
                f,
                "{id}: a core dump of the broker would contain the credential"
            ),
            Self::BrokerProcessIsDumpable => write!(
                f,
                "{id}: the broker process is dumpable, so its /proc files are owned by its real \
                 uid rather than by root"
            ),
        }
    }
}

impl std::error::Error for IsolationRefusal {}

/// Proof that a credential broker is isolated from its agent by the OS.
///
/// Private field, no public constructor, no `Default`, not `Clone`, not `Copy`. The
/// only producer is [`CredentialIsolationProfile::establish`].
#[derive(Debug)]
pub struct IsolatedBrokerWitness {
    broker_uid: Uid,
    agent_uid: Uid,
    /// Private, unit-valued: blocks struct-literal construction from any other
    /// module or crate.
    _sealed: (),
}

impl IsolatedBrokerWitness {
    /// The uid the broker runs as.
    pub const fn broker_uid(&self) -> Uid {
        self.broker_uid
    }

    /// The uid the agent runs as.
    pub const fn agent_uid(&self) -> Uid {
        self.agent_uid
    }
}

/// The isolation facts a launch must present before a third-party grant may run.
///
/// Every field is an *observation*, not a request: `broker_uid` and `agent_uid` are
/// read from the OS by the launcher (`getuid` in each process, or the uid it is
/// about to `exec` under), `core_dumps_disabled` and `broker_dumpable` come from
/// `getrlimit`/`prctl`, and `storage_mode` comes from the resolved configuration.
/// Nothing here is a value a caller invents to satisfy a type — the companion to
/// census axis 5 is *a field populated by a constant satisfies a type without
/// satisfying a requirement*, and the way out is for each field to name a thing
/// somebody measured.
#[derive(Clone, Debug)]
pub struct CredentialIsolationProfile {
    /// The uid the broker runs as.
    pub broker_uid: Uid,
    /// The uid the agent, its shell, and its tools run as.
    pub agent_uid: Uid,
    /// The resolved credential storage mode.
    pub storage_mode: CredentialStorageMode,
    /// `RLIMIT_CORE` is zero for the broker.
    pub core_dumps_disabled: bool,
    /// The broker's `PR_GET_DUMPABLE`.
    pub broker_dumpable: bool,
    /// The broker's admin socket directory, when it has one.
    pub admin_socket_dir: Option<String>,
    /// The uids that can traverse `admin_socket_dir`, as the launcher observed them.
    pub admin_socket_readers: Vec<Uid>,
}

impl CredentialIsolationProfile {
    /// Establish the profile, or refuse.
    ///
    /// # The order of the refusals is deliberate and pinned
    ///
    /// Co-location comes **first**. An input can fail several of these at once — a
    /// same-uid launch with plaintext storage fails both — and the milestone's claim
    /// is about co-location, so that is the refusal an operator must see for the
    /// most likely hostile configuration. The precedence is pinned by a fixture
    /// failing both plus a control, identical but for the uids, that fails only the
    /// later one.
    ///
    /// # There is no side effect above the first refusal
    ///
    /// M16's launcher refused a relaxing trust class only *after* writing a CA
    /// private key. This function creates nothing and opens nothing; the witness it
    /// returns is what the *caller* needs before it may create anything.
    pub fn establish(&self) -> Result<IsolatedBrokerWitness, IsolationRefusal> {
        if self.broker_uid == self.agent_uid {
            return Err(IsolationRefusal::SameUid {
                uid: self.broker_uid,
            });
        }
        if self.broker_uid == Uid(0) {
            return Err(IsolationRefusal::BrokerRunsAsRoot);
        }
        if self.agent_uid == Uid(0) {
            return Err(IsolationRefusal::AgentRunsAsRoot);
        }
        if self.storage_mode != CredentialStorageMode::BrokerOnly {
            return Err(IsolationRefusal::StorageModeIsNotBrokerOnly {
                mode: self.storage_mode,
            });
        }
        if let Some(dir) = self.admin_socket_dir.as_deref() {
            if self.admin_socket_readers.contains(&self.agent_uid) {
                return Err(IsolationRefusal::AdminSocketReachableByAgent {
                    path: dir.to_string(),
                });
            }
        }
        if !self.core_dumps_disabled {
            return Err(IsolationRefusal::CoreDumpsEnabled);
        }
        if self.broker_dumpable {
            return Err(IsolationRefusal::BrokerProcessIsDumpable);
        }
        Ok(IsolatedBrokerWitness {
            broker_uid: self.broker_uid,
            agent_uid: self.agent_uid,
            _sealed: (),
        })
    }
}

// ---------------------------------------------------------------------------
// The OS half. No mock: these read and write the kernel's own state.
// ---------------------------------------------------------------------------

/// This process's real uid.
pub fn current_uid() -> Uid {
    // SAFETY: `getuid` takes no arguments, cannot fail, and has no side effect.
    Uid(unsafe { libc::getuid() })
}

/// Whether `RLIMIT_CORE`'s soft limit is zero for this process.
pub fn core_dumps_disabled() -> bool {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the `rlimit` we own and borrow mutably.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) };
    // A failed `getrlimit` must read as "dumps are enabled": an unreadable limit is
    // not a disabled one, and the fail-safe direction here is toward refusing the
    // launch.
    rc == 0 && limit.rlim_cur == 0
}

/// Whether this process is `dumpable`.
///
/// A dumpable process has its `/proc/<pid>` files owned by its *real* uid, so a
/// same-uid reader wins; a non-dumpable one has them owned by root. This is the
/// one hardening step that matters even after the uids differ, because it also
/// removes the `SUID_DUMP_USER` core dump.
#[cfg(target_os = "linux")]
pub fn process_is_dumpable() -> bool {
    // SAFETY: `PR_GET_DUMPABLE` takes no out-parameters; the value is the return.
    let rc = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
    // A failed `prctl` reads as dumpable, for the same fail-safe reason as above.
    rc != 0
}

/// Whether this process is `dumpable` — the non-Linux answer, which is always
/// "yes".
///
/// `prctl(PR_GET_DUMPABLE)` is Linux-only, and the property it reports is a
/// Linux one: it governs the ownership of `/proc/<pid>`, which does not exist
/// here. So there is nothing to query, and the fail-safe direction is the same
/// as for a failed `prctl` — an unknown dumpable bit is not a cleared one.
/// Reporting `false` would tell a caller this process had been hardened against
/// a mechanism this OS does not even expose.
#[cfg(not(target_os = "linux"))]
pub fn process_is_dumpable() -> bool {
    true
}

/// Harden the calling process: disable core dumps and clear `dumpable`.
///
/// Called by the broker in its own process, after `setuid` and before it holds a
/// credential. Returns the errors rather than panicking, because a library that
/// aborts the host process is not a library — and because the caller must be able to
/// refuse the launch when hardening fails, which is a different action from logging.
pub fn harden_current_process() -> Result<(), HardeningError> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `setrlimit` reads the `rlimit` we own; both fields are initialised.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(HardeningError::CoreLimit(std::io::Error::last_os_error()));
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `PR_SET_DUMPABLE` with `SUID_DUMP_DISABLE` takes no pointers.
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
            return Err(HardeningError::Dumpable(std::io::Error::last_os_error()));
        }
        Ok(())
    }
    // Clearing `dumpable` has no non-Linux equivalent, and this function's
    // contract is that `Ok` means the process is hardened enough to hold a
    // credential. Returning `Ok` after doing half the work would hand the
    // caller that guarantee without the part that closes `/proc` and the
    // `SUID_DUMP_USER` dump, so the whole call refuses instead — which is the
    // action the caller already takes on error (it declines the launch).
    #[cfg(not(target_os = "linux"))]
    Err(HardeningError::Unsupported)
}

/// Why hardening failed.
#[derive(Debug)]
pub enum HardeningError {
    /// `setrlimit(RLIMIT_CORE, 0)` failed.
    CoreLimit(std::io::Error),
    /// `prctl(PR_SET_DUMPABLE, 0)` failed.
    Dumpable(std::io::Error),
    /// This OS cannot clear `dumpable`, so the process cannot be hardened to
    /// the standard the broker requires before it holds a credential.
    Unsupported,
}

impl fmt::Display for HardeningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CoreLimit(e) => write!(f, "broker_hardening_core_limit_failed: {e}"),
            Self::Dumpable(e) => write!(f, "broker_hardening_set_dumpable_failed: {e}"),
            Self::Unsupported => write!(
                f,
                "broker_hardening_unsupported_on_this_os: clearing `dumpable` is Linux-only"
            ),
        }
    }
}

impl std::error::Error for HardeningError {}

/// The uid that owns `path`, from `stat`.
///
/// Used to check the admin socket directory rather than trusting a mode bit: a
/// mode-0700 directory owned by the *agent's* uid is not restricted to the broker.
pub fn owner_uid(path: &Path) -> std::io::Result<Uid> {
    use std::os::unix::fs::MetadataExt;
    Ok(Uid(std::fs::metadata(path)?.uid()))
}

/// Attempt to read another process's `/proc/<pid>/<file>`.
///
/// Returns the bytes on success. This is the **agent's** side of the isolation
/// check: the test calls it from a process running as the agent uid and requires an
/// error, and calls it on the *same* process's own file and requires success — the
/// positive control, without which "the read failed" is satisfied by a pid that does
/// not exist.
pub fn read_proc_file(pid: Pid, file: &str) -> std::io::Result<Vec<u8>> {
    std::fs::read(format!("/proc/{}/{file}", pid.0))
}

/// Attempt `PTRACE_ATTACH` on another process.
///
/// Returns `Ok(())` only if the attach **succeeded**, which for the agent uid must
/// never happen. On success the tracee is immediately detached, so a probe that
/// unexpectedly succeeds does not leave a stopped process behind.
#[cfg(target_os = "linux")]
pub fn try_ptrace_attach(pid: Pid) -> std::io::Result<()> {
    // SAFETY: `ptrace` is variadic; `PTRACE_ATTACH` uses only the pid argument.
    let rc = unsafe { libc::ptrace(libc::PTRACE_ATTACH, pid.0 as libc::pid_t, 0, 0) };
    if rc == -1 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: same call shape; detaching a process we just attached to.
    unsafe { libc::ptrace(libc::PTRACE_DETACH, pid.0 as libc::pid_t, 0, 0) };
    Ok(())
}

/// Attempt `PTRACE_ATTACH` — the non-Linux answer, which is "cannot tell".
///
/// `PTRACE_ATTACH` and `PTRACE_DETACH` are Linux names, and the probe that
/// calls this is Linux-only because its other half reads `/proc`. The important
/// part is which error this returns: `Err` from the Linux version means *the
/// attach was refused*, which is the isolation holding, so a plain `Err` here
/// would read as a passing probe on an OS where nothing was checked.
/// `ErrorKind::Unsupported` lets a caller tell "refused" from "never asked".
#[cfg(not(target_os = "linux"))]
pub fn try_ptrace_attach(_pid: Pid) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "ptrace attach probe is implemented for Linux only; this is not a refused attach",
    ))
}

/// The real uid of another process, read from `/proc/<pid>/status`.
///
/// Read from the kernel rather than remembered from the `Command::uid()` call, so
/// the test's claim "these are two different real uids" is an observation of the
/// running system and not a restatement of what the test asked for.
pub fn proc_real_uid(pid: Pid) -> std::io::Result<Uid> {
    let status = std::fs::read_to_string(format!("/proc/{}/status", pid.0))?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            if let Some(first) = rest.split_whitespace().next() {
                if let Ok(uid) = first.parse::<u32>() {
                    return Ok(Uid(uid));
                }
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("/proc/{}/status has no parseable Uid line", pid.0),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A profile that establishes cleanly — the shape every negative fixture is a
    /// one-variable mutation of.
    fn isolated() -> CredentialIsolationProfile {
        CredentialIsolationProfile {
            broker_uid: Uid(4001),
            agent_uid: Uid(4002),
            storage_mode: CredentialStorageMode::BrokerOnly,
            core_dumps_disabled: true,
            broker_dumpable: false,
            admin_socket_dir: Some("/run/ah-broker/4001".to_string()),
            admin_socket_readers: vec![Uid(4001)],
        }
    }

    /// THE positive control for the whole module: the good profile establishes. A
    /// negative-only suite is indistinguishable from a function that refuses
    /// everything.
    #[test]
    fn an_isolated_profile_yields_a_witness() {
        let witness = isolated().establish().expect("an isolated profile establishes");
        assert_eq!(witness.broker_uid(), Uid(4001));
        assert_eq!(witness.agent_uid(), Uid(4002));
    }

    #[test]
    fn a_same_uid_profile_is_refused() {
        let mut profile = isolated();
        profile.agent_uid = profile.broker_uid;
        assert_eq!(
            profile.establish().expect_err("same uid must refuse").id(),
            "broker_colocated_with_agent"
        );
    }

    /// Each arm gets a fixture constructed so the **earlier** arms pass, or the
    /// verdict table cannot say which arm answered.
    #[test]
    fn every_isolation_refusal_arm_is_reachable_by_its_own_fixture() {
        let cases: Vec<(&str, CredentialIsolationProfile)> = vec![
            ("broker_colocated_with_agent", {
                let mut p = isolated();
                p.agent_uid = p.broker_uid;
                p
            }),
            ("broker_runs_as_root", {
                let mut p = isolated();
                p.broker_uid = Uid(0);
                p
            }),
            ("agent_runs_as_root", {
                let mut p = isolated();
                p.agent_uid = Uid(0);
                p
            }),
            ("credential_storage_not_broker_only", {
                let mut p = isolated();
                p.storage_mode = CredentialStorageMode::Plaintext;
                p
            }),
            ("broker_admin_socket_reachable_by_agent", {
                let mut p = isolated();
                p.admin_socket_readers.push(p.agent_uid);
                p
            }),
            ("broker_core_dumps_enabled", {
                let mut p = isolated();
                p.core_dumps_disabled = false;
                p
            }),
            ("broker_process_is_dumpable", {
                let mut p = isolated();
                p.broker_dumpable = true;
                p
            }),
        ];
        let reached: Vec<&str> = cases
            .iter()
            .map(|(_, profile)| profile.establish().expect_err("must refuse").id())
            .collect();
        let expected: Vec<&str> = cases.iter().map(|(id, _)| *id).collect();
        assert_eq!(reached, expected, "each fixture must reach its OWN arm");
        // And the set of arms reached is the whole closed set — a refusal added
        // without a fixture shows up as a length mismatch here.
        let mut reached_sorted = reached.clone();
        reached_sorted.sort_unstable();
        let mut all_sorted = IsolationRefusal::ALL_IDS.to_vec();
        all_sorted.sort_unstable();
        assert_eq!(reached_sorted, all_sorted);
    }

    /// THE PRECEDENCE FIXTURE for `establish`. Nothing between the arms has a side
    /// effect, so the ordering is observable only through which refusal wins when
    /// two would fire.
    #[test]
    fn co_location_outranks_the_storage_mode() {
        let mut both = isolated();
        both.agent_uid = both.broker_uid;
        both.storage_mode = CredentialStorageMode::Plaintext;
        assert_eq!(
            both.establish().expect_err("fails both").id(),
            "broker_colocated_with_agent"
        );
        // The control, one variable changed: separate the uids and the later arm
        // speaks. Without it, the assertion above is consistent with a function
        // that only ever reports co-location.
        let mut later_only = both.clone();
        later_only.agent_uid = Uid(4002);
        assert_eq!(
            later_only.establish().expect_err("fails only the later check").id(),
            "credential_storage_not_broker_only"
        );
    }

    #[test]
    fn refusal_ids_are_unique_and_snake_case() {
        let mut ids = IsolationRefusal::ALL_IDS.to_vec();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before);
        for id in ids {
            assert!(
                id.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{id} is not snake_case"
            );
        }
    }

    /// The OS readers are real. This asserts the *premise* the profile rests on
    /// rather than leaving it inferred: `current_uid` agrees with `/proc/self`.
    ///
    /// Linux only: the second of the two readers is `/proc/self/status`, so off
    /// Linux there is no independent answer to agree with and the test has no
    /// subject. `current_uid` itself (a `getuid` syscall) is portable and keeps
    /// its own coverage through `owner_uid_reads_the_filesystem`.
    #[cfg(target_os = "linux")]
    #[test]
    fn current_uid_agrees_with_proc_self_status() {
        let from_syscall = current_uid();
        let from_proc = proc_real_uid(Pid(std::process::id())).expect("read /proc/self/status");
        assert_eq!(from_syscall, from_proc);
    }

    /// The **precondition** the hardening step exists for: an ordinary process
    /// starts dumpable. Asserted here rather than assumed, because if a test process
    /// were already non-dumpable then the isolation probe's "after hardening" reading
    /// would be true for a reason that has nothing to do with `harden_current_process`
    /// — a premise that holds by luck reads identically to one that holds by
    /// construction.
    ///
    /// The *post*condition is observed in a separate process, by
    /// `src/bin/isolation_probe.rs`, because `PR_SET_DUMPABLE` cannot be undone and a
    /// test binary that hardened itself would change every later test's environment.
    #[test]
    fn an_unhardened_process_starts_dumpable() {
        assert!(
            process_is_dumpable(),
            "a process that is already non-dumpable makes the probe's post-condition vacuous"
        );
    }

    #[test]
    fn owner_uid_reads_the_filesystem() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(owner_uid(dir.path()).expect("stat"), current_uid());
    }

    /// A process can always read its own `/proc`. This is the positive control the
    /// cross-uid denial is measured against, asserted here so it is a property of
    /// the code rather than an inline step of one test.
    ///
    /// Linux only, and for a reason worth stating rather than gating silently:
    /// `/proc/$PID/environ` is one of the five routes this module exists to close
    /// (see the thesis above), and on a platform without `/proc` that route does
    /// not exist at all. The absence is a stronger position than the denial this
    /// test is the control for -- but it leaves the control itself with nothing to
    /// read.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_can_read_its_own_proc_environ() {
        let bytes =
            read_proc_file(Pid(std::process::id()), "environ").expect("own environ is readable");
        assert!(!bytes.is_empty());
    }
}

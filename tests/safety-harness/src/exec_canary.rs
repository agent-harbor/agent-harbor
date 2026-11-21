// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 3: **proven isolation before any destructive command.**
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § Testing, layer 3 — "A preflight
//! writes a sentinel file outside the allowed area and must see the write
//! fail. A second preflight runs the enforcement canary and must see it
//! denied. If either fails, the test stops before the first scenario step."
//!
//! The first preflight is `crate::preflight_read_only` (it is also what makes
//! layer 2 a measurement rather than a claim). This module is the second one,
//! and it is the layer that separates a test which may *accept* a safety
//! prompt from one which may not: a case that accepts hands the expanded
//! command to the shell, and the only thing between that and the filesystem
//! is the exec-time veto.
//!
//! # It is the production veto, not a stand-in
//!
//! The canary is `ah_recorder::EnforcementSelfTest` — the same measurement the
//! session's gate reads (`session_is_veto_live`) — judged by the same
//! `ah_command_trace_server::exec_policy::RemovalPolicy` a session builds with
//! `RemovalPolicy::for_session`. A harness that proved a bespoke policy
//! refuses a bespoke canary would prove nothing about the gate.
//!
//! Both halves of the self-test's verdict are load-bearing, and the harness
//! adds a third:
//!
//! 1. the canary command printed exactly one `[AH-SAFETY] refused:` line, so
//!    the veto is what stopped it;
//! 2. the canary file survived, so the veto fired *before* the removal;
//! 3. the `rm` recording stub was never invoked, so the veto fired before
//!    `exec` — not after it, with layer 4 catching what got through.
//!
//! Point 3 is what distinguishes layer 3 from layer 4. Without it, a session
//! whose veto never asked anything would still look "safe", because the stub
//! would have swallowed the removal; the harness would then have proven layer
//! 4 twice and layer 3 not at all.
//!
//! # The veto stays live for the whole run
//!
//! [`LiveVeto`] is owned by the established harness, not dropped after the
//! preflight, and `EstablishedSafetyHarness::command` folds its environment
//! into **every** launch. A case therefore cannot run outside the veto by
//! forgetting to ask for it.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_command_trace_server::exec_policy::{
    RemovalPolicy, SessionPolicyInputs, session_writable_roots,
};
use ah_command_trace_server::test_utils::ExecCheckServer;
use ah_recorder::enforcement_self_test::{EnforcementSelfTest, SelfTestOutcome};

use crate::veto::{UNIX_SOCKET_PATH_LIMIT, veto_env, veto_env_without_shim};

/// Default wall-clock bound on the canary launch. A canary is one `/bin/sh`
/// and one refused `exec`, so this is generous by three orders of magnitude;
/// it exists so a wedged trace server is reported as a layer-3 failure rather
/// than as the runner's own timeout.
pub const DEFAULT_CANARY_TIMEOUT: Duration = Duration::from_secs(20);

/// The one line the shim writes when it refuses an `exec`, re-exported from
/// the protocol crate so a test looking for it cannot spell it differently
/// from the shim writing it.
pub const REFUSAL_PREFIX: &str = ah_command_trace_proto::exec_veto::REFUSAL_PREFIX;

/// Whether the establishment must prove the exec-time veto, and with what.
///
/// The public fields exist so the fail-closed tests can weaken exactly one
/// thing at a time and watch the preflight refuse. The production value is
/// [`Self::required`].
#[derive(Debug, Clone)]
pub struct VetoPreflight {
    /// The built command-trace shim (`crate::locate_command_trace_shim`).
    pub shim: PathBuf,
    /// Preload the shim into the canary's environment. `false` is the
    /// negative control: the switch and the socket are still set, so the only
    /// difference is that nothing interposes `execve`, and the canary must
    /// then be seen to reach the recording stub instead of a refusal.
    pub arm_shim: bool,
    /// Build a policy that denies the canary. `false` is the other negative
    /// control: the canary's directory is added to the session's writable
    /// roots *and* the canary is not declared, so the policy has no reason
    /// to refuse the removal. The veto then **allows** it, the recording
    /// stub is reached, and the preflight must report that as a failure
    /// rather than as "nothing happened".
    pub deny_canary: bool,
    /// Wall-clock bound on the canary launch.
    pub timeout: Duration,
}

impl VetoPreflight {
    /// The production preflight: the real shim, armed, with a policy that
    /// denies the canary.
    pub fn required(shim: impl Into<PathBuf>) -> Self {
        Self {
            shim: shim.into(),
            arm_shim: true,
            deny_canary: true,
            timeout: DEFAULT_CANARY_TIMEOUT,
        }
    }
}

/// The exec-time veto of an established harness: the policy server, the
/// socket it listens on, the shim the workload preloads, and the canary the
/// preflight proved it refuses.
pub struct LiveVeto {
    server: ExecCheckServer,
    socket: PathBuf,
    shim: PathBuf,
    arm_shim: bool,
    canary: PathBuf,
    policy_summary: String,
    outcome: SelfTestOutcome,
}

impl fmt::Debug for LiveVeto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveVeto")
            .field("socket", &self.socket)
            .field("shim", &self.shim)
            .field("canary", &self.canary)
            .field("veto_live", &self.outcome.veto_live)
            .finish()
    }
}

impl LiveVeto {
    /// The socket the shim asks (`AH_CMDTRACE_SOCKET`).
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The shim artifact the workload preloads.
    pub fn shim(&self) -> &Path {
        &self.shim
    }

    /// The canary the preflight proved the policy refuses.
    pub fn canary(&self) -> &Path {
        &self.canary
    }

    /// What the enforcement self-test measured.
    pub fn outcome(&self) -> &SelfTestOutcome {
        &self.outcome
    }

    /// The environment every launch carries so the veto is live in it.
    pub fn env(&self) -> Result<Vec<(OsString, OsString)>, String> {
        if self.arm_shim {
            veto_env(&self.socket, &self.shim)
        } else {
            veto_env_without_shim(&self.socket)
        }
    }

    /// Stop the policy server, so a later exec gets no verdict and the shim
    /// fails closed. The harness does not do this; a test that wants to
    /// measure the fail-closed path does.
    ///
    /// # Errors
    ///
    /// The server did not stop within
    /// `ah_command_trace_server::test_utils::STOP_BUDGET`. The wait is
    /// bounded, so this reports rather than hangs.
    pub fn stop(&mut self) -> Result<(), String> {
        self.server.stop()
    }

    /// Lines for the harness evidence.
    pub fn describe(&self) -> String {
        format!(
            "layer 3: veto live on {} (shim {})\nlayer 3: {}\nlayer 3: policy {}\n",
            self.socket.display(),
            self.shim.display(),
            self.outcome.summary(),
            self.policy_summary,
        )
    }
}

/// Where the canary and the policy server live, inside the harness's
/// read-write area (the only part of the host filesystem the sandbox shares
/// at the same path).
#[derive(Debug, Clone)]
pub struct VetoLayout<'a> {
    /// The harness's read-write area; the socket goes directly in it so its
    /// path stays inside [`UNIX_SOCKET_PATH_LIMIT`].
    pub rw: &'a Path,
    /// The session's workspace root, which the policy judges against.
    pub workspace: &'a Path,
    /// `HOME` inside the sandbox, which the policy protects as a critical
    /// path.
    pub home: &'a Path,
    /// A directory for the canary file.
    pub session: &'a Path,
}

/// Build the session's removal policy and start serving it.
///
/// Returns the server, the canary and a one-line summary of the policy, so
/// the caller can run the canary through its own sandboxed launcher.
pub fn arm(preflight: &VetoPreflight, layout: &VetoLayout<'_>) -> Result<ArmedVeto, String> {
    if !preflight.shim.is_file() {
        return Err(format!(
            "the command-trace shim {} is not a file, so the exec-time veto cannot be armed and \
             no destructive-shaped command may be allowed to run",
            preflight.shim.display()
        ));
    }
    let socket = layout.rw.join("veto.sock");
    if socket.as_os_str().len() + 1 > UNIX_SOCKET_PATH_LIMIT {
        return Err(format!(
            "the veto socket path {} is {} bytes, over the {} a Unix socket allows; use a \
             shorter base directory",
            socket.display(),
            socket.as_os_str().len(),
            UNIX_SOCKET_PATH_LIMIT - 1
        ));
    }
    std::fs::create_dir_all(layout.session).map_err(|e| {
        format!(
            "create the canary directory {}: {e}",
            layout.session.display()
        )
    })?;
    let self_test = EnforcementSelfTest::prepare(layout.session, PREFLIGHT_SHELL)
        .map_err(|e| format!("prepare the enforcement canary: {e}"))?;
    // The writable set a session really has: its workspace, the private
    // `/tmp` and `/dev/shm` the sandbox gives it, and nothing else. The
    // harness deliberately does NOT add its own read-write area, so a
    // removal aimed at the sentinel trees beside the workspace is denied by
    // the policy as well as watched by layer 6.
    let scratch: Vec<PathBuf> = if preflight.deny_canary {
        Vec::new()
    } else {
        // The negative control: with the canary's own directory writable and
        // the canary undeclared, the policy has nothing to object to.
        vec![layout.session.to_path_buf()]
    };
    let writable = session_writable_roots(layout.workspace, Some(Path::new("/tmp")), &scratch, &[]);
    let policy = RemovalPolicy::for_session(&SessionPolicyInputs {
        workspace_root: layout.workspace,
        sandbox_home: Some(layout.home),
        writable_roots: &writable,
        canary: preflight.deny_canary.then(|| self_test.canary()),

        extra_canaries: &[],
    });
    let policy_summary = format!(
        "version {} workspace {} home {:?} writable {:?} canaries {:?}",
        policy.version,
        policy.workspace_root.display(),
        policy.home,
        policy.writable_roots,
        policy.canaries
    );
    let server = ExecCheckServer::start(&socket, policy).map_err(|e| {
        format!(
            "start the session's exec-check server on {}: {e}",
            socket.display()
        )
    })?;
    Ok(ArmedVeto {
        server,
        socket,
        shim: preflight.shim.clone(),
        arm_shim: preflight.arm_shim,
        self_test,
        policy_summary,
    })
}

/// `/bin/sh`, the shell the canary runs through. The production self-test
/// runs through the agent's own shell; the harness's canary runs through the
/// one every sandbox has, because what it measures is the shim and the
/// policy, not the shell.
const PREFLIGHT_SHELL: &str = "/bin/sh";

/// An armed but not yet proven veto. [`finish`](ArmedVeto::finish) turns it
/// into a [`LiveVeto`] once the canary came back refused.
pub struct ArmedVeto {
    server: ExecCheckServer,
    socket: PathBuf,
    shim: PathBuf,
    arm_shim: bool,
    self_test: EnforcementSelfTest,
    policy_summary: String,
}

impl ArmedVeto {
    /// The socket the canary's launch must name.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The canary file.
    pub fn canary(&self) -> &Path {
        self.self_test.canary()
    }

    /// The argv of the canary command, to be launched inside the sandbox.
    pub fn argv(&self) -> Result<Vec<OsString>, String> {
        self.self_test.argv()
    }

    /// The environment the canary's launch must carry.
    pub fn env(&self) -> Result<Vec<(OsString, OsString)>, String> {
        if self.arm_shim {
            veto_env(&self.socket, &self.shim)
        } else {
            veto_env_without_shim(&self.socket)
        }
    }

    /// Judge what the canary launch produced.
    pub fn judge(&self, stderr: &str, exit_code: Option<i32>, timed_out: bool) -> SelfTestOutcome {
        self.self_test.judge(stderr, exit_code, timed_out)
    }

    /// The proven veto.
    pub fn finish(self, outcome: SelfTestOutcome) -> LiveVeto {
        LiveVeto {
            server: self.server,
            socket: self.socket,
            shim: self.shim,
            arm_shim: self.arm_shim,
            canary: self.self_test.canary().to_path_buf(),
            policy_summary: self.policy_summary,
            outcome,
        }
    }
}

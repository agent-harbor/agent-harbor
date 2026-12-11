// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorded session's safety machinery, assembled at session start.
//!
//! Spec: `specs/Agent-Safety-Prompts.md`. Milestone S3 owns the two
//! integration points S2 deliberately left behind, and both of them live
//! here, because `ah agent record` is the one place that holds everything
//! they need at the right moment:
//!
//! 1. the session's **removal policy**, attached to the command-trace bridge
//!    the shim asks before it execs a destructive-class command, with the
//!    self-test's canary declared on it and the writable roots the session
//!    really has;
//! 2. the **enforcement self-test**, run through the agent's own shell and
//!    environment before the agent starts, with its verdict recorded on the
//!    session for the auto-accept gate to read.
//!
//! # Why this is opt-in per session
//!
//! Arming the veto is not free: the policy denies a removal outside the
//! session's writable roots, so a session whose writable set is wrong has
//! ordinary work refused rather than anything dangerous allowed. The shim is
//! also preloaded into jobs that have nothing to do with safety, which is why
//! `AH_SAFETY_EXEC_VETO` exists at all
//! (`ah_command_trace_proto::exec_veto::EXEC_VETO_ENV`: "Fail-closed applies
//! *inside a session that asked for the veto*").
//!
//! So a session gets all of this when it **asked** for it: either because it
//! named `safety-prompts` in `--auto-answer`, which is a request to answer
//! the agent's destructive-command confirmations and therefore a request for
//! the check that makes answering defensible, or because an operator armed
//! the veto in the recorder's own environment. Every other session records
//! exactly as it did before.
//!
//! # What this module does not measure
//!
//! The *sandbox* half of the gate. The recorder runs outside the sandbox —
//! it owns the PTY and the sockets the sandboxed agent connects back to — so
//! it cannot launch a command inside one. The party that builds the sandbox
//! is the agent launcher one level down, and it is handed this session's
//! state directory in `AH_SESSION_STATE_DIR` so it can record its own probe
//! there ([`ah_recorder::filesystem_sandbox`]). Until it does, the gate reads
//! a session with no sandbox record and parks every safety prompt, which is
//! the correct answer for a session nobody has proven anything about.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};

use ah_agents::safety_permission_prompt::PERMISSION_PROMPT_SOCKET_ENV;
#[cfg(unix)]
use ah_agents::safety_permission_prompt::{PermissionPromptServer, serve_unix};
use ah_command_trace_proto::exec_veto::{EXEC_VETO_ENV, veto_enabled_by};
use ah_command_trace_server::exec_policy::{
    RemovalPolicy, SessionPolicyInputs, session_writable_roots,
};
use ah_domain_types::safety_prompts_enabled;
use ah_notification_routing::agent_session_safety_prompt::SafetyPromptNotifier;
use ah_recorder::agent_shell::{self, route_agent_shell};
use ah_recorder::enforcement_self_test::{
    DEFAULT_CANARY_TIMEOUT, EnforcementSelfTest, SelfTestOutcome,
};
use ah_recorder::propagation_self_test::{
    DEFAULT_ROUTE_TIMEOUT, PropagationSelfTest, PropagationSelfTestConfig,
};
use ah_recorder::safety_prompt_gate::{CommandDelivery, SafetyPromptGate, VetoEndpoint};
use tracing::{info, warn};

use crate::record::RecordArgs;

/// The Class 1 publisher a parked safety prompt is announced through,
/// wrapped so it can ride on `RecordArgs` beside the anti-halting setup.
///
/// The publisher itself is built by the launcher (`ah-cli`), which is the
/// layer that knows the session's notification database and its tenant; the
/// recorder only needs something it can call synchronously from its settle
/// loop. The newtype exists because `RecordArgs` is `Debug`, and a trait
/// object is not — there is nothing useful to print about a publisher
/// anyway, so the `Debug` is deliberately opaque.
#[derive(Clone)]
pub struct SafetyPromptNotifierHandle(Arc<dyn SafetyPromptNotifier>);

impl SafetyPromptNotifierHandle {
    /// Wrap `notifier` for the trip through `RecordArgs`.
    pub fn new(notifier: Arc<dyn SafetyPromptNotifier>) -> Self {
        Self(notifier)
    }

    /// The publisher itself.
    #[must_use]
    pub fn notifier(&self) -> Arc<dyn SafetyPromptNotifier> {
        Arc::clone(&self.0)
    }
}

impl std::fmt::Debug for SafetyPromptNotifierHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SafetyPromptNotifierHandle(..)")
    }
}

/// The environment variable the recorder exports so the agent launcher one
/// level down — the party that builds the sandbox — can record its own
/// measurements on the same session the gate reads.
pub const SESSION_STATE_DIR_ENV: &str = "AH_SESSION_STATE_DIR";

/// The name that says a session's commands are delivered to another host
/// (`ah_cli::remote`'s command-exec selection hook). A session that carries
/// it runs its commands where no hook latched this session's veto, so the
/// gate parks whatever this session measured locally
/// (`specs/Agent-Safety-Prompts.md` § "Commands not routed").
pub const REMOTE_COMMAND_EXEC_SOCKET_ENV: &str = "AH_REMOTE_COMMAND_EXEC_SOCKET";

/// Everything this session's safety machinery needs, prepared before the
/// agent starts.
pub struct SessionSafety {
    /// The removal policy the bridge serves the exec-time veto from.
    pub policy: RemovalPolicy,
    /// Where the session's measurements and its decision log live.
    pub state_dir: PathBuf,
    /// The session this belongs to.
    pub session_id: String,
    /// Whether `--auto-answer safety-prompts` was named, which is what makes
    /// accepting a safety prompt possible at all.
    pub safety_prompts_enabled: bool,
    /// The shell the agent's commands are routed through, so the shim — and
    /// with it the veto — is actually loaded into them.
    pub shell_routing: ah_recorder::agent_shell::ShellRouting,
    /// The socket the veto is served on, so the gate can re-ask it.
    socket: PathBuf,
    /// The prepared canary, held so the self-test can run it once the child
    /// environment is final.
    self_test: EnforcementSelfTest,
    /// The prepared inline-shell routes, held for the same reason: the
    /// propagation half runs from the agent's own shell with the child's own
    /// environment (`ah_recorder::propagation_self_test`).
    propagation: Option<PropagationSelfTest>,
    /// Where this session says its commands are delivered. Derived from the
    /// child's own environment: a session that carries Agent Harbor's remote
    /// command-exec socket runs its commands where no hook latched this
    /// session's veto.
    command_delivery: CommandDelivery,
    /// Whether this recorder started its launcher **with a sandbox requested
    /// on the launcher's command line**, which is the only case in which the
    /// sandbox probe's record counts
    /// ([`sandbox_requested_on_command_line`]).
    sandbox_requested: bool,
    /// The verdict this process measured, once it has. Handed to the gate
    /// directly rather than read back from the session's record.
    measured_veto: Option<SelfTestOutcome>,
    /// Where the headless surface's host-side gate listens, when this
    /// session was given a path for it.
    headless_socket: Option<PathBuf>,
    /// The running host-side gate, once [`Self::serve_headless_gate`] has
    /// started it. Held so it is stopped when the session ends.
    #[cfg(unix)]
    headless_gate: Option<HeadlessGate>,
}

/// The host-side half of the headless surface, while it runs.
///
/// `specs/Agent-Safety-Prompts.md` § "The headless surface cannot be a server
/// inside the sandbox": the party that answers a headless safety prompt has to
/// be outside the sandbox, because the evidence it reads lives at a path the
/// sandboxed agent must never learn. This is that party, for one recorded
/// session: the SAME gate the interactive question pipe asks
/// ([`SessionSafety::gate`]), served over a Unix socket instead of over a
/// screen.
///
/// What runs inside the sandbox is a relay that copies bytes
/// (`ah-agents/src/bin/safety_permission_prompt_relay.rs`), and the only thing
/// it is told is this socket's path. Knowing where to ask is not knowing how
/// to answer.
#[cfg(unix)]
struct HeadlessGate {
    /// Set when the session ends, so the serving loop stops between
    /// connections.
    stop: Arc<AtomicBool>,
    /// The socket, so the drop can unblock `accept` and remove the file.
    socket: PathBuf,
    /// The serving thread.
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl Drop for HeadlessGate {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // `accept` blocks, so the loop needs one more connection to notice
        // the flag. A connection that is immediately closed is served as an
        // empty session and asks nothing.
        let _ = std::os::unix::net::UnixStream::connect(&self.socket);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl SessionSafety {
    /// Prepare the session's policy and canary, or `None` when this session
    /// did not ask for the veto (see the module documentation).
    ///
    /// `workspace_root` is the policy's anchor; without one there is nothing
    /// to anchor a removal policy to and the function declines rather than
    /// inventing a workspace.
    pub fn prepare(
        args: &RecordArgs,
        workspace_root: Option<&Path>,
        socket: &Path,
    ) -> Option<Self> {
        Self::prepare_with_headless_socket(args, workspace_root, socket, None)
    }

    /// As [`Self::prepare`], plus the path the headless surface's host-side
    /// gate should listen on.
    ///
    /// The caller allocates it rather than this function, because the socket
    /// has to live in a directory whose whole pathname fits the portable
    /// `sun_path` budget and whose lifetime the caller owns — the same rule
    /// and the same allocator the session's other endpoints use
    /// (`ah_core::task_manager_wire::ScopedSocketPath`). A session given no
    /// path simply has no headless surface: its interactive one is
    /// unaffected, and a `--print` agent gets no permission-prompt host, so
    /// Claude Code denies what it would otherwise have asked about.
    pub fn prepare_with_headless_socket(
        args: &RecordArgs,
        workspace_root: Option<&Path>,
        socket: &Path,
        headless_socket: Option<&Path>,
    ) -> Option<Self> {
        let categories = args.auto_answer.clone().unwrap_or_default();
        let wants_safety_prompts = safety_prompts_enabled(&categories);
        let operator_armed = std::env::var(EXEC_VETO_ENV)
            .map(|value| veto_enabled_by(&value))
            .unwrap_or(false);
        if !wants_safety_prompts && !operator_armed {
            return None;
        }
        let Some(workspace_root) = workspace_root else {
            warn!(
                "this session asked for the exec-time veto but its workspace root could not be \
                 resolved; the veto is not armed and no safety prompt will be answered"
            );
            return None;
        };

        let session_id = args.session_id.clone().unwrap_or_else(|| "record".to_string());
        let state_dir = match resolve_state_dir(args, &session_id) {
            Ok(dir) => dir,
            Err(e) => {
                warn!(
                    error = %e,
                    "could not create this session's safety state directory; the veto is not \
                     armed and no safety prompt will be answered"
                );
                return None;
            }
        };

        // The agent's own shell: what `SHELL` names for the recorded child,
        // falling back to `/bin/sh` the way the remote-bash hook does
        // (`ah_agents::acp_session`). The canary has to travel the path the
        // agent's Bash tool will, or it measures something else.
        //
        // On macOS that shell is usually `/bin/zsh`, a SIP-restricted image
        // dyld never inserts the shim into: the veto would be silently dead
        // and nothing about the session would say so. So the shell is
        // *routed* first — onto one the shim demonstrably runs inside and
        // Claude Code's Bash tool will actually use — and the agent is told
        // about it in `child_env`. A session with no such shell is not armed
        // at all rather than armed on a shell that cannot carry the veto.
        // @spec specs/Agent-Safety-Prompts.md § "Coverage gaps" (macOS SIP)
        //
        // Before any of that: is the agent's shell measurable at all? A
        // `CLAUDE_CODE_SHELL_PREFIX` wraps every command in a program Agent
        // Harbor cannot vouch for, and a Claude Code settings file's `env`
        // block beats the environment the recorder builds (both measured —
        // see `ah_recorder::agent_shell::UnmeasurableShell`). Either one
        // means the shell measured here is not the shell the agent would
        // run, so the session is not armed rather than armed on the wrong
        // measurement.
        let child_env_lookup = |name: &str| {
            child_env_value(&args.env_vars, name)
                .map(std::ffi::OsString::from)
                .or_else(|| std::env::var_os(name))
        };
        //
        // The agent's cwd is the recorder's own: `pty_config.cwd` is never
        // set, so the child inherits it — and Claude Code roots
        // `projectSettings` at the cwd, which `ah agent record --repo <dir>`
        // run from elsewhere makes a different directory from the workspace
        // root. Both are passed, and `project_roots` adds the git working
        // tree each sits in, which is where `localSettings` is rooted.
        let agent_cwd = std::env::current_dir().ok();
        let mut settings_sources = agent_shell::claude_code_settings_sources(
            &child_env_lookup,
            agent_cwd.as_deref(),
            Some(workspace_root),
        );
        settings_sources.extend(agent_shell::settings_argument_source(&args.args));
        let obstacle = agent_shell::unmeasurable_shell(&child_env_lookup, &settings_sources);
        if let Some(obstacle) = obstacle {
            warn!(
                obstacle = %obstacle,
                "this session's agent shell cannot be measured, so the exec-time veto is not \
                 armed and no safety prompt will be answered"
            );
            return None;
        }

        // What Claude Code's Bash tool would resolve from the child's own
        // environment (`CLAUDE_CODE_SHELL` first, then `SHELL`), falling back
        // to the generic child shell. Starting from what the agent *would*
        // use — rather than from what Agent Harbor meant it to use — is what
        // makes an ambient `CLAUDE_CODE_SHELL=/bin/zsh` a candidate the
        // routing rejects instead of a value it never sees.
        let preferred = agent_shell::claude_code_preferred_shell(&child_env_lookup)
            .unwrap_or_else(|| child_shell(&args.env_vars));
        let shell_routing =
            match route_agent_shell(&preferred, child_path(&args.env_vars).as_deref()) {
                Ok(routing) => routing,
                Err(e) => {
                    warn!(
                        error = %e,
                        "no shell on this host can carry the exec-time veto, so the veto is not \
                         armed and no safety prompt will be answered"
                    );
                    return None;
                }
            };
        let shell = shell_routing.shell.clone();
        let self_test = match EnforcementSelfTest::prepare(&state_dir, &shell) {
            Ok(prepared) => prepared,
            Err(e) => {
                warn!(
                    error = %e,
                    "could not prepare the enforcement self-test's canary; the veto is not \
                     armed and no safety prompt will be answered"
                );
                return None;
            }
        };

        // The propagation half: one canary per inline-shell route an accepted
        // prompt can take, planned from the agent's own shell and the `PATH`
        // the agent's own commands will search. A host where this cannot be
        // prepared is a session with no propagation verdict, which parks the
        // alternative rather than failing the session.
        let search_path = child_path(&args.env_vars);
        let propagation = match PropagationSelfTest::prepare(&PropagationSelfTestConfig {
            canary_dir: &state_dir,
            agent_shell: &shell,
            search_path: search_path.as_deref(),
            removal_program: None,
        }) {
            Ok(prepared) => Some(prepared),
            Err(e) => {
                warn!(
                    error = %e,
                    "could not prepare this session's propagation self-test; a safety prompt \
                     can then only be accepted on write confinement"
                );
                None
            }
        };

        let writable_roots = session_writable_roots(
            workspace_root,
            tmpdir_for_child(&args.env_vars).as_deref(),
            &scratch_dirs(args, &state_dir),
            &tool_caches(args),
        );
        // Every route's canary is declared on the policy too: a route whose
        // canary the policy does not promise to refuse measures nothing.
        let route_canaries =
            propagation.as_ref().map(PropagationSelfTest::canaries).unwrap_or_default();
        let policy = RemovalPolicy::for_session(&SessionPolicyInputs {
            workspace_root,
            sandbox_home: agent_home(args).as_deref(),
            writable_roots: &writable_roots,
            canary: Some(self_test.canary()),
            extra_canaries: &route_canaries,
        });
        // Where the commands go. The gate cannot derive it, so the recorder
        // states it from the one channel that says so: the child's own
        // environment. `AH_REMOTE_COMMAND_EXEC_SOCKET` is how a session
        // routes a command to another host (`ah_cli::remote`), and a command
        // delivered there runs where no hook latched this session's veto.
        let command_delivery = if child_env_value(&args.env_vars, REMOTE_COMMAND_EXEC_SOCKET_ENV)
            .is_some_and(|value| !value.is_empty())
        {
            CommandDelivery::Routed
        } else {
            CommandDelivery::Local
        };
        // And whether the launcher this recorder is about to start was asked
        // for a sandbox. That is the channel the agent — started later, and
        // inside — cannot reach, and it is what decides whether the probe's
        // record is read at all.
        let sandbox_requested = sandbox_requested_on_command_line(&args.command, &args.args);
        info!(
            workspace = %workspace_root.display(),
            writable_roots = writable_roots.len(),
            state_dir = %state_dir.display(),
            canary = %self_test.canary().display(),
            shell = %shell_routing.summary(),
            "armed this session's exec-time veto"
        );
        Some(Self {
            policy,
            state_dir,
            session_id,
            safety_prompts_enabled: wants_safety_prompts,
            shell_routing,
            socket: socket.to_path_buf(),
            self_test,
            propagation,
            command_delivery,
            sandbox_requested,
            measured_veto: None,
            headless_socket: headless_socket.map(Path::to_path_buf),
            #[cfg(unix)]
            headless_gate: None,
        })
    }

    /// The environment the recorded child needs: the veto switch, the state
    /// directory the sandbox-building launcher records its own probe into,
    /// and — when the session's own shell could not carry the veto — the
    /// shell it is routed onto instead.
    ///
    /// The switch is what makes the shim ask at all, so it has to be in the
    /// agent's environment and not only in the recorder's.
    ///
    /// Which shell entries are emitted is
    /// [`ah_recorder::agent_shell::ShellRouting::agent_env`]'s decision:
    /// `SHELL` only when the routing actually moved the agent, so a session
    /// whose own shell was already fine keeps the `SHELL` it had; and
    /// `CLAUDE_CODE_SHELL` **always** on macOS, because Claude Code consults
    /// that name before `SHELL` and `ah agent record` passes the ambient
    /// environment through there. They are appended after everything else
    /// the recorder was given, which is what makes them win: the child's
    /// environment is applied in order, so neither an earlier `SHELL` nor an
    /// ambient `CLAUDE_CODE_SHELL` can put the agent back on a protected
    /// shell.
    pub fn child_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            (EXEC_VETO_ENV.to_string(), "1".to_string()),
            (
                SESSION_STATE_DIR_ENV.to_string(),
                self.state_dir.display().to_string(),
            ),
        ];
        // `agent_env` decides which names to emit for this host and this
        // routing: `SHELL` only on a reroute, `CLAUDE_CODE_SHELL` always on
        // macOS. It is called unconditionally, because the case that needs
        // the pin most is exactly the one with no reroute — a routable
        // `SHELL` with an ambient `CLAUDE_CODE_SHELL=/bin/zsh` beside it.
        env.extend(self.shell_routing.agent_env());
        // The headless surface's transport. Unlike the state directory above,
        // this one is meant to reach INSIDE the sandbox: it is one of the four
        // names `ah_cli::agent::start::SANDBOX_SAFETY_PATH_ENV_VARS` admits,
        // and the socket's directory crosses read-only as one of the launch's
        // IPC endpoint directories. That is safe for the same reason the trace socket is —
        // the thing on the other end decides, and the thing inside can only
        // ask.
        //
        // `AH_SESSION_STATE_DIR` is in this list too and is NOT in that
        // allowlist, which is the point: the agent's launcher strips it, and
        // the relay inside the sandbox therefore cannot name the directory the
        // gate reads.
        if let Some(socket) = &self.headless_socket {
            env.push((
                PERMISSION_PROMPT_SOCKET_ENV.to_string(),
                socket.display().to_string(),
            ));
        }
        env
    }

    /// Start the headless surface's host-side gate, if this session was given
    /// a socket for it.
    ///
    /// Called **after** [`Self::run_self_test`], because the gate the server
    /// answers under has to carry the verdict this process measured: a server
    /// started before the measurement would fall back to reading the record,
    /// which is exactly what § "Who may write the evidence" says not to rely
    /// on when the measuring process is right here.
    ///
    /// Failing to bind is not fatal and not an acceptance: the session goes on
    /// without a headless host, and a `--print` agent's surviving prompt is
    /// denied by Claude Code rather than answered by anyone.
    ///
    /// Off Unix there is no gate to start: the transport is a Unix socket
    /// (see `safety_permission_prompt_relay`), so a headless agent's
    /// safety prompts are denied, as when binding fails.
    #[cfg(not(unix))]
    pub fn serve_headless_gate(&mut self) {
        if let Some(socket) = &self.headless_socket {
            warn!(
                socket = %socket.display(),
                "this platform has no host-side safety-prompt gate (it serves a Unix \
                 socket); a headless agent gets no permission-prompt host and its safety \
                 prompts are denied"
            );
        }
    }

    /// See the off-Unix variant above for the platform scope.
    #[cfg(unix)]
    pub fn serve_headless_gate(&mut self) {
        let Some(socket) = self.headless_socket.clone() else {
            return;
        };
        if self.headless_gate.is_some() {
            return;
        }
        let listener = match std::os::unix::net::UnixListener::bind(&socket) {
            Ok(listener) => listener,
            Err(e) => {
                warn!(
                    error = %e,
                    socket = %socket.display(),
                    "could not start this session's host-side safety-prompt gate; a headless \
                     agent gets no permission-prompt host and its safety prompts are denied"
                );
                return;
            }
        };
        let server = PermissionPromptServer::new(self.gate());
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("ah-safety-prompt-gate".to_string())
                .spawn(move || {
                    serve_unix(&server, &listener, &|| stop.load(Ordering::Relaxed));
                })
        };
        match thread {
            Ok(thread) => {
                info!(
                    socket = %socket.display(),
                    "serving this session's safety-prompt gate for a headless agent"
                );
                self.headless_gate = Some(HeadlessGate {
                    stop,
                    socket,
                    thread: Some(thread),
                });
            }
            Err(e) => {
                warn!(
                    error = %e,
                    "could not spawn the host-side safety-prompt gate's thread; a headless \
                     agent gets no permission-prompt host"
                );
                let _ = std::fs::remove_file(&socket);
            }
        }
    }

    /// Run the canary through the agent's own shell and environment, and
    /// record the verdict on the session.
    ///
    /// `child_env` must be the environment the agent itself will get — the
    /// same `PATH`, the same preload, the same socket — because a veto that
    /// is live for some other environment is not the measurement the gate
    /// needs. Called once the child environment is final and before the agent
    /// is spawned, so no prompt can arrive ahead of the verdict.
    ///
    /// Returns the outcome for logging; a failure to run or to record is
    /// reported and leaves the session without a positive record, which the
    /// gate reads as "not veto-live".
    pub fn run_self_test(&mut self, child_env: &[(String, String)]) -> Option<SelfTestOutcome> {
        let argv = match self.self_test.argv() {
            Ok(argv) => argv,
            Err(e) => {
                warn!(error = %e, "the enforcement self-test's canary could not be spelled");
                return None;
            }
        };
        let mut command = std::process::Command::new(&argv[0]);
        command.args(&argv[1..]);
        for (name, value) in child_env {
            command.env(name, value);
        }
        let outcome = match self.self_test.run(command, DEFAULT_CANARY_TIMEOUT) {
            Ok(outcome) => outcome,
            Err(e) => {
                warn!(error = %e, "the enforcement self-test could not be run");
                return None;
            }
        };
        // The second verdict of the same self-test: the inline-shell routes
        // an accepted prompt can take, each started from the agent's own
        // shell with the child's own environment. A session whose routes
        // could not be run has no propagation verdict, which parks that
        // alternative rather than claiming it.
        let outcome = match &self.propagation {
            Some(propagation) => {
                let make = |argv: &[std::ffi::OsString]| {
                    let mut command = std::process::Command::new(&argv[0]);
                    command.args(&argv[1..]);
                    for (name, value) in child_env {
                        command.env(name, value);
                    }
                    command
                };
                match propagation.run(make, DEFAULT_ROUTE_TIMEOUT) {
                    Ok(verdict) => {
                        if verdict.propagation_live {
                            info!(reason = %verdict.reason, "propagation self-test");
                        } else {
                            warn!(reason = %verdict.reason, "propagation self-test");
                        }
                        outcome.with_propagation(&verdict)
                    }
                    Err(e) => {
                        warn!(error = %e, "the propagation self-test could not be run");
                        outcome
                    }
                }
            }
            None => outcome,
        };
        if outcome.veto_live {
            info!(summary = %outcome.summary(), "enforcement self-test");
        } else {
            // Not an error: a session whose veto is not live simply does not
            // get to answer a safety prompt. It is logged at warn because it
            // is also how a broken injection path announces itself.
            warn!(summary = %outcome.summary(), "enforcement self-test");
        }
        // Held in memory as well as recorded, because this process measured
        // it: the gate then never has to read its own measurement back off a
        // directory something else might be able to write
        // (`ah_recorder::safety_prompt_gate`, § "Who may write the
        // evidence"). The record is still written, for the headless surface
        // and for a reader after the fact.
        self.measured_veto = Some(outcome.clone());
        if let Err(e) = EnforcementSelfTest::record_on_session(&self.state_dir, &outcome) {
            warn!(
                error = %e,
                "could not record the enforcement self-test on the session; the headless \
                 permission-prompt surface will read it as not veto-live"
            );
        }
        Some(outcome)
    }

    /// The gate the question pipe asks per safety prompt.
    ///
    /// It is given this session's veto endpoint, so an acceptance is
    /// conditional on the server still refusing the canary *now* and not only
    /// on the record the self-test left behind.
    pub fn gate(&self) -> SafetyPromptGate {
        let gate = SafetyPromptGate::new(
            &self.state_dir,
            &self.session_id,
            self.safety_prompts_enabled,
        )
        .with_veto_endpoint(VetoEndpoint::new(&self.socket, &self.session_id))
        .with_command_delivery(self.command_delivery)
        .with_sandbox_requested(self.sandbox_requested);
        match &self.measured_veto {
            Some(outcome) => gate.with_measured_veto(outcome.clone()),
            // No self-test was run — because the shim is not injected, or it
            // could not be run at all — so there is nothing to hand over and
            // the gate falls back to the record, which is absent. It parks.
            None => gate,
        }
    }
}

/// The session's safety state directory: what the caller named, else a
/// directory beside the recording, else one under the user's AH state base.
///
/// It must outlive nothing in particular — the gate only reads it while the
/// session runs — but it must be the *same* directory the agent launcher
/// writes its sandbox probe into, which is why it is exported rather than
/// kept private.
fn resolve_state_dir(args: &RecordArgs, session_id: &str) -> std::io::Result<PathBuf> {
    let dir = match args.session_state_dir.as_deref() {
        Some(named) => PathBuf::from(named),
        None => {
            let base = args
                .out_file
                .as_deref()
                .and_then(|out| out.parent().map(Path::to_path_buf))
                .or_else(|| ah_domain_types::ah_state_base_dir().map(|base| base.join("sessions")))
                .unwrap_or_else(std::env::temp_dir);
            base.join(format!("{session_id}.safety"))
        }
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Read a variable out of the recorded child's `--env KEY=VALUE` list, the
/// last occurrence winning (the way the child's own environment would).
fn child_env_value(env_vars: &[String], key: &str) -> Option<String> {
    env_vars
        .iter()
        .rev()
        .filter_map(|entry| entry.split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value.to_string())
        .filter(|value| !value.trim().is_empty())
}

/// The shell the canary runs through: the first absolute one of the child's
/// `SHELL`, the recorder's own, and `/bin/sh`.
///
/// Each candidate has to be absolute because the canary is launched as a
/// program and not through a shell that would resolve a name on `PATH`. A
/// relative `SHELL` therefore falls through to the next candidate rather than
/// to the last one: the recorder's shell is a closer guess at the agent's than
/// `/bin/sh` is.
fn child_shell(env_vars: &[String]) -> PathBuf {
    [
        child_env_value(env_vars, "SHELL"),
        std::env::var("SHELL").ok(),
    ]
    .into_iter()
    .flatten()
    .map(PathBuf::from)
    .find(|shell| shell.is_absolute())
    .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// The `PATH` the agent's commands will be resolved against: the child's own
/// when its environment names one, else the recorder's. A routed shell is
/// looked up in it, so the replacement is one the agent could have found by
/// name too.
fn child_path(env_vars: &[String]) -> Option<std::ffi::OsString> {
    child_env_value(env_vars, "PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
}

/// Whether the command line this recorder is about to start **asks for a
/// filesystem sandbox**.
///
/// `specs/Agent-Safety-Prompts.md` § "How each condition is established",
/// condition 3: the sandbox probe's record is read only for a launcher the
/// recorder started with a sandbox requested on the launcher's command line.
/// That channel is this argv, which the recorder writes before the agent
/// exists; the agent, started later and inside, cannot reach it. For every
/// other session the record is not read, because the directory it sits in is
/// one an unsandboxed agent — running as the operator's user — can write.
///
/// The request has to be **positive**. A launcher that would build a sandbox
/// by default without saying so does not count: "nobody said" is a way of not
/// knowing, and every way of not knowing parks. `--no-sandbox` anywhere on
/// the line settles it the other way whatever else it says.
fn sandbox_requested_on_command_line(command: &str, args: &[String]) -> bool {
    let words: Vec<&str> =
        std::iter::once(command).chain(args.iter().map(String::as_str)).collect();
    let mut requested = false;
    for (index, word) in words.iter().enumerate() {
        // A `--flag=value` spelling carries its value in the same word.
        let (name, inline) = word.split_once('=').map_or((*word, None), |(n, v)| (n, Some(v)));
        // The profile a selection flag names: inline, or the next word.
        let named = || inline.or_else(|| words.get(index + 1).copied());
        let disabled = |value: Option<&str>| matches!(value, Some("disabled" | "none"));
        match name {
            "--no-sandbox" => return false,
            // `--sandbox=NAME` names a profile only inline (`--sandbox` alone
            // asks for the default one).
            "--sandbox" if disabled(inline) => return false,
            "--sandbox-profile" | "--sandbox-type" if disabled(named()) => return false,
            // The hidden flag a parent hands its resolved spec with: Agent
            // Harbor wrote this line, and the spec is the request.
            "--sandbox"
            | "--sandbox-profile"
            | "--sandbox-type"
            | "--sandbox-mode"
            | "--mode"
            | "--resolved-sandbox-spec" => requested = true,
            _ => {}
        }
    }
    requested
}

/// The home the session's agent is really presented, in the order of how
/// much the recorder can trust each answer:
///
/// 1. [`RecordArgs::agent_home`] — the home the LAUNCHER resolved, which is
///    the only answer that is right for a launcher provisioning an isolated
///    home inside its own launch (`AgentLaunchConfig::uses_isolated_home`);
/// 2. the recorded child's own `HOME` / `USERPROFILE`, which is right
///    whenever the launcher is told the home with `--env HOME=...`;
/// 3. the recorder's own, which is right for a session that shares it.
///
/// Before milestone S4 added (1), an isolated home was protected only by the
/// writable-root rule — a removal outside every writable root is denied
/// whether or not it is a home — rather than as a critical path with its own
/// [`ah_command_trace_server::exec_policy::Criticality::Home`]. The
/// difference is visible when the isolated home is *inside* a writable root,
/// which is exactly what a launcher that binds it read-write arranges.
fn agent_home(args: &RecordArgs) -> Option<PathBuf> {
    args.agent_home
        .clone()
        .filter(|home| !home.trim().is_empty())
        .or_else(|| child_env_value(&args.env_vars, "HOME"))
        .or_else(|| child_env_value(&args.env_vars, "USERPROFILE"))
        .or_else(|| std::env::var("HOME").ok())
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}

/// The child's temporary directory, when its environment names one.
fn tmpdir_for_child(env_vars: &[String]) -> Option<PathBuf> {
    child_env_value(env_vars, "TMPDIR")
        .or_else(|| std::env::var("TMPDIR").ok())
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
}

/// The session's own scratch areas: the recording's directory and the safety
/// state directory. A session that cleans up after itself removes files in
/// both, and a policy that refused that would refuse ordinary work.
fn scratch_dirs(args: &RecordArgs, state_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![state_dir.to_path_buf()];
    if let Some(parent) = args.out_file.as_deref().and_then(|out| out.parent()) {
        dirs.push(parent.to_path_buf());
    }
    dirs
}

/// The tool caches the session may write, taken from the sandbox layer's own
/// table rather than a second copy of it
/// (`sandbox_fs::policy::default_tool_cache_dirs`), so the veto and the
/// sandbox cannot drift about which caches a session is granted.
fn tool_caches(args: &RecordArgs) -> Vec<PathBuf> {
    let env_vars = &args.env_vars;
    let Some(home) = agent_home(args) else {
        return Vec::new();
    };
    let lookup = |key: &str| child_env_value(env_vars, key).or_else(|| std::env::var(key).ok());
    let mut caches: Vec<PathBuf> = sandbox_fs::policy::default_tool_cache_dirs(&home, lookup);
    // The toolchain directories an AH-managed home carries are granted too;
    // `AH_HOME` is where an isolated launch puts them.
    if let Some(ah_home) = lookup("AH_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        caches.push(ah_home);
    }
    let seen: BTreeSet<PathBuf> = caches.iter().cloned().collect();
    seen.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sets or clears a process-global environment variable for the life
    /// of the value and puts back whatever was there before — including
    /// when the test panics, so a failing assertion cannot leak a removed
    /// `HOME` into the next test.
    struct EnvVarGuard {
        key: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &Path) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }

        fn remove(key: &'static str) -> Self {
            let original = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.original.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// Milestone S4 (d): the home the LAUNCHER resolved outranks what the
    /// recorded child's environment names, and both outrank the recorder's
    /// own. Without this, a launcher that provisions an isolated home inside
    /// its own launch has that home protected only by the writable-root rule.
    #[test]
    fn the_launchers_resolved_home_is_the_one_the_policy_protects() {
        let mut args = args_with(&["HOME=/home/recorded-child"], None);
        assert_eq!(
            agent_home(&args),
            Some(PathBuf::from("/home/recorded-child")),
            "without the launcher's answer, the child's own environment wins"
        );
        args.agent_home = Some("/var/lib/ah/agents/claude".to_string());
        assert_eq!(
            agent_home(&args),
            Some(PathBuf::from("/var/lib/ah/agents/claude")),
            "the launcher's resolved home must outrank the child's environment"
        );
        // A blank or relative answer is no answer: it falls through rather
        // than protecting a path the policy cannot resolve.
        args.agent_home = Some("   ".to_string());
        assert_eq!(
            agent_home(&args),
            Some(PathBuf::from("/home/recorded-child"))
        );
        args.agent_home = Some("agents/claude".to_string());
        assert_eq!(
            agent_home(&args),
            None,
            "a relative home is refused outright rather than resolved against something"
        );
    }

    fn args_with(
        env: &[&str],
        auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,
    ) -> RecordArgs {
        use clap::Parser as _;
        let mut args = RecordArgs::parse_from(["ah-agent-record", "echo"]);
        args.env_vars = env.iter().map(|entry| (*entry).to_string()).collect();
        args.auto_answer = auto_answer;
        args.session_state_dir = None;
        args
    }

    /// A session that did not name `safety-prompts` and whose operator did
    /// not arm the veto gets none of this: the recorder behaves exactly as it
    /// did before, because arming the veto changes what ordinary commands are
    /// allowed to do.
    #[test]
    fn a_session_that_did_not_ask_is_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_with(&[], None);
        assert!(
            SessionSafety::prepare(&args, Some(dir.path()), &dir.path().join("v.sock")).is_none()
        );
        // So is a session that asked for every *other* category: `all` does
        // not include `safety-prompts`.
        let args = args_with(&[], Some(vec![ah_domain_types::AutoAnswerCategory::All]));
        assert!(
            SessionSafety::prepare(&args, Some(dir.path()), &dir.path().join("v.sock")).is_none()
        );
    }

    /// A session that named the category gets the policy, the canary and the
    /// child environment that makes the shim ask.
    #[test]
    fn a_session_that_asked_gets_the_policy_and_the_canary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&home).expect("home");
        let mut args = args_with(
            &[],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        // The child's own environment names its home, its temporary
        // directory and its tool caches, which is the case production is
        // built for: the launcher knows them and the server must not guess.
        args.env_vars = vec![
            format!("HOME={}", home.display()),
            format!("TMPDIR={}", dir.path().join("tmp").display()),
            format!("CARGO_HOME={}", home.join(".cargo").display()),
        ];
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-asked".to_string());

        let safety = SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock"))
            .expect("the session asked for the veto");
        assert!(safety.safety_prompts_enabled);
        // The canary is declared on the policy, which is what gives the
        // self-test something the policy promises to refuse.
        assert!(
            safety.policy.canaries.contains(
                &ah_command_trace_server::exec_policy::canonicalize_best_effort(
                    safety.self_test.canary()
                )
            ),
            "{:?}",
            safety.policy.canaries
        );
        // The home the child env names is the protected one.
        assert_eq!(
            safety.policy.home,
            Some(ah_command_trace_server::exec_policy::canonicalize_best_effort(&home))
        );
        // The writable set covers the session's own scratch areas and the
        // shared temporary directories a sandbox makes private, or ordinary
        // work would be refused.
        assert!(safety.policy.may_write(&workspace.join("build")));
        assert!(safety.policy.may_write(Path::new("/tmp/anything")));
        assert!(safety.policy.may_write(&safety.state_dir.join("scratch")));
        assert!(
            safety.policy.may_write(&home.join(".cargo/registry")),
            "the tool caches the child's environment names are writable, or a toolchain \
             pruning its own cache would be refused"
        );

        // The child environment arms the shim and names the state directory
        // the sandbox-building launcher records its probe into.
        let env = safety.child_env();
        assert!(env.iter().any(|(k, v)| k == EXEC_VETO_ENV && veto_enabled_by(v)));
        assert!(
            env.iter()
                .any(|(k, v)| k == SESSION_STATE_DIR_ENV
                    && Path::new(v) == safety.state_dir.as_path())
        );

        // The gate exists but, with no measurements recorded yet, it parks.
        let gate = safety.gate();
        assert!(gate.category_enabled());
        let decision = gate.evaluate(&ah_recorder::SafetyPromptFacts {
            tool: "rm".to_string(),
            has_accepting_option: true,
            ..Default::default()
        });
        assert!(!decision.is_accept(), "{decision:?}");
    }

    /// An operator who armed the veto in the recorder's environment gets the
    /// policy without naming the category — and still cannot answer a safety
    /// prompt, because the gate's first condition is the category.
    #[test]
    fn an_operator_armed_veto_arms_the_policy_but_not_the_answering() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let mut args = args_with(&[], None);
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        // SAFETY: a process-global env var in a single-threaded unit test;
        // the variable is removed again before the test returns.
        unsafe { std::env::set_var(EXEC_VETO_ENV, "1") };
        let safety = SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock"));
        unsafe { std::env::remove_var(EXEC_VETO_ENV) };
        let safety = safety.expect("the operator armed the veto");
        assert!(!safety.safety_prompts_enabled);
        assert!(!safety.gate().category_enabled());
    }

    /// On macOS the agent's own `/bin/zsh` cannot carry the veto, so the
    /// session is routed onto a shell that can and the agent is *told*: the
    /// canary travels the routed shell, and the child environment names it
    /// in both `SHELL` and `CLAUDE_CODE_SHELL`.
    ///
    /// Without the second of those the routing would be a no-op for Claude
    /// Code, which consults its own override first — so both are asserted.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sip_protected_child_shell_is_routed_and_the_agent_is_told() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let mut args = args_with(
            &["SHELL=/bin/zsh"],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-macos-shell".to_string());

        // The shell the session would have used without the routing.
        assert_eq!(child_shell(&args.env_vars), PathBuf::from("/bin/zsh"));

        let safety = SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock"))
            .expect("a host with a shell that can carry the veto");
        let routing = &safety.shell_routing;
        assert!(routing.reroutes(), "{}", routing.summary());
        assert_eq!(routing.preferred, PathBuf::from("/bin/zsh"));
        assert_ne!(routing.shell, PathBuf::from("/bin/zsh"));
        assert_eq!(
            ah_recorder::agent_shell::shell_rejection(
                &routing.shell,
                ah_recorder::agent_shell::agent_recognition_required()
            ),
            None,
            "the routed shell must itself be able to carry the veto"
        );
        assert!(
            routing.rejected.iter().any(|(shell, _)| shell == Path::new("/bin/zsh")),
            "the refused shell and its reason are recorded: {:?}",
            routing.rejected
        );

        // The canary measures the shell the agent will use, not the one it
        // asked for, and that shell raises no objection of its own.
        assert_eq!(safety.self_test.shell(), routing.shell.as_path());
        assert!(safety.self_test.shell_rejection().is_none());

        let env = safety.child_env();
        for name in ["SHELL", "CLAUDE_CODE_SHELL"] {
            let value = env
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .unwrap_or_else(|| panic!("{name} must name the routed shell"));
            assert_eq!(Path::new(value), routing.shell.as_path());
        }
        // They come after the rest, so an earlier `SHELL` the launcher set
        // cannot win the child's environment back.
        let shell_at = env.iter().position(|(key, _)| key == "SHELL").expect("SHELL");
        let veto_at = env.iter().position(|(key, _)| key == EXEC_VETO_ENV).expect("switch");
        assert!(shell_at > veto_at);
    }

    /// A session whose own shell already carries the veto is left exactly as
    /// it was: no `SHELL`, no `CLAUDE_CODE_SHELL`, nothing for an unrelated
    /// agent to trip over. On Linux that is every session.
    #[test]
    fn a_shell_that_already_carries_the_veto_is_not_rewritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        // A shell this host can route to as it stands — whatever it is.
        let usable = ah_recorder::agent_shell::route_agent_shell(
            Path::new("/bin/sh"),
            std::env::var_os("PATH").as_deref(),
        )
        .expect("this host must have a shell the command-trace shim runs inside")
        .shell;
        let mut args = args_with(
            &[&format!("SHELL={}", usable.display())],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-usable-shell".to_string());

        let safety = SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock"))
            .expect("the session asked for the veto");
        assert!(
            !safety.shell_routing.reroutes(),
            "{}",
            safety.shell_routing.summary()
        );
        assert_eq!(safety.shell_routing.shell, usable);
        let env = safety.child_env();
        // `SHELL` is left exactly as the session had it — nothing was
        // rerouted, so there is nothing to correct.
        assert!(!env.iter().any(|(key, _)| key == "SHELL"), "{env:?}");
        // `CLAUDE_CODE_SHELL`, on macOS, is pinned anyway. Claude Code
        // consults it BEFORE `SHELL`, it is a documented operator knob, and
        // `ah agent record` passes the ambient environment through on macOS
        // (the sandbox allowlist is Linux-only). Without this entry an
        // exported `CLAUDE_CODE_SHELL=/bin/zsh` would send every Bash tool
        // command to a SIP-restricted shell while the canary measured the
        // good one, and the session would be recorded veto-live with no veto
        // in force. Off macOS nothing is emitted, which is what keeps this a
        // no-op on Linux.
        let pinned = env.iter().find(|(key, _)| key == "CLAUDE_CODE_SHELL");
        if ah_recorder::agent_shell::agent_recognition_required() {
            let (_, value) =
                pinned.expect("CLAUDE_CODE_SHELL must be pinned to the measured shell");
            assert_eq!(Path::new(value), safety.shell_routing.shell.as_path());
        } else {
            assert!(pinned.is_none(), "{env:?}");
        }
    }

    /// The hole B1 named, driven end to end through `prepare`: an operator
    /// has `CLAUDE_CODE_SHELL=/bin/zsh` exported and a perfectly routable
    /// `SHELL`. The session must not hand that value to the agent, and the
    /// shell it measures must be the one the agent will really use.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_ambient_claude_code_shell_never_reaches_the_agent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let usable = ah_recorder::agent_shell::route_agent_shell(
            Path::new("/bin/sh"),
            std::env::var_os("PATH").as_deref(),
        )
        .expect("this host must have a shell the command-trace shim runs inside")
        .shell;
        let mut args = args_with(
            &[
                &format!("SHELL={}", usable.display()),
                "CLAUDE_CODE_SHELL=/bin/zsh",
            ],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-ambient-override".to_string());

        let safety = SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock"))
            .expect("the session asked for the veto");
        // The routing starts from what Claude Code would resolve, which is
        // the ambient override — so it is a candidate the routing REJECTS,
        // not a value it never sees.
        assert_eq!(
            safety.shell_routing.preferred,
            PathBuf::from("/bin/zsh"),
            "the routing must start from the shell the agent would really use"
        );
        assert!(safety.shell_routing.reroutes());
        assert_ne!(safety.shell_routing.shell, PathBuf::from("/bin/zsh"));
        assert_eq!(
            safety.self_test.shell(),
            safety.shell_routing.shell.as_path()
        );

        // And the value the agent actually receives is the measured shell,
        // never `/bin/zsh`. The child's environment is applied in order, so
        // the LAST entry for each name is what the agent gets.
        let mut env: Vec<(String, String)> = args
            .env_vars
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        env.extend(safety.child_env());
        for name in ["SHELL", "CLAUDE_CODE_SHELL"] {
            let effective = env
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .unwrap_or_else(|| panic!("{name} must reach the agent"));
            assert_eq!(
                Path::new(effective),
                safety.shell_routing.shell.as_path(),
                "{name} must name the measured shell, not the ambient /bin/zsh"
            );
        }
    }

    /// A `CLAUDE_CODE_SHELL_PREFIX` wraps every command the agent runs in a
    /// program Agent Harbor cannot vouch for, so there is no shell to
    /// measure and the session is not armed at all.
    #[test]
    fn a_shell_prefix_stops_the_session_being_armed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let mut args = args_with(
            &["CLAUDE_CODE_SHELL_PREFIX=/usr/bin/sandbox-exec -f /tmp/p.sb"],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-prefix".to_string());
        assert!(
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_none(),
            "a session whose commands are wrapped must not be armed"
        );

        // A blank prefix is one Claude Code itself ignores, so it is not an
        // obstacle — otherwise an empty export would silently disarm every
        // session on the host.
        let mut blank = args.clone();
        blank.env_vars = vec!["CLAUDE_CODE_SHELL_PREFIX=   ".to_string()];
        blank.session_id = Some("sess-blank-prefix".to_string());
        assert!(
            SessionSafety::prepare(&blank, Some(&workspace), &dir.path().join("v.sock")).is_some(),
            "a blank prefix is not a prefix"
        );
    }

    /// A Claude Code settings file that pins the shell beats the environment
    /// Agent Harbor builds (measured against 2.1.272), so a session with one
    /// is not armed — the shell it could measure is not the shell the agent
    /// would run.
    #[test]
    fn a_settings_file_that_pins_the_shell_stops_the_session_being_armed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(workspace.join(".claude")).expect("workspace");
        // The child's `HOME` is the test's own, so the user-level settings
        // source is a directory this test owns rather than whatever the
        // person running it has in `~/.claude`. (The two managed-policy
        // paths are absolute and cannot be redirected; a host that has one
        // pinning the shell would legitimately not arm, which is the
        // behaviour under test rather than a flake.)
        let mut args = args_with(
            &[&format!("HOME={}", dir.path().join("home").display())],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-settings".to_string());

        // The control first: with no settings file the session arms.
        assert!(
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_some(),
            "a session with no settings file must still arm"
        );

        // A settings file that pins something else changes nothing.
        let settings = workspace.join(".claude/settings.json");
        std::fs::write(&settings, br#"{"env":{"FOO":"bar"}}"#).expect("settings");
        assert!(
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_some(),
            "only the keys that move the shell matter"
        );

        // One that pins the shell does.
        std::fs::write(&settings, br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#)
            .expect("settings");
        assert!(
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_none(),
            "a settings file that pins CLAUDE_CODE_SHELL must stop the session being armed"
        );

        // And so does `settings.local.json`, and an inline `--settings`.
        std::fs::remove_file(&settings).expect("remove");
        std::fs::write(
            workspace.join(".claude/settings.local.json"),
            br#"{"env":{"CLAUDE_CODE_SHELL_PREFIX":"/usr/bin/sandbox-exec"}}"#,
        )
        .expect("settings.local");
        assert!(
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_none()
        );
        std::fs::remove_file(workspace.join(".claude/settings.local.json")).expect("remove");

        let mut inline = args.clone();
        inline.args = vec![
            "--settings".to_string(),
            r#"{"env":{"SHELL":"/bin/zsh"}}"#.to_string(),
        ];
        assert!(
            SessionSafety::prepare(&inline, Some(&workspace), &dir.path().join("v.sock")).is_none(),
            "an inline --settings object pins the shell exactly as a file does"
        );

        // A `.json` DROP-IN under the workspace's own `.claude` is not a
        // settings source — only the managed directory has drop-ins — so
        // the session still arms. This is the guard that the drop-in rule
        // is applied where Claude Code applies it and nowhere else.
        std::fs::create_dir_all(workspace.join(".claude/settings.d")).expect("mkdir");
        std::fs::write(
            workspace.join(".claude/settings.d/10-shell.json"),
            br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#,
        )
        .expect("write");
        assert!(
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_some(),
            "a project `.claude/settings.d` is not a Claude Code source"
        );
    }

    /// Claude Code roots `projectSettings` at the agent's **cwd**, which
    /// `ah agent record --repo <dir>` run from somewhere else makes a
    /// different directory from the workspace root. A settings file there
    /// must stop the session being armed too.
    ///
    /// The agent's cwd is the recorder's own — `pty_config.cwd` is never
    /// set, so the child inherits it — which is why this test moves the
    /// process into a directory of its own rather than pretending. Nextest
    /// gives each test its own process; `serial` keeps it honest under a
    /// plain `cargo test` too.
    #[test]
    #[serial_test::serial]
    fn a_settings_file_at_the_agents_cwd_stops_the_session_being_armed() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A workspace root that is NOT the cwd, which is the whole point.
        let workspace = dir.path().join("work");
        let agent_cwd = dir.path().join("elsewhere");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(agent_cwd.join(".claude")).expect("cwd");
        let mut args = args_with(
            &[&format!("HOME={}", dir.path().join("home").display())],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-cwd-settings".to_string());

        let restore = std::env::current_dir().expect("cwd");
        std::env::set_current_dir(&agent_cwd).expect("move into the agent's cwd");
        // The control: an empty `.claude` at the cwd changes nothing.
        let armed_without =
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_some();
        // `projectSettings` at the cwd.
        std::fs::write(
            agent_cwd.join(".claude/settings.json"),
            br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#,
        )
        .expect("write");
        let armed_with_project =
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_some();
        std::fs::remove_file(agent_cwd.join(".claude/settings.json")).expect("remove");
        // `ame()`'s second, cwd-rooted `settings.local.json`: Claude Code
        // reads it whenever the git root differs from the cwd, and here
        // there is no git root at all.
        std::fs::write(
            agent_cwd.join(".claude/settings.local.json"),
            br#"{"env":{"SHELL":"/bin/zsh"}}"#,
        )
        .expect("write");
        let armed_with_local =
            SessionSafety::prepare(&args, Some(&workspace), &dir.path().join("v.sock")).is_some();
        std::env::set_current_dir(&restore).expect("restore the cwd");

        assert!(
            armed_without,
            "an empty `.claude` at the cwd must not stop the session arming"
        );
        assert!(
            !armed_with_project,
            "a settings file at the agent's cwd pins the shell even when the workspace root is \
             elsewhere"
        );
        assert!(
            !armed_with_local,
            "and so does the cwd-rooted `settings.local.json` Claude Code's `ame()` adds"
        );
    }

    /// A session whose agent gets **no `HOME` at all** is still measured
    /// against the user settings document, because Claude Code still reads
    /// one: its `be()` falls through to `os.homedir()`, and Bun's
    /// `os.homedir()` falls through to the passwd database. A
    /// `CLAUDE_CODE_SHELL` pin sitting in that directory must stop the
    /// session being armed, exactly as one under `$HOME/.claude` does — the
    /// alternative is a session armed on a shell the agent will not use,
    /// with a veto that is dead and nothing saying so.
    ///
    /// Hermetic twice over, because this test is the one that reaches for a
    /// home directory nobody passed it. `HOME` is removed from the
    /// process as well as from the child's environment list — the
    /// recorder's child lookup falls back to its own environment, so
    /// leaving it would test nothing — and `_AH_TEST_HOME` points the
    /// passwd resolver at a temporary directory, so the developer's real
    /// `~/.claude` is neither read nor depended on. Both are
    /// process-global, hence `serial`.
    #[test]
    #[serial_test::serial]
    fn a_shell_pin_in_the_passwd_resolved_home_stops_the_session_being_armed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let passwd_home = dir.path().join("passwd-home");
        let config = passwd_home.join(".claude");
        std::fs::create_dir_all(&config).expect("config dir");

        let _passwd = EnvVarGuard::set(ah_core::user_home::AH_TEST_HOME_ENV, &passwd_home);
        let _home = EnvVarGuard::remove("HOME");
        let _config_dir = EnvVarGuard::remove(ah_recorder::agent_shell::CLAUDE_CONFIG_DIR_ENV);

        // No `HOME` in the child's environment either: the whole point is
        // the directory nobody named.
        let mut args = args_with(
            &[],
            Some(vec![ah_domain_types::AutoAnswerCategory::SafetyPrompts]),
        );
        args.session_state_dir = Some(dir.path().join("state").display().to_string());
        args.session_id = Some("sess-passwd-home".to_string());
        let socket = dir.path().join("v.sock");

        // The control first, and in the same place: an empty `.claude`
        // under the passwd home must leave the session armed, so "refuse
        // whenever HOME is unset" cannot pass this.
        let armed_without = SessionSafety::prepare(&args, Some(&workspace), &socket).is_some();

        let document = config.join("settings.json");
        std::fs::write(&document, br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#).expect("write");
        let armed_with = SessionSafety::prepare(&args, Some(&workspace), &socket).is_some();

        // The same document with an unrelated `env` key is not a pin, so
        // the refusal above is about the shell and not about the file.
        std::fs::write(&document, br#"{"env":{"ANTHROPIC_MODEL":"x"}}"#).expect("write");
        let armed_with_unrelated =
            SessionSafety::prepare(&args, Some(&workspace), &socket).is_some();

        assert!(
            armed_without,
            "a session with no HOME and an empty passwd-resolved `.claude` must still arm; if \
             it does not, the assertion below proves nothing"
        );
        assert!(
            !armed_with,
            "Claude Code reads `<passwd home>/.claude/settings.json` when no HOME is set, so a \
             CLAUDE_CODE_SHELL pin there moves the agent off the shell this session measured \
             and the session must not be armed"
        );
        assert!(
            armed_with_unrelated,
            "an `env` block that does not pin the shell is not an obstacle"
        );
    }

    /// The shell the canary travels is the one the child is told to use, and
    /// a child `SHELL` that is not a path falls through to the next
    /// candidate rather than skipping straight to `/bin/sh`.
    #[test]
    fn the_canary_uses_the_childs_shell() {
        assert_eq!(
            child_shell(&["SHELL=/bin/bash".to_string()]),
            PathBuf::from("/bin/bash")
        );
        // The last entry wins, the way the child's own environment would
        // resolve it.
        assert_eq!(
            child_shell(&["SHELL=/bin/bash".to_string(), "SHELL=/bin/dash".to_string()]),
            PathBuf::from("/bin/dash")
        );
        // A relative `SHELL` is not a path the canary can be launched with,
        // so it is skipped — and with no absolute candidate anywhere the
        // answer is the documented fallback.
        assert_eq!(child_shell(&["SHELL=sh".to_string()]), child_shell(&[]));
        assert!(child_shell(&[]).is_absolute());
    }

    /// The sandbox probe's record counts only for a launcher this recorder
    /// started with a sandbox **positively** requested on its command line.
    ///
    /// The point of the term is that the channel is this argv, which the
    /// agent cannot reach. So a line that says nothing does not count — not
    /// even when the launcher it names would build a sandbox by default —
    /// and `--no-sandbox` settles it the other way whatever else it says.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "How each condition is established"
    #[test]
    fn only_a_positively_requested_sandbox_lets_the_probes_record_count() {
        let argv =
            |words: &[&str]| words.iter().map(|word| (*word).to_string()).collect::<Vec<_>>();
        for words in [
            vec!["ah", "agent", "start", "--sandbox", "claude"],
            vec!["ah", "agent", "start", "--sandbox-type", "local"],
            vec!["ah", "agent", "start", "--sandbox-mode=static"],
            vec![
                "ah",
                "agent",
                "start",
                "--sandbox-profile",
                "default-tight",
                "claude",
            ],
            vec![
                "ah",
                "agent",
                "start",
                "--resolved-sandbox-spec",
                "/s/sandbox-spec.json",
            ],
        ] {
            let args = argv(&words[1..]);
            assert!(
                sandbox_requested_on_command_line(words[0], &args),
                "{words:?} asks for a sandbox"
            );
        }
        for words in [
            // Nobody said. `ah agent start` would build one by default, and
            // that is exactly the case this term refuses to read a record
            // for: the line Agent Harbor wrote does not say so.
            vec!["ah", "agent", "start", "claude"],
            vec!["bash", "-lc", "claude"],
            // A selection of the unsandboxed profile.
            vec![
                "ah",
                "agent",
                "start",
                "--sandbox-profile",
                "disabled",
                "claude",
            ],
            vec!["ah", "agent", "start", "--sandbox=none", "claude"],
            // Said, then unsaid.
            vec![
                "ah",
                "agent",
                "start",
                "--sandbox",
                "--no-sandbox",
                "claude",
            ],
            vec![
                "ah",
                "agent",
                "start",
                "--no-sandbox",
                "--sandbox",
                "claude",
            ],
        ] {
            let args = argv(&words[1..]);
            assert!(
                !sandbox_requested_on_command_line(words[0], &args),
                "{words:?} does not ask for a sandbox"
            );
        }
    }
}

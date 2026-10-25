// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hidden `ah agent static-supervise` subcommand (SBI-M4b).
//!
//! This is the launch-time wiring of the SBI-M4a external ptrace
//! execve-supervisor ([`ah_static_inject::ExecSupervisor`]) into `ah`'s native
//! agent launch. It exists because `LD_PRELOAD` is structurally ineffective for
//! static / static-pie / Go agents (grok): the kernel jumps straight to the
//! binary's `_start`, `ld.so` never runs, and the command-trace shim `.so` is
//! never loaded — so grok's OWN `execve` of its shell tool is never interposed
//! and its filesystem write lands locally.
//!
//! Instead of loading a shim, `ah` becomes the tracer of the static agent and
//! rewrites, at each `execve`/`execveat` syscall-entry stop, the agent's tool
//! command into the SAME `ah agent record --passthrough … -- <realprog args>`
//! invocation the `LD_PRELOAD` shim would have produced — so the routed command
//! reaches the remote command-exec daemon over the identical path.
//!
//! ## Process model
//!
//! This subcommand IS the PTY child (the supervisor process); the agent is its
//! traced grandchild-of-`ah` (child of this process) inheriting fds 0/1/2. When
//! invoked with `--pty-slave-fd <fd>` (the `PtyRunningAgent::spawn` seam, which
//! opens a fresh PTY) this process first performs the SAME controlling-terminal
//! setup the direct spawn's `pre_exec` does — `setsid` + `TIOCSCTTY` +
//! `dup2`-onto-stdio — so the supervisor, not the agent, is the session leader
//! exactly as the agent would have been. When invoked WITHOUT it (the
//! production `llm-api-proxy` seam, where this process already inherited the
//! recorder's PTY as its stdio and a session already exists) it does nothing to
//! the terminal, so job control is not disturbed.
//!
//! ## Routing policy
//!
//! For each caught `execve`, the policy renders the command string with the
//! SHARED renderer ([`ah_cmdtrace_allowlist::render_cmd_string`]) — the exact
//! form the shim uses as the allowlist key and `--cmd` payload — and issues the
//! atomic `AllowlistMatchConsume` RPC (`ah-command-trace-proto`) to
//! `AH_CMDTRACE_ALLOWLIST_SOCKET`. On a hit it returns a `Route` whose argv is
//! byte-for-byte the shim's Route argv:
//!
//! ```text
//! ah agent record --passthrough --cmd <cmd_string>
//!    --session-socket <AH_CMDTRACE_SESSION_SOCKET>
//!    [--headless]                                  (iff AH_REMOTE_COMMAND_EXEC_SOCKET set)
//!    [--parent-recorder-socket <AH_CMDTRACE_PARENT_SOCKET>]  (iff set)
//!    -- <realprog> <orig argv[1..]>
//! ```
//!
//! Real program = the exec PATHNAME (not a spoofed argv[0]); `argv[1..]` are the
//! agent's own arguments. On any RPC error (socket absent/refused, timeout,
//! decode failure) the policy fails safe to `Local` — the exec runs unchanged.
//! The routed child inherits this process's environment (session/remote/allowlist
//! sockets included), so no envp rewrite is needed — exactly like the shim path.

// The imports and consts below are used solely by the Linux/x86_64 ptrace
// supervisor (`run_linux` and its helpers, all gated the same way). Gate them
// with the identical cfg so a non-Linux/x86_64 build (e.g. macOS) does not warn
// on unused imports / dead consts.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use std::ffi::CString;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use std::path::PathBuf;

use clap::Args;

/// Bounded timeout for the per-exec allowlist RPC, mirroring the shim
/// (`passthrough.rs::ALLOWLIST_RPC_TIMEOUT`). Kept small: this runs
/// synchronously on the intercepted exec path, so a dead/slow service must never
/// stall the agent. On timeout (or any other error) the policy fails safe to
/// Local (route nothing).
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const ALLOWLIST_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Env: the command-trace session socket (`ah agent record --session-socket`).
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const ENV_SESSION_SOCKET: &str = "AH_CMDTRACE_SESSION_SOCKET";
/// Env: optional parent-recorder socket.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const ENV_PARENT_SOCKET: &str = "AH_CMDTRACE_PARENT_SOCKET";
/// Env: SSH-Remote-Sessions command-exec socket. Presence ⇒ emit `--headless`.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const ENV_REMOTE_COMMAND_EXEC_SOCKET: &str = "AH_REMOTE_COMMAND_EXEC_SOCKET";
/// Env: the server-owned allowlist service socket (allowlist mode).
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const ENV_ALLOWLIST_SOCKET: &str = "AH_CMDTRACE_ALLOWLIST_SOCKET";
/// Env: the resolved `ah` binary path used as the Route program (argv[0] slot).
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
const ENV_AH_PATH: &str = "AH_CMDTRACE_AH_PATH";

/// `ah agent static-supervise -- <agent-binary> <args…>` (hidden/internal).
#[derive(Args, Clone, Debug)]
pub struct StaticSuperviseArgs {
    /// When set, `dup2` this already-open PTY slave fd onto stdin/stdout/stderr
    /// and become its session leader (`setsid` + `TIOCSCTTY`) BEFORE spawning
    /// the traced agent — the same setup the direct PTY spawn does in its
    /// `pre_exec`. Omitted when this process already inherited the PTY as its
    /// stdio (the `llm-api-proxy` seam), so job control is left untouched.
    #[arg(long)]
    pub pty_slave_fd: Option<i32>,

    /// The agent binary followed by its argv (after `--`). `agent_argv[0]` is
    /// the binary path; the rest are its arguments.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 1..)]
    pub agent_argv: Vec<String>,
}

impl StaticSuperviseArgs {
    /// Run the supervisor to completion and exit with the supervised agent's
    /// exit code. Never returns on success (calls `std::process::exit`).
    pub fn run(self) -> anyhow::Result<()> {
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            self.run_linux()
        }
        #[cfg(not(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        {
            anyhow::bail!(
                "ah agent static-supervise is only supported on linux/x86_64 and linux/aarch64 \
                 (the ptrace execve-supervisor is Linux-only)"
            )
        }
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn run_linux(self) -> anyhow::Result<()> {
        use ah_static_inject::ExecSupervisor;

        if self.agent_argv.is_empty() {
            anyhow::bail!("ah agent static-supervise: missing agent binary after `--`");
        }

        // If handed a fresh PTY slave, establish the controlling terminal on
        // THIS (supervisor) process — mirroring `PtyRunningAgent::spawn`'s
        // `pre_exec` so the traced agent inherits the PTY as its stdio and the
        // supervisor is the session leader exactly as the agent would have been.
        if let Some(fd) = self.pty_slave_fd {
            // SAFETY: `fd` is an inherited-open PTY slave; this runs once, before
            // any threads are spawned (the supervisor forks the agent below).
            unsafe {
                ah_recorder::setup_controlling_terminal(fd).map_err(|e| {
                    anyhow::anyhow!("static-supervise: controlling-terminal setup failed: {e}")
                })?;
            }
        }

        let target = PathBuf::from(&self.agent_argv[0]);
        let argv: Vec<CString> = self
            .agent_argv
            .iter()
            .map(|a| CString::new(a.as_bytes()))
            .collect::<Result<_, _>>()
            .map_err(|e| anyhow::anyhow!("static-supervise: NUL byte in agent argv: {e}"))?;
        use std::os::unix::ffi::OsStringExt as _;
        let envp: Vec<CString> = std::env::vars_os()
            .filter_map(|(k, v)| {
                let mut kv = k.into_vec();
                kv.push(b'=');
                kv.extend_from_slice(&v.into_vec());
                CString::new(kv).ok()
            })
            .collect();

        let mut supervisor = match ExecSupervisor::spawn(&target, &argv, &envp) {
            Ok(s) => s,
            Err(e) if e.is_permission_denied() => {
                // Loud fallback: ptrace is disallowed (yama `ptrace_scope` /
                // missing `CAP_SYS_PTRACE`). Surface a clear, greppable error so
                // the caller can fall back to ACP — never silently run the static
                // agent un-supervised (its tool writes would leak locally).
                anyhow::bail!(
                    "static-supervise: ptrace permission denied — cannot supervise a \
                     static (LD_PRELOAD-immune) agent on this host; fall back to ACP. \
                     Detail: {e}"
                );
            }
            Err(e) => anyhow::bail!("static-supervise: failed to spawn traced agent: {e}"),
        };

        let mut policy = RoutePolicy::from_env();
        let outcome = match supervisor.run(&mut policy) {
            Ok(o) => o,
            Err(e) if e.is_permission_denied() => {
                anyhow::bail!(
                    "static-supervise: ptrace permission denied mid-run — cannot supervise a \
                     static agent on this host; fall back to ACP. Detail: {e}"
                );
            }
            Err(e) => anyhow::bail!("static-supervise: supervise loop failed: {e}"),
        };

        tracing::info!(
            execs_seen = outcome.execs_seen,
            routes_applied = outcome.routes_applied,
            exec_thread_records_pruned = outcome.exec_thread_records_pruned,
            exit_code = outcome.exit_code,
            "static-supervise: agent completed"
        );
        std::process::exit(outcome.exit_code);
    }
}

/// The SBI-M4b routing policy: mirror the command-trace shim's per-exec decision
/// (render → allowlist RPC → Route/Local) for a static agent under ptrace.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
struct RoutePolicy {
    /// The `ah` binary path used as the Route program (argv[0] slot), resolved
    /// from `AH_CMDTRACE_AH_PATH` or the current exe.
    ah_path: PathBuf,
    /// The command-trace session socket (`--session-socket`).
    session_socket: Option<String>,
    /// Optional parent-recorder socket (`--parent-recorder-socket`).
    parent_socket: Option<String>,
    /// Emit `--headless` when SSH-Remote-Sessions in-place routing is active.
    headless: bool,
    /// The allowlist service socket; `None` ⇒ allowlist mode OFF (never route:
    /// the gate only engages this path in allowlist mode, so `None` here is a
    /// misconfiguration and we fail safe to Local).
    allowlist_socket: Option<String>,
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
impl RoutePolicy {
    fn from_env() -> Self {
        let ah_path = std::env::var_os(ENV_AH_PATH)
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| PathBuf::from("ah"));
        Self {
            ah_path,
            session_socket: env_nonempty(ENV_SESSION_SOCKET),
            parent_socket: env_nonempty(ENV_PARENT_SOCKET),
            headless: env_nonempty(ENV_REMOTE_COMMAND_EXEC_SOCKET).is_some(),
            allowlist_socket: env_nonempty(ENV_ALLOWLIST_SOCKET),
        }
    }

    /// Build the mirrored Route argv for a routed exec:
    ///   ah agent record --passthrough --cmd <cmd> --session-socket <sock>
    ///      [--headless] [--parent-recorder-socket <p>] -- <realprog> <args[1..]>
    /// where `realprog` is the exec PATHNAME (`event.path`) and `args` is the
    /// caught argv. Returns `None` if the session socket is absent (fail safe to
    /// Local: without it `ah agent record` cannot report to the recorder).
    fn route_argv(&self, path: &str, argv: &[String], cmd_string: &str) -> Option<Vec<String>> {
        let session_socket = self.session_socket.as_ref()?;
        let mut out = vec![
            self.ah_path.to_string_lossy().into_owned(),
            "agent".to_string(),
            "record".to_string(),
            "--passthrough".to_string(),
            "--cmd".to_string(),
            cmd_string.to_string(),
            "--session-socket".to_string(),
            session_socket.clone(),
        ];
        if self.headless {
            out.push("--headless".to_string());
        }
        if let Some(parent) = &self.parent_socket {
            out.push("--parent-recorder-socket".to_string());
            out.push(parent.clone());
        }
        out.push("--".to_string());
        // Real program = the exec PATHNAME (not a spoofed argv[0]), followed by
        // the ORIGINAL argv[1..]. Mirrors the shim's `effective_args`.
        out.push(path.to_string());
        out.extend(argv.iter().skip(1).cloned());
        Some(out)
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
impl ah_static_inject::ExecPolicy for RoutePolicy {
    fn decide(&mut self, event: &ah_static_inject::ExecEvent) -> ah_static_inject::ExecDecision {
        use ah_static_inject::ExecDecision;

        // Render the command exactly as the shim does: real exec target in slot
        // 0 (event.path, not a spoofed argv[0]) + the original argv[1..].
        let mut effective: Vec<Vec<u8>> = Vec::with_capacity(event.argv.len().max(1));
        effective.push(event.path.clone().into_bytes());
        effective.extend(event.argv.iter().skip(1).map(|a| a.clone().into_bytes()));
        let cmd_string = ah_cmdtrace_allowlist::render_cmd_string(&effective);

        // Allowlist gate. `None` socket ⇒ fail safe to Local (the gate only
        // engages this supervisor path in allowlist mode, so a missing socket is
        // a misconfiguration — never route-everything).
        let Some(socket) = self.allowlist_socket.as_ref() else {
            supervise_debug_log("exec-local-no-allowlist", event.pid, &cmd_string, false);
            return ExecDecision::Local;
        };
        let routed = match_and_consume_rpc(socket, &cmd_string);
        supervise_debug_log("exec-decision", event.pid, &cmd_string, routed);
        if !routed {
            return ExecDecision::Local;
        }

        match self.route_argv(&event.path, &event.argv, &cmd_string) {
            Some(argv) => ExecDecision::Route {
                program: self.ah_path.clone(),
                argv,
            },
            None => ExecDecision::Local,
        }
    }
}

/// Append a one-line JSON record of a caught exec + its route/local decision to
/// the file named by `AH_SBI_SUPERVISE_LOG`, when set. Diagnostic only (mirrors
/// the shim's `passthrough_debug_log`); absent env ⇒ no-op.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn supervise_debug_log(event: &str, pid: i32, cmd: &str, routed: bool) {
    let Some(path) = std::env::var_os("AH_SBI_SUPERVISE_LOG").filter(|v| !v.is_empty()) else {
        return;
    };
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    use std::io::Write as _;
    let esc: String = cmd
        .chars()
        .flat_map(|c| match c {
            '"' => vec!['\\', '"'],
            '\\' => vec!['\\', '\\'],
            '\n' => vec!['\\', 'n'],
            '\r' => vec!['\\', 'r'],
            c => vec![c],
        })
        .collect();
    let esc: String = esc.chars().take(600).collect();
    let _ = writeln!(
        f,
        "{{\"event\":\"sbi-supervise-{event}\",\"pid\":{pid},\"routed\":{routed},\"cmd\":\"{esc}\"}}"
    );
}

/// Read an env var, returning `Some` only when present and non-empty.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// Issue an atomic `AllowlistMatchConsume` RPC to the server-owned allowlist at
/// `socket` for `cmd_string`. Returns `true` iff the service matched (and
/// consumed) an entry → route. FAILS SAFE to `false` (run Local) on any error.
///
/// This mirrors the shim's `passthrough.rs::match_and_consume_rpc` verbatim: a
/// plain blocking `UnixStream` with read/write timeouts and the shared
/// `ah-command-trace-proto` SSZ framing — no async runtime, one round-trip.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn match_and_consume_rpc(socket: &str, cmd_string: &str) -> bool {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;

    let request = ah_command_trace_proto::Request::AllowlistMatchConsume(
        ah_command_trace_proto::AllowlistMatchConsume {
            command: cmd_string.as_bytes().to_vec(),
        },
    );
    let payload = ah_command_trace_proto::encode_ssz(&request);
    let Ok(len) = u32::try_from(payload.len()) else {
        return false;
    };

    let attempt = || -> std::io::Result<bool> {
        let mut stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(ALLOWLIST_RPC_TIMEOUT))?;
        stream.set_write_timeout(Some(ALLOWLIST_RPC_TIMEOUT))?;

        stream.write_all(&len.to_le_bytes())?;
        stream.write_all(&payload)?;
        stream.flush()?;

        let mut resp_len_buf = [0u8; 4];
        stream.read_exact(&mut resp_len_buf)?;
        let resp_len = u32::from_le_bytes(resp_len_buf) as usize;
        if resp_len > 64 * 1024 {
            return Ok(false);
        }
        let mut resp_buf = vec![0u8; resp_len];
        stream.read_exact(&mut resp_buf)?;

        match ah_command_trace_proto::decode_ssz::<ah_command_trace_proto::Response>(&resp_buf) {
            Ok(ah_command_trace_proto::Response::AllowlistMatchConsume(r)) => Ok(r.route),
            _ => Ok(false),
        }
    };

    match attempt() {
        Ok(route) => route,
        Err(error) => {
            tracing::debug!(
                socket,
                error = %error,
                "static-supervise: allowlist RPC failed — running exec LOCAL (fail-safe)"
            );
            false
        }
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    test
))]
mod tests {
    use super::*;
    use ah_static_inject::{ExecDecision, ExecEvent, ExecPolicy};

    fn policy() -> RoutePolicy {
        RoutePolicy {
            ah_path: PathBuf::from("/opt/ah"),
            session_socket: Some("/tmp/sess.sock".to_string()),
            parent_socket: None,
            headless: true,
            allowlist_socket: Some("/tmp/allow.sock".to_string()),
        }
    }

    /// The mirrored Route argv matches the shim's exactly: real program = the
    /// exec PATHNAME, original argv[1..] preserved, `--headless` present when
    /// remote routing is active, and the shared renderer's `--cmd`.
    #[test]
    #[serial_test::parallel(env)]
    fn route_argv_mirrors_shim() {
        let p = policy();
        let path = "/usr/bin/bash";
        let argv = vec![
            "sh".to_string(), // spoofed argv[0] — must be DROPPED in favor of path
            "-c".to_string(),
            "printf x > m; cat m".to_string(),
        ];
        let effective: Vec<Vec<u8>> = std::iter::once(path.as_bytes().to_vec())
            .chain(argv.iter().skip(1).map(|a| a.as_bytes().to_vec()))
            .collect();
        let cmd = ah_cmdtrace_allowlist::render_cmd_string(&effective);
        let out = p.route_argv(path, &argv, &cmd).expect("route argv");
        assert_eq!(
            out,
            vec![
                "/opt/ah",
                "agent",
                "record",
                "--passthrough",
                "--cmd",
                &cmd,
                "--session-socket",
                "/tmp/sess.sock",
                "--headless",
                "--",
                "/usr/bin/bash", // real program, not "sh"
                "-c",
                "printf x > m; cat m",
            ]
        );
    }

    /// A missing session socket fails safe to Local (no route argv).
    #[test]
    #[serial_test::parallel(env)]
    fn route_argv_requires_session_socket() {
        let mut p = policy();
        p.session_socket = None;
        assert!(p.route_argv("/bin/true", &["true".to_string()], "true").is_none());
    }

    /// With no allowlist socket the policy runs the exec Local (never
    /// route-everything on a misconfigured supervisor).
    #[test]
    #[serial_test::parallel(env)]
    fn no_allowlist_socket_is_local() {
        let mut p = policy();
        p.allowlist_socket = None;
        let ev = ExecEvent {
            pid: 1,
            is_execveat: false,
            path: "/bin/sh".to_string(),
            argv: vec!["sh".to_string(), "-c".to_string(), "echo hi".to_string()],
        };
        assert!(matches!(p.decide(&ev), ExecDecision::Local));
    }
}

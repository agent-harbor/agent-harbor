// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Command-exec service for the remote-session daemon (SSH-Remote-Sessions M3).
//!
//! This is the *server* side of the command-execution channel described in
//! `specs/SSH-Remote-Sessions.md` §4.5. A local passthrough recorder
//! (`ah_recorder::passthrough_recorder::PtySource::Remote`) connects to the
//! command-exec socket and sends a single
//! [`ah_recorder::command_exec::SpawnRequest`]; this service:
//!
//! 1. allocates a PTY and launches the child using the *same*
//!    [`ah_recorder::PtyRecorder`] backend the local passthrough recorder uses;
//! 2. launches the child with the **loopback FS interpose shim** pointed at the
//!    daemon's own (local) FS socket, so the remote child's file I/O shares the
//!    agent's `FsCore` over a fast same-machine socket — *normal* FD-passing
//!    interpose, **not** `AGENTHARBORFS_INTERPOSE_REMOTE` (§4.6);
//! 3. replies with a [`ah_recorder::command_exec::SpawnAck`];
//! 4. relays the PTY event stream as
//!    [`ah_core::task_manager_wire::TaskManagerMessage`] frames (`PtyData`,
//!    `PtyResize`, terminal `PtyExit`) back to the client, and applies the
//!    client's `InjectInput` / `PtyResize` / `Signal` frames to the PTY.
//!
//! ## Command-trace shim decision (§4.5 "both shims")
//!
//! The spec asks for *both* shims on the remote child. For M3 we inject **only
//! the FS interpose shim** against the loopback FS socket — the must-have for
//! consistency. The command-trace shim is intentionally **not** injected on the
//! remote child: this service *is* the command-execution endpoint, so a child
//! that re-intercepted its own grandchildren would forward them straight back to
//! this same service over the loopback command-exec socket, an unbounded
//! self-recursion (every `sh -c` inside the command would re-enter the PTY
//! service). Re-enabling nested command tracing safely requires a re-entry guard
//! that is out of M3 scope; it is deferred to a later milestone. The FS
//! interpose shim has no such hazard (it terminates at `FsCore`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_core::task_manager_wire::{PtyExitSignalPayload, TaskManagerMessage};
use ah_recorder::command_exec::{SpawnAck, SpawnRequest};
use ah_recorder::{PtyEvent, PtyRecorder, PtyRecorderConfig};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

use crate::ChildRegistry;

const COMPONENT: &str = "ah-remote-session-daemon::command-exec";

/// Maximum number of times [`spawn_child_under_pty_with_retry`] retries a
/// transient PTY-spawn failure before giving up and surfacing the error to the
/// client. Small enough that a genuinely-bad command fails fast, large enough to
/// ride out a burst of load-induced `openpty`/`fork` failures.
const MAX_PTY_SPAWN_ATTEMPTS: u32 = 5;

/// Resolve a command-exec request cwd in the remote daemon's path namespace.
///
/// An omitted cwd uses the session's resolved remote `--workdir`. ACP agents
/// may send a workspace-relative cwd, which must be joined to that same remote
/// default rather than interpreted relative to the daemon launcher. Absolute
/// request paths remain explicit overrides.
fn resolve_command_cwd(requested: Option<&str>, default_cwd: Option<&Path>) -> Option<PathBuf> {
    match requested.map(PathBuf::from) {
        Some(requested) if requested.is_relative() => {
            default_cwd.map(|default| default.join(&requested)).or(Some(requested))
        }
        Some(requested) => Some(requested),
        None => default_cwd.map(Path::to_path_buf),
    }
}

const COMMAND_EXEC_DROP_ENV_KEYS: &[&str] = &[
    "AH_CMDTRACE_SESSION_SOCKET",
    "AH_CMDTRACE_PARENT_SOCKET",
    "AH_CMDTRACE_PASSTHROUGH",
    "AH_CMDTRACE_AH_PATH",
    "AH_CMDTRACE_ALLOWLIST_SOCKET",
    "AH_CMDTRACE_SKIP_REWRITE",
    "AH_CMDTRACE_DISABLE_SHIM",
    "AH_CMDTRACE_HIDE_PRELOAD_ENV",
    "AH_CMDTRACE_HIDE_PRELOAD_SKIP_COUNT",
    "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION",
    "AH_CMDTRACE_CONNECT_REDIRECTS",
    "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS",
    "AH_CMDTRACE_CONNECT_REDIRECT_SHIM",
    "AH_CMDTRACE_CONNECT_REDIRECT_DEBUG",
    "AH_CMDTRACE_CONNECT_REDIRECT_LOG",
    "AH_NODE_CONNECT_REDIRECTS",
    "AH_NODE_CONNECT_REDIRECT_DEBUG",
    "AH_NODE_CONNECT_REDIRECT_LOG",
    "AH_REQUEST_CAPTURE",
    "AH_REQUEST_CAPTURE_ACTIVE",
    "AH_REQUEST_CAPTURE_OUT_DIR",
    "AH_REQUEST_CAPTURE_CODEX_API_KEY",
    "AH_RAW_TLS_MITM_OUT_DIR",
];

/// Spawn a child under a PTY, retrying on transient failure with a short capped
/// backoff. See the call site for why this is safe (a failed spawn has no side
/// effects) and necessary (load-induced `openpty`/`fork` failures were failing
/// individual command-exec commands outright, so their markers never landed).
///
/// Backoff between attempts is 25ms, 50ms, 100ms, 200ms … capped at 500ms —
/// short, because a PTY/fork resource shortage clears quickly, and this is on
/// the latency path of an agent's tool command.
async fn spawn_child_under_pty_with_retry(
    program: &str,
    args: &[String],
    config: &PtyRecorderConfig,
) -> anyhow::Result<(PtyRecorder, mpsc::UnboundedReceiver<PtyEvent>)> {
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        match PtyRecorder::spawn(program, args, config.clone()) {
            Ok(pair) => return Ok(pair),
            Err(e) => {
                if attempt >= MAX_PTY_SPAWN_ATTEMPTS {
                    return Err(e);
                }
                warn!(
                    component = COMPONENT,
                    attempt,
                    program = %program,
                    error = %e,
                    "PTY spawn failed transiently; retrying after backoff"
                );
                // Async sleep: never block a tokio worker while backing off.
                let backoff_ms = 25u64 * (1u64 << (attempt - 1).min(4));
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms.min(500))).await;
            }
        }
    }
}

/// Unregisters a spawned child from the daemon's [`ChildRegistry`] when the
/// serve loop ends (child exited or client disconnected), so the registry only
/// ever holds genuinely-live PIDs for the shutdown reaper (M7).
struct ChildReapGuard {
    children: ChildRegistry,
    pid: i32,
}

impl Drop for ChildReapGuard {
    fn drop(&mut self) {
        self.children.unregister(self.pid);
    }
}

/// Environment passed to remote children so their file syscalls interpose to
/// the daemon's loopback FS socket (§4.6).
///
/// In **in-place mode** (the default, SSH-Remote-Sessions §1.1) NO FS shim is
/// injected: the command runs directly on the real remote filesystem, which the
/// agent's forwarded ops also target, so consistency is automatic. Express that
/// with `fs_socket: None` and `fs_shim_path: None` — [`env_entries`] then emits
/// no interpose variables at all.
///
/// [`env_entries`]: LoopbackFsEnv::env_entries
#[derive(Clone, Debug)]
pub struct LoopbackFsEnv {
    /// Absolute path of the daemon's local FS socket (loopback). `None` in
    /// in-place mode, where the child does not interpose at all.
    pub fs_socket: Option<PathBuf>,
    /// Absolute path of the FS interpose shared library to preload. When
    /// `None`, no shim is injected (the child runs without FS interpose — used
    /// in in-place mode, or when no shim is available on the host).
    pub fs_shim_path: Option<PathBuf>,
}

impl LoopbackFsEnv {
    /// Build the `(KEY, VALUE)` env entries that wire a child to the loopback
    /// FS interpose. The shim is preloaded via the platform dynamic-loader var
    /// and `AGENTHARBORFS_INTERPOSE_SOCKET` points at the *local* FS socket, so the
    /// child shares the agent's `FsCore` over a fast same-machine socket with no
    /// network round-trip (§4.6 consistency).
    ///
    /// **Mode:** the entries set `AGENTHARBORFS_INTERPOSE_REMOTE=1` (FD-less mode).
    /// The original §4.6 sketch envisioned *normal FD-passing* loopback
    /// interpose, but the unified `ah-remote-session-daemon` serves its single
    /// `FsCore` to *every* FS client in FD-less remote mode (it refuses any
    /// handshake without the `remote` capability). FD-less mode over the
    /// loopback socket preserves the must-have — a single shared `FsCore`
    /// reached locally — and is what lets the remote child and the agent's
    /// forwarded FS observe one another's writes. (The FD-passing variant was a
    /// performance note, not a correctness requirement; it can be revisited if
    /// the daemon ever offers a dual-mode FS listener.)
    pub fn env_entries(&self) -> Vec<(String, String)> {
        // In-place mode: no socket and no shim → no interpose at all. The child
        // runs directly against the real remote filesystem (§1.1).
        let Some(ref socket) = self.fs_socket else {
            return Vec::new();
        };
        let mut env = Vec::new();
        env.push((
            "AGENTHARBORFS_INTERPOSE_SOCKET".to_string(),
            socket.display().to_string(),
        ));
        // FD-less mode: matches the remote-session daemon's uniform FS service.
        env.push((
            "AGENTHARBORFS_INTERPOSE_REMOTE".to_string(),
            "1".to_string(),
        ));
        // Serve every path through the interpose so the child's writes land in
        // the shared FsCore (the daemon's session enforces real authz).
        env.push((
            "AGENTHARBORFS_INTERPOSE_ALLOWLIST".to_string(),
            "*".to_string(),
        ));
        if let Some(ref shim) = self.fs_shim_path {
            #[cfg(target_os = "macos")]
            {
                // macOS's dyld purges DYLD_INSERT_LIBRARIES from the environment
                // whenever a SIP-restricted binary is exec'd. `wrap_argv_with_extra_fds`
                // interposes the restricted `/bin/sh` in front of the real child, so a
                // bare DYLD_INSERT_LIBRARIES here is stripped before the child — the very
                // process that must load the interpose shim — ever runs. Carry the shim
                // path in a non-dyld var that survives the purge; the sh prologue
                // re-exports DYLD_INSERT_LIBRARIES from it right before exec'ing the
                // unrestricted child (see `wrap_argv_with_extra_fds`).
                env.push((
                    "AGENTHARBORFS_INTERPOSE_DYLD".to_string(),
                    shim.display().to_string(),
                ));
                env.push((
                    "DYLD_INSERT_LIBRARIES".to_string(),
                    shim.display().to_string(),
                ));
            }
            #[cfg(not(target_os = "macos"))]
            env.push(("LD_PRELOAD".to_string(), shim.display().to_string()));
        }
        env
    }
}

/// Wrap a routed command's `(program, args)` so the spawned child is guaranteed
/// to see **fd 3** (readable, at immediate EOF) and **fd 4** (writable sink) in
/// addition to the PTY on fds 0/1/2.
///
/// # Why this is needed
///
/// The daemon spawns routed commands under a PTY via `portable-pty`, whose
/// child `pre_exec` unconditionally runs `close_random_fds()` — it enumerates
/// `/proc/self/fd` and `close(2)`s every descriptor numbered ≥ 3 just before
/// `exec`. So there is no way to hand the child pre-opened fds 3/4 from the
/// parent: they would be closed before the target program runs.
///
/// Some agents' shell tools hard-depend on out-of-band fds. cursor's
/// bash-state-continuity harness reads a state snapshot from fd 3
/// (`snap=$(command cat <&3)`) and writes its post-command state to fd 4
/// (`dump_bash_state >&4`); with fd 3 closed on the remote host that leading
/// `&&` chain aborts *before* the actual marker command (`builtin eval "$1"`)
/// ever runs, so the marker never lands. Agents that don't use fds 3/4 (gemini,
/// qwen, claude, goose, codex — which exec self-contained `bash -c '<cmd>'`)
/// simply ignore the two extra descriptors.
///
/// # How
///
/// Re-establish the descriptors from *inside* the child, i.e. **after**
/// `close_random_fds()` has run, by prefixing a tiny POSIX-`sh` prologue that
/// opens fd 3 read-only and fd 4 write-only against `/dev/null`, then `exec`s
/// the original argv (which inherits fds 3/4 across the `exec`):
///
/// ```sh
/// sh -c 'exec 3</dev/null 4>/dev/null; exec "$@"' sh <program> <args...>
/// ```
///
/// fd 3 on `/dev/null` reads immediate EOF (cursor's `cat <&3` yields `snap=""`);
/// fd 4 on `/dev/null` discards writes (`dump_bash_state >&4` is a no-op). The
/// original argv is passed as the shell's positional parameters (`"$@"`), so the
/// command and its arguments are re-exec'd **verbatim** with no quoting hazard.
/// The final `exec` replaces the shell in place, so the target program keeps the
/// same PID (the daemon's tracking/reaping is unaffected).
///
/// `interpose_active` is true when the command-exec child is wired to the
/// daemon's loopback `FsCore` (agentharborfs mode — `LoopbackFsEnv::fs_socket` is
/// `Some`). On macOS that flips the wrapper onto a **non-SIP toolchain** (see
/// [`sip_safe_tools_bin`]): the wrapper shell, an inner shell program, and the
/// child's `PATH` are all pointed at nix `sandbox-tools` binaries so that
/// `DYLD_INSERT_LIBRARIES` survives every exec and the interpose shim actually
/// loads. In-place mode (fs_socket `None`) keeps the stock `/bin/sh` + system
/// tools, since the command runs directly on the real remote FS with no shim.
///
/// Returns the wrapped `(program, args)`. On non-Unix targets `/dev/null` and
/// this fd model don't apply, so the command is returned unchanged.
fn wrap_argv_with_extra_fds(
    program: &str,
    args: &[String],
    interpose_active: bool,
) -> (String, Vec<String>) {
    // Prologue: open fd 3 (read, EOF) and fd 4 (write, sink) from /dev/null,
    // then exec the original argv preserving those descriptors. `"$@"` is the
    // original argv passed positionally after the `sh` argv[0] placeholder.
    #[cfg(target_os = "macos")]
    {
        // macOS's dyld purges DYLD_INSERT_LIBRARIES from the environment whenever
        // a SIP-restricted binary (`/bin/sh`, `/usr/bin/*`, coreutils) is exec'd.
        // For an interposed command the shell that performs the marker I/O AND
        // every coreutil it execs (`cat`, `printf`, `wc`, `head`, `cp`, …) must be
        // NON-SIP, or the shim never loads and the write bypasses FsCore. Resolve
        // a nix `sandbox-tools` toolchain and (a) run the wrapper under its shell,
        // (b) rewrite an inner shell program to it, and (c) prepend its `bin` to
        // PATH so bare coreutils resolve non-SIP too. The AGENTHARBORFS_INTERPOSE_DYLD
        // carrier (set by `LoopbackFsEnv::env_entries`) is re-exported as a
        // belt-and-suspenders in case the wrapper shell is still SIP (no toolchain
        // found). System `wc -c` also pads its output (`   65536`) where GNU's does
        // not, so the non-SIP toolchain additionally keeps command output stable.
        let tools_bin = if interpose_active {
            sip_safe_tools_bin()
        } else {
            None
        };
        let shell = tools_bin
            .as_ref()
            .map(|bin| bin.join("sh"))
            .filter(|sh| sh.exists())
            .map(|sh| sh.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let inner_program = rewrite_inner_program_to_non_sip(program, tools_bin.as_deref());

        let mut prologue = String::from(
            "exec 3</dev/null 4>/dev/null; \
             [ -n \"${AGENTHARBORFS_INTERPOSE_DYLD:-}\" ] && export DYLD_INSERT_LIBRARIES=\"$AGENTHARBORFS_INTERPOSE_DYLD\"; ",
        );
        if let Some(bin) = tools_bin.as_ref() {
            // Nix store paths carry no shell metacharacters, so plain quoting is
            // safe; prepend so the command's bare tools resolve non-SIP first.
            prologue.push_str(&format!("export PATH=\"{}:$PATH\"; ", bin.display()));
        }
        prologue.push_str("exec \"$@\"");

        let mut wrapped_args = Vec::with_capacity(args.len() + 3);
        wrapped_args.push("-c".to_string());
        wrapped_args.push(prologue);
        // argv[0] for the transient shell (conventional placeholder). The next
        // positional ($1) becomes the real program, so `exec "$@"` runs it.
        wrapped_args.push("sh".to_string());
        wrapped_args.push(inner_program);
        wrapped_args.extend_from_slice(args);
        (shell, wrapped_args)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // On Linux LD_PRELOAD survives `/bin/sh`, so no re-export/rewrite is
        // needed and the prologue stays minimal.
        let _ = interpose_active;
        const PROLOGUE: &str = "exec 3</dev/null 4>/dev/null; exec \"$@\"";
        let mut wrapped_args = Vec::with_capacity(args.len() + 3);
        wrapped_args.push("-c".to_string());
        wrapped_args.push(PROLOGUE.to_string());
        wrapped_args.push("sh".to_string());
        wrapped_args.push(program.to_string());
        wrapped_args.extend_from_slice(args);
        ("/bin/sh".to_string(), wrapped_args)
    }
    #[cfg(not(unix))]
    {
        let _ = interpose_active;
        (program.to_string(), args.to_vec())
    }
}

/// Discover a SIP-safe tools directory's `bin/` — the shell + coreutils of a nix
/// `sandbox-tools` package, which live under `/nix/store` (NOT a SIP-protected
/// `/bin`/`/usr/bin` prefix), so `DYLD_INSERT_LIBRARIES` survives their exec.
///
/// The directory is found as every launcher finds the drop-in replacements
/// (`exec_image_compat::sandbox_tools_dir`: `AH_SANDBOX_TOOLS_DIR`, an app
/// bundle's own directory, the directory compiled into this build), then, as
/// `ah-cli`'s `discover_sandbox_tools_dir` does, by scanning `/nix/store`
/// (`exec_image_compat::nix_store_sandbox_tools_dir`), so the daemon resolves
/// the identical toolchain whether or not it inherited the env var. Returns
/// `None` when no such toolchain exists (e.g. a non-nix remote host); the
/// caller then falls back to the stock `/bin/sh`.
#[cfg(target_os = "macos")]
fn sip_safe_tools_bin() -> Option<PathBuf> {
    exec_image_compat::sandbox_tools_dir()
        .or_else(exec_image_compat::nix_store_sandbox_tools_dir)
        .map(|dir| dir.join("bin"))
}

/// Rewrite the routed program to its non-SIP `sandbox-tools` equivalent when it
/// is a shell (or coreutil) that would otherwise resolve to a SIP-protected
/// `/bin`/`/usr/bin` binary and purge `DYLD_INSERT_LIBRARIES` before it runs.
///
/// Only a bare name (PATH-resolved, e.g. ACP's normalized `sh`) or an explicit
/// SIP path (e.g. m7-perf's `/bin/sh`) is rewritten, and only when the equivalent
/// actually exists in the toolchain. A non-SIP absolute program (a freshly-built
/// helper) is left untouched — rewriting it would be wrong and unnecessary.
#[cfg(target_os = "macos")]
fn rewrite_inner_program_to_non_sip(program: &str, tools_bin: Option<&Path>) -> String {
    let Some(bin) = tools_bin else {
        return program.to_string();
    };
    let Some(basename) = Path::new(program).file_name().and_then(|name| name.to_str()) else {
        return program.to_string();
    };
    let is_bare = !program.contains('/');
    let is_sip_path = program.starts_with("/bin/") || program.starts_with("/usr/bin/");
    if is_bare || is_sip_path {
        let candidate = bin.join(basename);
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    program.to_string()
}

fn sanitize_command_exec_child_env(env: &mut Vec<(String, String)>) {
    env.retain(|(key, _)| !command_exec_drop_env_key(key));
    scrub_loader_env(env, "LD_PRELOAD");
    scrub_loader_env(env, "DYLD_INSERT_LIBRARIES");
    scrub_node_options(env);
}

fn command_exec_drop_env_key(key: &str) -> bool {
    COMMAND_EXEC_DROP_ENV_KEYS.contains(&key)
        || key.starts_with("AH_CMDTRACE_CONNECT_REDIRECT")
        || key.starts_with("AH_NODE_CONNECT_REDIRECT")
        || key.starts_with("AH_REQUEST_CAPTURE")
        || key.starts_with("AGENTHARBORFS_INTERPOSE_")
        || key.starts_with("STACKABLE_HOOKS_")
}

fn scrub_loader_env(env: &mut Vec<(String, String)>, key: &str) {
    let Some((_, value)) = env.iter_mut().find(|(env_key, _)| env_key == key) else {
        return;
    };
    let filtered = value
        .split(':')
        .filter(|entry| !entry.trim().is_empty())
        .filter(|entry| !is_agent_harbor_preload_entry(entry))
        .collect::<Vec<_>>()
        .join(":");
    if filtered.is_empty() {
        env.retain(|(env_key, _)| env_key != key);
    } else {
        *value = filtered;
    }
}

fn scrub_node_options(env: &mut Vec<(String, String)>) {
    let Some((_, value)) = env.iter_mut().find(|(key, _)| key == "NODE_OPTIONS") else {
        return;
    };
    let mut scrubbed = Vec::new();
    let mut iter = value.split_whitespace().peekable();
    while let Some(token) = iter.next() {
        if matches!(token, "--require" | "-r") {
            if iter.peek().is_some_and(|next| is_agent_harbor_node_hook(next)) {
                let _ = iter.next();
                continue;
            }
            scrubbed.push(token.to_string());
            continue;
        }
        if let Some(path) = token.strip_prefix("--require=") {
            if is_agent_harbor_node_hook(path) {
                continue;
            }
        }
        if let Some(path) = token.strip_prefix("-r") {
            if !path.is_empty() && is_agent_harbor_node_hook(path) {
                continue;
            }
        }
        if is_agent_harbor_node_hook(token) {
            continue;
        }
        scrubbed.push(token.to_string());
    }
    if scrubbed.is_empty() {
        env.retain(|(key, _)| key != "NODE_OPTIONS");
    } else {
        *value = scrubbed.join(" ");
    }
}

fn is_agent_harbor_node_hook(entry: &str) -> bool {
    let lower = entry.to_ascii_lowercase();
    lower.contains("ah_node_connect_redirect")
        || lower.contains("ah-node-connect-redirect")
        || lower.contains("node_connect_redirect")
}

fn is_agent_harbor_preload_entry(entry: &str) -> bool {
    let lower = entry.to_ascii_lowercase();
    lower.contains("libah_command_trace_shim")
        || lower.contains("ah-command-trace-shim")
        || lower.contains("libagentharborfs_interpose")
        || lower.contains("agentharborfs-interpose-shim")
        || lower.contains("ah_sandbox_interpose")
        || lower.contains("ah-sandbox-interpose")
        || lower.contains("stackable-hooks")
        || lower.contains("stackable_hooks")
}

/// Serve a single command-exec connection to completion.
///
/// `stream` is the accepted (forwarded) connection from the local recorder.
/// `loopback` describes how to wire the spawned child to the daemon's loopback
/// FS socket. This runs the full lifecycle: handshake → spawn → relay → exit.
pub async fn serve_command_exec_connection<S>(stream: S, loopback: LoopbackFsEnv)
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    serve_command_exec_connection_tracked(stream, loopback, ChildRegistry::default(), None, None)
        .await;
}

/// Like [`serve_command_exec_connection`], but registers the spawned child PID
/// in `children` so the daemon's shutdown reaper can guarantee no orphaned
/// remote process survives teardown (M7). The PID is unregistered when the
/// relay ends (child exited or client disconnected).
///
/// `exec_nonce`, when set, is injected into every spawned child's environment as
/// `AH_REMOTE_EXEC_NONCE=<value>`. It is a routing witness: a command that
/// actually executed THROUGH this command-exec service sees the nonce in its
/// environment, whereas a command that bypassed the daemon (ran locally) does
/// not. Loopback tests use it to prove — decisively, even when the "remote" FS
/// is a real local directory — that a marker was produced by a daemon-run child.
/// Production launches leave it `None`, so no nonce is injected.
pub async fn serve_command_exec_connection_tracked<S>(
    stream: S,
    loopback: LoopbackFsEnv,
    children: ChildRegistry,
    default_cwd: Option<PathBuf>,
    exec_nonce: Option<String>,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (mut reader, writer) = tokio::io::split(stream);
    let writer = Arc::new(tokio::sync::Mutex::new(writer));

    // 1. Read the spawn request.
    let req = match SpawnRequest::read_from(&mut reader).await {
        Ok(req) => req,
        Err(e) => {
            warn!(component = COMPONENT, error = %e, "failed to read SpawnRequest; closing");
            return;
        }
    };

    let program = req.program();
    if program.is_empty() {
        let mut w = writer.lock().await;
        let _ = SpawnAck::err("empty argv").write_to(&mut *w).await;
        return;
    }
    let args = req.args();
    // In in-place mode the daemon supplies the resolved `--workdir` as the
    // default cwd so the command acts on the same real FS root the agent's
    // forwarded ops target (§1.1). ACP cwd values may be workspace-relative;
    // resolve those against the REMOTE default here rather than the client's
    // local workspace. An explicit absolute cwd still wins unchanged.
    let cwd = resolve_command_cwd(req.cwd_str().as_deref(), default_cwd.as_deref());

    info!(
        component = COMPONENT,
        program = %program,
        args = ?args,
        "command-exec spawn request received"
    );

    // 2. Build the child env: caller-supplied env first, then the loopback FS
    //    interpose entries on top (the consistency must-have, §4.6). We do NOT
    //    inject the command-trace shim (see module docs: recursion hazard).
    let mut env = req.env_pairs();
    sanitize_command_exec_child_env(&mut env);
    for (k, v) in loopback.env_entries() {
        if let Some(existing) = env.iter_mut().find(|(ek, _)| *ek == k) {
            existing.1 = v;
        } else {
            env.push((k, v));
        }
    }
    // Inject the routing-witness nonce (when configured) into the child env. A
    // command that actually runs THROUGH this service therefore sees
    // `AH_REMOTE_EXEC_NONCE` set; one that bypassed the daemon does not. This is
    // what makes the loopback "lands on real remote FS" tests decisive: the
    // marker they probe contains the nonce IFF a daemon-run child produced it.
    if let Some(ref nonce) = exec_nonce {
        let key = "AH_REMOTE_EXEC_NONCE".to_string();
        if let Some(existing) = env.iter_mut().find(|(ek, _)| *ek == key) {
            existing.1 = nonce.clone();
        } else {
            env.push((key, nonce.clone()));
        }
    }

    // 3. Spawn the child under a PTY using the shared ah-recorder backend.
    //
    // Pass the requested cwd EXPLICITLY on the config (concurrency-safe) rather
    // than mutating the daemon's process-global `current_dir`. This daemon
    // serves many overlapping command-exec connections (e.g. goose forks a Node
    // runtime, git, ripgrep, a persistent shell); a shared `set_current_dir`
    // guard raced across those concurrent spawns — one connection's restore
    // could reset the cwd while another's `spawn_command` was mid-flight,
    // producing spurious "failed to spawn child under PTY" errors under load.
    let pty_config = PtyRecorderConfig {
        cols: req.cols,
        rows: req.rows,
        env_vars: env,
        cwd,
        ..Default::default()
    };

    // Spawn the child under a PTY, retrying a bounded number of times on a
    // transient failure. Under heavy host load `openpty(2)` / the child `fork`
    // can fail momentarily (fd, PTY-slot, thread or memory pressure), surfacing
    // as "Failed to create PTY" / "Failed to spawn command in PTY". Those are
    // transient: the daemon serves many overlapping command-exec connections
    // (an agent like goose forks a Node runtime, git, ripgrep, a persistent
    // shell) and a single unlucky spawn used to fail the whole command — the
    // client saw "remote command-exec spawn failed" and the tool command never
    // ran, so its marker never landed (the M18 SSH real-agent flake). A fresh
    // spawn has no side effects yet, so retrying is safe and idempotent. A
    // genuinely bad command (e.g. ENOENT program) fails every attempt and still
    // surfaces its error to the client after the bounded retries.
    //
    // Wrap the argv so the child sees fd 3 (readable, immediate EOF) and fd 4
    // (writable sink) in addition to the PTY on 0/1/2. `portable-pty`'s child
    // `pre_exec` closes every fd ≥ 3 before exec, so the descriptors must be
    // re-established from inside the child; the wrapper does this via a POSIX-sh
    // prologue that then execs the original argv in place. Commands that don't
    // use fds 3/4 ignore them; cursor's bash-state harness reads/writes them.
    let (spawn_program, spawn_args) =
        wrap_argv_with_extra_fds(&program, &args, loopback.fs_socket.is_some());
    let spawn_result =
        spawn_child_under_pty_with_retry(&spawn_program, &spawn_args, &pty_config).await;
    let (mut recorder, mut event_rx) = match spawn_result {
        Ok(pair) => pair,
        Err(e) => {
            error!(component = COMPONENT, error = %e, "failed to spawn child under PTY");
            let mut w = writer.lock().await;
            let _ = SpawnAck::err(format!("spawn failed: {e}")).write_to(&mut *w).await;
            return;
        }
    };

    let pid = recorder.child_pid().unwrap_or(0);

    // Register the child so a daemon shutdown reaps it (M7); the guard
    // unregisters it once this relay ends (child exited / client gone).
    children.register(pid as i32);
    let _child_guard = ChildReapGuard {
        children: children.clone(),
        pid: pid as i32,
    };

    let pty_writer = recorder.take_writer();
    let (capture_handle, mut child_killer, controller) = recorder.start_capture_and_get_killer();

    // 4. Acknowledge the spawn.
    {
        let mut w = writer.lock().await;
        if let Err(e) = SpawnAck::ok(pid).write_to(&mut *w).await {
            warn!(component = COMPONENT, error = %e, "failed to send SpawnAck; aborting");
            let _ = child_killer.kill();
            return;
        }
    }
    info!(component = COMPONENT, pid, "remote child spawned; relaying");

    // PTY writer shared between the input-forwarding task and nothing else.
    let pty_writer = Arc::new(std::sync::Mutex::new(pty_writer));

    // 5a. Reader task: client → server control frames (input/resize/signal).
    let ctrl_writer = Arc::clone(&pty_writer);
    let ctrl_controller = controller.clone();
    let mut ctrl_killer = child_killer.clone_killer();
    let control_task = tokio::spawn(async move {
        loop {
            match TaskManagerMessage::read_from(&mut reader).await {
                Ok(TaskManagerMessage::InjectInput(bytes)) => {
                    if let Ok(mut guard) = ctrl_writer.lock() {
                        if let Some(ref mut w) = *guard {
                            use std::io::Write;
                            let _ = w.write_all(&bytes);
                            let _ = w.flush();
                        }
                    }
                }
                Ok(TaskManagerMessage::PtyResize((cols, rows))) => {
                    if let Err(e) = ctrl_controller.resize(cols, rows) {
                        debug!(component = COMPONENT, error = %e, "remote PTY resize failed");
                    }
                }
                Ok(TaskManagerMessage::Signal(sig)) => {
                    debug!(
                        component = COMPONENT,
                        sig, "delivering signal to remote child"
                    );
                    // We only have a portable-pty ChildKiller (SIGKILL-style).
                    // Any signal request terminates the child, which is the
                    // semantics the recorder needs for shutdown.
                    let _ = ctrl_killer.kill();
                }
                Ok(_) => {}
                Err(e) => {
                    debug!(component = COMPONENT, error = %e, "command-exec control stream closed");
                    // The client (the local recorder) is gone — e.g. the local
                    // `ah task` was killed. Terminate the remote child now so a
                    // silent command (one producing no output, on which the
                    // relay would otherwise block forever) is not orphaned and
                    // the serve task can complete so the daemon can idle out (M7).
                    let _ = ctrl_killer.kill();
                    // The portable-pty ChildKiller / controlling-terminal SIGHUP
                    // does not reliably reap a child that ignores SIGHUP, so
                    // SIGKILL the child's whole process group directly.
                    #[cfg(unix)]
                    if pid > 0 {
                        // SAFETY: SIGKILL is always safe; a dead PID returns ESRCH.
                        unsafe {
                            libc::kill(-(pid as i32), libc::SIGKILL);
                            libc::kill(pid as i32, libc::SIGKILL);
                        }
                    }
                    break;
                }
            }
        }
    });

    // 5b. Relay PTY events server → client.
    relay_pty_events(&mut event_rx, &writer).await;

    // 6. Teardown.
    control_task.abort();
    let _ = child_killer.kill();
    // Join the capture thread off the async runtime.
    let _ = tokio::task::spawn_blocking(move || {
        let _ = capture_handle.join();
    })
    .await;
    info!(
        component = COMPONENT,
        pid, "command-exec connection complete"
    );
}

/// Drain the PTY event channel and forward each event to the client as a
/// `TaskManagerMessage` frame, terminating on `Exit`.
async fn relay_pty_events<W>(
    event_rx: &mut mpsc::UnboundedReceiver<PtyEvent>,
    writer: &Arc<tokio::sync::Mutex<W>>,
) where
    W: AsyncWrite + Unpin,
{
    while let Some(event) = event_rx.recv().await {
        match event {
            PtyEvent::Data(bytes) => {
                let mut w = writer.lock().await;
                if TaskManagerMessage::PtyData(bytes).write_to(&mut *w).await.is_err() {
                    break;
                }
            }
            PtyEvent::Resize { cols, rows } => {
                let mut w = writer.lock().await;
                if TaskManagerMessage::PtyResize((cols, rows)).write_to(&mut *w).await.is_err() {
                    break;
                }
            }
            PtyEvent::Exit { code, signaled } => {
                let code = code.unwrap_or(u32::MAX);
                let mut w = writer.lock().await;
                // `PtyExit` first, then how the child ended: a recorder that
                // predates `PtyExitSignal` stops reading at `PtyExit`, so the
                // frame after it costs that recorder nothing
                // (`specs/Session-Activity-States.md` § How an execution
                // ends, decision 4). The channel closes after both, when the
                // connection's writer is dropped at teardown.
                if TaskManagerMessage::PtyExit(code).write_to(&mut *w).await.is_ok() {
                    let _ =
                        TaskManagerMessage::PtyExitSignal(PtyExitSignalPayload::for_exit(signaled))
                            .write_to(&mut *w)
                            .await;
                }
                break;
            }
            PtyEvent::Error(err) => {
                warn!(component = COMPONENT, error = %err, "remote PTY error");
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_recorder::{PtyEvent, PtyRecorder, PtyRecorderConfig};

    /// NI-M7 (4), `specs/Session-Activity-States.md` § How an execution
    /// ends, decision 4: the relay writes the exit as `PtyExit` (the code)
    /// and then `PtyExitSignal` (whether it was a signal), in that order, so
    /// a recorder that stops reading at `PtyExit`, as one predating the
    /// frame does, still reads the exit and never sees the frame.
    #[tokio::test]
    async fn test_ni_m7_4_the_relay_sends_the_signal_after_the_exit() {
        use ah_core::task_manager_wire::PTY_EXIT_SIGNAL_VERSION_CURRENT;
        for signaled in [true, false] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            tx.send(PtyEvent::Data(b"out".to_vec())).unwrap();
            tx.send(PtyEvent::Exit {
                code: Some(1),
                signaled,
            })
            .unwrap();
            let writer = Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));
            relay_pty_events(&mut rx, &writer).await;
            let bytes = writer.lock().await.clone();
            let mut frames = Vec::new();
            let mut cursor = std::io::Cursor::new(bytes);
            while let Ok(frame) = TaskManagerMessage::read_from(&mut cursor).await {
                frames.push(frame);
            }
            assert_eq!(
                frames,
                vec![
                    TaskManagerMessage::PtyData(b"out".to_vec()),
                    TaskManagerMessage::PtyExit(1),
                    TaskManagerMessage::PtyExitSignal(PtyExitSignalPayload {
                        version: PTY_EXIT_SIGNAL_VERSION_CURRENT,
                        signaled: u8::from(signaled),
                        signal: 0,
                    }),
                ],
                "signaled = {signaled}"
            );
        }
    }

    #[test]
    fn command_cwd_uses_remote_default_namespace() {
        let default = Path::new("/remote/worktree");

        assert_eq!(
            resolve_command_cwd(None, Some(default)),
            Some(default.to_path_buf())
        );
        assert_eq!(
            resolve_command_cwd(Some("nested/source"), Some(default)),
            Some(default.join("nested/source"))
        );
        assert_eq!(
            resolve_command_cwd(Some("/explicit/remote/path"), Some(default)),
            Some(PathBuf::from("/explicit/remote/path"))
        );
        assert_eq!(
            resolve_command_cwd(Some("relative-without-default"), None),
            Some(PathBuf::from("relative-without-default"))
        );
    }

    #[test]
    fn command_exec_child_env_drops_inherited_interposition_state() {
        let mut env = vec![
            ("KEEP".to_string(), "value".to_string()),
            (
                "AH_CMDTRACE_SESSION_SOCKET".to_string(),
                "/tmp/session.sock".to_string(),
            ),
            (
                "AH_CMDTRACE_CONNECT_REDIRECTS".to_string(),
                "api.example.test=127.0.0.1:443".to_string(),
            ),
            (
                "AH_CMDTRACE_CONNECT_REDIRECT_HOSTS".to_string(),
                "api.example.test:443=127.0.0.1:4000".to_string(),
            ),
            ("AH_NODE_CONNECT_REDIRECTS".to_string(), "rules".to_string()),
            ("AH_REQUEST_CAPTURE_ACTIVE".to_string(), "1".to_string()),
            (
                "AGENTHARBORFS_INTERPOSE_SOCKET".to_string(),
                "/tmp/local-fs.sock".to_string(),
            ),
            ("STACKABLE_HOOKS_LOG".to_string(), "1".to_string()),
        ];

        sanitize_command_exec_child_env(&mut env);

        assert_eq!(env, vec![("KEEP".to_string(), "value".to_string())]);
    }

    #[test]
    fn command_exec_child_env_strips_only_agent_harbor_loader_entries() {
        let mut env = vec![
            (
                "LD_PRELOAD".to_string(),
                "/opt/user/libcustom.so:/nix/store/x-libah_command_trace_shim.so:/nix/store/y-agentharborfs-interpose-shim.so:/nix/store/z-stackable-hooks.so".to_string(),
            ),
            (
                "DYLD_INSERT_LIBRARIES".to_string(),
                "/opt/user/libcustom.dylib:/nix/store/x-ah-sandbox-interpose.dylib".to_string(),
            ),
            (
                "NODE_OPTIONS".to_string(),
                "--require /nix/store/x-ah_node_connect_redirect.cjs --max-old-space-size=512 --require=/opt/user/hook.cjs".to_string(),
            ),
        ];

        sanitize_command_exec_child_env(&mut env);

        assert_eq!(
            env.iter().find(|(key, _)| key == "LD_PRELOAD").map(|(_, value)| value.as_str()),
            Some("/opt/user/libcustom.so")
        );
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "DYLD_INSERT_LIBRARIES")
                .map(|(_, value)| value.as_str()),
            Some("/opt/user/libcustom.dylib")
        );
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "NODE_OPTIONS")
                .map(|(_, value)| value.as_str()),
            Some("--max-old-space-size=512 --require=/opt/user/hook.cjs")
        );
    }

    #[test]
    fn command_exec_child_env_removes_empty_sanitized_loader_vars() {
        let mut env = vec![
            (
                "LD_PRELOAD".to_string(),
                "/nix/store/x-libah_command_trace_shim.so".to_string(),
            ),
            (
                "NODE_OPTIONS".to_string(),
                "--require=/nix/store/x-ah_node_connect_redirect.cjs".to_string(),
            ),
        ];

        sanitize_command_exec_child_env(&mut env);

        assert!(env.iter().all(|(key, _)| key != "LD_PRELOAD"));
        assert!(env.iter().all(|(key, _)| key != "NODE_OPTIONS"));
    }

    /// The wrapper must produce a `/bin/sh -c <prologue> sh <program> <args...>`
    /// argv so the original command is re-exec'd verbatim (no quoting hazard)
    /// with fds 3/4 established by the prologue.
    #[test]
    fn wrap_argv_shape_preserves_original_argv_verbatim() {
        // In-place mode (interpose_active = false) keeps the stock `/bin/sh`
        // wrapper on every platform and passes the original argv verbatim.
        let (prog, args) = wrap_argv_with_extra_fds(
            "bash",
            &[
                "-O".to_string(),
                "extglob".to_string(),
                "-c".to_string(),
                "printf hi".to_string(),
                "--".to_string(),
                "arg with spaces".to_string(),
            ],
            false,
        );
        assert_eq!(prog, "/bin/sh");
        assert_eq!(args[0], "-c");
        assert!(args[1].contains("exec 3</dev/null 4>/dev/null"));
        assert!(args[1].contains("exec \"$@\""));
        assert_eq!(args[2], "sh"); // shell argv[0] placeholder
        assert_eq!(args[3], "bash"); // original program becomes $1
        // Original args preserved verbatim as later positionals — including the
        // whitespace-bearing one, proving no re-quoting/splitting.
        assert_eq!(
            &args[4..],
            &["-O", "extglob", "-c", "printf hi", "--", "arg with spaces"]
        );
    }

    /// Drive a real PTY spawn through the wrapper and assert the child sees fd 3
    /// at immediate EOF and fd 4 as a writable sink — exactly what cursor's
    /// bash-state harness needs. Mirrors cursor's pattern: read fd 3 into a var
    /// (must be empty), write to fd 4 (must succeed), then run the real command.
    #[test]
    fn wrapped_child_observes_fd3_eof_and_fd4_sink() {
        // cursor-shaped harness: `snap=$(cat <&3)` must yield empty, the write to
        // fd 4 must succeed, and only then does the marker (`echo MARKER:$snap:`)
        // run. If fd 3 were closed, `cat <&3` fails and (with `&&`) the marker is
        // skipped — the exact failure this change fixes.
        let harness = "snap=$(cat <&3) && echo state >&4 && echo \"MARKER:${snap}:done\"";
        let (prog, args) =
            wrap_argv_with_extra_fds("bash", &["-c".to_string(), harness.to_string()], false);

        let config = PtyRecorderConfig::default();
        let (recorder, mut rx) =
            PtyRecorder::spawn(&prog, &args, config).expect("spawn wrapped child under PTY");
        let capture = recorder.start_capture();

        let mut out = Vec::new();
        while let Some(ev) = rx.blocking_recv() {
            if let PtyEvent::Data(d) = ev {
                out.extend_from_slice(&d);
            }
        }
        let _ = capture.join();
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("MARKER::done"),
            "wrapped child must run the marker with empty fd-3 snapshot; got PTY output {text:?}"
        );
    }

    /// The daemon's toolchain is the launchers' replacement directory
    /// (`exec_image_compat::sandbox_tools_dir`), and its `bin/`: one lookup,
    /// so the daemon and the agents' launchers never disagree on which
    /// toolchain stands in for the protected binaries.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_toolchain_is_the_launchers_replacement_directory() {
        let Some(dir) = exec_image_compat::sandbox_tools_dir() else {
            // Then only the store scan can supply one.
            assert_eq!(
                sip_safe_tools_bin(),
                exec_image_compat::nix_store_sandbox_tools_dir().map(|dir| dir.join("bin"))
            );
            return;
        };
        assert_eq!(sip_safe_tools_bin(), Some(dir.join("bin")));
    }

    /// On macOS an interposed command (`interpose_active = true`) must be wrapped
    /// under a NON-SIP shell and prepend the non-SIP toolchain to PATH, so
    /// `DYLD_INSERT_LIBRARIES` survives every exec and the interpose shim loads.
    /// An inner `/bin/sh` program is rewritten to the toolchain shell. Gated on a
    /// discoverable `sandbox-tools` toolchain (always present in the dev shell via
    /// `AH_SANDBOX_TOOLS_DIR`); skips cleanly if none is available.
    #[cfg(target_os = "macos")]
    #[test]
    fn wrap_argv_uses_non_sip_toolchain_when_interposed() {
        let Some(tools_bin) = sip_safe_tools_bin() else {
            tracing::warn!("no sandbox-tools toolchain discoverable; skipping");
            return;
        };
        let tools_bin_str = tools_bin.display().to_string();

        let (prog, args) = wrap_argv_with_extra_fds(
            "/bin/sh",
            &["-c".to_string(), "printf hi".to_string()],
            true,
        );

        // Wrapper shell is the non-SIP toolchain `sh`, never SIP `/bin/sh`.
        assert_eq!(prog, tools_bin.join("sh").to_string_lossy());
        // Prologue re-exports the DYLD carrier and prepends the toolchain to PATH.
        assert!(args[1].contains("DYLD_INSERT_LIBRARIES=\"$AGENTHARBORFS_INTERPOSE_DYLD\""));
        assert!(
            args[1].contains(&format!("export PATH=\"{tools_bin_str}:$PATH\"")),
            "prologue must prepend the non-SIP toolchain to PATH; got {:?}",
            args[1]
        );
        // The inner SIP `/bin/sh` program is rewritten to the toolchain shell.
        assert_eq!(args[2], "sh"); // argv[0] placeholder
        assert_eq!(args[3], tools_bin.join("sh").to_string_lossy());
        assert_eq!(&args[4..], &["-c", "printf hi"]);

        // A non-SIP absolute program (e.g. a built helper) is left untouched.
        assert_eq!(
            rewrite_inner_program_to_non_sip("/opt/build/agentharborfs-helper", Some(&tools_bin)),
            "/opt/build/agentharborfs-helper"
        );
    }
}

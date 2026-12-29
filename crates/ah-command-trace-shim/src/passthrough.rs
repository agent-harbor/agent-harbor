// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//! Passthrough recorder rewrite helpers (Milestone 5 scaffold).
//!
//! When enabled via `AH_CMDTRACE_PASSTHROUGH=1`, exec/posix_spawn calls are
//! rewritten so the requested command is launched through
//! `ah agent record --passthrough ...` with the recorder sockets supplied by
//! environment. The rewrite is fail-open: if configuration is incomplete or a
//! string cannot be represented as a C string, we simply return `None` and let
//! the original exec proceed unmodified. A `AH_CMDTRACE_SKIP_REWRITE=1` guard
//! prevents recursive rewriting once the wrapper is active.

use std::{
    ffi::{CStr, CString},
    io::Write as _,
    os::raw::c_char,
};

extern "C" {
    #[allow(improper_ctypes)]
    static mut environ: *mut *mut c_char;
}

/// Environment keys controlling passthrough rewrite.
const ENV_PASSTHROUGH: &str = "AH_CMDTRACE_PASSTHROUGH";
const ENV_SKIP: &str = "AH_CMDTRACE_SKIP_REWRITE";
/// Test-only decisiveness hatch. When truthy, the shim performs NO passthrough
/// rewrite regardless of how it was loaded (LD_PRELOAD injection or
/// auto-propagation from a parent recorder), so an agent's self-exec'd command
/// runs locally and is NOT forwarded to any remote command-exec service. Never
/// set in production; the remote-agent matrix's negative test sets it to prove
/// its nonce-backed "lands on real remote FS" assertion is decisive (the marker
/// then lacks the daemon-injected nonce because the command bypassed the daemon).
const ENV_DISABLE_SHIM: &str = "AH_CMDTRACE_DISABLE_SHIM";
const ENV_SESSION_SOCKET: &str = "AH_CMDTRACE_SESSION_SOCKET";
const ENV_PARENT_SOCKET: &str = "AH_CMDTRACE_PARENT_SOCKET";
const ENV_AH_PATH: &str = "AH_CMDTRACE_AH_PATH";
/// SSH-Remote-Sessions in-place command-exec socket. When present, the agent's
/// launched command must be forwarded to the remote daemon's command-exec
/// service (the selection hook in `crates/ah-tui/src/record.rs`). That hook
/// only runs on the headless passthrough-recorder path, so under remote routing
/// the rewrite emits `--headless`. @spec specs/SSH-Remote-Sessions.md §4.5
const ENV_REMOTE_COMMAND_EXEC_SOCKET: &str = "AH_REMOTE_COMMAND_EXEC_SOCKET";

/// SSH-Remote-Sessions per-command allowlist SERVICE socket (M20). When set to a
/// unix-socket path, the shim runs in *allowlist mode* backed by the server-owned
/// allowlist: at each exec decision it issues an atomic `AllowlistMatchConsume`
/// RPC to this socket (`ah-command-trace-proto`). On a hit the server removes the
/// entry (consume-on-match) and answers Route; the shim then rewrite-routes that
/// one exec to the remote command-exec service. Every other exec (and any RPC
/// failure/absence) runs LOCALLY — fail-safe (never route-everything on error).
/// This is the SOLE allowlist transport (the legacy file transport
/// `AH_CMDTRACE_ALLOWLIST_FILE` was retired in M20). Writers — the ACP client and
/// the LLM API proxy — `AllowlistInsert` each declared tool command into the same
/// service BEFORE the agent self-execs it. @spec
/// specs/Proxy-Driven-Command-Routing.md
const ENV_ALLOWLIST_SOCKET: &str = "AH_CMDTRACE_ALLOWLIST_SOCKET";
const ENV_CONNECT_REDIRECT_DEBUG: &str = "AH_CMDTRACE_CONNECT_REDIRECT_DEBUG";
const ENV_CONNECT_REDIRECT_LOG: &str = "AH_CMDTRACE_CONNECT_REDIRECT_LOG";

/// Environment keys controlling sudo-interception rewrite (Sudo-Broker M7).
///
/// When the broker is armed it exports `AH_SUDO_SOCKET` (the broker socket) into
/// the agent's environment; the PATH shim already routes a bare `sudo` to the
/// broker client. This interpose layer is the HARDENING fallback that catches an
/// agent which bypasses the PATH shim by exec'ing an elevation binary at an
/// absolute path (e.g. `/usr/bin/sudo`, `/run/wrappers/bin/sudo`). When armed,
/// such an exec is rewritten to `<broker-client> client <args...>` so it is
/// still routed to the broker, policy-checked, and run/denied accordingly.
const ENV_SUDO_INTERCEPT: &str = "AH_SUDO_INTERCEPT";
const ENV_SUDO_SOCKET: &str = "AH_SUDO_SOCKET";
const ENV_SUDO_BROKER_CLIENT: &str = "AH_SUDO_BROKER_CLIENT";
/// Guard preventing the broker client (and the real sudo it eventually execs)
/// from being re-intercepted, which would otherwise loop forever.
const ENV_SUDO_INTERCEPT_SKIP: &str = "AH_SUDO_INTERCEPT_SKIP";

/// Parsed configuration for passthrough rewrite.
#[derive(Debug, Clone)]
pub struct PassthroughConfig {
    pub ah_path: CString,
    pub session_socket: CString,
    pub parent_socket: Option<CString>,
    /// Emit `--headless` in the rewritten `ah agent record` invocation. Set when
    /// SSH-Remote-Sessions in-place routing is active
    /// (`AH_REMOTE_COMMAND_EXEC_SOCKET`): the remote command-exec selection hook
    /// lives on the headless passthrough-recorder path, so the rewrite must run
    /// headless for the command to forward to the remote daemon. Off otherwise,
    /// preserving the historical local rewrite byte-for-byte.
    pub headless: bool,

    /// Server-owned allowlist SERVICE socket (see [`ENV_ALLOWLIST_SOCKET`]). When
    /// `Some`, allowlist mode is ON and routing decisions go through an atomic
    /// `AllowlistMatchConsume` RPC to this socket (consume-on-match). This is the
    /// SOLE allowlist transport (the legacy file transport was retired in M20).
    pub allowlist_socket: Option<CString>,
}

impl PassthroughConfig {
    /// Build configuration from the current process environment.
    /// Returns `None` when passthrough is disabled or misconfigured.
    ///
    /// Consumes the one-shot `AH_CMDTRACE_PASSTHROUGH` marker (see
    /// [`from_env_impl`]). Use this from the `execve`-family hooks, where the
    /// calling process is about to be replaced by the exec, so the removal has
    /// no lasting effect on a surviving process environment.
    pub fn from_env() -> Option<Self> {
        Self::from_env_impl(true)
    }

    /// Like [`from_env`](Self::from_env) but does NOT consume (remove) the
    /// `AH_CMDTRACE_PASSTHROUGH` marker from the current process environment.
    ///
    /// Used by the `posix_spawn`/`posix_spawnp` hooks under SSH-Remote-Sessions
    /// in-place routing. Those hooks run in the **parent** process, which —
    /// unlike the `execve` family — survives the spawn. Some real agents (e.g.
    /// codex) are long-lived processes that launch EVERY tool command via
    /// `posix_spawn` from the same parent; consuming the marker on the parent's
    /// first spawn (often an unrelated startup probe such as `lsb_release`)
    /// would strip passthrough from all later spawns, so the actual tool command
    /// would run locally instead of being rewritten to `ah agent record
    /// --passthrough` and routed to the remote command-exec service. Keeping the
    /// marker is safe: re-wrap protection does not depend on the removal —
    /// [`rewrite`](Self::rewrite) injects `AH_CMDTRACE_SKIP_REWRITE=1` into each
    /// rewritten child's env and [`is_already_wrapped`] guards the argv.
    pub fn from_env_keep_marker() -> Option<Self> {
        Self::from_env_impl(false)
    }

    /// Shared body for [`from_env`](Self::from_env) /
    /// [`from_env_keep_marker`](Self::from_env_keep_marker). When
    /// `consume_marker` is true the one-shot `AH_CMDTRACE_PASSTHROUGH` flag is
    /// removed from the current process environment.
    fn from_env_impl(consume_marker: bool) -> Option<Self> {
        // Test-only decisiveness hatch: fully disable the passthrough rewrite so
        // the command runs locally (uninterceptable), bypassing remote routing.
        if is_truthy(crate::fork_window::var(ENV_DISABLE_SHIM).as_deref()) {
            passthrough_debug_log("config-disabled", None);
            return None;
        }
        let passthrough =
            is_truthy(crate::fork_window::var(ENV_PASSTHROUGH).as_deref().or(Some("0")));
        if !passthrough {
            passthrough_debug_log("config-no-passthrough", None);
            return None;
        }

        // Allowlist mode detection (read here so we can gate marker consumption on
        // it). In allowlist mode the marker MUST survive every exec: a self-exec
        // agent (claude) issues MANY execs from the same process tree — its Node
        // runtime, git, ripgrep, the persistent shell, and finally the declared
        // tool command. Only the tool command matches the allowlist; if the
        // one-shot marker were consumed on any earlier (non-allowlisted) exec, it
        // would be gone by the time the tool command runs and the rewrite would
        // never fire. So we DO NOT consume the marker when allowlist mode is
        // active. NOTE: consume-on-match (M20 step 2) consumes the ALLOWLIST ENTRY
        // server-side when the tool command routes — NOT this process-env marker.
        // The marker still gates whether the shim even evaluates each exec, so it
        // must persist across all of the agent's execs (and, for multiple tool
        // calls, each gets its own inserted entry consumed exactly once).
        //
        // Allowlist mode is active when the service socket
        // (`ENV_ALLOWLIST_SOCKET`) is configured.
        let allowlist_env = crate::fork_window::var_os(ENV_ALLOWLIST_SOCKET);
        if is_truthy(crate::fork_window::var(ENV_SKIP).as_deref()) {
            if allowlist_env.is_some() && current_executable_is_not_ah() {
                crate::fork_window::remove_var(ENV_SKIP);
                passthrough_debug_log("cleared-stale-skip-guard", None);
            } else {
                passthrough_debug_log(
                    "config-skip-guard",
                    Some(&format!(
                        "\"allowlist_env\":{},\"exe\":\"{}\"",
                        allowlist_env.is_some(),
                        current_executable_for_log()
                    )),
                );
                return None;
            }
        }

        // Prevent the marker from leaking into grandchildren; once we decide to run
        // in passthrough mode inside the agent process, clear the flag so indirect
        // children fall back to capture-only semantics. Skipped in allowlist mode
        // (see above) so the marker persists across the agent's many execs.
        if consume_marker && allowlist_env.is_none() {
            crate::fork_window::remove_var(ENV_PASSTHROUGH);
        }

        let Some(session) = crate::fork_window::var(ENV_SESSION_SOCKET) else {
            passthrough_debug_log("config-missing-session-socket", None);
            return None;
        };
        let ah = crate::fork_window::var(ENV_AH_PATH).unwrap_or_else(|| "ah".into());

        let Some(ah_path) = CString::new(ah).ok() else {
            passthrough_debug_log("config-invalid-ah-path", None);
            return None;
        };
        let Some(session_socket) = CString::new(session).ok() else {
            passthrough_debug_log("config-invalid-session-socket", None);
            return None;
        };
        let parent_socket =
            crate::fork_window::var(ENV_PARENT_SOCKET).and_then(|p| CString::new(p).ok());

        // Under SSH-Remote-Sessions in-place routing the rewrite must run headless
        // so it reaches the remote command-exec selection hook (see
        // `ENV_REMOTE_COMMAND_EXEC_SOCKET`).
        let headless = crate::fork_window::var_os(ENV_REMOTE_COMMAND_EXEC_SOCKET)
            .is_some_and(|v| !v.is_empty());

        // Allowlist mode transport: the server-owned allowlist SERVICE. We capture
        // the socket path (cheap) and defer the actual routing decision to a
        // per-exec `AllowlistMatchConsume` RPC (see `command_is_allowed`), which the
        // server answers atomically with consume-on-match.
        let allowlist_socket =
            crate::fork_window::var(ENV_ALLOWLIST_SOCKET).and_then(|p| CString::new(p).ok());

        passthrough_debug_log(
            "config-ready",
            Some(&format!(
                "\"headless\":{},\"allowlist_socket\":{}",
                headless,
                allowlist_socket.is_some(),
            )),
        );

        Some(Self {
            ah_path,
            session_socket,
            parent_socket,
            headless,
            allowlist_socket,
        })
    }

    /// Whether allowlist mode is active. In allowlist mode the shim rewrite-routes
    /// ONLY matching execs; every other exec runs local.
    fn allowlist_mode(&self) -> bool {
        self.allowlist_socket.is_some()
    }

    /// Whether `cmd_string` (the rendered exec command) is permitted to
    /// rewrite-route to the remote, and — in the service transport —
    /// **consume** the matching allowlist entry as a side effect.
    ///
    /// Precedence:
    /// * service socket present (allowlist mode ON) → issue an atomic
    ///   `AllowlistMatchConsume` RPC to the server-owned allowlist; a hit routes
    ///   AND removes the entry (consume-on-match). Any RPC failure/absence fails
    ///   safe to `false` (Local) — never route-everything on error, and never hang
    ///   the exec (bounded timeout).
    /// * else allowlist mode is OFF → every command is allowed (route-everything;
    ///   used by self-exec agents whose only meaningful execs are their tool
    ///   commands, e.g. codex-acp, and by the native-TUI test fixtures).
    ///
    /// Called exactly once per exec decision (from [`rewrite`](Self::rewrite)),
    /// so the service consumes at most one entry per routed tool command.
    fn command_is_allowed(&self, cmd_string: &str) -> bool {
        match &self.allowlist_socket {
            Some(sock) => match_and_consume_rpc(sock, cmd_string),
            None => true,
        }
    }

    /// Build argv/envp buffers for the rewritten exec. The original argv/envp
    /// pointers are walked to construct the `--cmd` payload while preserving
    /// the existing environment (plus a skip guard to avoid recursion).
    ///
    /// `exec_path` is the real exec TARGET — the `pathname`/`file` argument the
    /// caller passed to `execve`/`execvp`/`posix_spawn` — which is the source of
    /// truth for WHICH program runs. It is used as the reconstructed command's
    /// program (argv[0] slot) instead of the intercepted `argv[0]`, because an
    /// `exec -a`/argv[0]-spoofing wrapper deliberately sets `argv[0]` to a
    /// DIFFERENT name than the real program. cursor-cli's launcher is exactly
    /// this shape: `exec -a "$0" "$NODE_BIN" --use-system-ca "$SCRIPT_DIR/index.js"
    /// "$@"` — i.e. `execve(<node_bin>, ["cursor-agent", "--use-system-ca", …])`.
    /// Reconstructing from `argv[0]` would route `cursor-agent --use-system-ca …`
    /// (cursor's own CLI rejects `--use-system-ca`); reconstructing from
    /// `exec_path` correctly routes `<node_bin> --use-system-ca …`. The routing
    /// protocol renders a single shell command (`--cmd` + the trailing `-- argv`
    /// that becomes the recorder's program/args), so there is no separate slot to
    /// re-spoof argv[0]; the real exec target as program + `argv[1..]` as args is
    /// the correct, general reconstruction for any argv[0]-spoofing launcher.
    /// A null `exec_path` falls back to the intercepted `argv[0]`.
    ///
    /// # Safety
    /// Caller must ensure `exec_path` (when non-null), `argv` and `envp` remain
    /// valid null-terminated C strings/arrays for the duration of this call and
    /// that the resulting buffers are used immediately in an exec/posix_spawn
    /// path without being freed.
    pub unsafe fn rewrite(
        &self,
        exec_path: *const c_char,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> Option<RewriteBuffers> {
        let original_args = collect_args(argv);
        if is_already_wrapped(&original_args) {
            return None;
        }

        // A launch whose OWN environment carries the skip guard is one Agent
        // Harbor marked as not to be rewritten: `ah agent start`'s launch of
        // the capture wrapper, the wrapper's launch of `ah tui acp-client`
        // (both carry the guard so the agent itself runs locally, SSH-Remote-
        // Sessions §4.5). `from_env` sees only the CALLING process's
        // environment, which for a parent-side `posix_spawn` hook is the
        // launcher's, not the launch's: without this check a mark set on the
        // launched program's environment was missed, and on macOS, where Rust
        // launches with `posix_spawn`, `ah agent start` routed the whole agent
        // launch to the remote command-exec service. Allowlist mode keeps its
        // own handling: there a guard in a child's environment is a leak from a
        // denied helper (`env_without_rewrite_skip`), not a mark.
        if !self.allowlist_mode() && envp_carries_skip_guard(envp) {
            passthrough_debug_log("rewrite-skip-child-guard", None);
            return None;
        }

        // Real program = the exec TARGET, not the possibly-spoofed argv[0].
        let program: Vec<u8> = if !exec_path.is_null() {
            CStr::from_ptr(exec_path).to_bytes().to_vec()
        } else if let Some(first) = original_args.first() {
            first.clone()
        } else {
            // No program to run and no argv[0] to fall back to: fail open.
            return None;
        };

        // A path the exec would fail on is not rewritten: the original exec
        // fails as the caller expects (ENOENT / EACCES). Callers that search
        // `PATH` themselves — Python's `subprocess`, `posix_spawnp` emulation,
        // shells — try each `<dir>/<name>` with `execve` and move on to the
        // next directory on failure; rewriting the first, nonexistent
        // candidate made the nested recorder run it and exit 127 instead.
        // A bare name (no `/`) is left to the recorder's own `PATH` search.
        if program.contains(&b'/') && !is_executable_path(&program) {
            passthrough_debug_log(
                "rewrite-skip-not-executable",
                Some(&format!(
                    "\"program\":\"{}\"",
                    json_escape(&String::from_utf8_lossy(&program))
                )),
            );
            return None;
        }

        // Effective argv used for BOTH the telemetry `--cmd` string and the
        // executed trailing `-- argv`: the real program in slot 0, followed by
        // the original argv[1..]. This preserves the arguments the launcher
        // passed while replacing only the spoofed argv[0] with the real target.
        let mut effective_args: Vec<Vec<u8>> = Vec::with_capacity(original_args.len().max(1));
        effective_args.push(program);
        effective_args.extend(original_args.iter().skip(1).cloned());

        let cmd_string = render_cmd_string(&effective_args);

        // Allowlist gate (SSH-Remote-Sessions self-exec agents): when allowlist
        // mode is active, only the agent's DECLARED tool command routes to the
        // remote; its internal helper execs run locally (return None → the caller
        // proceeds with the original, unmodified exec).
        let allowed = self.command_is_allowed(&cmd_string);
        passthrough_debug_log(
            "rewrite-decision",
            Some(&format!(
                "\"allowed\":{},\"headless\":{},\"allowlist_mode\":{},\"cmd\":\"{}\"",
                allowed,
                self.headless,
                self.allowlist_mode(),
                json_escape(&truncate_for_log(&cmd_string, 500))
            )),
        );
        if !allowed {
            return None;
        }

        let mut argv_storage = vec![
            self.ah_path.clone(),
            CString::new("agent").ok()?,
            CString::new("record").ok()?,
            CString::new("--passthrough").ok()?,
            CString::new("--cmd").ok()?,
            CString::new(cmd_string).ok()?,
            CString::new("--session-socket").ok()?,
            self.session_socket.clone(),
        ];
        if self.headless {
            // SSH-Remote-Sessions in-place routing: the remote command-exec
            // selection hook only runs on the headless passthrough-recorder path.
            argv_storage.push(CString::new("--headless").ok()?);
        }
        if let Some(parent) = &self.parent_socket {
            argv_storage.push(CString::new("--parent-recorder-socket").ok()?);
            argv_storage.push(parent.clone());
        }
        // Separator followed by the effective argv (real program + original
        // argv[1..]). This is what `ah agent record` runs as the recorder's
        // program/args (`config.command`/`config.args`) — so the real exec
        // target, not the spoofed argv[0], is what actually executes.
        argv_storage.push(CString::new("--").ok()?);
        for arg in &effective_args {
            argv_storage.push(CString::new(arg.as_slice()).ok()?);
        }

        let mut argv_ptrs: Vec<*const c_char> =
            argv_storage.iter().map(|c| c.as_ptr() as *const c_char).collect();
        argv_ptrs.push(std::ptr::null());

        let mut env_storage = collect_env(envp)
            .into_iter()
            .filter_map(|e| CString::new(e).ok())
            .collect::<Vec<CString>>();
        env_storage.push(CString::new(format!("{ENV_SKIP}=1")).ok()?);

        let mut env_ptrs: Vec<*const c_char> =
            env_storage.iter().map(|c| c.as_ptr() as *const c_char).collect();
        env_ptrs.push(std::ptr::null());

        Some(RewriteBuffers {
            _argv_storage: argv_storage,
            argv_ptrs,
            _env_storage: env_storage,
            env_ptrs,
        })
    }

    /// Build a copy of `envp` with the rewrite recursion guard removed.
    ///
    /// In allowlist mode, denied helper execs intentionally run locally. They
    /// must not carry `AH_CMDTRACE_SKIP_REWRITE` onward, because that guard is
    /// only valid for children that were actually rewritten into `ah agent
    /// record --passthrough`. If a local helper leaks the guard into a later
    /// tool-command process, the shim never evaluates the allowlisted command.
    ///
    /// # Safety
    ///
    /// `envp`, when non-null, must point to a null-terminated environment vector
    /// whose entries remain valid for the duration of this call. A null `envp`
    /// reads the process `environ` pointer with the same requirement.
    pub unsafe fn env_without_rewrite_skip(&self, envp: *const *mut c_char) -> Option<EnvBuffers> {
        if !self.allowlist_mode() {
            return None;
        }

        let mut removed = false;
        let env_storage = collect_env(envp)
            .into_iter()
            .filter_map(|e| {
                if env_key_matches(&e, ENV_SKIP) {
                    removed = true;
                    None
                } else {
                    CString::new(e).ok()
                }
            })
            .collect::<Vec<CString>>();

        if !removed {
            return None;
        }

        let mut env_ptrs: Vec<*const c_char> =
            env_storage.iter().map(|c| c.as_ptr() as *const c_char).collect();
        env_ptrs.push(std::ptr::null());

        passthrough_debug_log("scrubbed-skip-guard", None);

        Some(EnvBuffers {
            _env_storage: env_storage,
            env_ptrs,
        })
    }
}

fn passthrough_debug_log(event: &str, fields: Option<&str>) {
    let path = crate::fork_window::var(ENV_CONNECT_REDIRECT_LOG)
        .filter(|path| !path.trim().is_empty())
        .or_else(|| {
            let enabled = crate::fork_window::var(ENV_CONNECT_REDIRECT_DEBUG)
                .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
                .unwrap_or(false);
            if !enabled {
                return None;
            }
            crate::fork_window::var("AH_RAW_TLS_MITM_OUT_DIR")
                .filter(|outdir| !outdir.trim().is_empty())
                .map(|outdir| format!("{outdir}/native-connect-redirect.log"))
        });
    let Some(path) = path else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) else {
        return;
    };
    let extra = fields
        .filter(|fields| !fields.trim().is_empty())
        .map(|fields| format!(",{fields}"))
        .unwrap_or_default();
    // One `write(2)` per line: the file is shared by every shimmed process of
    // a launch, and `O_APPEND` keeps a single small write whole, while
    // `writeln!` on a `File` may split a line into several writes that
    // another process's line can land between.
    let line = format!(
        "{{\"event\":\"passthrough-{event}\",\"pid\":{}{extra}}}\n",
        std::process::id()
    );
    let _ = file.write_all(line.as_bytes());
}

fn truncate_for_log(value: &str, max_chars: usize) -> String {
    let mut truncated = String::new();
    for (idx, ch) in value.chars().enumerate() {
        if idx >= max_chars {
            truncated.push_str("...");
            return truncated;
        }
        truncated.push(ch);
    }
    truncated
}

fn json_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// Bounded timeout for the per-exec allowlist RPC. Kept small: this runs
/// synchronously on the intercepted exec path, so a dead/slow service must never
/// stall the agent. On timeout (or any other error) the caller fails safe to
/// Local (route nothing).
const ALLOWLIST_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Issue an atomic `AllowlistMatchConsume` RPC to the server-owned allowlist at
/// `socket` for the rendered `cmd_string`. Returns `true` iff the service
/// matched an entry (and consumed it) → route to the remote. FAILS SAFE to
/// `false` (run Local) on any error: socket absent/refused, timeout, short
/// read/write, decode failure, or a non-matching response variant. This
/// preserves the historical "missing allowlist ⇒ route nothing" semantics and
/// guarantees the exec is never hung by a bounded timeout.
///
/// Lean by design: a plain unix socket with read/write timeouts and
/// the existing SSZ proto — no async runtime, no extra dependency, one tiny
/// local round-trip.
#[cfg(unix)]
fn match_and_consume_rpc(socket: &CStr, cmd_string: &str) -> bool {
    use ah_command_trace_client::io_trait::SocketIO as _;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};

    let Ok(path) = socket.to_str() else {
        return false;
    };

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
        // The recorder client's reads and writes, whose timeouts hold also
        // while signals arrive; std's start anew after each one.
        let io = crate::posix::make_shim_io();
        let connected =
            io.connect_within(std::path::Path::new(path), Some(ALLOWLIST_RPC_TIMEOUT))?;
        // SAFETY: a descriptor just opened, owned by nobody else.
        let stream = unsafe { OwnedFd::from_raw_fd(connected) };
        let fd = stream.as_raw_fd();
        io.set_read_timeout(fd, ALLOWLIST_RPC_TIMEOUT)?;
        io.set_write_timeout(fd, ALLOWLIST_RPC_TIMEOUT)?;

        io.write_all(fd, &[&len.to_le_bytes(), payload.as_slice()].concat())?;

        let mut resp_len_buf = [0u8; 4];
        io.read_exact(fd, &mut resp_len_buf)?;
        let resp_len = u32::from_le_bytes(resp_len_buf) as usize;
        // Guard against an absurd length claim wedging the read.
        if resp_len > 64 * 1024 {
            return Ok(false);
        }
        let mut resp_buf = vec![0u8; resp_len];
        io.read_exact(fd, &mut resp_buf)?;

        match ah_command_trace_proto::decode_ssz::<ah_command_trace_proto::Response>(&resp_buf) {
            Ok(ah_command_trace_proto::Response::AllowlistMatchConsume(r)) => Ok(r.route),
            _ => Ok(false),
        }
    };

    match attempt() {
        Ok(route) => route,
        Err(error) => {
            passthrough_debug_log(
                "allowlist-rpc-failed-local",
                Some(&format!(
                    "\"socket\":\"{}\",\"error\":\"{}\",\"cmd\":\"{}\"",
                    json_escape(&truncate_for_log(path, 500)),
                    json_escape(&error.to_string()),
                    json_escape(&truncate_for_log(cmd_string, 500))
                )),
            );
            false
        }
    }
}

/// Non-unix stub: the allowlist service transport is a unix-socket mechanism.
/// Fail safe to Local (route nothing), matching the missing-service semantics.
#[cfg(not(unix))]
fn match_and_consume_rpc(_socket: &CStr, _cmd_string: &str) -> bool {
    false
}

/// The set of elevation-binary basenames the broker intercepts. An exec of any
/// of these at ANY absolute path (or by bare name) is routed to the broker when
/// armed. `pkexec` interception is a documented follow-up; the same
/// canonicalization applies, so it is included here behind the same path-name
/// match.
const ELEVATION_BINARIES: &[&str] = &["sudo"];

/// Parsed configuration for sudo-interception rewrite (Sudo-Broker M7).
#[derive(Debug, Clone)]
pub struct SudoInterceptConfig {
    /// The `ah-sudo-broker` client binary to forward to.
    pub broker_client: CString,
}

impl SudoInterceptConfig {
    /// Build configuration from the current process environment. Returns `None`
    /// when interception is disabled, the broker is not armed, or the broker
    /// client path is unknown.
    ///
    /// Interception is active when BOTH:
    /// * the broker is armed for this session (`AH_SUDO_SOCKET` is set), and
    /// * interception is enabled (`AH_SUDO_INTERCEPT` is truthy), and
    /// * a broker client binary is resolvable (`AH_SUDO_BROKER_CLIENT`).
    ///
    /// The skip guard (`AH_SUDO_INTERCEPT_SKIP`) short-circuits so the broker
    /// client itself — and the real `sudo` it ultimately execs — is never
    /// re-intercepted.
    pub fn from_env() -> Option<Self> {
        if is_truthy(crate::fork_window::var(ENV_SUDO_INTERCEPT_SKIP).as_deref()) {
            return None;
        }
        if !is_truthy(crate::fork_window::var(ENV_SUDO_INTERCEPT).as_deref()) {
            return None;
        }
        // The broker must be armed (socket exported into the agent env).
        let socket = crate::fork_window::var(ENV_SUDO_SOCKET)?;
        if socket.is_empty() {
            return None;
        }
        let client = crate::fork_window::var(ENV_SUDO_BROKER_CLIENT)?;
        let broker_client = CString::new(client).ok()?;
        Some(Self { broker_client })
    }

    /// If `argv[0]` names a known elevation binary (by basename, at any absolute
    /// path or bare), rewrite the exec to `<broker-client> client <args...>` so
    /// it is routed to the broker. Returns `None` (exec proceeds unmodified)
    /// when the target is not an elevation binary, when it is already the broker
    /// client, or when a buffer cannot be built.
    ///
    /// # Safety
    /// Caller must ensure `argv`/`envp` remain valid null-terminated arrays for
    /// the duration of this call and that the resulting buffers are used
    /// immediately in an exec/posix_spawn path without being freed.
    pub unsafe fn rewrite(
        &self,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> Option<RewriteBuffers> {
        let original_args = collect_args(argv);
        if original_args.is_empty() {
            return None;
        }
        if !is_elevation_binary(&original_args[0]) {
            return None;
        }

        // Build: <broker-client> client <original args after argv[0]>.
        // The broker client prepends a synthetic "sudo" front-end name itself,
        // so we forward only the arguments the agent passed to sudo (argv[1..]).
        let mut argv_storage = vec![self.broker_client.clone(), CString::new("client").ok()?];
        for arg in original_args.iter().skip(1) {
            argv_storage.push(CString::new(arg.as_slice()).ok()?);
        }

        let mut argv_ptrs: Vec<*const c_char> =
            argv_storage.iter().map(|c| c.as_ptr() as *const c_char).collect();
        argv_ptrs.push(std::ptr::null());

        // Preserve the environment, plus a skip guard so the broker client and
        // the real sudo it execs are not re-intercepted.
        let mut env_storage = collect_env(envp)
            .into_iter()
            .filter(|e| {
                // Drop any pre-existing skip var so we set exactly one.
                let key = e.split(|&b| b == b'=').next().unwrap_or(b"");
                key != ENV_SUDO_INTERCEPT_SKIP.as_bytes()
            })
            .filter_map(|e| CString::new(e).ok())
            .collect::<Vec<CString>>();
        env_storage.push(CString::new(format!("{ENV_SUDO_INTERCEPT_SKIP}=1")).ok()?);

        let mut env_ptrs: Vec<*const c_char> =
            env_storage.iter().map(|c| c.as_ptr() as *const c_char).collect();
        env_ptrs.push(std::ptr::null());

        Some(RewriteBuffers {
            _argv_storage: argv_storage,
            argv_ptrs,
            _env_storage: env_storage,
            env_ptrs,
        })
    }
}

/// Whether `argv0` (a path or bare name) is a known elevation binary, matched by
/// basename so an absolute path like `/usr/bin/sudo` or
/// `/run/wrappers/bin/sudo` is caught regardless of where it lives.
fn is_elevation_binary(argv0: &[u8]) -> bool {
    let s = String::from_utf8_lossy(argv0);
    let basename = s.rsplit('/').next().unwrap_or(&s);
    ELEVATION_BINARIES.contains(&basename)
}

/// Buffers that must outlive the exec/posix_spawn call.
pub struct RewriteBuffers {
    _argv_storage: Vec<CString>,
    argv_ptrs: Vec<*const c_char>,
    _env_storage: Vec<CString>,
    env_ptrs: Vec<*const c_char>,
}

impl RewriteBuffers {
    /// Buffers over `argv_storage` and `env_storage` (each NULL-terminated
    /// pointer array built here).
    pub(crate) fn new(argv_storage: Vec<CString>, env_storage: Vec<CString>) -> Self {
        let argv_ptrs = argv_storage
            .iter()
            .map(|c| c.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        let env_ptrs = env_storage
            .iter()
            .map(|c| c.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        Self {
            _argv_storage: argv_storage,
            argv_ptrs,
            _env_storage: env_storage,
            env_ptrs,
        }
    }

    pub fn argv_ptr(&self) -> *const *mut c_char {
        self.argv_ptrs.as_ptr() as *const *mut c_char
    }

    pub fn env_ptr(&self) -> *const *mut c_char {
        self.env_ptrs.as_ptr() as *const *mut c_char
    }
}

/// Environment-only buffers that must outlive an exec/posix_spawn call.
pub struct EnvBuffers {
    _env_storage: Vec<CString>,
    env_ptrs: Vec<*const c_char>,
}

impl EnvBuffers {
    pub fn env_ptr(&self) -> *const *mut c_char {
        self.env_ptrs.as_ptr() as *const *mut c_char
    }
}

fn is_truthy(value: Option<&str>) -> bool {
    matches!(
        value.map(|s| s.to_ascii_lowercase()),
        Some(ref v) if v == "1" || v == "true" || v == "yes" || v == "on"
    )
}

/// Whether `path` names a file this process may execute (`access(2)` with
/// `X_OK`, <https://man7.org/linux/man-pages/man2/access.2.html>).
fn is_executable_path(path: &[u8]) -> bool {
    let Ok(path) = CString::new(path) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string for the call's duration.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

fn is_already_wrapped(args: &[Vec<u8>]) -> bool {
    if args.is_empty() {
        return false;
    }
    let first = String::from_utf8_lossy(&args[0]).to_ascii_lowercase();
    if !first.contains("ah") {
        return false;
    }
    args.get(1)
        .map(|a| String::from_utf8_lossy(a).to_ascii_lowercase())
        .map(|s| s.contains("agent"))
        .unwrap_or(false)
}

fn render_cmd_string(args: &[Vec<u8>]) -> String {
    if args.is_empty() {
        return "<unknown>".to_string();
    }
    args.iter().map(|a| shell_escape_bytes(a)).collect::<Vec<String>>().join(" ")
}

fn shell_escape_bytes(bytes: &[u8]) -> String {
    let s = String::from_utf8_lossy(bytes);
    if s.is_empty() {
        "''".to_string()
    } else if s
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b'/'))
    {
        s.to_string()
    } else {
        let mut escaped = String::with_capacity(s.len() + 2);
        escaped.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                escaped.push_str("'\\''");
            } else {
                escaped.push(ch);
            }
        }
        escaped.push('\'');
        escaped
    }
}

pub(crate) unsafe fn collect_args(argv: *const *mut c_char) -> Vec<Vec<u8>> {
    if argv.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0isize;
    loop {
        let ptr = *argv.offset(i);
        if ptr.is_null() {
            break;
        }
        out.push(CStr::from_ptr(ptr).to_bytes().to_vec());
        i += 1;
    }
    out
}

pub(crate) unsafe fn collect_env(envp: *const *mut c_char) -> Vec<Vec<u8>> {
    let envp = if envp.is_null() {
        environ as *const *mut c_char
    } else {
        envp
    };
    if envp.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0isize;
    loop {
        let ptr = *envp.offset(i);
        if ptr.is_null() {
            break;
        }
        out.push(CStr::from_ptr(ptr).to_bytes().to_vec());
        i += 1;
    }
    out
}

/// Whether the environment a launch is given (`envp`; null means this
/// process's `environ`) sets the rewrite skip guard to a truthy value.
///
/// # Safety
///
/// As for [`collect_env`].
unsafe fn envp_carries_skip_guard(envp: *const *mut c_char) -> bool {
    collect_env(envp).iter().any(|entry| {
        env_key_matches(entry, ENV_SKIP)
            && is_truthy(std::str::from_utf8(&entry[ENV_SKIP.len() + 1..]).ok())
    })
}

fn env_key_matches(env: &[u8], key: &str) -> bool {
    env.strip_prefix(key.as_bytes()).is_some_and(|rest| rest.first() == Some(&b'='))
}

fn current_executable_is_not_ah() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
        .is_none_or(|name| name != "ah")
}

fn current_executable_for_log() -> String {
    std::env::current_exe()
        .ok()
        .map(|path| json_escape(&path.display().to_string()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{LazyLock, Mutex};

    static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    /// Build a `PassthroughConfig` in allowlist mode (service socket set) or route-
    /// everything mode (no socket). The signature-based matching itself lives in the
    /// shared `ah_cmdtrace_allowlist` crate (unit-tested there) and, at runtime, in
    /// the allowlist SERVICE the socket points at; these tests only exercise the
    /// mode-gated shim behavior (route-everything default + skip-guard scrubbing).
    fn cfg_with_allowlist_socket(socket: Option<&str>) -> PassthroughConfig {
        PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/s.sock").unwrap(),
            parent_socket: None,
            headless: true,
            allowlist_socket: socket.map(|s| CString::new(s).unwrap()),
        }
    }

    /// Allowlist mode OFF (no service socket) allows every command
    /// (route-everything: used by self-exec agents like codex-acp).
    #[test]
    fn allowlist_off_allows_everything() {
        let cfg = cfg_with_allowlist_socket(None);
        assert!(cfg.command_is_allowed("anything at all"));
        assert!(cfg.command_is_allowed(""));
    }

    /// Allowlist mode ON but the service is unreachable → fail-safe to Local
    /// (route nothing), never route-everything on error.
    #[test]
    fn allowlist_on_with_dead_service_routes_nothing() {
        let cfg = cfg_with_allowlist_socket(Some("/nonexistent/ah-allowlist-does-not-exist.sock"));
        assert!(!cfg.command_is_allowed("/usr/bin/node index.js"));
        assert!(!cfg.command_is_allowed("git config --get remote.origin.url"));
    }

    /// A launch given the skip guard in its own environment is not rewritten
    /// outside allowlist mode (`ah agent start` launching the capture wrapper
    /// with `posix_spawn`, whose hook reads the parent's environment), and the
    /// guard reaches the child unchanged; a launch without it is rewritten.
    #[test]
    fn a_launch_given_the_skip_guard_is_not_rewritten() {
        let cfg = cfg_with_allowlist_socket(None);
        let program = CString::new("/bin/sh").unwrap();
        let arg0 = CString::new("sh").unwrap();
        let argv: Vec<*mut c_char> = vec![arg0.as_ptr() as *mut c_char, std::ptr::null_mut()];
        let guard = CString::new(format!("{}=1", ENV_SKIP)).unwrap();
        let path = CString::new("PATH=/usr/bin").unwrap();
        let guarded: Vec<*mut c_char> = vec![
            path.as_ptr() as *mut c_char,
            guard.as_ptr() as *mut c_char,
            std::ptr::null_mut(),
        ];
        let plain: Vec<*mut c_char> = vec![path.as_ptr() as *mut c_char, std::ptr::null_mut()];

        assert!(
            unsafe { cfg.rewrite(program.as_ptr(), argv.as_ptr(), guarded.as_ptr()) }.is_none(),
            "a launch carrying {ENV_SKIP}=1 must run as given"
        );
        assert!(
            unsafe { cfg.env_without_rewrite_skip(guarded.as_ptr()) }.is_none(),
            "outside allowlist mode the guard is passed on, not scrubbed"
        );
        let off = CString::new(format!("{}=0", ENV_SKIP)).unwrap();
        let disabled: Vec<*mut c_char> = vec![off.as_ptr() as *mut c_char, std::ptr::null_mut()];
        assert!(
            unsafe { cfg.rewrite(program.as_ptr(), argv.as_ptr(), disabled.as_ptr()) }.is_some(),
            "a falsy guard does not stop the rewrite"
        );
        assert!(
            unsafe { cfg.rewrite(program.as_ptr(), argv.as_ptr(), plain.as_ptr()) }.is_some(),
            "a launch without the guard is rewritten"
        );
    }

    #[test]
    fn allowlist_denied_exec_scrubs_rewrite_skip_guard_from_child_env() {
        let cfg = cfg_with_allowlist_socket(Some("/tmp/ah-allowlist.sock"));
        let env = CString::new(format!("{}=1", ENV_SKIP)).unwrap();
        let path = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![
            env.as_ptr() as *mut c_char,
            path.as_ptr() as *mut c_char,
            std::ptr::null_mut(),
        ];

        let buffers = unsafe { cfg.env_without_rewrite_skip(env_ptrs.as_ptr()) }
            .expect("allowlist mode should scrub leaked skip guard");
        let scrubbed = unsafe { collect_env(buffers.env_ptr()) };

        assert!(
            scrubbed.iter().all(|entry| !env_key_matches(entry, ENV_SKIP)),
            "scrubbed env must not contain {ENV_SKIP}: {scrubbed:?}"
        );
        assert!(
            scrubbed.iter().any(|entry| entry == b"PATH=/usr/bin"),
            "unrelated env vars must be preserved"
        );
    }

    #[test]
    fn allowlist_denied_exec_scrubs_rewrite_skip_guard_from_current_env_when_envp_null() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let cfg = cfg_with_allowlist_socket(Some("/tmp/ah-allowlist.sock"));
        std::env::set_var(ENV_SKIP, "1");
        std::env::set_var("AH_TEST_KEEP_ENV_FOR_SCRUB", "yes");

        let buffers = unsafe { cfg.env_without_rewrite_skip(std::ptr::null()) }
            .expect("null envp should be read from current environ and scrubbed");
        let scrubbed = unsafe { collect_env(buffers.env_ptr()) };

        assert!(
            scrubbed.iter().all(|entry| !env_key_matches(entry, ENV_SKIP)),
            "scrubbed env must not contain {ENV_SKIP}: {scrubbed:?}"
        );
        assert!(
            scrubbed.iter().any(|entry| entry == b"AH_TEST_KEEP_ENV_FOR_SCRUB=yes"),
            "current environment entries must be preserved"
        );

        std::env::remove_var(ENV_SKIP);
        std::env::remove_var("AH_TEST_KEEP_ENV_FOR_SCRUB");
    }

    #[test]
    fn non_allowlist_env_scrub_is_disabled() {
        let cfg = cfg_with_allowlist_socket(None);
        let env = CString::new(format!("{}=1", ENV_SKIP)).unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        assert!(
            unsafe { cfg.env_without_rewrite_skip(env_ptrs.as_ptr()) }.is_none(),
            "skip guard scrubbing is only for allowlist mode"
        );
    }

    #[test]
    fn allowlist_mode_clears_stale_skip_guard_in_non_ah_process() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let socket = "/tmp/ah-allowlist-stale-guard.sock";

        std::env::set_var(ENV_SKIP, "1");
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");
        std::env::set_var(ENV_ALLOWLIST_SOCKET, socket);

        let cfg = PassthroughConfig::from_env_keep_marker()
            .expect("non-ah allowlist process should clear stale skip guard");
        assert_eq!(
            cfg.allowlist_socket.as_ref().and_then(|s| s.to_str().ok()),
            Some(socket),
            "allowlist mode on: the service socket is captured"
        );
        assert!(
            std::env::var(ENV_SKIP).is_err(),
            "stale skip guard should be removed from the current process"
        );

        std::env::remove_var(ENV_ALLOWLIST_SOCKET);
        std::env::remove_var(ENV_SESSION_SOCKET);
        std::env::remove_var(ENV_PASSTHROUGH);
    }

    /// Verifies that shell_escape_bytes quotes strings with spaces and escapes quotes.
    #[test]
    fn shell_escape_handles_spaces_and_quotes() {
        assert_eq!(shell_escape_bytes(b"simple"), "simple");
        assert_eq!(shell_escape_bytes(b"a b"), "'a b'");
        assert_eq!(shell_escape_bytes(b"weird'quote"), "'weird'\\''quote'");
    }

    /// Verifies that render_cmd_string joins command arguments with spaces.
    #[test]
    fn render_cmd_string_joins_args() {
        let cmd =
            render_cmd_string(&[b"python3".to_vec(), b"main.py".to_vec(), b"--flag".to_vec()]);
        assert_eq!(cmd, "python3 main.py --flag");
    }

    /// Verifies that AH_SHIM_SKIP env var disables passthrough config.
    #[test]
    fn skip_guard_short_circuits() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::set_var(ENV_SKIP, "1");
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");
        assert!(PassthroughConfig::from_env().is_none());
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_PASSTHROUGH);
        std::env::remove_var(ENV_SESSION_SOCKET);
    }

    /// Verifies that missing AH path falls back to default.
    #[test]
    fn missing_ah_path_fails_open() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");
        // Remove AH path to force default; still should produce config
        std::env::remove_var(ENV_AH_PATH);
        let cfg = PassthroughConfig::from_env().expect("config");
        assert_eq!(cfg.session_socket.to_str().unwrap(), "/tmp/sock");
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::remove_var(ENV_AH_PATH);
        std::env::remove_var(ENV_SESSION_SOCKET);
        std::env::remove_var(ENV_PASSTHROUGH);
    }

    /// Verifies that PassthroughConfig parses env vars correctly.
    #[test]
    fn config_parses_truthy() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");
        std::env::set_var(ENV_PARENT_SOCKET, "/tmp/parent");
        std::env::remove_var(ENV_SKIP);
        let cfg = PassthroughConfig::from_env().expect("config");
        assert_eq!(cfg.session_socket.to_str().unwrap(), "/tmp/sock");
        assert!(cfg.parent_socket.is_some());
        // The marker should be cleared so children do not inherit passthrough mode.
        assert!(std::env::var(ENV_PASSTHROUGH).is_err());
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_AH_PATH);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::remove_var(ENV_SESSION_SOCKET);
    }

    /// Verifies that `from_env_keep_marker` does NOT consume the one-shot
    /// passthrough marker, while `from_env` does. This is the SSH-Remote-Sessions
    /// fix: a long-lived agent that spawns every command via `posix_spawn` from
    /// the same parent must keep passthrough armed across spawns.
    #[test]
    fn keep_marker_preserves_passthrough_flag() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::remove_var(ENV_AH_PATH);
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");
        // Keep variant leaves the marker in place.
        let cfg = PassthroughConfig::from_env_keep_marker().expect("config");
        assert_eq!(cfg.session_socket.to_str().unwrap(), "/tmp/sock");
        assert_eq!(std::env::var(ENV_PASSTHROUGH).as_deref(), Ok("1"));
        // Consuming variant clears it.
        let _ = PassthroughConfig::from_env().expect("config");
        assert!(std::env::var(ENV_PASSTHROUGH).is_err());
        std::env::remove_var(ENV_SESSION_SOCKET);
    }

    /// Verifies the rewrite emits `--headless` exactly when the remote
    /// command-exec socket is configured (SSH-Remote-Sessions in-place routing),
    /// and never otherwise (local behavior unchanged).
    #[test]
    fn rewrite_emits_headless_only_under_remote_routing() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let (_argv_store, argv_ptrs) = make_argv(&["/bin/sh", "-c", "echo hi"]);
        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        // Local (no remote socket): no `--headless`.
        std::env::remove_var(ENV_REMOTE_COMMAND_EXEC_SOCKET);
        let local = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: false,
            allowlist_socket: None,
        };
        let buffers =
            unsafe { local.rewrite(std::ptr::null(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }
                .expect("rw");
        let rendered = unsafe { collect_args(buffers.argv_ptr()) };
        assert!(
            !rendered.iter().any(|a| a == b"--headless"),
            "local rewrite must NOT emit --headless"
        );

        // Remote routing: `--headless` present right after `--passthrough`.
        let remote = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: true,
            allowlist_socket: None,
        };
        let buffers =
            unsafe { remote.rewrite(std::ptr::null(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }
                .expect("rw");
        let rendered = unsafe { collect_args(buffers.argv_ptr()) };
        assert!(
            rendered.iter().any(|a| a == b"--headless"),
            "remote-routing rewrite must emit --headless"
        );
    }

    /// Verifies `headless` is derived from `AH_REMOTE_COMMAND_EXEC_SOCKET`.
    #[test]
    fn headless_flag_follows_remote_socket_env() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::remove_var(ENV_AH_PATH);
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");

        std::env::remove_var(ENV_REMOTE_COMMAND_EXEC_SOCKET);
        assert!(!PassthroughConfig::from_env_keep_marker().expect("cfg").headless);

        std::env::set_var(ENV_REMOTE_COMMAND_EXEC_SOCKET, "/tmp/cmd-exec.sock");
        assert!(PassthroughConfig::from_env_keep_marker().expect("cfg").headless);

        std::env::remove_var(ENV_REMOTE_COMMAND_EXEC_SOCKET);
        std::env::remove_var(ENV_SESSION_SOCKET);
        std::env::remove_var(ENV_PASSTHROUGH);
    }

    /// Verifies that config returns None when session socket is missing.
    #[test]
    fn config_fail_open_without_session_socket() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_AH_PATH);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::remove_var(ENV_SESSION_SOCKET);
        let cfg = PassthroughConfig::from_env();
        assert!(
            cfg.is_none(),
            "config should fail open when session socket missing"
        );
        std::env::remove_var(ENV_SKIP);
        std::env::remove_var(ENV_AH_PATH);
        std::env::remove_var(ENV_PARENT_SOCKET);
        std::env::remove_var(ENV_PASSTHROUGH);
    }

    /// Verifies that argv rewrite skips when already wrapped with "ah agent record".
    #[test]
    fn rewrite_skips_when_already_wrapped() {
        // Simulate argv starting with "ah agent record" so rewrite should bail.
        let argv = [
            CString::new("ah").unwrap(),
            CString::new("agent").unwrap(),
            CString::new("record").unwrap(),
        ];
        let mut argv_ptrs: Vec<*mut c_char> =
            argv.iter().map(|c| c.as_ptr() as *mut c_char).collect();
        argv_ptrs.push(std::ptr::null_mut());

        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        let cfg = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: false,
            allowlist_socket: None,
        };

        unsafe {
            assert!(cfg.rewrite(std::ptr::null(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()).is_none());
        }
    }

    /// The routed command must be reconstructed from the real exec TARGET
    /// (`exec_path`), NOT the intercepted `argv[0]`. This is the cursor-cli
    /// launcher shape: `exec -a "$0" "$NODE_BIN" --use-system-ca …` produces
    /// `execve(<node_bin>, ["cursor-agent", "--use-system-ca", …])`. Rebuilding
    /// from argv[0] would route `cursor-agent --use-system-ca …` (cursor's own
    /// CLI rejects `--use-system-ca`); rebuilding from `exec_path` correctly
    /// routes `<node_bin> --use-system-ca …`. The real program must appear both
    /// in the telemetry `--cmd` string and, load-bearingly, as the recorder's
    /// program in the trailing `-- argv` (`ah agent record … -- <program> …`).
    #[test]
    fn rewrite_uses_exec_path_not_spoofed_argv0() {
        // execve(path=<node_bin>, argv=["cursor-agent", "--use-system-ca", "<index.js>"]).
        // A real executable stands in for the node binary: a target the exec
        // would fail on is not rewritten (`rewrite_leaves_an_exec_that_would_fail_alone`).
        let node = std::env::current_exe().expect("test binary").to_string_lossy().into_owned();
        let exec_path = CString::new(node.clone()).unwrap();
        let (_argv_store, argv_ptrs) =
            make_argv(&["cursor-agent", "--use-system-ca", "/opt/cursor/index.js"]);
        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        let cfg = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: true,
            allowlist_socket: None,
        };

        let buffers =
            unsafe { cfg.rewrite(exec_path.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }
                .expect("spoofed-argv0 exec must still rewrite");
        let rendered = unsafe { collect_args(buffers.argv_ptr()) };
        let rendered_str: Vec<String> =
            rendered.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();

        // Locate the trailing `--`; everything after it is the recorder's
        // program + args (config.command / config.args), which actually runs.
        let sep = rendered_str.iter().position(|a| a == "--").expect("trailing -- present");
        let trailing = &rendered_str[sep + 1..];
        assert_eq!(
            trailing,
            &[
                node.clone(),
                "--use-system-ca".to_string(),
                "/opt/cursor/index.js".to_string(),
            ],
            "recorder program must be the real exec target, not the spoofed argv[0]"
        );

        // The telemetry `--cmd` payload must also use the real program.
        let cmd_idx = rendered_str.iter().position(|a| a == "--cmd").expect("--cmd present");
        let cmd = &rendered_str[cmd_idx + 1];
        assert!(
            cmd.starts_with(&format!("{node} --use-system-ca /opt/cursor/index.js")),
            "--cmd must render the real exec target as program, got: {cmd}"
        );
        assert!(
            !cmd.contains("cursor-agent"),
            "the spoofed argv[0] must not appear as the program: {cmd}"
        );
    }

    /// A null `exec_path` falls back to the intercepted `argv[0]` (defensive:
    /// every real hook passes a non-null path/file, but the method must not
    /// panic or drop the command if a caller passes null).
    #[test]
    fn rewrite_falls_back_to_argv0_when_exec_path_null() {
        let program = std::env::current_exe().expect("test binary").to_string_lossy().into_owned();
        let (_argv_store, argv_ptrs) = make_argv(&[program.as_str(), "main.py"]);
        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        let cfg = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: false,
            allowlist_socket: None,
        };

        let buffers =
            unsafe { cfg.rewrite(std::ptr::null(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }
                .expect("null exec_path must fall back to argv[0]");
        let rendered = unsafe { collect_args(buffers.argv_ptr()) };
        let rendered_str: Vec<String> =
            rendered.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let sep = rendered_str.iter().position(|a| a == "--").expect("trailing -- present");
        assert_eq!(
            &rendered_str[sep + 1..],
            &[program.clone(), "main.py".to_string()]
        );
    }

    /// An exec whose target does not exist (or may not be executed) is not
    /// rewritten, so it fails as the caller expects and a caller searching
    /// `PATH` itself (Python's `subprocess` tries `<dir>/<name>` for each
    /// directory) moves on to the next candidate. A bare name is still
    /// rewritten: the nested recorder searches `PATH` for it.
    ///
    /// Fails before the fix: the first, nonexistent `PATH` candidate was
    /// rewritten into a nested recording that ran it and exited 127.
    #[test]
    fn rewrite_leaves_an_exec_that_would_fail_alone() {
        let cfg = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: false,
            allowlist_socket: None,
        };
        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];
        let missing = CString::new("/nonexistent/ah-shim-test/bin/git").unwrap();
        let (_argv_store, argv_ptrs) = make_argv(&["git", "rev-parse"]);
        assert!(
            unsafe { cfg.rewrite(missing.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }
                .is_none(),
            "a nonexistent exec target is left to fail"
        );
        let scratch = tempfile::tempdir().expect("tempdir");
        let not_executable = scratch.path().join("data.txt");
        std::fs::write(&not_executable, b"not a program").expect("write");
        let not_executable = CString::new(not_executable.to_string_lossy().into_owned()).unwrap();
        assert!(
            unsafe {
                cfg.rewrite(
                    not_executable.as_ptr(),
                    argv_ptrs.as_ptr(),
                    env_ptrs.as_ptr(),
                )
            }
            .is_none(),
            "a file without execute permission is left to fail"
        );
        let bare = CString::new("git").unwrap();
        assert!(
            unsafe { cfg.rewrite(bare.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }.is_some(),
            "a bare name is rewritten; the recorder searches PATH for it"
        );
    }

    /// Helper: build a null-terminated C argv from `&str`s.
    fn make_argv(args: &[&str]) -> (Vec<CString>, Vec<*mut c_char>) {
        let storage: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap()).collect();
        let mut ptrs: Vec<*mut c_char> =
            storage.iter().map(|c| c.as_ptr() as *mut c_char).collect();
        ptrs.push(std::ptr::null_mut());
        (storage, ptrs)
    }

    /// `is_elevation_binary` matches `sudo` at any absolute path and bare name,
    /// but not unrelated programs.
    #[test]
    fn elevation_binary_matched_by_basename() {
        assert!(is_elevation_binary(b"/usr/bin/sudo"));
        assert!(is_elevation_binary(b"/run/wrappers/bin/sudo"));
        assert!(is_elevation_binary(b"sudo"));
        assert!(!is_elevation_binary(b"/usr/bin/apt-get"));
        assert!(!is_elevation_binary(b"sudoedit"));
    }

    /// SudoInterceptConfig rewrites an absolute-path `sudo` exec to the broker
    /// client, forwarding the sudo arguments and setting the skip guard.
    #[test]
    fn sudo_intercept_rewrites_absolute_path_sudo() {
        let cfg = SudoInterceptConfig {
            broker_client: CString::new("/opt/ah/bin/ah-sudo-broker").unwrap(),
        };
        let (_argv_storage, argv_ptrs) = make_argv(&["/usr/bin/sudo", "apt-get", "update"]);
        let (_env_storage, env_ptrs) = make_argv(&["PATH=/usr/bin"]);

        let buffers = unsafe { cfg.rewrite(argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }
            .expect("absolute-path sudo must be rewritten to the broker client");

        // Reconstruct the rewritten argv from the buffers.
        let argv = unsafe { collect_args(buffers.argv_ptr()) };
        let argv_str: Vec<String> =
            argv.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        assert_eq!(
            argv_str,
            vec![
                "/opt/ah/bin/ah-sudo-broker".to_string(),
                "client".to_string(),
                "apt-get".to_string(),
                "update".to_string(),
            ],
            "exec must forward to the broker client with the sudo args"
        );

        // The skip guard must be present so the broker client is not re-intercepted.
        let env = unsafe { collect_env(buffers.env_ptr()) };
        let has_skip = env.iter().any(|e| e.starts_with(b"AH_SUDO_INTERCEPT_SKIP=1"));
        assert!(has_skip, "rewrite must set the intercept skip guard");
    }

    /// `match_and_consume_rpc` speaks the SSZ framed protocol to a server-owned
    /// allowlist: it sends an `AllowlistMatchConsume` request and returns the
    /// server's `route` flag. Here a one-shot stub server echoes `route = true`
    /// for the expected command and the RPC returns `true`.
    #[cfg(unix)]
    #[test]
    fn match_and_consume_rpc_routes_on_server_hit() {
        use std::io::{Read as _, Write as _};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().expect("tmpdir");
        let sock = dir.path().join("allowlist.sock");
        let listener = UnixListener::bind(&sock).expect("bind");

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut len_buf = [0u8; 4];
            stream.read_exact(&mut len_buf).expect("read len");
            let len = u32::from_le_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            stream.read_exact(&mut buf).expect("read body");
            let req: ah_command_trace_proto::Request =
                ah_command_trace_proto::decode_ssz(&buf).expect("decode req");
            let route = matches!(
                req,
                ah_command_trace_proto::Request::AllowlistMatchConsume(ref r)
                    if r.command == b"printf remote-only"
            );
            let resp = ah_command_trace_proto::Response::AllowlistMatchConsume(
                ah_command_trace_proto::AllowlistMatchConsumeResponse { route },
            );
            let bytes = ah_command_trace_proto::encode_ssz(&resp);
            stream.write_all(&(bytes.len() as u32).to_le_bytes()).expect("write len");
            stream.write_all(&bytes).expect("write body");
            stream.flush().expect("flush");
        });

        let sock_c = CString::new(sock.to_str().unwrap()).unwrap();
        assert!(
            match_and_consume_rpc(&sock_c, "printf remote-only"),
            "server hit must route"
        );
        server.join().expect("server thread");
    }

    /// An absent/refused socket fails safe to Local (`false`) without hanging.
    #[cfg(unix)]
    #[test]
    fn match_and_consume_rpc_fails_safe_local_when_socket_absent() {
        let sock_c = CString::new("/nonexistent/ah-allowlist-does-not-exist.sock").unwrap();
        assert!(
            !match_and_consume_rpc(&sock_c, "printf remote-only"),
            "absent socket must fail safe to Local (route nothing)"
        );
    }

    /// A non-elevation exec is left unmodified by the sudo interposer.
    #[test]
    fn sudo_intercept_ignores_non_elevation_binary() {
        let cfg = SudoInterceptConfig {
            broker_client: CString::new("/opt/ah/bin/ah-sudo-broker").unwrap(),
        };
        let (_argv_storage, argv_ptrs) = make_argv(&["/usr/bin/ls", "-la"]);
        let (_env_storage, env_ptrs) = make_argv(&["PATH=/usr/bin"]);
        assert!(
            unsafe { cfg.rewrite(argv_ptrs.as_ptr(), env_ptrs.as_ptr()) }.is_none(),
            "a non-elevation exec must not be rewritten"
        );
    }
}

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
/// the rewrite emits `--headless`. @spec specs/Public/SSH-Remote-Sessions.md §4.5
const ENV_REMOTE_COMMAND_EXEC_SOCKET: &str = "AH_REMOTE_COMMAND_EXEC_SOCKET";

/// SSH-Remote-Sessions per-command allowlist (M12 fix for self-exec agents that
/// also fork many internal helpers, e.g. claude-agent-acp). When set to a
/// readable file path, the shim runs in *allowlist mode*: it rewrite-routes an
/// exec to the remote command-exec service ONLY when the exec's rendered command
/// string matches one of the newline-separated entries in this file; every other
/// exec (the agent's internal helpers: its Node runtime, git, config reads, …)
/// runs LOCALLY, unmodified. The ACP client (which learns each declared tool
/// command from the agent's `session/update` `tool_call`) appends the command to
/// this file BEFORE responding, so the entry is present by the time the agent
/// self-execs it. Without this var the shim keeps its historical all-or-nothing
/// behavior (route every exec under remote routing). @spec
/// specs/Public/SSH-Remote-Sessions.md §4.5
const ENV_ALLOWLIST_FILE: &str = "AH_CMDTRACE_ALLOWLIST_FILE";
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

    /// Per-command allowlist entries (see [`ENV_ALLOWLIST_FILE`]). `None` =
    /// allowlist mode is OFF (route every exec, historical behavior). `Some`
    /// (even if empty) = allowlist mode is ON: only execs whose rendered command
    /// contains one of these entries are rewrite-routed; all others run locally.
    pub allowlist: Option<Vec<String>>,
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
        if is_truthy(std::env::var(ENV_DISABLE_SHIM).ok().as_deref()) {
            passthrough_debug_log("config-disabled", None);
            return None;
        }
        let passthrough = is_truthy(std::env::var(ENV_PASSTHROUGH).ok().as_deref().or(Some("0")));
        if !passthrough {
            passthrough_debug_log("config-no-passthrough", None);
            return None;
        }

        // Allowlist mode detection (read here so we can gate marker consumption on
        // it). In allowlist mode the marker MUST survive every exec: a self-exec
        // agent (claude) issues MANY execs from the same process tree — its Node
        // runtime, git, ripgrep, the persistent shell, and finally the declared
        // tool command. Only the last matches the allowlist; if the one-shot
        // marker were consumed on any earlier (non-allowlisted) exec, it would be
        // gone by the time the tool command runs and the rewrite would never fire.
        // So we DO NOT consume the marker when allowlist mode is active.
        let allowlist_env = std::env::var_os(ENV_ALLOWLIST_FILE);
        if is_truthy(std::env::var(ENV_SKIP).ok().as_deref()) {
            if allowlist_env.is_some() && current_executable_is_not_ah() {
                std::env::remove_var(ENV_SKIP);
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
            std::env::remove_var(ENV_PASSTHROUGH);
        }

        let Some(session) = std::env::var(ENV_SESSION_SOCKET).ok() else {
            passthrough_debug_log("config-missing-session-socket", None);
            return None;
        };
        let ah = std::env::var(ENV_AH_PATH).ok().unwrap_or_else(|| "ah".into());

        let Some(ah_path) = CString::new(ah).ok() else {
            passthrough_debug_log("config-invalid-ah-path", None);
            return None;
        };
        let Some(session_socket) = CString::new(session).ok() else {
            passthrough_debug_log("config-invalid-session-socket", None);
            return None;
        };
        let parent_socket =
            std::env::var(ENV_PARENT_SOCKET).ok().and_then(|p| CString::new(p).ok());

        // Under SSH-Remote-Sessions in-place routing the rewrite must run headless
        // so it reaches the remote command-exec selection hook (see
        // `ENV_REMOTE_COMMAND_EXEC_SOCKET`).
        let headless =
            std::env::var_os(ENV_REMOTE_COMMAND_EXEC_SOCKET).is_some_and(|v| !v.is_empty());

        // Allowlist mode: read the current entries fresh on every call. The file
        // is re-read (not cached) because the ACP client appends the agent's
        // declared tool command to it at runtime, AFTER the agent process (and
        // this shim) started — so a snapshot taken at process init would miss it.
        // Reads are cheap (one small file) and only happen while an exec is being
        // decided. A missing/unreadable file yields an empty allowlist (route
        // nothing), which fails safe: internal helpers stay local.
        let allowlist = allowlist_env.map(|path| {
            std::fs::read_to_string(&path)
                .map(|s| {
                    s.lines()
                        .map(|l| l.trim())
                        .filter(|l| !l.is_empty())
                        .map(|l| l.to_string())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        passthrough_debug_log(
            "config-ready",
            Some(&format!(
                "\"headless\":{},\"allowlist_len\":{}",
                headless,
                allowlist.as_ref().map_or(usize::MAX, Vec::len)
            )),
        );

        Some(Self {
            ah_path,
            session_socket,
            parent_socket,
            headless,
            allowlist,
        })
    }

    /// Whether `cmd_string` (the rendered exec command) is permitted to
    /// rewrite-route to the remote under allowlist mode. When allowlist mode is
    /// OFF (`allowlist == None`) every command is allowed (historical behavior).
    /// When ON, a command is allowed IFF its quote/space-normalized form contains
    /// an allowlisted entry's normalized form as a substring.
    ///
    /// Normalization strips shell quoting (`'`, `"`, backslash) and all ASCII
    /// whitespace. This is load-bearing: a self-exec agent does NOT run its
    /// declared tool command verbatim — claude Code wraps it as
    /// `bash -c 'source <snapshot>; … && eval '<cmd-with-'"'"'-escaped-quotes>''`,
    /// so the raw entry (with plain single quotes) is NOT a literal substring of
    /// the exec'd argv (whose quotes are rewritten to `'"'"'`). Both sides lose
    /// their quote/space noise under normalization, so the declared command's
    /// distinctive body (`printf…edit+command…m12_marker.txt…`) matches while an
    /// unrelated helper (`node`, `git`, the snapshot-writer bash) never contains
    /// the tool command and stays local.
    fn command_is_allowed(&self, cmd_string: &str) -> bool {
        let result = match &self.allowlist {
            None => true,
            Some(entries) => {
                let hay = normalize_for_match(cmd_string);
                entries.iter().any(|e| {
                    let needle = normalize_for_match(e);
                    !needle.is_empty() && hay.contains(&needle)
                })
            }
        };
        result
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

        // Real program = the exec TARGET, not the possibly-spoofed argv[0].
        let program: Vec<u8> = if !exec_path.is_null() {
            CStr::from_ptr(exec_path).to_bytes().to_vec()
        } else if let Some(first) = original_args.first() {
            first.clone()
        } else {
            // No program to run and no argv[0] to fall back to: fail open.
            return None;
        };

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
                self.allowlist.is_some(),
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
        self.allowlist.as_ref()?;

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
    let path = std::env::var(ENV_CONNECT_REDIRECT_LOG)
        .ok()
        .filter(|path| !path.trim().is_empty())
        .or_else(|| {
            let enabled = std::env::var(ENV_CONNECT_REDIRECT_DEBUG)
                .map(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
                .unwrap_or(false);
            if !enabled {
                return None;
            }
            std::env::var("AH_RAW_TLS_MITM_OUT_DIR")
                .ok()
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
    let _ = writeln!(
        file,
        "{{\"event\":\"passthrough-{event}\",\"pid\":{}{extra}}}",
        std::process::id()
    );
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
        if is_truthy(std::env::var(ENV_SUDO_INTERCEPT_SKIP).ok().as_deref()) {
            return None;
        }
        if !is_truthy(std::env::var(ENV_SUDO_INTERCEPT).ok().as_deref()) {
            return None;
        }
        // The broker must be armed (socket exported into the agent env).
        let socket = std::env::var(ENV_SUDO_SOCKET).ok()?;
        if socket.is_empty() {
            return None;
        }
        let client = std::env::var(ENV_SUDO_BROKER_CLIENT).ok()?;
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

/// Normalize a command string for allowlist matching by dropping shell quoting
/// (`'`, `"`, backslash) and all ASCII whitespace. See
/// [`PassthroughConfig::command_is_allowed`] for why this is required: the agent
/// re-quotes its declared tool command before exec'ing it (e.g. claude's
/// `eval '<cmd-with-'"'"'-escaped-quotes>'`), so a verbatim substring match would
/// fail. After normalization the declared command's distinctive body is a stable
/// substring of the wrapped exec on both sides.
fn normalize_for_match(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '\'' && *c != '"' && *c != '\\')
        .collect()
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

unsafe fn collect_args(argv: *const *mut c_char) -> Vec<Vec<u8>> {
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

unsafe fn collect_env(envp: *const *mut c_char) -> Vec<Vec<u8>> {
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

    /// Helper to build a `PassthroughConfig` with a given allowlist for match tests.
    fn cfg_with_allowlist(allowlist: Option<Vec<&str>>) -> PassthroughConfig {
        PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/s.sock").unwrap(),
            parent_socket: None,
            headless: true,
            allowlist: allowlist.map(|v| v.into_iter().map(|s| s.to_string()).collect()),
        }
    }

    /// `normalize_for_match` drops shell quoting and whitespace so a re-quoted
    /// command matches its declared form.
    #[test]
    fn normalize_strips_quotes_and_whitespace() {
        assert_eq!(normalize_for_match("printf 'a b' \"c\""), "printfabc");
        // The `'"'"'`-escaped single quote collapses to nothing, same as a plain
        // single quote — so an eval-re-quoted command normalizes identically.
        assert_eq!(normalize_for_match("x'\"'\"'y"), "xy");
        assert_eq!(normalize_for_match("a\\nb\tc"), "anbc");
    }

    /// Allowlist OFF (`None`) allows every command (historical behavior).
    #[test]
    fn allowlist_none_allows_everything() {
        let cfg = cfg_with_allowlist(None);
        assert!(cfg.command_is_allowed("anything at all"));
        assert!(cfg.command_is_allowed(""));
    }

    /// Allowlist ON but empty routes nothing (fail-safe: helpers stay local).
    #[test]
    fn empty_allowlist_routes_nothing() {
        let cfg = cfg_with_allowlist(Some(vec![]));
        assert!(!cfg.command_is_allowed("/usr/bin/node index.js"));
        assert!(!cfg.command_is_allowed("git config --get remote.origin.url"));
    }

    /// The declared tool command matches even when the agent re-wraps it in a
    /// snapshot-sourcing `bash -c '… && eval '<'"'"'-escaped cmd>''` — the exact
    /// shape claude-agent-acp 0.52 exec's. An unrelated helper does NOT match.
    #[test]
    fn allowlist_matches_claude_eval_wrapped_command() {
        let declared = "printf 'edit+command marker %s\\n' \"$AH_REMOTE_EXEC_NONCE\" > \
                        'm12_marker.txt'; printf 'READBACK '; cat 'm12_marker.txt'; printf 'DONE\\n'";
        let cfg = cfg_with_allowlist(Some(vec![declared]));

        // Reproduce claude's wrapping: each `'` in the declared command becomes
        // `'"'"'` inside the outer `eval '…'`.
        let escaped = declared.replace('\'', "'\"'\"'");
        let wrapped = format!(
            "/bin/bash -c source /home/u/.claude/shell-snapshots/snap.sh 2>/dev/null || true \
             && shopt -u extglob 2>/dev/null || true && eval '{escaped}' < /dev/null \
             && pwd -P >| /tmp/claude-x-cwd"
        );
        assert!(
            cfg.command_is_allowed(&wrapped),
            "declared tool command must match its eval-wrapped exec form"
        );

        // Internal helpers the agent also runs must NOT match.
        assert!(!cfg.command_is_allowed("/usr/bin/node /path/to/index.js"));
        assert!(!cfg.command_is_allowed("git config --get remote.origin.url"));
        assert!(!cfg.command_is_allowed("/bin/sh -c npm root -g"));
        // The snapshot-writer bash (a different bash -c) must NOT match.
        assert!(!cfg.command_is_allowed(
            "/bin/bash -c -l SNAPSHOT_FILE=/x/snap.sh; echo '# Snapshot file' >| \"$SNAPSHOT_FILE\""
        ));
    }

    #[test]
    fn allowlist_denied_exec_scrubs_rewrite_skip_guard_from_child_env() {
        let cfg = cfg_with_allowlist(Some(vec!["printf remote-only"]));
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
        let cfg = cfg_with_allowlist(Some(vec!["printf remote-only"]));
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
        let cfg = cfg_with_allowlist(None);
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
        let dir = tempfile::tempdir().expect("tmpdir");
        let allowlist = dir.path().join("allowlist.txt");
        std::fs::write(&allowlist, b"printf remote-only\n").expect("write allowlist");

        std::env::set_var(ENV_SKIP, "1");
        std::env::set_var(ENV_PASSTHROUGH, "1");
        std::env::set_var(ENV_SESSION_SOCKET, "/tmp/sock");
        std::env::set_var(ENV_ALLOWLIST_FILE, &allowlist);

        let cfg = PassthroughConfig::from_env_keep_marker()
            .expect("non-ah allowlist process should clear stale skip guard");
        assert_eq!(cfg.allowlist, Some(vec!["printf remote-only".to_string()]));
        assert!(
            std::env::var(ENV_SKIP).is_err(),
            "stale skip guard should be removed from the current process"
        );

        std::env::remove_var(ENV_ALLOWLIST_FILE);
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
            allowlist: None,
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
            allowlist: None,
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
            allowlist: None,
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
        let exec_path = CString::new("/nix/store/abc/bin/node").unwrap();
        let (_argv_store, argv_ptrs) =
            make_argv(&["cursor-agent", "--use-system-ca", "/opt/cursor/index.js"]);
        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        let cfg = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: true,
            allowlist: None,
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
                "/nix/store/abc/bin/node".to_string(),
                "--use-system-ca".to_string(),
                "/opt/cursor/index.js".to_string(),
            ],
            "recorder program must be the real exec target, not the spoofed argv[0]"
        );

        // The telemetry `--cmd` payload must also use the real program.
        let cmd_idx = rendered_str.iter().position(|a| a == "--cmd").expect("--cmd present");
        let cmd = &rendered_str[cmd_idx + 1];
        assert!(
            cmd.starts_with("/nix/store/abc/bin/node --use-system-ca /opt/cursor/index.js"),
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
        let (_argv_store, argv_ptrs) = make_argv(&["/usr/bin/python3", "main.py"]);
        let env = CString::new("PATH=/usr/bin").unwrap();
        let env_ptrs: Vec<*mut c_char> = vec![env.as_ptr() as *mut c_char, std::ptr::null_mut()];

        let cfg = PassthroughConfig {
            ah_path: CString::new("ah").unwrap(),
            session_socket: CString::new("/tmp/session.sock").unwrap(),
            parent_socket: None,
            headless: false,
            allowlist: None,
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
            &["/usr/bin/python3".to_string(), "main.py".to_string()]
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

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
    os::raw::c_char,
};

/// Environment keys controlling passthrough rewrite.
const ENV_PASSTHROUGH: &str = "AH_CMDTRACE_PASSTHROUGH";
const ENV_SKIP: &str = "AH_CMDTRACE_SKIP_REWRITE";
const ENV_SESSION_SOCKET: &str = "AH_CMDTRACE_SESSION_SOCKET";
const ENV_PARENT_SOCKET: &str = "AH_CMDTRACE_PARENT_SOCKET";
const ENV_AH_PATH: &str = "AH_CMDTRACE_AH_PATH";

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
}

impl PassthroughConfig {
    /// Build configuration from the current process environment.
    /// Returns `None` when passthrough is disabled or misconfigured.
    pub fn from_env() -> Option<Self> {
        if is_truthy(std::env::var(ENV_SKIP).ok().as_deref()) {
            return None;
        }
        let passthrough = is_truthy(std::env::var(ENV_PASSTHROUGH).ok().as_deref().or(Some("0")));
        if !passthrough {
            return None;
        }
        // Prevent the marker from leaking into grandchildren; once we decide to run
        // in passthrough mode inside the agent process, clear the flag so indirect
        // children fall back to capture-only semantics.
        std::env::remove_var(ENV_PASSTHROUGH);

        let session = std::env::var(ENV_SESSION_SOCKET).ok()?;
        let ah = std::env::var(ENV_AH_PATH).ok().unwrap_or_else(|| "ah".into());

        let ah_path = CString::new(ah).ok()?;
        let session_socket = CString::new(session).ok()?;
        let parent_socket =
            std::env::var(ENV_PARENT_SOCKET).ok().and_then(|p| CString::new(p).ok());

        Some(Self {
            ah_path,
            session_socket,
            parent_socket,
        })
    }

    /// Build argv/envp buffers for the rewritten exec. The original argv/envp
    /// pointers are walked to construct the `--cmd` payload while preserving
    /// the existing environment (plus a skip guard to avoid recursion).
    ///
    /// # Safety
    /// Caller must ensure `argv`/`envp` remain valid null-terminated arrays
    /// for the duration of this call and that the resulting buffers are used
    /// immediately in an exec/posix_spawn path without being freed.
    pub unsafe fn rewrite(
        &self,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> Option<RewriteBuffers> {
        let original_args = collect_args(argv);
        if is_already_wrapped(&original_args) {
            return None;
        }

        let cmd_string = render_cmd_string(&original_args);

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
        if let Some(parent) = &self.parent_socket {
            argv_storage.push(CString::new("--parent-recorder-socket").ok()?);
            argv_storage.push(parent.clone());
        }
        // Separator to preserve the original argv (useful for debugging/telemetry).
        argv_storage.push(CString::new("--").ok()?);
        if let Some(first) = original_args.first() {
            argv_storage.push(CString::new(first.as_slice()).ok()?);
        }
        for arg in original_args.iter().skip(1) {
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

fn is_truthy(value: Option<&str>) -> bool {
    matches!(
        value.map(|s| s.to_ascii_lowercase()),
        Some(ref v) if v == "1" || v == "true" || v == "yes" || v == "on"
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{LazyLock, Mutex};

    static ENV_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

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
        };

        unsafe {
            assert!(cfg.rewrite(argv_ptrs.as_ptr(), env_ptrs.as_ptr()).is_none());
        }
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

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tier-3 EndpointSecurity `AUTH_EXEC` observer — the exec authorization seam.
//!
//! This crate is the macOS **Tier-3** command-interception path from
//! `specs/Public/Static-Binary-Command-Interception.macOS.md`: an
//! EndpointSecurity client subscribes to `ES_EVENT_TYPE_AUTH_EXEC` and, for each
//! attempted exec, decides `ES_AUTH_RESULT_ALLOW` vs `ES_AUTH_RESULT_DENY`.
//! Unlike the LD_PRELOAD shim (Tier 1) or the SBI ptrace notifier, an ES observer
//! **cannot rewrite** an exec — it can only observe, allow, or deny it.
//!
//! # The single source of truth: reuse, don't reinvent
//!
//! The authorization decision is the SAME allowlist match the SBI/Linux path
//! makes. It reuses:
//!
//! * [`ah_cmdtrace_allowlist::render_cmd_string`] — the SHARED command renderer,
//!   so the string matched here is byte-identical to the one the LD_PRELOAD shim
//!   and the SBI supervisor / aarch64 notifier match; and
//! * the [`ah_command_trace_proto::AllowlistMatchConsume`] RPC over
//!   `AH_CMDTRACE_ALLOWLIST_SOCKET` — the SAME atomic match-and-consume the
//!   notifier's `allowlist_match_consume` issues (see
//!   `crates/ah-static-inject/src/notifier_aarch64.rs`).
//!
//! [`authorize_with`] mirrors the notifier's `build_missed_exec_decision`
//! one-for-one: same env var, same [`render_exec_command`] rendering, same
//! injected `route_check` bool. Only the terminal mapping differs, because Tier 3
//! cannot rewrite:
//!
//! | allowlist state                       | SBI notifier      | Tier-3 observer   |
//! |---------------------------------------|-------------------|-------------------|
//! | socket unset (allowlist mode OFF)     | `Local` (runs)    | [`Decision::Allow`] |
//! | `route_check` → true  (matched)       | `Route` (rewrite) | [`Decision::Allow`] |
//! | `route_check` → false (miss OR error) | `Local` (runs)    | [`Decision::Deny`]  |
//!
//! ## Fail-safe semantics (documented, matching the SBI path)
//!
//! * **Absent socket → allow-all.** When `AH_CMDTRACE_ALLOWLIST_SOCKET` is unset
//!   or empty the allowlist mode is OFF and every exec is allowed. This matches
//!   the SBI notifier, which returns `MissedExecDecision::Local` (the command
//!   still runs) before it ever consults the allowlist. The observer must not
//!   brick a host that never opted into gating.
//! * **RPC error / miss → deny.** Once the socket IS configured the observer is
//!   gating. The concrete [`route_check_match_consume`] collapses any transport
//!   error into `false` exactly like the notifier's
//!   `allowlist_match_consume` (`attempt().unwrap_or(false)`); in the Tier-3
//!   model a `false` (the exec is not an authorized tool command, or the
//!   authority is unreachable) is a **DENY**, because an observer that cannot
//!   confirm an exec is on the allowlist must not let it through.
//!
//! The pure decision ([`authorize_with`] / [`render_exec_command`]) is
//! dependency-light and cross-platform, so it builds and unit-tests on every
//! host. The concrete unix RPC ([`route_check_match_consume`]) is `cfg(unix)`,
//! and the EndpointSecurity client layer ([`es`]) is `cfg(target_os = "macos")`.

use ah_cmdtrace_allowlist::render_cmd_string;

#[cfg(target_os = "macos")]
pub mod es;

/// The environment variable naming the command-trace allowlist service socket.
/// Identical to the one the SBI notifier and the LD_PRELOAD shim read.
pub const ALLOWLIST_SOCKET_ENV: &str = "AH_CMDTRACE_ALLOWLIST_SOCKET";

/// The observer's terminal verdict for one `AUTH_EXEC`.
///
/// Maps directly onto `ES_AUTH_RESULT_ALLOW` / `ES_AUTH_RESULT_DENY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Permit the exec (`ES_AUTH_RESULT_ALLOW`).
    Allow,
    /// Block the exec (`ES_AUTH_RESULT_DENY`).
    Deny,
}

impl Decision {
    /// `true` for [`Decision::Allow`]. Used by the C shim FFI boundary, which
    /// speaks `int` (1 = allow, 0 = deny).
    #[must_use]
    pub fn is_allow(self) -> bool {
        matches!(self, Decision::Allow)
    }
}

/// Render an exec (`exec_path` + `argv`) into the single canonical command
/// string used as the allowlist match key.
///
/// This mirrors the SBI notifier's `build_missed_exec_decision` rendering exactly
/// so the string matched here cannot drift from the one the shim / supervisor /
/// notifier match: the real exec target (the `AUTH_EXEC` executable path) goes in
/// slot 0 — NOT the spoofable `argv[0]` — followed by the caught `argv[1..]`. The
/// join + shell-escaping is [`ah_cmdtrace_allowlist::render_cmd_string`], the
/// shared renderer.
#[must_use]
pub fn render_exec_command(exec_path: &str, argv: &[String]) -> String {
    let mut effective: Vec<Vec<u8>> = Vec::with_capacity(argv.len().max(1));
    effective.push(exec_path.as_bytes().to_vec());
    effective.extend(argv.iter().skip(1).map(|a| a.as_bytes().to_vec()));
    render_cmd_string(&effective)
}

/// Pure exec-authorization decision (fully unit-testable — no ES, no live socket).
///
/// Structurally identical to the SBI notifier's `build_missed_exec_decision`:
///
/// 1. render the command with the SHARED renderer ([`render_exec_command`]);
/// 2. look up `AH_CMDTRACE_ALLOWLIST_SOCKET` via the injected `env_lookup`; if it
///    is unset/empty the allowlist mode is OFF → [`Decision::Allow`] (allow-all,
///    matching the notifier's pre-allowlist `Local`);
/// 3. otherwise ask the injected `route_check(socket, cmd)` — the SAME bool the
///    notifier's `allowlist_match_consume` returns (true ⇒ matched-and-consumed).
///    `true` ⇒ [`Decision::Allow`]; `false` (a miss, or a transport error the
///    concrete check collapses to `false`) ⇒ [`Decision::Deny`].
///
/// `env_lookup` and `route_check` are injected so tests drive every branch with
/// no environment or socket. At runtime the observer passes
/// `|k| std::env::var(k).ok()` and [`route_check_match_consume`].
pub fn authorize_with(
    exec_path: &str,
    argv: &[String],
    env_lookup: impl Fn(&str) -> Option<String>,
    route_check: impl Fn(&str, &str) -> bool,
) -> Decision {
    let cmd = render_exec_command(exec_path, argv);

    let socket = env_lookup(ALLOWLIST_SOCKET_ENV).filter(|v| !v.is_empty());
    let Some(socket) = socket else {
        // Allowlist mode OFF → allow-all (matches the SBI notifier's `Local`
        // before it consults the allowlist; the observer never opted into gating).
        return Decision::Allow;
    };

    if route_check(&socket, &cmd) {
        Decision::Allow
    } else {
        // A miss (not an authorized tool command) OR a transport error the
        // concrete check collapsed to `false`. Tier 3 cannot rewrite, so a
        // non-routable exec under an ENABLED allowlist is denied.
        Decision::Deny
    }
}

/// Runtime authorization: read the environment and issue the real RPC.
///
/// Convenience wrapper binding [`authorize_with`] to `std::env::var` and
/// [`route_check_match_consume`]. This is what the ES handler calls per exec.
///
/// Gated `cfg(unix)` because it binds the unix-only concrete RPC
/// [`route_check_match_consume`]; its sole caller is the macOS EndpointSecurity
/// [`es`] handler. Cross-platform callers use [`authorize_with`] with an
/// injected `route_check` instead.
#[cfg(unix)]
#[must_use]
pub fn authorize(exec_path: &str, argv: &[String]) -> Decision {
    authorize_with(
        exec_path,
        argv,
        |k| std::env::var(k).ok(),
        route_check_match_consume,
    )
}

/// The concrete allowlist check: one atomic `AllowlistMatchConsume` round-trip.
///
/// Byte-for-byte the same RPC the SBI notifier's `allowlist_match_consume`
/// issues — connect to the unix socket, send an SSZ-encoded
/// [`ah_command_trace_proto::Request::AllowlistMatchConsume`], read the
/// [`ah_command_trace_proto::AllowlistMatchConsumeResponse`], return its `route`
/// flag. Every transport / decode error fail-safes to `false`
/// (`attempt().unwrap_or(false)`), exactly like the notifier; the caller
/// ([`authorize_with`]) maps `false` to [`Decision::Deny`] under an enabled
/// allowlist.
///
/// The command-trace client crate (`ah-command-trace-client`) only exposes
/// one-way notification sends, so — like the notifier — this issues the
/// request/response round-trip directly with the shared proto codec.
#[cfg(unix)]
#[must_use]
pub fn route_check_match_consume(socket: &str, cmd: &str) -> bool {
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let request = ah_command_trace_proto::Request::AllowlistMatchConsume(
        ah_command_trace_proto::AllowlistMatchConsume {
            command: cmd.as_bytes().to_vec(),
        },
    );
    let payload = ah_command_trace_proto::encode_ssz(&request);
    let Ok(len) = u32::try_from(payload.len()) else {
        return false;
    };

    let attempt = || -> std::io::Result<bool> {
        let mut stream = UnixStream::connect(socket)?;
        let t = Duration::from_millis(500);
        stream.set_read_timeout(Some(t))?;
        stream.set_write_timeout(Some(t))?;
        stream.write_all(&len.to_le_bytes())?;
        stream.write_all(&payload)?;
        stream.flush()?;
        let mut rl = [0u8; 4];
        stream.read_exact(&mut rl)?;
        let rlen = u32::from_le_bytes(rl) as usize;
        if rlen > 64 * 1024 {
            return Ok(false);
        }
        let mut rb = vec![0u8; rlen];
        stream.read_exact(&mut rb)?;
        match ah_command_trace_proto::decode_ssz::<ah_command_trace_proto::Response>(&rb) {
            Ok(ah_command_trace_proto::Response::AllowlistMatchConsume(r)) => Ok(r.route),
            _ => Ok(false),
        }
    };
    attempt().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    /// The rendered command puts the real exec target in slot 0 (not the
    /// spoofable argv[0]) and preserves argv[1..], exactly like the SBI notifier.
    #[test]
    fn render_uses_exec_path_not_argv0() {
        let cmd = render_exec_command("/usr/bin/bash", &argv(&["sh", "-c", "printf x > m"]));
        assert_eq!(cmd, "/usr/bin/bash -c 'printf x > m'");
    }

    /// Empty argv still renders the exec path (never the `<unknown>` sentinel).
    #[test]
    fn render_empty_argv_uses_exec_path() {
        assert_eq!(render_exec_command("/bin/true", &[]), "/bin/true");
    }

    /// Absent socket ⇒ allowlist mode OFF ⇒ ALLOW (allow-all), matching the SBI
    /// notifier's pre-allowlist `Local`. The route_check must never be consulted.
    #[test]
    fn absent_socket_allows_all() {
        let d = authorize_with(
            "/usr/bin/curl",
            &argv(&["curl", "evil.example"]),
            |_| None,
            |_, _| panic!("route_check must not run when the socket is absent"),
        );
        assert_eq!(d, Decision::Allow);
    }

    /// An empty socket value is treated the same as unset (allow-all).
    #[test]
    fn empty_socket_value_allows_all() {
        let d = authorize_with(
            "/usr/bin/curl",
            &argv(&["curl"]),
            |k| (k == ALLOWLIST_SOCKET_ENV).then(String::new),
            |_, _| panic!("route_check must not run for an empty socket value"),
        );
        assert_eq!(d, Decision::Allow);
    }

    /// Socket set + the command matches the allowlist (route_check → true) ⇒
    /// ALLOW. The command handed to route_check is the shared-rendered form.
    #[test]
    fn matching_command_is_allowed() {
        let seen = std::cell::Cell::new(None);
        let d = authorize_with(
            "/usr/bin/git",
            &argv(&["git", "status"]),
            |k| (k == ALLOWLIST_SOCKET_ENV).then(|| "/tmp/allow.sock".to_string()),
            |sock, cmd| {
                seen.set(Some((sock.to_string(), cmd.to_string())));
                true
            },
        );
        assert_eq!(d, Decision::Allow);
        assert_eq!(
            seen.into_inner(),
            Some((
                "/tmp/allow.sock".to_string(),
                "/usr/bin/git status".to_string()
            ))
        );
    }

    /// Socket set + the command does NOT match (route_check → false) ⇒ DENY.
    /// This is the Tier-3 divergence from the SBI notifier (which would run it
    /// `Local`): a disallowed exec under an enabled allowlist is blocked.
    #[test]
    fn non_matching_command_is_denied() {
        let d = authorize_with(
            "/usr/bin/curl",
            &argv(&["curl", "http://evil.example"]),
            |k| (k == ALLOWLIST_SOCKET_ENV).then(|| "/tmp/allow.sock".to_string()),
            |_, _| false,
        );
        assert_eq!(d, Decision::Deny);
    }

    /// A transport error surfaces to `authorize_with` as `false` (the concrete
    /// check collapses errors to false), and under an enabled allowlist that is a
    /// DENY — the observer will not pass an exec it could not confirm.
    #[test]
    fn rpc_error_under_enabled_allowlist_denies() {
        // Model the concrete check's `attempt().unwrap_or(false)` behavior.
        let route_check_erroring = |_: &str, _: &str| false;
        let d = authorize_with(
            "/usr/bin/curl",
            &argv(&["curl"]),
            |k| (k == ALLOWLIST_SOCKET_ENV).then(|| "/tmp/does-not-exist.sock".to_string()),
            route_check_erroring,
        );
        assert_eq!(d, Decision::Deny);
    }

    /// `Decision::is_allow` maps the FFI `int` at the C-shim boundary.
    #[test]
    fn decision_is_allow_maps_ffi_int() {
        assert!(Decision::Allow.is_allow());
        assert!(!Decision::Deny.is_allow());
    }

    /// End-to-end through the real concrete unix RPC against a socket that does
    /// not exist: the connect fails, the check returns false, and the verdict is
    /// DENY. Proves the concrete `route_check_match_consume` fail-safes to false
    /// (no panic, no hang) and that the seam wires it to DENY.
    #[cfg(unix)]
    #[test]
    fn concrete_rpc_missing_socket_denies() {
        let dir = std::env::temp_dir().join(format!("ah-es-observer-{}", std::process::id()));
        let missing = dir.join("absent-allowlist.sock");
        let socket = missing.to_string_lossy().to_string();
        // Direct check: a missing socket ⇒ false (fail-safe), no panic.
        assert!(!route_check_match_consume(&socket, "/usr/bin/git status"));
        // Through the seam: false under an enabled allowlist ⇒ DENY.
        let d = authorize_with(
            "/usr/bin/git",
            &argv(&["git", "status"]),
            |k| (k == ALLOWLIST_SOCKET_ENV).then(|| socket.clone()),
            route_check_match_consume,
        );
        assert_eq!(d, Decision::Deny);
    }
}

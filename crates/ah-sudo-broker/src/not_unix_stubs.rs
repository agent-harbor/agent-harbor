// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-unix stubs for the unix-only public surface.
//!
//! The M1..M7 broker implementation is Unix-socket / `SCM_RIGHTS` /
//! `getpeereid` based; the Windows equivalent (named pipes + Windows token
//! SIDs + elevated helper) is tracked in the Sudo-Broker Windows milestone
//! and lands under the `win_*` modules. Until that milestone is done, the
//! Windows build gets stubs with the same public API surface so downstream
//! crates (`ah-cli`, `ah-rest-server`, `ah-tui`, …) compile without every
//! call site having to cfg-gate its `use ah_sudo_broker::{Broker, Shim, …}`.
//!
//! Every stub method that would touch the broker transport returns an
//! `Unsupported` error (via `unsupported()`) so a caller that actually tries
//! to arm/serve/execute the broker on Windows gets a clear runtime signal —
//! not a partial success or a silent no-op. Consumers that only *reference*
//! the types (imports, config plumbing, disarmed-default paths that never
//! call `Broker::bind`) are unaffected.
//!
//! Signatures MUST stay in lock-step with the real unix modules; that is
//! covered by the guard test in the parent `lib.rs`.

#![cfg(not(unix))]
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Message returned by every stub method that would touch the broker
/// transport. Callers surface this to users so it must be self-explanatory
/// out of context.
const NOT_SUPPORTED_MSG: &str = "ah-sudo-broker: the Windows implementation is not yet available (Sudo-Broker Windows milestone).";

fn unsupported<T>() -> std::io::Result<T> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        NOT_SUPPORTED_MSG,
    ))
}

// ────────────────────────────────────────────────────────────────────────────
// `shim` mirror.
// ────────────────────────────────────────────────────────────────────────────

/// Env var naming the broker's transport endpoint. Kept in lock-step with
/// `shim::SOCKET_ENV` so the resolved-config layer treats both platforms the
/// same.
pub const SOCKET_ENV: &str = "AH_SUDO_SOCKET";
/// Env var naming the real elevation binary. Kept in lock-step with
/// `shim::REAL_SUDO_ENV`.
pub const REAL_SUDO_ENV: &str = "AH_SUDO_REAL_SUDO";
/// Env var marking the broker armed/active. Kept in lock-step with
/// `shim::SESSION_ACTIVE_ENV`.
pub const SESSION_ACTIVE_ENV: &str = "AH_SUDO_SESSION_ACTIVE";

/// Non-unix mirror of [`crate::shim::Shim`]. Cannot be constructed on
/// Windows; [`Shim::create`] returns an `Unsupported` error so a caller that
/// tries to arm the broker learns immediately.
#[derive(Debug, Clone)]
pub struct Shim {
    /// Root runtime dir (never populated on Windows).
    pub dir: PathBuf,
    /// PATH-prefix bin dir (never populated on Windows).
    pub bin_dir: PathBuf,
    /// Transport endpoint (never populated on Windows).
    pub socket_path: PathBuf,
}

impl Shim {
    pub fn create(_broker_bin: &Path) -> std::io::Result<Self> {
        unsupported()
    }

    pub fn path_prefix(&self) -> &Path {
        &self.bin_dir
    }

    pub fn prepend_path(&self, base_path: &str) -> String {
        base_path.to_string()
    }

    pub fn env_vars(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    pub fn cleanup(&self) {}
}

// ────────────────────────────────────────────────────────────────────────────
// `server` mirror: Broker, BrokerConfig, BrokerContext.
// ────────────────────────────────────────────────────────────────────────────

/// Non-unix mirror of [`crate::server::BrokerConfig`]. Fields mirror the real
/// struct 1:1 so caller code that reads/writes them (e.g. setting
/// `keepalive_secs`, `use_daemon`, `ready_file`) compiles unchanged.
#[derive(Debug, Clone)]
pub struct BrokerConfig {
    /// Path that would bind the transport endpoint.
    pub socket_path: PathBuf,
    /// Optional ready-file (mirrors real semantics).
    pub ready_file: Option<PathBuf>,
    /// Comma-separated allowlist.
    pub allowed_commands: String,
    /// Whether dynamic requests are enabled.
    pub allow_dynamic: bool,
    /// Keepalive interval seconds.
    pub keepalive_secs: u64,
    /// Session id recorded in approval requests and audit entries.
    pub session_id: String,
    /// Whether to prefer the privileged-daemon backend.
    pub use_daemon: bool,
    /// Explicit `ah-fs-snapshots-daemon` socket path override.
    pub daemon_socket: Option<PathBuf>,
}

impl BrokerConfig {
    /// Build with the default keepalive interval and a generated session id.
    /// Matches the real `BrokerConfig::new` signature so callers do not need
    /// per-platform construction.
    pub fn new(socket_path: PathBuf, allowed_commands: String, allow_dynamic: bool) -> Self {
        Self {
            socket_path,
            ready_file: None,
            allowed_commands,
            allow_dynamic,
            keepalive_secs: DEFAULT_KEEPALIVE_SECS,
            session_id: default_session_id(),
            use_daemon: true,
            daemon_socket: None,
        }
    }
}

/// Mirror of `crate::arming::DEFAULT_KEEPALIVE_SECS` for callers that reach
/// for it via `BrokerConfig::new`'s default.
pub const DEFAULT_KEEPALIVE_SECS: u64 = 60;

fn default_session_id() -> String {
    format!("sudo-{}", std::process::id())
}

/// Non-unix mirror of [`crate::server::BrokerContext`]. Reserved for
/// completeness — kept as an empty struct so downstream code that names the
/// type (e.g. test scaffolding cfg-gated to unix) still compiles.
#[derive(Debug, Clone, Default)]
pub struct BrokerContext {}

/// Non-unix mirror of [`crate::server::Broker`]. `bind`/`serve` return an
/// `Unsupported` error; `stop_flag` returns a fresh unused flag so callers
/// that hold a `stop.store(true, …)` on Drop still typecheck.
pub struct Broker {
    stop: Arc<AtomicBool>,
}

impl Broker {
    pub fn bind(_config: BrokerConfig) -> std::io::Result<Self> {
        unsupported()
    }

    pub fn serve(&self) -> std::io::Result<()> {
        unsupported()
    }

    pub fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }
}

// ────────────────────────────────────────────────────────────────────────────
// `client` mirror: request_sudo, run_client, GrantResult.
// ────────────────────────────────────────────────────────────────────────────

/// Non-unix mirror of [`crate::client::GrantResult`]. Fields match the real
/// struct so caller-side pattern access (`result.granted`, `result.status`,
/// `result.message`) compiles unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantResult {
    /// Whether the broker granted permission (always `false` on Windows).
    pub granted: bool,
    /// Process exit status the CLI should propagate.
    pub status: i32,
    /// Human-readable outcome message.
    pub message: String,
}

/// Non-unix mirror of [`crate::client::request_sudo`]. Returns a denial with
/// the "not yet implemented" reason so a caller (e.g. `ah agent request-sudo`)
/// surfaces a clear message instead of failing with a partial socket error.
pub fn request_sudo(_command: &str, _reason: &str, _cwd: Option<&str>) -> GrantResult {
    GrantResult {
        granted: false,
        status: 2,
        message: NOT_SUPPORTED_MSG.to_string(),
    }
}

/// Non-unix mirror of [`crate::client::run_client`]. Returns a non-zero exit
/// so the shim front-end that would have execed this reports "broker not
/// available" rather than silently succeeding.
///
/// Uses `writeln!(stderr(), ...)` rather than `eprintln!` to comply with
/// the workspace's `disallowed-methods` policy — the message is a
/// user-facing CLI error, not a diagnostic log, so it goes to stderr
/// directly (same pattern as `crate::client::warn`).
pub fn run_client(_front_end_argv: &[String]) -> i32 {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{}", NOT_SUPPORTED_MSG);
    2
}

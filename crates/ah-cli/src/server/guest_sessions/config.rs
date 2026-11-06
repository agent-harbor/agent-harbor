// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host's choice of where sessions run (Batch K2c-1): on the host itself
//! (`host`, the default, exactly today's code path) or each in a guest VM of
//! its own (`guest`). It is opt-in through the host's own configuration only,
//! so personal, BYO and operator hosts and the local sandbox keep their zero
//! setup tax (`specs/Executor-Enrollment.md` §3.1.1, owner decision of
//! 2026-10-26).
//!
//! - `enrollment.session-runtime`: `"host"` (default) or `"guest"`.
//!   `AH_EXECUTOR_SESSION_RUNTIME` overrides it for the daemon process; the
//!   NixOS module's `services.agent-harbor.enrollment-daemon.sessionRuntime`
//!   sets that variable for the unit.
//! - `[enrollment.guest]`: `image`, `cpus`, `memory-mb`, `disk-gb`,
//!   `max-guests`, `max-session-lifetime-secs`.
//!
//! Read from the host's own layers (system, user, environment), never a
//! workspace's. Any value other than `host` or `guest` is a configuration
//! error that **fails closed**: the host treats it as guest mode without a
//! usable runtime, refuses every session and reports `bare`; it never runs a
//! session on the host because a key was misspelled.

use std::time::Duration;

/// The variable that overrides `enrollment.session-runtime`.
pub const SESSION_RUNTIME_ENV: &str = "AH_EXECUTOR_SESSION_RUNTIME";

/// The configuration key, as a JSON pointer into the merged configuration.
pub const SESSION_RUNTIME_POINTER: &str = "/enrollment/session-runtime";

/// The guest runtime's settings, as a JSON pointer.
pub const GUEST_POINTER: &str = "/enrollment/guest";

/// The default ceiling on a guest's life: D5's 24-hour maximum session
/// lifetime. The executor tears a guest down past it even when no
/// `EndSession` arrives (D8's backstop).
pub const DEFAULT_GUEST_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the host pushes a fresh recording-upload token into a guest: a
/// token lives an hour, so every 40 minutes leaves a margin.
pub const DEFAULT_RECORDING_REFRESH_INTERVAL: Duration = Duration::from_secs(40 * 60);

/// The default number of guests one host runs at once.
pub const DEFAULT_MAX_GUESTS: usize = 4;

/// Where sessions run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRuntime {
    /// On the host (the default; today's code path).
    Host,
    /// Each in a guest of its own.
    Guest,
    /// The configuration names neither: guest mode with no usable runtime
    /// (fail closed). Carries the reason.
    Misconfigured(String),
}

impl SessionRuntime {
    /// Whether this host is in guest mode (configured, or misconfigured).
    pub fn is_guest(&self) -> bool {
        !matches!(self, SessionRuntime::Host)
    }
}

/// The guest runtime's settings (`[enrollment.guest]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestRuntimeConfig {
    /// The image guests boot from when no starting point names one.
    pub image: Option<String>,
    pub cpus: Option<u32>,
    pub memory_mb: Option<u64>,
    pub disk_gb: Option<u64>,
    pub max_guests: usize,
    pub max_session_lifetime: Duration,
    pub recording_refresh_interval: Duration,
}

impl Default for GuestRuntimeConfig {
    fn default() -> Self {
        Self {
            image: None,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            max_guests: DEFAULT_MAX_GUESTS,
            max_session_lifetime: DEFAULT_GUEST_LIFETIME,
            recording_refresh_interval: DEFAULT_RECORDING_REFRESH_INTERVAL,
        }
    }
}

/// The session runtime `environment` (the override variable) and `config` (the
/// merged host configuration) select.
pub fn session_runtime_from(
    environment: Option<&std::ffi::OsStr>,
    config: &serde_json::Value,
) -> SessionRuntime {
    let named = match environment.map(|value| value.to_string_lossy().trim().to_string()) {
        Some(value) if !value.is_empty() => Some((value, SESSION_RUNTIME_ENV)),
        _ => match config.pointer(SESSION_RUNTIME_POINTER) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(value)) => {
                Some((value.trim().to_string(), "enrollment.session-runtime"))
            }
            Some(other) => {
                return SessionRuntime::Misconfigured(format!(
                    "enrollment.session-runtime is {other}, not \"host\" or \"guest\""
                ));
            }
        },
    };
    match named {
        None => SessionRuntime::Host,
        Some((value, _)) if value == "host" => SessionRuntime::Host,
        Some((value, _)) if value == "guest" => SessionRuntime::Guest,
        Some((value, from)) => SessionRuntime::Misconfigured(format!(
            "{from} is \"{value}\", not \"host\" or \"guest\""
        )),
    }
}

/// The guest runtime's settings in `config`. A malformed entry is logged and
/// its default kept.
pub fn guest_runtime_config_from(config: &serde_json::Value) -> GuestRuntimeConfig {
    let mut out = GuestRuntimeConfig::default();
    let Some(guest) = config.pointer(GUEST_POINTER) else {
        return out;
    };
    let number = |key: &str| -> Option<u64> {
        match guest.get(key) {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => value
                .as_u64()
                .or_else(|| value.as_str().and_then(|raw| raw.trim().parse().ok()))
                .or_else(|| {
                    tracing::warn!(
                        component = "guest-sessions",
                        key,
                        value = %value,
                        "enrollment.guest.{key} is not a non-negative integer; using its default"
                    );
                    None
                }),
        }
    };
    out.image = guest.get("image").and_then(|value| value.as_str()).map(str::to_string);
    out.cpus = number("cpus").and_then(|value| u32::try_from(value).ok());
    out.memory_mb = number("memory-mb");
    out.disk_gb = number("disk-gb");
    if let Some(max) = number("max-guests").filter(|max| *max > 0) {
        out.max_guests = usize::try_from(max).unwrap_or(DEFAULT_MAX_GUESTS);
    }
    if let Some(secs) = number("max-session-lifetime-secs").filter(|secs| *secs > 0) {
        out.max_session_lifetime = Duration::from_secs(secs);
    }
    out
}

/// This host's session runtime and guest settings, from the override
/// variable and the host's own configuration layers.
///
/// Decided once per daemon process, the first time a connection needs it, and
/// the same for every connection after: a reconnect never re-reads it. A
/// guest-mode daemon's guests outlive its connections, so a later read that
/// came out differently (an edited file, a file that failed to parse) must not
/// switch a connection to serving its sessions on the host while their guests
/// still run. Changing the runtime takes a daemon restart.
pub fn configured() -> (SessionRuntime, GuestRuntimeConfig) {
    static DECIDED: std::sync::OnceLock<(SessionRuntime, GuestRuntimeConfig)> =
        std::sync::OnceLock::new();
    DECIDED.get_or_init(read_configured).clone()
}

/// [`configured`]'s one read.
///
/// A configuration that cannot be loaded reads as unset, exactly as the
/// daemon's other host keys do (`enrollment.workspace-roots`,
/// `[enrollment] state-dir`), so a personal, BYO or operator host with a
/// broken file keeps today's behaviour. A guest-mode host therefore names its
/// runtime with [`SESSION_RUNTIME_ENV`] as well (the NixOS module does), which
/// no configuration file can break, and the failure is logged as an error.
fn read_configured() -> (SessionRuntime, GuestRuntimeConfig) {
    let config = match crate::config::load_config(None, None, None) {
        Ok(config) => config.resolved_json,
        Err(error) => {
            tracing::error!(
                component = "guest-sessions",
                error = %format!("{error:#}"),
                "could not load the host configuration; enrollment.session-runtime reads as \
                 unset (host) unless AH_EXECUTOR_SESSION_RUNTIME names it"
            );
            serde_json::Value::Null
        }
    };
    let environment = std::env::var_os(SESSION_RUNTIME_ENV);
    let runtime = session_runtime_from(environment.as_deref(), &config);
    tracing::info!(
        component = "guest-sessions",
        runtime = ?runtime,
        "this daemon's session runtime"
    );
    (runtime, guest_runtime_config_from(&config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_unset_key_keeps_sessions_on_the_host() {
        assert_eq!(session_runtime_from(None, &json!({})), SessionRuntime::Host);
        assert_eq!(
            session_runtime_from(None, &serde_json::Value::Null),
            SessionRuntime::Host
        );
        assert_eq!(
            session_runtime_from(None, &json!({"enrollment": {"session-runtime": "host"}})),
            SessionRuntime::Host
        );
    }

    #[test]
    fn guest_mode_is_opt_in_by_key_or_variable() {
        assert_eq!(
            session_runtime_from(None, &json!({"enrollment": {"session-runtime": "guest"}})),
            SessionRuntime::Guest
        );
        assert_eq!(
            session_runtime_from(Some(std::ffi::OsStr::new("guest")), &json!({})),
            SessionRuntime::Guest
        );
        // The variable outranks the key.
        assert_eq!(
            session_runtime_from(
                Some(std::ffi::OsStr::new("host")),
                &json!({"enrollment": {"session-runtime": "guest"}})
            ),
            SessionRuntime::Host
        );
    }

    #[test]
    fn a_misspelled_runtime_fails_closed_into_guest_mode() {
        for config in [
            json!({"enrollment": {"session-runtime": "gues"}}),
            json!({"enrollment": {"session-runtime": true}}),
        ] {
            let runtime = session_runtime_from(None, &config);
            assert!(
                matches!(runtime, SessionRuntime::Misconfigured(_)),
                "{runtime:?}"
            );
            assert!(runtime.is_guest());
        }
        assert!(session_runtime_from(Some(std::ffi::OsStr::new("vm")), &json!({})).is_guest());
    }

    /// Review of K2c-1: the runtime is decided once per daemon process. A
    /// guest-mode daemon's guests outlive its connections, so a later read
    /// that came out differently (an edited or unreadable file, a changed
    /// variable) must not switch a reconnect to serving sessions on the host.
    /// The only test in this binary that calls [`configured`].
    #[test]
    #[serial_test::serial(env)]
    fn the_runtime_is_decided_once_per_process() {
        // Restores the environment when the test ends (`serial(env)` keeps
        // every other environment-touching test out meanwhile).
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::set_var(SESSION_RUNTIME_ENV, "guest");
        let first = configured().0;
        std::env::set_var(SESSION_RUNTIME_ENV, "host");
        let second = configured().0;
        assert_eq!(first, SessionRuntime::Guest);
        assert_eq!(
            second,
            SessionRuntime::Guest,
            "a reconnect keeps the runtime the daemon started with"
        );
    }

    #[test]
    fn guest_settings_are_read_with_their_defaults() {
        let config = guest_runtime_config_from(&json!({"enrollment": {"guest": {
            "image": "/var/lib/ah/images/base.qcow2",
            "cpus": 2,
            "memory-mb": "4096",
            "max-guests": 0,
            "max-session-lifetime-secs": 3600,
        }}}));
        assert_eq!(
            config.image.as_deref(),
            Some("/var/lib/ah/images/base.qcow2")
        );
        assert_eq!(config.cpus, Some(2));
        assert_eq!(config.memory_mb, Some(4096));
        assert_eq!(config.max_guests, DEFAULT_MAX_GUESTS);
        assert_eq!(config.max_session_lifetime, Duration::from_secs(3600));
        assert_eq!(
            guest_runtime_config_from(&json!({})),
            GuestRuntimeConfig::default()
        );
    }
}

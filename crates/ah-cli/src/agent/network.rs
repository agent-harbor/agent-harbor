// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Egress (network-domain) settings + grant-sink wiring for the agent-launch
//! path (EG0/EG2a).
//!
//! This module turns the `--allow-dynamic-domains` launch flag (plus the
//! `[network]` config section and the `AH_NET_ALLOW_DYNAMIC_DOMAINS` env var)
//! into an *effective* [`DomainSettings`], following the standard precedence
//! (CLI > env > config). Since EG2a there is **no separate egress broker or
//! socket**: when the domain knob is armed the ONE per-session broker (see
//! [`crate::agent::sudo::ArmedBroker`]) registers a domain decider + grant sink
//! and serves `ah agent request-domain` over the SAME `AH_SUDO_SOCKET`. This
//! module provides the pieces that broker consumes:
//!
//! - [`DomainSettings`] / the "Network access:" prompt preamble;
//! - [`LateBoundGrantSink`] + [`resolve_grant_sink`] — the fail-closed grant sink
//!   whose resolver control channel is bound lazily.
//!
//! Everything stays disabled by default: when neither the flag, env, nor config
//! arms the knob, [`DomainSettings::resolve`] returns a disarmed value and no env
//! / prompt changes are made.
//!
//! # Grant application
//!
//! On approval the broker opens egress by sending an `AddHost` grant to the
//! in-netns filtering resolver's control channel. The trusted launcher/supervisor
//! passes that channel to the broker as an inherited fd named by
//! `AH_NET_RESOLVER_CONTROL_FD`; when it is present the grant sink is a real
//! [`ControlSocketGrantSink`]. When it is absent (a launch path that has not yet
//! wired the resolver control channel into its own sandbox), grant application
//! **fails closed**: an approved request is reported as unable to be applied
//! rather than silently claiming egress is open.

use std::sync::RwLock;

use ah_config_types::network::NetworkAccessConfig;
use ah_egress_broker::{ControlSocketGrantSink, EgressGrantSink};

/// The env var naming an inherited fd for the resolver control channel. When set
/// by the trusted launcher, the broker's grant sink writes `AddHost` grants to
/// it; the guest never holds this fd (capability authentication).
pub const RESOLVER_CONTROL_FD_ENV: &str = "AH_NET_RESOLVER_CONTROL_FD";

/// Raw launch-flag values for the egress broker, taken straight from the CLI.
/// `false` means "not specified on the CLI" so lower-precedence layers apply.
#[derive(Debug, Clone, Default)]
pub struct DomainFlags {
    /// `--allow-dynamic-domains` (a bare flag; `true` means specified).
    pub allow_dynamic_domains: bool,
}

/// The effective, precedence-resolved egress-broker settings for a session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DomainSettings {
    /// Whether the agent may request runtime access to a network domain.
    pub allow_dynamic_domains: bool,
}

/// Read the `AH_NET_*` environment variables into a `NetworkAccessConfig` overlay.
fn env_overlay() -> NetworkAccessConfig {
    fn env_bool(name: &str) -> Option<bool> {
        match std::env::var(name) {
            Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" | "" => Some(false),
                _ => None,
            },
            Err(_) => None,
        }
    }
    NetworkAccessConfig {
        allow_dynamic_domains: env_bool("AH_NET_ALLOW_DYNAMIC_DOMAINS"),
    }
}

impl DomainSettings {
    /// Resolve the effective settings from the layered configuration. Precedence
    /// (highest first): CLI flag > env var > config file.
    ///
    /// `config` is the `[network]` section already merged across config-file
    /// layers by the standard loader (and, upstream, clamped by the monotonic
    /// policy floor for this security-critical key); `flags` are the CLI args.
    pub fn resolve(config: Option<&NetworkAccessConfig>, flags: &DomainFlags) -> Self {
        let mut merged = config.cloned().unwrap_or_default();
        merged.merge(&env_overlay());
        // CLI flag overrides everything; a bare flag only overrides when passed.
        let cli = NetworkAccessConfig {
            allow_dynamic_domains: flags.allow_dynamic_domains.then_some(true),
        };
        merged.merge(&cli);
        Self {
            allow_dynamic_domains: merged.effective_allow_dynamic_domains(),
        }
    }

    /// Whether these settings arm the egress broker. The default is disarmed.
    pub fn is_armed(&self) -> bool {
        self.allow_dynamic_domains
    }

    /// The "Network access:" prompt preamble injected when armed. Returns `None`
    /// when the broker is not armed (no preamble emitted).
    pub fn prompt_preamble(&self) -> Option<String> {
        if !self.is_armed() {
            return None;
        }
        Some(String::from(
            "Network access:\n\
             - This environment restricts outbound network access. Some hosts are\n\
             \x20 reachable directly; others require approval.\n\
             - If a hostname fails to resolve (NXDOMAIN) or a connection is refused,\n\
             \x20 you may request access to that domain:\n\
             \x20   ah agent request-domain --host <fqdn> --reason '<why you need it>'\n\
             \x20 This blocks until a human approves or denies. If approved, retry the\n\
             \x20 connection (the host now resolves and its egress is allowed).\n\
             - Only request domains you actually need, and give a specific reason.\n",
        ))
    }
}

/// A grant sink whose backing resolver control channel is bound *lazily*.
///
/// The egress broker is armed early in the launch (before the concrete sandbox
/// branch — and thus its in-netns resolver — is known), but a grant may only be
/// applied once the resolver control channel is actually wired. This sink starts
/// **fail-closed**: `grant()` returns `Err` (never falsely claiming egress
/// opened) until [`wire`](Self::wire) binds a real [`ControlSocketGrantSink`].
///
/// Two things wire it:
/// - the external-launcher fast path: when `AH_NET_RESOLVER_CONTROL_FD` names an
///   inherited fd at arm time, it is bound immediately (preserving the EG0
///   behavior of a launcher that pre-wired the channel);
/// - the CLI self-launch path (EG1):
///   [`ArmedBroker::wire_resolver_control`](crate::agent::sudo::ArmedBroker::wire_resolver_control)
///   creates the resolver socketpair, binds the broker end here, and hands the
///   resolver end to the sandbox `ProcessConfig`.
pub(crate) struct LateBoundGrantSink {
    inner: RwLock<Option<ControlSocketGrantSink>>,
}

impl LateBoundGrantSink {
    fn unwired() -> Self {
        Self {
            inner: RwLock::new(None),
        }
    }

    /// Whether a real control channel is bound (a grant would be applied live).
    pub(crate) fn is_wired(&self) -> bool {
        self.inner.read().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Bind the broker end of the resolver control channel. Idempotent-safe: a
    /// second wire replaces the previous binding.
    pub(crate) fn wire(&self, stream: std::os::unix::net::UnixStream) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ControlSocketGrantSink::new(stream));
    }
}

impl EgressGrantSink for LateBoundGrantSink {
    fn grant(&self, host: &str) -> std::io::Result<()> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(sink) => sink.grant(host),
            None => Err(std::io::Error::other(format!(
                "resolver control channel not wired for this session; cannot open egress to \
                 '{host}'"
            ))),
        }
    }
}

/// Build the late-bound grant sink, pre-wiring it from `AH_NET_RESOLVER_CONTROL_FD`
/// when an external launcher already handed us the inherited fd.
pub(crate) fn resolve_grant_sink() -> std::sync::Arc<LateBoundGrantSink> {
    let sink = LateBoundGrantSink::unwired();
    if let Ok(v) = std::env::var(RESOLVER_CONTROL_FD_ENV) {
        if let Ok(fd) = v.trim().parse::<std::os::fd::RawFd>() {
            // SAFETY: the launcher hands us sole ownership of this inherited fd
            // (one end of a socketpair whose other end the resolver holds).
            let stream = unsafe {
                use std::os::fd::FromRawFd;
                std::os::unix::net::UnixStream::from_raw_fd(fd)
            };
            sink.wire(stream);
        }
    }
    std::sync::Arc::new(sink)
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn clear_env() {
        std::env::remove_var("AH_NET_ALLOW_DYNAMIC_DOMAINS");
    }

    #[test]
    #[serial_test::serial(env)]
    fn default_is_disarmed_no_preamble() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = DomainSettings::resolve(None, &DomainFlags::default());
        assert!(!s.is_armed());
        assert!(s.prompt_preamble().is_none());
    }

    #[test]
    #[serial_test::serial(env)]
    fn flag_arms_and_preamble_present() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = DomainSettings::resolve(
            None,
            &DomainFlags {
                allow_dynamic_domains: true,
            },
        );
        assert!(s.is_armed());
        let preamble = s.prompt_preamble().expect("armed → preamble");
        assert!(preamble.contains("Network access"));
        assert!(preamble.contains("ah agent request-domain"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn precedence_cli_over_env_over_config() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        // Config says off; env says on → env wins (no CLI flag).
        let config = NetworkAccessConfig {
            allow_dynamic_domains: Some(false),
        };
        std::env::set_var("AH_NET_ALLOW_DYNAMIC_DOMAINS", "1");
        let s_env = DomainSettings::resolve(Some(&config), &DomainFlags::default());
        assert!(s_env.is_armed(), "env overrides config-file false");

        // Env says off; CLI flag on → CLI wins.
        std::env::set_var("AH_NET_ALLOW_DYNAMIC_DOMAINS", "0");
        let s_cli = DomainSettings::resolve(
            Some(&config),
            &DomainFlags {
                allow_dynamic_domains: true,
            },
        );
        assert!(s_cli.is_armed(), "CLI flag overrides env off");
        clear_env();
    }
}

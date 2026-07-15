// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Egress-broker integration for the agent-launch path (EG0).
//!
//! This module is the domain-egress analog of [`crate::agent::sudo`]. It turns
//! the `--allow-dynamic-domains` launch flag (plus the `[network]` config section
//! and the `AH_NET_ALLOW_DYNAMIC_DOMAINS` env var) into an *effective*
//! [`DomainSettings`], following the standard precedence (CLI > env > config).
//! When the egress broker is armed it:
//!
//! - starts a per-session [`DomainBroker`] over a private Unix socket, with the
//!   reused [`PendingRegistry`] approval bus (an out-of-process UI resolves
//!   pending requests — EG1);
//! - exports `AH_NET_REQUEST_SOCKET` + `AH_NET_SESSION_ACTIVE=1` into the agent
//!   env so `ah agent request-domain` can reach the broker;
//! - assembles the "Network access:" prompt preamble telling the agent how to
//!   ask.
//!
//! Everything stays disabled by default: when neither the flag, env, nor config
//! arms the broker, [`DomainSettings::resolve`] returns a disarmed value and no
//! env / prompt changes are made (no behavior change from a session that never
//! heard of the egress broker).
//!
//! # Grant application
//!
//! On approval the broker opens egress by sending an `AddHost` grant to the
//! in-netns filtering resolver's control channel. The trusted launcher/supervisor
//! passes that channel to the broker as an inherited fd named by
//! `AH_NET_RESOLVER_CONTROL_FD`; when it is present the broker uses a real
//! [`ControlSocketGrantSink`]. When it is absent (a launch path that has not yet
//! wired the resolver control channel into its own sandbox — completed in EG1),
//! grant application **fails closed**: an approved request is reported as unable
//! to be applied rather than silently claiming egress is open.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use ah_config_types::network::NetworkAccessConfig;
use ah_egress_broker::{
    ApprovalDecider, ControlSocketGrantSink, DomainApprovalRequest, DomainBroker,
    DomainBrokerConfig, DomainBrokerContext, EgressGrantSink, PendingRegistry, REQUEST_SOCKET_ENV,
    SESSION_ACTIVE_ENV,
};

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
/// - the CLI self-launch path (EG1): [`ArmedDomainBroker::wire_resolver_control`]
///   creates the resolver socketpair, binds the broker end here, and hands the
///   resolver end to the sandbox `ProcessConfig`.
struct LateBoundGrantSink {
    inner: RwLock<Option<ControlSocketGrantSink>>,
}

impl LateBoundGrantSink {
    fn unwired() -> Self {
        Self {
            inner: RwLock::new(None),
        }
    }

    /// Whether a real control channel is bound (a grant would be applied live).
    fn is_wired(&self) -> bool {
        self.inner.read().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Bind the broker end of the resolver control channel. Idempotent-safe: a
    /// second wire replaces the previous binding.
    fn wire(&self, stream: std::os::unix::net::UnixStream) {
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
fn resolve_grant_sink() -> Arc<LateBoundGrantSink> {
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
    Arc::new(sink)
}

/// A live, armed egress broker for an agent session. Dropping it stops the serve
/// loop and removes the socket. Exposes the env vars to inject into the agent and
/// the prompt preamble.
pub struct ArmedDomainBroker {
    settings: DomainSettings,
    socket_dir: PathBuf,
    socket_path: PathBuf,
    serve_handle: Option<std::thread::JoinHandle<()>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _broker: std::sync::Arc<DomainBroker>,
    /// The reused approval bus an out-of-process surface resolves against (EG1).
    registry: PendingRegistry<DomainApprovalRequest>,
    /// The lazily-bound grant sink (fail-closed until the resolver control
    /// channel is wired). Shared with the broker; the launch path wires it via
    /// [`Self::wire_resolver_control`].
    grant_sink: Arc<LateBoundGrantSink>,
}

impl ArmedDomainBroker {
    /// Arm the egress broker for `settings`: bind + serve the broker and prepare
    /// the env. Returns `Ok(None)` when the settings are not armed (no behavior
    /// change). Fails closed if the broker cannot bind.
    pub fn arm(settings: DomainSettings) -> anyhow::Result<Option<Self>> {
        if !settings.is_armed() {
            return Ok(None);
        }

        // A private 0700 runtime dir holding the 0600 broker socket.
        let socket_dir = std::env::temp_dir().join(format!("ah-egress-{}", std::process::id()));
        std::fs::create_dir_all(&socket_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700));
        }
        let socket_path = socket_dir.join("broker.sock");

        let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
        let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> = Arc::new(registry.clone());
        let grant_sink = resolve_grant_sink();
        let grant_sink_dyn: Arc<dyn EgressGrantSink> = grant_sink.clone();

        let config = DomainBrokerConfig::new(socket_path.clone());
        let ctx = DomainBrokerContext::new(&config, decider, grant_sink_dyn);
        let broker = std::sync::Arc::new(DomainBroker::bind(config, ctx)?);
        let stop = broker.stop_flag();
        let serve_broker = std::sync::Arc::clone(&broker);
        let serve_handle = std::thread::spawn(move || {
            let _ = serve_broker.serve();
        });

        Ok(Some(Self {
            settings,
            socket_dir,
            socket_path,
            serve_handle: Some(serve_handle),
            stop,
            _broker: broker,
            registry,
            grant_sink,
        }))
    }

    /// Wire the resolver control channel for the CLI self-launch path (EG1).
    ///
    /// When the grant sink is not already bound (e.g. an external launcher set
    /// `AH_NET_RESOLVER_CONTROL_FD`), this creates a `socketpair`: the broker end
    /// is bound into the grant sink so an approval sends an `AddHost` grant live,
    /// and the resolver end's raw fd is returned for the caller to hand to the
    /// sandbox `ProcessConfig::resolver_control_fd` (inherited by the in-netns
    /// filtering resolver; the guest never holds it).
    ///
    /// Returns `Ok(None)` when the channel is already wired (nothing to thread).
    /// The returned fd is leaked into the caller's ownership (it must survive for
    /// inheritance by the resolver fork), mirroring the EG0 e2e proof.
    pub fn wire_resolver_control(&self) -> std::io::Result<Option<std::os::fd::RawFd>> {
        use std::os::fd::IntoRawFd;
        if self.grant_sink.is_wired() {
            return Ok(None);
        }
        let (broker_end, resolver_end) = std::os::unix::net::UnixStream::pair()?;
        self.grant_sink.wire(broker_end);
        Ok(Some(resolver_end.into_raw_fd()))
    }

    /// The env vars to inject into the agent's environment.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        vec![
            (
                REQUEST_SOCKET_ENV.to_string(),
                self.socket_path.to_string_lossy().into_owned(),
            ),
            (SESSION_ACTIVE_ENV.to_string(), "1".to_string()),
            (
                "AH_NET_ALLOW_DYNAMIC_DOMAINS".to_string(),
                if self.settings.allow_dynamic_domains {
                    "1"
                } else {
                    "0"
                }
                .to_string(),
            ),
        ]
    }

    /// The prompt preamble to inject (always `Some` for an armed broker).
    pub fn prompt_preamble(&self) -> Option<String> {
        self.settings.prompt_preamble()
    }

    /// The reused approval-bus registry, for an out-of-process approval surface
    /// (TUI/WebUI/REST — EG1) to list and resolve pending domain requests.
    pub fn registry(&self) -> &PendingRegistry<DomainApprovalRequest> {
        &self.registry
    }
}

impl Drop for ArmedDomainBroker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.serve_handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_dir_all(&self.socket_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn clear_env() {
        std::env::remove_var("AH_NET_ALLOW_DYNAMIC_DOMAINS");
    }

    #[test]
    fn default_is_disarmed_no_preamble() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = DomainSettings::resolve(None, &DomainFlags::default());
        assert!(!s.is_armed());
        assert!(s.prompt_preamble().is_none());
    }

    #[test]
    fn flag_arms_and_preamble_present() {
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
    fn precedence_cli_over_env_over_config() {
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

    #[test]
    fn arm_when_disarmed_is_none() {
        let armed = ArmedDomainBroker::arm(DomainSettings::default()).unwrap();
        assert!(armed.is_none(), "disarmed settings arm nothing");
    }

    #[test]
    fn arm_when_armed_exports_env_and_serves() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let armed = ArmedDomainBroker::arm(DomainSettings {
            allow_dynamic_domains: true,
        })
        .unwrap()
        .expect("armed");
        let env = armed.env_vars();
        assert!(env.iter().any(|(k, _)| k == REQUEST_SOCKET_ENV));
        assert!(env.iter().any(|(k, v)| k == SESSION_ACTIVE_ENV && v == "1"));
        assert!(armed.registry().list_pending().is_empty());
        // Socket exists while armed.
        assert!(armed.socket_path.exists());
    }
}

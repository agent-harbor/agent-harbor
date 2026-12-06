// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sudo-broker integration for the agent-launch path (M3).
//!
//! This module turns the `--allowed-sudo-commands` / `--allow-dynamic-sudo` /
//! `--sudo-run-as` / `--no-sudo-daemon` launch flags (and the `[sudo]` config
//! section + `AH_SUDO_*` env vars) into an *effective* [`SudoSettings`],
//! following the standard precedence (CLI > env > config-file). When the broker
//! is armed it:
//!
//! - starts a per-session [`Broker`] over a private Unix socket;
//! - creates the shim dir with a `sudo` stand-in and exposes the PATH prefix +
//!   `AH_SUDO_*` env vars to inject into the agent's environment;
//! - assembles the "Privileged commands" prompt preamble.
//!
//! On session end the [`ArmedBroker`] guard tears the broker down (disarm +
//! socket cleanup) on drop.
//!
//! Everything stays disabled by default: when neither flag nor config arms the
//! broker, [`SudoSettings::resolve`] returns a disarmed value and no env / PATH
//! / prompt changes are made.

use std::path::PathBuf;
use std::sync::Arc;

use ah_config_types::sudo::SudoConfig;
use ah_sudo_broker::{
    ApprovalDecider, ApprovalOutcome, ApprovalRequest, Broker, BrokerConfig, BrokerContext,
    Decision, DomainApprovalRequest, EgressGrantSink, GateOutcome, GateReporter, PendingRegistry,
    PolicyScope, ReportingDecider, SESSION_ACTIVE_ENV, SOCKET_ENV, Shim, SudoApprovalRequest,
    UserStore,
};

use crate::agent::network::{DomainSettings, LateBoundGrantSink, resolve_grant_sink};

/// Raw launch-flag values for the sudo broker, taken straight from the CLI
/// args. `None` / `false` mean "not specified on the CLI" so lower-precedence
/// layers can supply the value.
#[derive(Debug, Clone, Default)]
pub struct SudoFlags {
    /// `--allowed-sudo-commands <patterns>`
    pub allowed_commands: Option<String>,
    /// `--allow-dynamic-sudo` (a bare flag; `true` means specified).
    pub allow_dynamic: bool,
    /// `--sudo-run-as <user>`
    pub run_as: Option<String>,
    /// `--no-sudo-daemon` (a bare flag; `true` means specified).
    pub no_daemon: bool,
}

/// The effective, precedence-resolved sudo settings for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SudoSettings {
    /// Comma-separated allowlist (may be empty).
    pub allowed_commands: String,
    /// Whether dynamic `request-sudo` is permitted.
    pub allow_dynamic: bool,
    /// Elevation identity for approved commands (default "root").
    pub run_as: String,
    /// Whether the privileged-daemon backend may be used.
    pub use_daemon: bool,
    /// Keepalive interval (seconds) for the fallback backend.
    pub keepalive_secs: u64,
}

impl Default for SudoSettings {
    fn default() -> Self {
        Self {
            allowed_commands: String::new(),
            allow_dynamic: false,
            run_as: "root".to_string(),
            use_daemon: true,
            keepalive_secs: 60,
        }
    }
}

/// Read the `AH_SUDO_*` environment variables into a `SudoConfig` overlay.
/// Only the variables that are set produce `Some` fields, so this layer merges
/// cleanly between the config file and the CLI flags.
fn env_overlay() -> SudoConfig {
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
    SudoConfig {
        allow_dynamic: env_bool("AH_SUDO_ALLOW_DYNAMIC"),
        allowed_commands: std::env::var("AH_SUDO_ALLOWED_COMMANDS").ok(),
        run_as: std::env::var("AH_SUDO_RUN_AS").ok(),
        use_daemon: env_bool("AH_SUDO_USE_DAEMON"),
        keepalive_secs: std::env::var("AH_SUDO_KEEPALIVE_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok()),
    }
}

impl SudoSettings {
    /// Resolve the effective settings from the layered configuration. Precedence
    /// (highest first): CLI flags > env vars > config file. The lower-precedence
    /// layers are merged first, then the env overlay, then the CLI flags.
    ///
    /// `config` is the `[sudo]` section already merged across config-file layers
    /// (system/user/repo/...) by the standard loader; `flags` are the CLI args.
    pub fn resolve(config: Option<&SudoConfig>, flags: &SudoFlags) -> Self {
        // Start from the config-file layer (lowest precedence here).
        let mut merged = config.cloned().unwrap_or_default();

        // Env overlay overrides config-file values.
        merged.merge(&env_overlay());

        // CLI flags override everything. Bare boolean flags only override when
        // they were actually passed (`true`); `--no-sudo-daemon` forces
        // `use-daemon = false`.
        let cli = SudoConfig {
            allow_dynamic: flags.allow_dynamic.then_some(true),
            allowed_commands: flags.allowed_commands.clone(),
            run_as: flags.run_as.clone(),
            use_daemon: flags.no_daemon.then_some(false),
            keepalive_secs: None,
        };
        merged.merge(&cli);

        Self {
            allowed_commands: merged.effective_allowed_commands(),
            allow_dynamic: merged.effective_allow_dynamic(),
            run_as: merged.effective_run_as(),
            use_daemon: merged.effective_use_daemon(),
            keepalive_secs: merged.effective_keepalive_secs(),
        }
    }

    /// Whether these settings arm the broker (dynamic enabled or a non-empty
    /// allowlist). The default (no flags, no config) is disarmed.
    pub fn is_armed(&self) -> bool {
        self.allow_dynamic || !self.allowed_commands.trim().is_empty()
    }

    /// The "Privileged commands" prompt preamble injected when armed. Includes
    /// the allowlist summary when an allowlist is present. Returns `None` when
    /// the broker is not armed (no preamble emitted).
    pub fn prompt_preamble(&self) -> Option<String> {
        if !self.is_armed() {
            return None;
        }
        let mut s = String::from(
            "Privileged commands:\n\
             - This environment has a sudo broker. Some privileged commands may run\n\
             \x20 directly with `sudo`; others require approval.\n\
             - If `sudo <cmd>` is refused with a policy message, you may request it:\n\
             \x20   ah agent request-sudo --command '<cmd>' --reason '<why you need it>'\n\
             \x20 This blocks until a human approves or denies. If approved, run `sudo <cmd>`.\n\
             - Only request commands you actually need, and give a specific reason.\n",
        );
        let allowlist = self.allowed_commands.trim();
        if !allowlist.is_empty() {
            s.push_str(&format!(
                "- These are pre-approved and need no request: {allowlist}\n"
            ));
        }
        Some(s)
    }
}

/// Env var that overrides the `ah-sudo-broker` binary path (test seam +
/// nonstandard installs).
pub const BROKER_BIN_ENV: &str = "AH_SUDO_BROKER_BIN";

/// Locate the `ah-sudo-broker` binary the shim forwards to. Honors
/// `AH_SUDO_BROKER_BIN` first, then a sibling of the current `ah` executable
/// (the usual install layout), then `$PATH`.
fn resolve_broker_bin() -> std::io::Result<PathBuf> {
    if let Some(p) = std::env::var_os(BROKER_BIN_ENV) {
        if !p.is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("ah-sudo-broker");
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    which::which("ah-sudo-broker")
        .map_err(|_| std::io::Error::other("ah-sudo-broker binary not found"))
}

/// **Test/headless-only** gate: when this env var is truthy AND the domain
/// (egress) knob is armed, the broker attaches a background *auto-approver* that
/// supplies the human "Allow" decision headlessly for every pending
/// [`DomainApprovalRequest`]. This exists solely so an unattended end-to-end test
/// (EG2b: a real agent, launched for real, calling `ah agent request-domain`
/// inside the sandbox) can drive the REAL broker → grant → resolver → egress
/// vertical without a human at a TUI/WebUI/REST surface.
///
/// It is **not** a production default (fail-closed remains the default when the
/// gate is absent) and it does **not** bypass the broker or the grant path: it
/// drives the exact same [`PendingRegistry::resolve`] seam an out-of-process
/// approval surface (EG1's REST endpoint / the TUI) drives — it merely furnishes
/// the "Allow" verdict programmatically. The broker still parks on
/// [`ApprovalDecider::decide`], mints the request, applies the `AddHost` grant
/// through the real [`EgressGrantSink`], and fails closed if that grant cannot be
/// applied. Think of it as a headless stand-in for the human clicking "Allow".
pub const AUTO_APPROVE_DOMAINS_ENV: &str = "AH_NET_AUTO_APPROVE_DOMAINS";

/// Whether the headless domain auto-approver gate ([`AUTO_APPROVE_DOMAINS_ENV`])
/// is set to a truthy value. Absent/false/empty ⇒ disabled (fail-closed).
fn auto_approve_domains_enabled() -> bool {
    match std::env::var(AUTO_APPROVE_DOMAINS_ENV) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

/// Spawn the headless domain auto-approver thread (the [`AUTO_APPROVE_DOMAINS_ENV`]
/// seam). It polls the domain approval-bus `registry` and resolves every pending
/// [`DomainApprovalRequest`] with `AllowPersist{Session}` — exactly what a human
/// approving at the EG1 surface would post — until `stop` is set. This drives the
/// REAL broker/grant path unattended; it never bypasses it.
fn spawn_domain_auto_approver(
    registry: PendingRegistry<DomainApprovalRequest>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<()> {
    use std::sync::atomic::Ordering;
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            for req in registry.list_pending() {
                // The headless "Allow": the same decision an approving human posts
                // through the TUI/WebUI/REST surface. The broker's grant sink then
                // applies the real `AddHost` grant (and fails closed if it can't).
                registry.resolve(
                    req.id,
                    ApprovalOutcome::decision(Decision::AllowPersist {
                        scope: PolicyScope::Session,
                    }),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    })
}

/// The longest raw summary the launcher sends, in bytes: well under a link
/// frame's bound (`ah_recorder::ipc::MAX_REQUEST_BYTES`), and more than the
/// recorder shows (`ah_recorder::ipc::GATE_SUMMARY_MAX_BYTES`), which cuts
/// it again and counts what it does not show. The recorder alone escapes it.
const RAW_SUMMARY_MAX_BYTES: usize = 16 * 1024;
const _: () = assert!(RAW_SUMMARY_MAX_BYTES + 64 < ah_recorder::ipc::MAX_REQUEST_BYTES);

/// `summary` cut on a character boundary to [`RAW_SUMMARY_MAX_BYTES`].
fn raw_summary(mut summary: String) -> String {
    if summary.len() > RAW_SUMMARY_MAX_BYTES {
        let mut end = RAW_SUMMARY_MAX_BYTES;
        while !summary.is_char_boundary(end) {
            end -= 1;
        }
        summary.truncate(end);
    }
    summary
}

/// The launcher's link to the recorder that owns its session
/// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport): the gate link
/// its `main` took ([`ah_recorder::gate_link`]), which carries every gate
/// report. Each request the broker escalates is reported on it, parked and
/// then ended, and the recorder records it as a session event, which travels
/// to every server that holds the session.
pub struct RecorderGateLink {
    link: ah_recorder::gate_link::GateLinkWriter,
}

impl RecorderGateLink {
    /// The gate link this launch was handed, once. `Ok(None)` when it was
    /// handed none (no recorder, a recorder that runs no launcher, a nested
    /// launch, a limit rollover's re-made launch); an error when it was
    /// handed one it could not connect to: the launch must not start its
    /// agent with the link left open for another to take.
    pub fn taken() -> anyhow::Result<Option<Arc<Self>>> {
        match ah_recorder::gate_link::take_link() {
            Ok(link) => Ok(link.map(|link| Arc::new(Self { link }))),
            Err(reason) => Err(anyhow::anyhow!(
                "the recorder's gate link could not be taken before the agent starts \
                 (specs/Sandboxing/Sudo-Broker.md § Approval transport): {reason}"
            )),
        }
    }

    /// A link over `link`, for a test that serves the recorder's end itself.
    #[cfg(test)]
    pub(crate) fn over(link: ah_recorder::gate_link::GateLinkWriter) -> Arc<Self> {
        Arc::new(Self { link })
    }

    /// The reporter of the sudo vertical's escalations.
    pub fn sudo_reporter(self: &Arc<Self>) -> Arc<dyn GateReporter<SudoApprovalRequest>> {
        Arc::new(LinkedReporter {
            link: Arc::clone(self),
            gate: "sudo",
            summary: |request: &SudoApprovalRequest| {
                format!("as {}: {}", request.run_as, request.command)
            },
        })
    }

    /// The reporter of the domain (egress) vertical's escalations.
    pub fn domain_reporter(self: &Arc<Self>) -> Arc<dyn GateReporter<DomainApprovalRequest>> {
        Arc::new(LinkedReporter {
            link: Arc::clone(self),
            gate: "egress",
            summary: |request: &DomainApprovalRequest| request.host.clone(),
        })
    }

    /// Write `report` on the link; a failure is logged and closes it (the
    /// request still waits for a person on this host's surfaces).
    fn report(&self, report: ah_recorder::ipc::GateReport) {
        self.link.report(report);
    }

    /// Resolve each decision the recorder sends down the link on the
    /// registry of its gate (`sudo` or `egress`), as a person deciding on
    /// this host would: the parked request runs or is refused. A decision for
    /// a request no longer parked, or for a vertical not armed, changes
    /// nothing. Never logs the credential.
    pub fn resolve_decisions(
        &self,
        sudo: Option<PendingRegistry<SudoApprovalRequest>>,
        domain: Option<PendingRegistry<DomainApprovalRequest>>,
    ) -> std::io::Result<()> {
        self.link.on_decisions(move |decision| {
            let outcome = ApprovalOutcome {
                decision: broker_decision(decision.verdict),
                credential: decision.credential,
            };
            let resolved = match (decision.gate.as_str(), &sudo, &domain) {
                ("sudo", Some(registry), _) => registry.resolve(decision.request_id, outcome),
                ("egress", _, Some(registry)) => registry.resolve(decision.request_id, outcome),
                _ => false,
            };
            if !resolved {
                tracing::info!(
                    gate = %decision.gate,
                    request_id = decision.request_id,
                    "a decision for a request no longer parked here changes nothing"
                );
            }
        })
    }
}

/// The broker's decision for a [`ah_recorder::gate_link::GateVerdict`].
fn broker_decision(verdict: ah_recorder::gate_link::GateVerdict) -> Decision {
    use ah_recorder::gate_link::{GateScope, GateVerdict};
    let scope = |scope| match scope {
        GateScope::Session => PolicyScope::Session,
        GateScope::User => PolicyScope::User,
        GateScope::Project => PolicyScope::Project,
        GateScope::Organization => PolicyScope::Organization,
    };
    match verdict {
        GateVerdict::Allow => Decision::Allow,
        GateVerdict::Deny => Decision::Deny,
        GateVerdict::AllowPersist(s) => Decision::AllowPersist { scope: scope(s) },
        GateVerdict::DenyPersist(s) => Decision::DenyPersist { scope: scope(s) },
    }
}

/// A [`GateReporter`] over a [`RecorderGateLink`] for one vertical: its gate
/// name and what a person approves of its requests.
struct LinkedReporter<R> {
    link: Arc<RecorderGateLink>,
    gate: &'static str,
    summary: fn(&R) -> String,
}

impl<R: ApprovalRequest> GateReporter<R> for LinkedReporter<R> {
    fn parked(&self, request: &R) {
        self.link.report(ah_recorder::ipc::GateReport::Parked {
            gate: self.gate.to_string(),
            request_id: request.id(),
            summary: raw_summary((self.summary)(request)),
        });
    }

    fn decided(&self, request: &R, outcome: GateOutcome) {
        self.link.report(ah_recorder::ipc::GateReport::Decided {
            gate: self.gate.to_string(),
            request_id: request.id(),
            outcome: outcome.as_str().to_string(),
        });
    }
}

/// A live, armed **request broker** for an agent session — the ONE guest↔host
/// request channel (EG2a consolidation). Holds the running [`Broker`] and the
/// [`Shim`] (the 0700 runtime dir + 0600 socket + the `sudo` PATH stand-in).
/// The single socket serves BOTH `request-sudo` and `request-domain`
/// (distinguished by `ah_sudo_broker::RequestKind`).
///
/// It is armed when the sudo vertical OR the domain (egress) knob is on:
///
/// - **sudo armed** → the sudo policy engine + PATH shim + sudo credential are
///   live, and `AH_SUDO_*` are exported;
/// - **domain armed** → a domain decider + a fail-closed [`LateBoundGrantSink`]
///   are registered on the broker, the "Network access:" preamble is injected,
///   and [`Self::wire_resolver_control`] threads the resolver control fd;
/// - **domain-only** (sudo off) → the broker binds and serves ONLY domain
///   requests; sudo requests are denied by the empty policy, no sudo credential
///   is taken, and the `sudo` shim is NOT prepended to `PATH`.
///
/// Dropping it disarms the broker (its own `Drop`) and removes the shim runtime
/// dir.
pub struct ArmedBroker {
    shim: Shim,
    sudo: SudoSettings,
    domain: DomainSettings,
    /// Whether the sudo vertical is armed (gates the PATH shim + `AH_SUDO_*`).
    sudo_armed: bool,
    // The serve loop runs on a background thread; the join handle is kept so the
    // thread is joined when the broker stops.
    serve_handle: Option<std::thread::JoinHandle<()>>,
    // The headless domain auto-approver thread (EG2b test seam), present only when
    // the domain knob is armed AND `AH_NET_AUTO_APPROVE_DOMAINS` is set. It shares
    // the broker `stop` flag and is joined on drop.
    approver_handle: Option<std::thread::JoinHandle<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    // `Broker` is dropped last (after the serve thread is signaled) to disarm.
    _broker: Arc<Broker>,
    /// The domain approval-bus registry an out-of-process surface resolves
    /// against (EG1). `None` when the domain knob is off.
    domain_registry: Option<PendingRegistry<DomainApprovalRequest>>,
    /// The sudo vertical's registry, which a decision from another host
    /// resolves. `None` when dynamic sudo requests are off.
    sudo_registry: Option<PendingRegistry<SudoApprovalRequest>>,
    /// The lazily-bound grant sink shared with the broker (fail-closed until the
    /// resolver control channel is wired). `None` when the domain knob is off.
    grant_sink: Option<Arc<LateBoundGrantSink>>,
}

impl ArmedBroker {
    /// Arm the ONE request broker for `sudo` and/or `domain` settings: create the
    /// shim, bind + serve the broker, and prepare the env. Returns `Ok(None)`
    /// when NEITHER vertical is armed (no behavior change). Fails closed if the
    /// broker cannot bind/arm.
    ///
    /// Every launch arms here, before its agent starts, so this is where it
    /// takes the gate link its `main` connected to ([`RecorderGateLink::taken`]):
    /// a link it was handed but not admitted to stops the launch.
    pub fn arm(sudo: SudoSettings, domain: DomainSettings) -> anyhow::Result<Option<Self>> {
        let link = RecorderGateLink::taken()?;
        Self::arm_reporting(sudo, domain, link)
    }

    /// [`Self::arm`], reporting each escalated request of either vertical to
    /// the session's recorder over `link` ([`RecorderGateLink`]), so its
    /// surfaces on other hosts list and decide it.
    pub fn arm_reporting(
        sudo: SudoSettings,
        domain: DomainSettings,
        link: Option<Arc<RecorderGateLink>>,
    ) -> anyhow::Result<Option<Self>> {
        let sudo_armed = sudo.is_armed();
        let domain_armed = domain.is_armed();
        if !sudo_armed && !domain_armed {
            return Ok(None);
        }

        let broker_bin = resolve_broker_bin()?;
        let shim = Shim::create(&broker_bin)?;

        let mut config = BrokerConfig::new(
            shim.socket_path.clone(),
            sudo.allowed_commands.clone(),
            sudo.allow_dynamic,
        );
        config.keepalive_secs = sudo.keepalive_secs;
        // A domain-only session takes no sudo credential (nothing to run under
        // `sudo`), so the broker binds + serves without `sudo -v` / keepalive.
        config.arm_sudo = sudo_armed;

        // Register the domain vertical on the same broker when the knob is on: a
        // decider (the reused approval bus) + a fail-closed grant sink.
        let (domain_registry, grant_sink, domain_wiring) = if domain_armed {
            let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
            let sink = resolve_grant_sink();
            let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> = match &link {
                Some(link) => Arc::new(ReportingDecider::new(
                    registry.clone(),
                    link.domain_reporter(),
                )),
                None => Arc::new(registry.clone()),
            };
            let sink_dyn: Arc<dyn EgressGrantSink> = sink.clone();
            (Some(registry), Some(sink), Some((decider, sink_dyn)))
        } else {
            (None, None, None)
        };

        // The sudo vertical's decider, as `Broker::bind_with_domain` builds it
        // (a pending registry when dynamic requests are on), kept here so a
        // decision from another host can resolve it, and reporting to the
        // recorder when linked.
        let sudo_registry = config.allow_dynamic.then(PendingRegistry::<SudoApprovalRequest>::new);
        let sudo_decider: Option<Arc<dyn ApprovalDecider>> =
            sudo_registry.as_ref().map(|registry| -> Arc<dyn ApprovalDecider> {
                match &link {
                    Some(link) => Arc::new(ReportingDecider::new(
                        registry.clone(),
                        link.sudo_reporter(),
                    )),
                    None => Arc::new(registry.clone()),
                }
            });
        let user_store = if config.allow_dynamic {
            UserStore::open_default().ok()
        } else {
            None
        };
        let mut context = BrokerContext::new(&config, sudo_decider, user_store)?;
        if let Some((domain_decider, grant_sink)) = domain_wiring {
            context = context.with_domain_support(domain_decider, grant_sink);
        }
        let broker = Arc::new(Broker::bind_with(config, context)?);
        // A person's decision from another host resolves the parked request.
        if let Some(link) = &link {
            if let Err(error) =
                link.resolve_decisions(sudo_registry.clone(), domain_registry.clone())
            {
                tracing::warn!(%error, "the gate link takes no decisions; requests are decided here only");
            }
        }

        let stop = broker.stop_flag();
        let serve_broker = Arc::clone(&broker);
        let serve_handle = std::thread::spawn(move || {
            let _ = serve_broker.serve();
        });

        // EG2b headless-approval seam: when the domain knob is armed AND the
        // clearly-test/non-production `AH_NET_AUTO_APPROVE_DOMAINS` gate is set,
        // attach a background auto-approver that resolves pending domain requests
        // with the same `AllowPersist{Session}` verdict a human posts at the EG1
        // surface. This lets an unattended real-agent e2e drive the REAL broker →
        // grant → resolver → egress vertical. Absent the gate, requests fail
        // closed (block for a real human), i.e. the production default is intact.
        let approver_handle = match (&domain_registry, auto_approve_domains_enabled()) {
            (Some(registry), true) => {
                tracing::warn!(
                    "egress broker: {} is set — attaching the HEADLESS domain auto-approver \
                     (test/non-production). Domain requests will be auto-approved.",
                    AUTO_APPROVE_DOMAINS_ENV
                );
                Some(spawn_domain_auto_approver(
                    registry.clone(),
                    Arc::clone(&stop),
                ))
            }
            _ => None,
        };

        Ok(Some(Self {
            shim,
            sudo,
            domain,
            sudo_armed,
            serve_handle: Some(serve_handle),
            approver_handle,
            stop,
            _broker: broker,
            domain_registry,
            sudo_registry,
            grant_sink,
        }))
    }

    /// Whether the sudo vertical is armed. The launch path prepends the `sudo`
    /// PATH shim only when this is true (a domain-only session must not shadow
    /// the real `sudo`).
    pub fn sudo_armed(&self) -> bool {
        self.sudo_armed
    }

    /// The env vars to inject into the agent's environment. Always exports the
    /// ONE request socket `AH_SUDO_SOCKET` (used by BOTH `request-sudo` and
    /// `request-domain`). Exports the sudo markers/settings only when the sudo
    /// vertical is armed, and the domain knob marker only when it is.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let mut env = vec![(
            SOCKET_ENV.to_string(),
            self.shim.socket_path.to_string_lossy().into_owned(),
        )];
        if self.sudo_armed {
            env.push((SESSION_ACTIVE_ENV.to_string(), "1".to_string()));
            env.push((
                "AH_SUDO_ALLOW_DYNAMIC".to_string(),
                if self.sudo.allow_dynamic { "1" } else { "0" }.to_string(),
            ));
            if !self.sudo.allowed_commands.is_empty() {
                env.push((
                    "AH_SUDO_ALLOWED_COMMANDS".to_string(),
                    self.sudo.allowed_commands.clone(),
                ));
            }
            env.push(("AH_SUDO_RUN_AS".to_string(), self.sudo.run_as.clone()));
            env.push((
                "AH_SUDO_USE_DAEMON".to_string(),
                if self.sudo.use_daemon { "1" } else { "0" }.to_string(),
            ));
        }
        if self.domain.is_armed() {
            env.push(("AH_NET_ALLOW_DYNAMIC_DOMAINS".to_string(), "1".to_string()));
        }
        env
    }

    /// Build a `PATH` value with the shim dir prepended to `base_path`.
    pub fn prepend_path(&self, base_path: &str) -> String {
        self.shim.prepend_path(base_path)
    }

    /// The shim bin dir to prepend to `PATH`.
    pub fn path_prefix(&self) -> &std::path::Path {
        self.shim.path_prefix()
    }

    /// The "Privileged commands" prompt preamble to inject. `None` when the sudo
    /// vertical is not armed.
    pub fn prompt_preamble(&self) -> Option<String> {
        self.sudo.prompt_preamble()
    }

    /// The "Network access:" prompt preamble to inject. `None` when the domain
    /// knob is not armed.
    pub fn domain_preamble(&self) -> Option<String> {
        self.domain.prompt_preamble()
    }

    /// The domain approval-bus registry, for an out-of-process approval surface
    /// (TUI/WebUI/REST — EG1) to list and resolve pending domain requests. `None`
    /// when the domain knob is not armed.
    pub fn domain_registry(&self) -> Option<&PendingRegistry<DomainApprovalRequest>> {
        self.domain_registry.as_ref()
    }

    /// The sudo vertical's registry, for a surface that resolves pending
    /// sudo requests. `None` when dynamic sudo requests are off.
    pub fn sudo_registry(&self) -> Option<&PendingRegistry<SudoApprovalRequest>> {
        self.sudo_registry.as_ref()
    }

    /// Wire the resolver control channel for the CLI self-launch path (EG1).
    ///
    /// When the domain knob is armed and the grant sink is not already bound
    /// (e.g. an external launcher set `AH_NET_RESOLVER_CONTROL_FD`), this creates
    /// a `socketpair`: the broker end is bound into the grant sink so an approval
    /// sends an `AddHost` grant live, and the resolver end's raw fd is returned
    /// for the caller to hand to the sandbox `ProcessConfig::resolver_control_fd`
    /// (inherited by the in-netns filtering resolver; the guest never holds it).
    ///
    /// Returns `Ok(None)` when the domain knob is off or the channel is already
    /// wired (nothing to thread). The returned fd is leaked into the caller's
    /// ownership (it must survive for inheritance by the resolver fork).
    pub fn wire_resolver_control(&self) -> std::io::Result<Option<std::os::fd::RawFd>> {
        use std::os::fd::IntoRawFd;
        let Some(sink) = &self.grant_sink else {
            return Ok(None);
        };
        if sink.is_wired() {
            return Ok(None);
        }
        let (broker_end, resolver_end) = std::os::unix::net::UnixStream::pair()?;
        sink.wire(broker_end);
        Ok(Some(resolver_end.into_raw_fd()))
    }
}

impl Drop for ArmedBroker {
    fn drop(&mut self) {
        // Signal the serve loop to stop, join it, then drop the broker (disarm).
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.serve_handle.take() {
            let _ = h.join();
        }
        // Join the headless auto-approver (shares the same stop flag).
        if let Some(h) = self.approver_handle.take() {
            let _ = h.join();
        }
        self.shim.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launcher links its recorder before the agent starts, and each
    /// request its broker escalates reaches the recorder as a park, then as
    /// its end: the command (or the domain) a person approves, never the
    /// credential (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
    ///
    /// The recorder's end is the real gate link on a real private socket; the
    /// broker's decider is the real pending registry behind the reporting
    /// decider.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_linked_launcher_reports_each_escalation_to_its_recorder() {
        use ah_recorder::ipc::{GateReport, IpcCommand};
        use ah_sudo_broker::{PeerIdentity, ReportingDecider, SudoApprovalRequest};

        let (commands_tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let (address, _) = ah_recorder::gate_link::serve(
            "s-1",
            commands_tx,
            Arc::new(std::sync::atomic::AtomicU32::new(std::process::id())),
            ah_recorder::gate_link::LauncherDepth::PtyChild,
        )
        .expect("serve the link");
        let recorder = tokio::spawn(async move {
            let mut got = Vec::new();
            while got.len() < 4 {
                match commands.recv().await {
                    Some(IpcCommand::Gate { report, .. }) => got.push(report),
                    other => panic!("unexpected {other:?}"),
                }
            }
            got
        });

        let link = RecorderGateLink::over(
            ah_recorder::gate_link::GateLinkWriter::connect(&address).expect("connect"),
        );
        let registry = PendingRegistry::<SudoApprovalRequest>::new();
        let decider = ReportingDecider::new(registry.clone(), link.sudo_reporter());
        let request = SudoApprovalRequest {
            id: 7,
            session_id: "s-1".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: "systemctl restart docker".to_string(),
            reason: None,
            cwd: "/work".to_string(),
            run_as: "root".to_string(),
            armed: false,
        };
        let parked = std::thread::spawn(move || decider.decide(&request));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while registry.list_pending().is_empty() {
            assert!(std::time::Instant::now() < deadline, "the request parks");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(registry.resolve(
            7,
            ApprovalOutcome {
                decision: Decision::Allow,
                credential: Some("hunter2".to_string()),
            }
        ));
        tokio::task::spawn_blocking(move || parked.join())
            .await
            .expect("join")
            .expect("decide")
            .expect("allowed");

        let domains = PendingRegistry::<DomainApprovalRequest>::with_timeout(
            std::time::Duration::from_millis(20),
        );
        let domain_decider = ReportingDecider::new(domains, link.domain_reporter());
        let domain = DomainApprovalRequest {
            id: 2,
            session_id: "s-1".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            host: "registry.npmjs.org".to_string(),
            reason: None,
            cwd: "/work".to_string(),
        };
        tokio::task::spawn_blocking(move || domain_decider.decide(&domain))
            .await
            .expect("join")
            .expect_err("nobody decides: it expires");

        let got = recorder.await.expect("recorder");
        assert_eq!(
            got,
            vec![
                GateReport::Parked {
                    gate: "sudo".to_string(),
                    request_id: 7,
                    summary: "as root: systemctl restart docker".to_string(),
                },
                GateReport::Decided {
                    gate: "sudo".to_string(),
                    request_id: 7,
                    outcome: "approved".to_string(),
                },
                GateReport::Parked {
                    gate: "egress".to_string(),
                    request_id: 2,
                    summary: "registry.npmjs.org".to_string(),
                },
                GateReport::Decided {
                    gate: "egress".to_string(),
                    request_id: 2,
                    outcome: "expired".to_string(),
                },
            ]
        );
    }

    /// A person's decision from another host, sent down the gate link,
    /// resolves the request the broker parked, credential included, as the
    /// request's own gate; a decision for an unknown request changes nothing
    /// (`specs/Sandboxing/Sudo-Broker.md` § Approval transport).
    #[test]
    fn a_decision_down_the_link_resolves_the_parked_request() {
        use ah_recorder::gate_link::{GateDecision, GateScope, GateVerdict};
        use ah_sudo_broker::{PeerIdentity, SudoApprovalRequest};

        let (commands_tx, _commands) = tokio::sync::mpsc::unbounded_channel();
        let (address, sender) = ah_recorder::gate_link::serve(
            "s-1",
            commands_tx,
            Arc::new(std::sync::atomic::AtomicU32::new(std::process::id())),
            ah_recorder::gate_link::LauncherDepth::PtyChild,
        )
        .expect("serve the link");
        let link = RecorderGateLink::over(
            ah_recorder::gate_link::GateLinkWriter::connect(&address).expect("connect"),
        );
        let sudo = PendingRegistry::<SudoApprovalRequest>::new();
        let domains = PendingRegistry::<DomainApprovalRequest>::new();
        link.resolve_decisions(Some(sudo.clone()), Some(domains.clone()))
            .expect("reader");

        let request = SudoApprovalRequest {
            id: 7,
            session_id: "s-1".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: "systemctl restart docker".to_string(),
            reason: None,
            cwd: "/work".to_string(),
            run_as: "root".to_string(),
            armed: false,
        };
        let parking = sudo.clone();
        let parked = std::thread::spawn(move || parking.decide(&request));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while sudo.list_pending().is_empty() {
            assert!(std::time::Instant::now() < deadline, "the request parks");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let decide = |request_id, verdict, credential: Option<&str>| GateDecision {
            gate: "sudo".to_string(),
            request_id,
            verdict,
            credential: credential.map(str::to_string),
        };
        // Unknown first: it changes nothing, and the real one still lands.
        while sender.send(&decide(99, GateVerdict::Deny, None)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "the recorder holds the link"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        sender
            .send(&decide(
                7,
                GateVerdict::AllowPersist(GateScope::User),
                Some("hunter2"),
            ))
            .expect("send");
        let outcome = parked.join().expect("join").expect("decided");
        assert_eq!(
            outcome.decision,
            Decision::AllowPersist {
                scope: PolicyScope::User
            }
        );
        // Compared without printing it on failure.
        assert!(
            outcome.credential.as_deref() == Some("hunter2"),
            "the credential"
        );
        assert!(domains.list_pending().is_empty());
    }

    /// A launch handed no gate link has none, and the launcher sends a
    /// summary raw (the recorder alone escapes it), cut on a character
    /// boundary only past what a frame may carry.
    #[test]
    fn a_launch_handed_no_link_has_none_and_summaries_go_raw() {
        assert!(RecorderGateLink::taken().expect("no error").is_none());
        assert_eq!(raw_summary("echo a\\b\n".to_string()), "echo a\\b\n");
        let long = "é".repeat(RAW_SUMMARY_MAX_BYTES);
        let cut = raw_summary(long);
        assert!(cut.len() <= RAW_SUMMARY_MAX_BYTES && cut.len() > RAW_SUMMARY_MAX_BYTES - 2);
    }

    /// Serializes tests that mutate the process-global `AH_SUDO_*` env vars.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn clear_env() {
        for k in [
            "AH_SUDO_ALLOW_DYNAMIC",
            "AH_SUDO_ALLOWED_COMMANDS",
            "AH_SUDO_RUN_AS",
            "AH_SUDO_USE_DAEMON",
            "AH_SUDO_KEEPALIVE_SECS",
        ] {
            std::env::remove_var(k);
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn default_is_disarmed_no_preamble() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = SudoSettings::resolve(None, &SudoFlags::default());
        assert!(!s.is_armed());
        assert!(s.prompt_preamble().is_none());
    }

    #[test]
    #[serial_test::serial(env)]
    fn flag_allow_dynamic_arms() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let flags = SudoFlags {
            allow_dynamic: true,
            ..Default::default()
        };
        let s = SudoSettings::resolve(None, &flags);
        assert!(s.is_armed());
        assert!(s.allow_dynamic);
    }

    #[test]
    #[serial_test::serial(env)]
    fn flag_allowlist_arms_and_preamble_lists_it() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let flags = SudoFlags {
            allowed_commands: Some("apt-get *, npm *".to_string()),
            ..Default::default()
        };
        let s = SudoSettings::resolve(None, &flags);
        assert!(s.is_armed());
        let preamble = s.prompt_preamble().expect("armed → preamble");
        assert!(preamble.contains("sudo broker"));
        assert!(preamble.contains("apt-get *, npm *"));
        assert!(preamble.contains("ah agent request-sudo"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn dynamic_only_preamble_has_no_allowlist_line() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = SudoSettings::resolve(
            None,
            &SudoFlags {
                allow_dynamic: true,
                ..Default::default()
            },
        );
        let preamble = s.prompt_preamble().unwrap();
        assert!(!preamble.contains("pre-approved"));
    }

    // CLI flag overrides env overrides config file (the M3 precedence test).
    #[test]
    #[serial_test::serial(env)]
    fn test_config_precedence_for_sudo_keys() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();

        // Config file says allowlist="config-cmd", run-as="cfguser", dynamic off.
        let config = SudoConfig {
            allow_dynamic: Some(false),
            allowed_commands: Some("config-cmd *".to_string()),
            run_as: Some("cfguser".to_string()),
            use_daemon: Some(true),
            keepalive_secs: Some(10),
        };

        // Env overrides allowlist + run-as + keepalive.
        std::env::set_var("AH_SUDO_ALLOWED_COMMANDS", "env-cmd *");
        std::env::set_var("AH_SUDO_RUN_AS", "envuser");
        std::env::set_var("AH_SUDO_KEEPALIVE_SECS", "20");

        // Resolve with NO CLI override for allowlist → env wins over config.
        let s_env = SudoSettings::resolve(Some(&config), &SudoFlags::default());
        assert_eq!(
            s_env.allowed_commands, "env-cmd *",
            "env overrides config for the allowlist"
        );
        assert_eq!(s_env.run_as, "envuser", "env overrides config for run-as");
        assert_eq!(s_env.keepalive_secs, 20, "env overrides config keepalive");

        // Now a CLI flag overrides the env value.
        let flags = SudoFlags {
            allowed_commands: Some("cli-cmd *".to_string()),
            run_as: Some("cliuser".to_string()),
            allow_dynamic: true,
            no_daemon: true,
        };
        let s_cli = SudoSettings::resolve(Some(&config), &flags);
        assert_eq!(
            s_cli.allowed_commands, "cli-cmd *",
            "CLI flag overrides the env var for the allowlist"
        );
        assert_eq!(
            s_cli.run_as, "cliuser",
            "CLI flag overrides the env var for run-as"
        );
        assert!(
            s_cli.allow_dynamic,
            "CLI --allow-dynamic-sudo overrides config-file false"
        );
        assert!(
            !s_cli.use_daemon,
            "CLI --no-sudo-daemon overrides config-file use-daemon=true"
        );
        // keepalive had no CLI override → still the env value.
        assert_eq!(s_cli.keepalive_secs, 20);

        clear_env();
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_prompt_preamble_emitted_when_armed() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        // Armed → preamble present.
        let armed = SudoSettings::resolve(
            None,
            &SudoFlags {
                allow_dynamic: true,
                ..Default::default()
            },
        );
        assert!(armed.prompt_preamble().is_some());
        // Not armed → preamble absent.
        let disarmed = SudoSettings::resolve(None, &SudoFlags::default());
        assert!(disarmed.prompt_preamble().is_none());
    }

    // Neither vertical armed → the broker is not started (strict no-op default).
    #[test]
    #[serial_test::serial(env)]
    fn arm_neither_vertical_is_none() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        std::env::remove_var("AH_NET_ALLOW_DYNAMIC_DOMAINS");
        let armed = ArmedBroker::arm(SudoSettings::default(), DomainSettings::default()).unwrap();
        assert!(armed.is_none(), "no sudo, no domain → nothing armed");
    }

    // Domain-only: the ONE socket binds and serves domain requests WITHOUT taking
    // a sudo credential, exports `AH_SUDO_SOCKET` but NOT the sudo session marker,
    // and does not shadow `sudo` on PATH.
    #[test]
    #[serial_test::serial(env)]
    fn arm_domain_only_serves_on_one_socket_without_sudo() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        std::env::remove_var("AH_NET_ALLOW_DYNAMIC_DOMAINS");
        // A stub broker-bin path so `Shim::create` can write its `sudo` stand-in;
        // the domain-only broker never execs it (`arm_sudo == false`).
        std::env::set_var(BROKER_BIN_ENV, "/bin/true");

        let armed = ArmedBroker::arm(
            SudoSettings::default(),
            DomainSettings {
                allow_dynamic_domains: true,
            },
        )
        .unwrap()
        .expect("the domain knob arms the one broker");

        assert!(!armed.sudo_armed(), "sudo vertical must be off");
        let env = armed.env_vars();
        // The ONE request socket is exported (used by request-domain).
        assert!(
            env.iter().any(|(k, _)| k == SOCKET_ENV),
            "AH_SUDO_SOCKET must be exported as the one request socket"
        );
        // But the sudo session marker is NOT (sudo is off).
        assert!(
            !env.iter().any(|(k, _)| k == SESSION_ACTIVE_ENV),
            "domain-only must not claim the sudo session is active"
        );
        assert!(
            env.iter().any(|(k, v)| k == "AH_NET_ALLOW_DYNAMIC_DOMAINS" && v == "1"),
            "domain knob marker must be exported"
        );
        // The domain approval-bus registry is available for EG1 surfaces...
        assert!(armed.domain_registry().is_some());
        // ...and the ONE socket is actually bound.
        assert!(
            armed.shim.socket_path.exists(),
            "the one broker socket exists"
        );
        // No preamble for the (disarmed) sudo vertical; the network one is present.
        assert!(armed.prompt_preamble().is_none());
        assert!(armed.domain_preamble().is_some());

        std::env::remove_var(BROKER_BIN_ENV);
        std::env::remove_var("AH_NET_ALLOW_DYNAMIC_DOMAINS");
    }

    // The headless auto-approver (EG2b test seam) resolves a pending domain
    // request with the same `AllowPersist{Session}` verdict a human posts at the
    // EG1 surface — driving the REAL `PendingRegistry::resolve` seam, not a bypass.
    #[test]
    #[serial_test::parallel(env)]
    fn headless_auto_approver_resolves_pending_domain_request() {
        use ah_sudo_broker::PeerIdentity;
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_domain_auto_approver(registry.clone(), Arc::clone(&stop));

        // The broker would call `decide` (parks the request as pending). Drive that
        // path from a worker thread; the auto-approver must unblock it.
        let reg = registry.clone();
        let worker = std::thread::spawn(move || {
            let req = DomainApprovalRequest {
                id: 42,
                session_id: "eg2b-unit".to_string(),
                requester: PeerIdentity {
                    uid: Some(1000),
                    gid: Some(1000),
                    sid: None,
                },
                host: "api.example.com".to_string(),
                reason: Some("unit test".to_string()),
                cwd: "/tmp".to_string(),
            };
            <PendingRegistry<DomainApprovalRequest> as ApprovalDecider<DomainApprovalRequest>>::decide(
                &reg, &req,
            )
        });

        // The parked `decide` must be resolved by the auto-approver promptly.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            worker.is_finished(),
            "the headless auto-approver should have resolved the pending domain request"
        );
        let outcome = worker.join().unwrap().expect("decide should return an outcome");
        assert_eq!(
            outcome.decision,
            Decision::AllowPersist {
                scope: PolicyScope::Session
            },
            "auto-approver must post the AllowPersist{{Session}} human-Allow verdict"
        );

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = handle.join();
    }

    #[test]
    #[serial_test::serial(env)]
    fn auto_approve_domains_gate_defaults_off() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::remove_var(AUTO_APPROVE_DOMAINS_ENV);
        assert!(
            !auto_approve_domains_enabled(),
            "the headless auto-approver is off by default (fail-closed)"
        );
        std::env::set_var(AUTO_APPROVE_DOMAINS_ENV, "1");
        assert!(auto_approve_domains_enabled());
        std::env::set_var(AUTO_APPROVE_DOMAINS_ENV, "0");
        assert!(!auto_approve_domains_enabled());
        std::env::remove_var(AUTO_APPROVE_DOMAINS_ENV);
    }
}

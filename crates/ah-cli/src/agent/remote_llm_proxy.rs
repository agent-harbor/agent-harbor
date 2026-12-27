// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launching an agent through the remote LLM proxy
//! (`specs/Remote-LLM-Proxy-Launch.md` § Client side and § Failure behaviour;
//! milestone M5 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`,
//! decisions Q5, Q6, Q11, Q12 and Q15).
//!
//! Every piece of the remote-mode launch lives here, so the launchers only
//! branch into it:
//!
//! 1. [`resolve_for_launch`] decides, before the agent is prepared, whether
//!    this launch is in remote mode ([`select_llm_proxy_mode`], decision Q5)
//!    and refuses the launches remote mode cannot serve. Remote mode does not
//!    depend on `--no-monitoring`: monitoring decides what is recorded, the
//!    proxy decides where the agent's provider traffic goes.
//! 2. [`launch_config`] gives the agent adapter the placeholder credential
//!    ([`PROXY_PLACEHOLDER_API_KEY`]), so it neither asks for nor copies a real
//!    one into the session home.
//! 3. [`prepare_agent_command`] obtains the verified CA, the device token and
//!    the capture session ([`RemoteProxyClient`]) **before the agent starts**,
//!    and wraps the agent in the device relay
//!    (`llm-api-proxy raw-tls-mitm-launch --remote-proxy`): the agent's
//!    environment points at the loopback relay and at the verified CA, every
//!    provider credential the operator exported is removed and replaced by
//!    the placeholder (Q12), and the device token goes to the relay on a
//!    named pipe ([`llm_api_proxy::remote::relay::create_credential_fifo`]),
//!    never in an argument or an environment variable (Q6).
//!    When the agent's measured switching strategy writes its native login
//!    (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`), the relay also
//!    runs the session's credential shim ([`plan_credential_shim`]), with
//!    its per-session key on the same pipe.
//! 4. [`prepare_recorded_launch`] runs the same preparation for a recorded
//!    launch before the recorder starts, so the recording's session metadata
//!    names the proxy and the capture session (Q15); the inner launch joins
//!    that capture session ([`RECORD_LLM_PROXY_ENV`]).
//!
//! Every failure fails the launch with a diagnostic. There is no fallback to
//! direct provider access, except the two the configuration asks for
//! (decision Q31, `specs/Remote-LLM-Proxy-Launch.md` § "Which agents remote mode
//! applies to"): an agent listed in `llm-proxy.direct-agents` is never routed
//! ([`resolve_for_launch`]), and with `llm-proxy.unserved-agents = "direct"`
//! an agent the proxy answers `remote_proxy_no_account` for launches directly
//! ([`open_capture_session`]). Both announce themselves on stderr.

use std::path::{Path, PathBuf};

use ah_agents::llm_credentials::{
    AGENT_CREDENTIAL_ENV_VARS, PROXY_PLACEHOLDER_API_KEY, launch_credential_roles,
};
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use ah_config_types::llm_proxy::{
    LlmProxyMode, RemoteLlmProxy, UnservedAgents, select_llm_proxy_mode,
};
use ah_domain_types::AgentSoftware;
pub use ah_tui::record::{RECORD_LLM_PROXY_ENV, RecordedLlmProxy};
use anyhow::Context as _;

use crate::connect_retry::ConnectRetry;
use crate::llm_proxy_client::{CaptureSessionParams, RemoteProxyClient};
use ah_credentials::held_placeholder::PlaceholderDescriptor;

pub mod acp_bridge;
pub mod daemon_account_source;
pub mod guest;
mod held_placeholder;
pub mod usage_feed;

/// A launch in remote mode: the proxy and its trust anchors, and the layered
/// configuration they were read from. The configuration is kept because the
/// launch scrubs `AH_HOME` and the other configuration-locating variables
/// before the agent command is prepared; the vouching server is resolved
/// from this snapshot, not from whatever a later load would find.
#[derive(Clone)]
pub struct RemoteLlmProxyLaunch {
    /// The remote proxy (Q5).
    pub proxy: RemoteLlmProxy,
    /// The agent whose provider traffic the launch carries: the launched
    /// agent, or for the ACP client the agent it bridges to (decision Q96).
    /// The capture session, the proxy host's account, the placeholders and
    /// the trust variables are this agent's.
    served_agent: AgentSoftware,
    /// For the ACP client, the bridged agent it was resolved from.
    bridge: Option<acp_bridge::AcpBridge>,
    config: std::sync::Arc<crate::config::ConfigResult>,
    /// `llm-proxy.unserved-agents` (decision Q31).
    unserved: UnservedAgents,
    /// The capture session [`open_capture_session`] opened before the agent
    /// is prepared; the launch joins it rather than opening a second one.
    opened: Option<RecordedLlmProxy>,
    /// The session's effective repository LLM policy in portable form, sent
    /// with the capture-session request (RLP-AREQ6, decision Q35).
    llm_policy: Option<ah_credentials::remote_policy::PortableRepoLlmPolicy>,
    /// The session's persisted `associated_account`, sent as the affinity
    /// hint (decision Q34): a fork's inherited account, a resumed or migrated
    /// session's.
    associated_account: Option<String>,
    /// The agent conversation the operator's passthrough arguments continue
    /// (`--resume <id>`, with or without `--fork-session`; `codex exec
    /// resume|fork <id>`), sent as `continues_native_session` so the proxy
    /// keeps the conversation on the account that holds its prompt cache
    /// (RAR-AREQ6, decision Q119).
    continues_native_session: Option<String>,
    /// The parent's AH session id when the launched session is a fork child
    /// (its row's `forked_from_session_id`), sent as `forked_from` so the
    /// proxy starts it on the parent's current account (ABG-M1).
    forked_from: Option<String>,
    /// The Manager's feed stage for this launch (`ah agent start
    /// --manager-feed`), sent as `manager_feed`.
    manager_feed: Option<ah_domain_types::manager_feed::ManagerFeedSpec>,
    /// The selection strategy the launch chose (`--accounts-strategy`), sent
    /// as `selection_strategy` when it is one the proxy host's scored choice
    /// is ordered by: `highest-limit` or `round-robin`
    /// ([`wire_strategy`]). ASTR-AREQ1.
    selection_strategy: Option<String>,
    /// The Manager's prefix-normalization stage for this launch (`ah agent
    /// start --prefix-normalization`), sent as `prefix_normalization`.
    prefix_normalization: Option<ah_domain_types::prefix_normalization::PrefixNormalizationSpec>,
    /// The account the proxy bound the capture session this launch opened
    /// to, with why (`selection_reason`).
    selected: Option<(String, Option<String>)>,
    /// The route to the proxy from inside the Linux namespace sandbox,
    /// resolved once, on this host, when the relay command is prepared
    /// ([`RemoteLlmProxyLaunch::resolve_linux_sandbox_route`]), so the relay's
    /// `--remote-proxy-dial` and the sandbox's allowlist name the same
    /// address.
    #[cfg(target_os = "linux")]
    linux_sandbox_route: std::sync::OnceLock<LinuxSandboxRoute>,
    /// The launch's one budget for retrying transient connection and name
    /// resolution failures, drawn from by every call to the server and the
    /// proxy and by the proxy host's lookup (decision Q103), so the latency
    /// the retries add to the launch stays bounded.
    connect_retry: ConnectRetry,
}

impl RemoteLlmProxyLaunch {
    /// Attach the session's policy and affinity hint, sent when the capture
    /// session is opened.
    pub fn with_session_context(
        mut self,
        llm_policy: Option<ah_credentials::remote_policy::PortableRepoLlmPolicy>,
        associated_account: Option<String>,
    ) -> Self {
        self.llm_policy = llm_policy;
        self.associated_account = associated_account;
        self
    }

    /// Name the agent conversation the launch continues (decision Q119),
    /// read from its passthrough arguments
    /// ([`continued_native_session`]).
    pub fn with_continued_native_session(mut self, conversation: Option<String>) -> Self {
        self.continues_native_session = conversation;
        self
    }

    /// Name the parent of a fork child (its session row's
    /// `forked_from_session_id`), sent as `forked_from` (ABG-M1). Blank is
    /// none.
    pub fn with_forked_from(mut self, parent: Option<String>) -> Self {
        self.forked_from = parent.filter(|parent| !parent.trim().is_empty());
        self
    }

    /// Name the selection strategy of the launch (`--accounts-strategy`),
    /// with the launch's named account, if any: a named account is step 1 of
    /// the selection and takes no strategy ([`wire_strategy`]).
    pub fn with_selection_strategy(
        mut self,
        strategy: Option<ah_credentials::SelectionStrategy>,
        account: Option<&str>,
    ) -> Self {
        self.selection_strategy = wire_strategy(strategy, account);
        self
    }

    /// Name the Manager feed stage the session's proxy runs (FM-AREQ36).
    pub fn with_manager_feed(
        mut self,
        spec: Option<ah_domain_types::manager_feed::ManagerFeedSpec>,
    ) -> Self {
        self.manager_feed = spec;
        self
    }

    /// Name the prefix-normalization stage the session's proxy runs
    /// (FM-AREQ37).
    pub fn with_prefix_normalization(
        mut self,
        spec: Option<ah_domain_types::prefix_normalization::PrefixNormalizationSpec>,
    ) -> Self {
        self.prefix_normalization = spec;
        self
    }

    /// The account the proxy bound the capture session this launch opened
    /// to (`None` when it joined a session opened elsewhere).
    pub fn selected_account(&self) -> Option<&str> {
        self.selected.as_ref().map(|(account, _)| account.as_str())
    }

    /// The OpenCode provider whose models the session must run (decision
    /// Q106): the provider of the placeholder login of the capture session
    /// this launch opened, or of the one it joins (as [`prepare_relay`] will
    /// find it). Every OpenCode account carries one, a provider API key
    /// included (Q106 as amended on 2026-11-02). `None` when the launch
    /// serves another agent, when the session carries a login OpenCode
    /// cannot use, or before a session is opened.
    pub fn opencode_session_provider(&self) -> Option<String> {
        if self.served_agent != AgentSoftware::Opencode || self.bridge.is_some() {
            return None;
        }
        session_opencode_provider(
            self.proxy.url.origin(),
            self.opened.clone().or_else(joined_capture_session),
        )
    }

    /// The agent whose provider traffic the launch carries, and whose
    /// account the proxy host selects: for the ACP client, the bridged agent
    /// (decision Q96), otherwise the launched agent.
    pub fn served_agent(&self) -> AgentSoftware {
        self.served_agent
    }

    /// The agent [`prepare_agent_command`] prepares for `launched`: for the
    /// ACP client, the bridged agent it was resolved with (decision Q96);
    /// otherwise `launched` itself. The ACP client without a resolved
    /// bridge, or a bridge resolved for another launch, is refused, never
    /// served under another agent's capture session.
    fn served_agent_for(&self, launched: AgentSoftware) -> anyhow::Result<AgentSoftware> {
        match (&self.bridge, launched) {
            (Some(bridge), AgentSoftware::Acp) => Ok(bridge.agent),
            (None, AgentSoftware::Acp) => anyhow::bail!(
                "remote LLM proxy mode cannot launch the ACP client without the agent it bridges \
                 to; the launch is refused rather than sent to the provider directly"
            ),
            (Some(bridge), other) => anyhow::bail!(
                "remote LLM proxy mode was resolved for the ACP client bridged to `{}` but asked \
                 to launch `{}`; the launch is refused",
                bridge.command,
                other.cli_arg()
            ),
            (None, other) => Ok(other),
        }
    }
}

/// The error code of a capture session refused because the proxy host has no
/// account of the agent and none was named (`llm_api_proxy::remote::injection`,
/// `InjectionError::NoAccount`). The only refusal that
/// `llm-proxy.unserved-agents = "direct"` turns into a direct launch
/// (decision Q31).
pub const NO_ACCOUNT_CODE: &str = "remote_proxy_no_account";

/// Whether `error`, the answer to a capture-session request made without
/// `--account`, says that the proxy serves no account of the agent: the one
/// case `llm-proxy.unserved-agents = "direct"` launches directly (decision
/// Q31). Every other failure means routing was intended and something is
/// broken (a token, the CA, reachability, an account the proxy has but
/// cannot present), so it keeps failing the launch.
pub fn falls_back_when_unserved(error: &crate::llm_proxy_client::RemoteProxyClientError) -> bool {
    matches!(
        error,
        crate::llm_proxy_client::RemoteProxyClientError::ProxyRefused { code, .. }
            if code == NO_ACCOUNT_CODE
    )
}

/// The stderr line of a launch `llm-proxy.direct-agents` keeps off the proxy.
fn direct_agent_note(agent: AgentSoftware, proxy: &RemoteLlmProxy) -> String {
    format!(
        "ah: llm-proxy: {agent} is listed in llm-proxy.direct-agents; it launches directly with \
         this device's own login, not through {url}",
        agent = agent.cli_arg(),
        url = proxy.url
    )
}

/// The stderr line of a launch `llm-proxy.unserved-agents = "direct"` falls
/// back for.
fn unserved_agent_note(agent: AgentSoftware, proxy: &RemoteLlmProxy) -> String {
    format!(
        "ah: llm-proxy: {url} serves no {agent} account ({NO_ACCOUNT_CODE}); \
         llm-proxy.unserved-agents = \"direct\", so {agent} launches directly with this \
         device's own login",
        agent = agent.cli_arg(),
        url = proxy.url
    )
}

/// Print a Q31 direct-launch line: the user-facing record of a launch the
/// configuration keeps off the remote proxy (the "CLI user interface output"
/// of `specs/Logging-Guidelines.md`), and the same line in the log.
fn announce_direct_launch(note: &str) {
    tracing::info!(target: "ah::agent::remote_llm_proxy", note, "remote LLM proxy not used");
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!("{note}");
    }
}

/// How a remote-mode launch reaches its proxy from inside the Linux
/// namespace sandbox, where the relay runs with the agent (as the local
/// capture wrapper does): the sandbox's egress allowlist admits the proxy and
/// nothing else of the agent's LLM traffic, and a proxy on this host's
/// loopback is reached the way the sandbox reaches any host-loopback LLM
/// endpoint, at the slirp gateway for that one port.
///
/// A proxy named by a host name is dialled at the address **this host**
/// resolves the name to (decision Q93). The sandbox resolves names only
/// through its filtering resolver and slirp's DNS forwarder, which see
/// neither what this host's name service resolves by other means (mDNS
/// `.local` names, `/etc/hosts` through `nscd`) nor admit an address the
/// relay learns any other way: the relay's connection was dropped or never
/// made, and it answered every agent request `502 Bad Gateway`.
///
/// The address is admitted for the proxy's port only
/// ([`LinuxSandboxRoute::egress_port_restrictions`]): the proxy host's other
/// services stay out of the sandbox's reach. The sandbox's slirp uplink
/// carries IPv4 only, so a proxy reachable only over IPv6 has no route.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSandboxRoute {
    /// The hosts (or IP literals) the deny-by-default egress allowlist must
    /// admit for the agent's LLM traffic: the proxy only. For a proxy named
    /// by a host name, the address the relay dials and the name itself; the
    /// name keeps the sandbox on its filtering resolver, so admitting the
    /// proxy does not open the sandbox's DNS to every name.
    pub egress_hosts: Vec<String>,
    /// The host-loopback ports the sandbox may reach at
    /// [`sandbox_core::SLIRP_HOST_ADDR`]: the proxy's, when it listens on
    /// this host's loopback.
    pub host_loopback_ports: Vec<u16>,
    /// Where the relay dials the proxy instead of the URL's `host:port`
    /// (`--remote-proxy-dial`); the TLS handshake still verifies the URL's
    /// host.
    pub dial: Option<std::net::SocketAddr>,
    /// The proxy's address and port, when it is reached through the egress
    /// allowlist: the allowlist admits an address whole, and the sandbox
    /// narrows this one to the proxy's port
    /// (`sandbox_core::Sandbox::with_egress_port_restrictions`).
    pub egress_port_restrictions: Vec<std::net::SocketAddr>,
}

impl RemoteLlmProxyLaunch {
    /// Resolve the route to the proxy from inside the Linux namespace
    /// sandbox ([`LinuxSandboxRoute`]), once per launch: a proxy named by a
    /// host name is looked up here, on this host, with this host's name
    /// service (decision Q93). Fails when the name does not resolve.
    #[cfg(target_os = "linux")]
    pub async fn resolve_linux_sandbox_route(&self) -> anyhow::Result<LinuxSandboxRoute> {
        if let Some(route) = self.linux_sandbox_route.get() {
            return Ok(route.clone());
        }
        let url = &self.proxy.url;
        let addresses: Vec<std::net::IpAddr> = if names_a_host(url) {
            // A busy resolver (an mDNS responder answering `EBUSY` for a
            // `.local` name) is retried within the launch's budget (Q103).
            self.connect_retry
                .run(
                    &format!("resolve {}", url.bare_host()),
                    || tokio::net::lookup_host((url.bare_host(), url.port())),
                    crate::connect_retry::transient_lookup_failure,
                )
                .await
                .map_err(|failed| {
                    let note = failed.note();
                    anyhow::anyhow!("{}{note}", failed.error)
                })
                .with_context(|| {
                    format!(
                        "resolve the remote LLM proxy's host {} on this host, to route the \
                         sandboxed relay to it",
                        url.bare_host()
                    )
                })?
                .map(|address| address.ip())
                .collect()
        } else {
            Vec::new()
        };
        let route = linux_sandbox_route_for(url, &addresses)?;
        Ok(self.linux_sandbox_route.get_or_init(|| route).clone())
    }

    /// The route [`RemoteLlmProxyLaunch::resolve_linux_sandbox_route`]
    /// resolved. A proxy named by an address needs no resolution; one named
    /// by a host name and not resolved first is an error, never a route the
    /// sandboxed relay could not use.
    #[cfg(target_os = "linux")]
    pub fn linux_sandbox_route(&self) -> anyhow::Result<LinuxSandboxRoute> {
        match self.linux_sandbox_route.get() {
            Some(route) => Ok(route.clone()),
            None => linux_sandbox_route_for(&self.proxy.url, &[]),
        }
    }
}

/// Whether `url` names its host by a name that must be resolved (neither
/// `localhost` nor an IP literal).
#[cfg(target_os = "linux")]
fn names_a_host(url: &ah_config_types::llm_proxy::LlmProxyUrl) -> bool {
    let host = url.bare_host();
    !host.eq_ignore_ascii_case("localhost") && host.parse::<std::net::IpAddr>().is_err()
}

/// [`RemoteLlmProxyLaunch::resolve_linux_sandbox_route`] for the proxy at
/// `url`, whose host name this host resolved to `resolved`.
///
/// A proxy on this host's loopback (`localhost`, a loopback address, or a
/// name resolving to one; the sandbox's network namespace has a loopback of
/// its own) is reached at the slirp gateway for its one port. A proxy named
/// by an address is reached through the egress allowlist at that address. A
/// proxy named by a host name is dialled at an IPv4 address it resolved to
/// (the first the resolver listed), which the allowlist admits together with
/// the name. Either address is admitted for the proxy's port only. The
/// sandbox's slirp uplink carries IPv4 only: a proxy at an IPv6 address, or
/// named by a host name that resolved to IPv6 addresses only, has no route,
/// and the launch fails saying so rather than with the relay's `502`.
#[cfg(target_os = "linux")]
fn linux_sandbox_route_for(
    url: &ah_config_types::llm_proxy::LlmProxyUrl,
    resolved: &[std::net::IpAddr],
) -> anyhow::Result<LinuxSandboxRoute> {
    let host = url.bare_host();
    let gateway_route = || {
        let gateway = sandbox_core::SLIRP_HOST_ADDR;
        LinuxSandboxRoute {
            egress_hosts: vec![gateway.to_string()],
            host_loopback_ports: vec![url.port()],
            dial: Some(std::net::SocketAddr::new(gateway.into(), url.port())),
            egress_port_restrictions: Vec::new(),
        }
    };
    let no_ipv6_route = |what: String| {
        anyhow::anyhow!(
            "{what}, and the Linux sandbox's network uplink (slirp4netns) carries IPv4 only, \
             so the sandboxed relay cannot reach the remote LLM proxy; name the proxy by an \
             IPv4 address or a name with one in `[llm-proxy] url`, or launch with --no-sandbox"
        )
    };
    if !names_a_host(url) {
        let on_host_loopback = host.eq_ignore_ascii_case("localhost")
            || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if on_host_loopback {
            return Ok(gateway_route());
        }
        let address: std::net::IpAddr = host.parse()?;
        if address.is_ipv6() {
            return Err(no_ipv6_route(format!(
                "the remote LLM proxy is at the IPv6 address {address}"
            )));
        }
        return Ok(LinuxSandboxRoute {
            egress_hosts: vec![host.to_string()],
            host_loopback_ports: Vec::new(),
            dial: None,
            egress_port_restrictions: vec![std::net::SocketAddr::new(address, url.port())],
        });
    }
    if resolved.is_empty() {
        anyhow::bail!(
            "the remote LLM proxy's host {host} was not resolved on this host; the sandboxed \
             relay cannot be routed to it"
        );
    }
    // The first IPv4 address the resolver listed: the one a `--no-sandbox`
    // launch's IPv4 connection would use. A loopback one (or, without any
    // IPv4 address, `::1`) is this host's loopback: the gateway route.
    let Some(address) = resolved.iter().copied().find(std::net::IpAddr::is_ipv4) else {
        if resolved.iter().any(std::net::IpAddr::is_loopback) {
            return Ok(gateway_route());
        }
        return Err(no_ipv6_route(format!(
            "the remote LLM proxy's host {host} resolved on this host to IPv6 addresses only"
        )));
    };
    if address.is_loopback() {
        return Ok(gateway_route());
    }
    let dial = std::net::SocketAddr::new(address, url.port());
    Ok(LinuxSandboxRoute {
        egress_hosts: vec![address.to_string(), host.to_string()],
        host_loopback_ports: Vec::new(),
        dial: Some(dial),
        egress_port_restrictions: vec![dial],
    })
}

/// Why a remote-mode launch cannot run in the macOS Seatbelt sandbox, if it
/// cannot (decision Q93, macOS): without `--allow-network` the profile
/// denies all network, `(deny network*)`, the loopback included, so the
/// relay can neither listen for the agent nor reach the proxy, and Seatbelt
/// has no per-destination egress allowlist to admit the proxy alone with.
/// Refusing up front replaces the agent's `502` or tunnel error with what to
/// do. Platform-independent so it is tested everywhere; only the macOS
/// launch calls it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn macos_seatbelt_refusal(sandboxed: bool, allow_network: bool) -> Option<String> {
    (sandboxed && !allow_network).then(|| {
        "remote mode cannot run in the default macOS sandbox: its Seatbelt profile denies all \
         network without --allow-network, the loopback the device relay listens on included, \
         and has no egress allowlist that could admit the remote LLM proxy alone. Launch with \
         --allow-network (the sandbox then allows all network) or with --no-sandbox"
            .to_string()
    })
}

/// Why a remote-mode launch cannot run in the default Windows sandbox, if it
/// cannot (decision Q97). The job-object launcher injects the interpose
/// shim into the relay, the first process of the session tree, and without
/// `--allow-network` its policy is `loopback_only`: the relay could listen
/// for the agent but never reach the proxy, nor tunnel the agent's other
/// hosts, and the shim's policy has no per-destination allowlist that could
/// admit the proxy alone (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
/// §7.1). Refusing up front replaces the relay's `502` with what to do.
/// Platform-independent so it is tested everywhere; only the Windows launch
/// calls it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_job_object_refusal(sandboxed: bool, allow_network: bool) -> Option<String> {
    (sandboxed && !allow_network).then(|| {
        "remote mode cannot run in the default Windows sandbox: its network policy without \
         --allow-network admits the loopback only, so the device relay could not reach the \
         remote LLM proxy, and the policy has no egress allowlist that could admit the proxy \
         alone. Launch with --allow-network true (the sandbox then allows all network) or \
         with --no-sandbox"
            .to_string()
    })
}

/// Why remote mode cannot serve `agent` on a native Windows device, if it
/// cannot (decision Q97). An agent that verifies TLS only against the
/// operating system's trust store (`agy`'s Go frontend: Go's platform
/// verifier on Windows ignores `SSL_CERT_FILE`) would need the proxy's CA in
/// the Windows certificate store, which neither a launch nor, today,
/// installation puts there (RLP-AREQ2 covers macOS only). Every other agent
/// takes the CA per process, as on Linux. `windows` is whether this is a
/// Windows host; the launch passes `cfg!(windows)`.
pub fn windows_agent_refusal(agent: AgentSoftware, windows: bool) -> Option<String> {
    (windows && verifies_only_against_system_trust(agent)).then(|| {
        format!(
            "`{agent}` verifies TLS only against the Windows certificate store, and nothing on \
             Windows makes the LLM proxy's CA trusted there yet (RLP-AREQ2 covers macOS only); \
             the launch is refused rather than sent to the provider directly. List `{agent}` in \
             llm-proxy.direct-agents to launch it with this device's own login",
            agent = agent.cli_arg()
        )
    })
}

impl std::fmt::Debug for RemoteLlmProxyLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteLlmProxyLaunch")
            .field("proxy", &self.proxy)
            .field("unserved", &self.unserved)
            .field(
                "opened",
                &self.opened.as_ref().map(|opened| &opened.capture_session_id),
            )
            .finish_non_exhaustive()
    }
}

/// Agents remote mode refuses, and why.
///
/// - The ACP client as itself: since decision Q96 it is served as the agent
///   it bridges to ([`acp_bridge`]), resolved before this is asked, and its
///   socket-forwarding launch path (which starts the agent outside the
///   relay) is not taken in remote mode.
/// - The browser-automation agents (`cloud-*`): they have no local agent
///   process whose provider traffic could be routed.
///
/// `agy` on macOS is no longer refused here (decision Q11 as amended by
/// RLP-AREQ2): installation trusts the proxy CA in the system trust
/// settings, and [`require_system_trust`] checks that trust at launch.
fn unsupported_agent_reason(agent: AgentSoftware) -> Option<&'static str> {
    match agent {
        // Decision Q96: the ACP client is served as the agent it bridges to
        // (`acp_bridge`), never as itself; `resolve_with` resolves that agent
        // first, so this arm only refuses a launch that skipped it.
        AgentSoftware::Acp => {
            Some("the ACP client is served only as the agent it bridges to, and none was resolved")
        }
        AgentSoftware::CloudCodex | AgentSoftware::CloudCopilot | AgentSoftware::CloudCursor => {
            Some("a browser-automation agent has no local agent process to route")
        }
        // Decision Q47: `cursor -n` hands the window to the running Cursor
        // application, whose network stack, trust store and login are its own
        // and outlive the launch, so nothing of the relay reaches them.
        AgentSoftware::Cursor => Some(
            "the Cursor GUI opens its window in the running Cursor application, whose network, \
             trust and login are not the launch's to route (use `cursor-cli`, or list \
             `cursor-gui` in `llm-proxy.direct-agents`)",
        ),
        // Decision Q56: the Antigravity GUI launcher attaches to the running
        // Antigravity application (`open -a` only when none runs) and hands
        // back a poller of that application's language server, so the relay
        // would wrap the poller while the application's own language server
        // (its login, network and trust) serves the window.
        AgentSoftware::Antigravity => Some(
            "the Antigravity GUI attaches to the running Antigravity application, whose language \
             server holds its own login, network and trust, not the launch's to route (use \
             `agy`, or list `antigravity` in `llm-proxy.direct-agents`)",
        ),
        _ => None,
    }
}

/// Whether `agent` verifies TLS only against the operating system's trust
/// settings on macOS, so per-process trust (`SSL_CERT_FILE` and the like)
/// does not reach it: Go agents (`agy`'s frontend), decision Q11 and
/// `specs/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md`
/// § Go.
pub(crate) const fn verifies_only_against_system_trust(agent: AgentSoftware) -> bool {
    matches!(agent, AgentSoftware::AntiGravity)
}

/// RLP-AREQ2 (Q11 as amended): on macOS, launch an agent that verifies only
/// against the system trust settings only when they trust `ca_pem`, the CA
/// it will see. A launch never changes the trust settings; when the CA is
/// not trusted the launch fails with a diagnostic naming the repair command.
pub(crate) fn require_system_trust(
    agent: AgentSoftware,
    macos: bool,
    ca_pem: &str,
    trust: Option<&dyn crate::health::proxy_trust::system_trust::SystemTrust>,
) -> anyhow::Result<()> {
    use crate::health::proxy_trust::system_trust::TrustState;
    if !macos || !verifies_only_against_system_trust(agent) {
        return Ok(());
    }
    let inspected = llm_api_proxy::remote::ca::inspect(ca_pem)
        .context("the verified proxy CA does not parse")?;
    let sha256 = inspected.sha256;
    let fix = ah_proxy_ca_custody::FIX_PROXY_TRUST_COMMAND;
    let state = match trust {
        Some(trust) => trust.state(&inspected.cert_der),
        None => Err("this build cannot read the system trust settings".to_string()),
    };
    let why = match state {
        Ok(TrustState::Trusted) => return Ok(()),
        Ok(TrustState::NotTrusted) => {
            "is not trusted for SSL in the system trust settings".to_string()
        }
        Ok(TrustState::Denied) => {
            "is explicitly distrusted in the system trust settings".to_string()
        }
        Err(error) => format!("could not be checked in the system trust settings ({error})"),
    };
    anyhow::bail!(
        "`{agent}` verifies TLS only against the macOS system trust settings, and the LLM proxy's \
         CA {sha256} {why}. The launch is refused (a launch never changes the trust settings); run \
         `{fix}` to trust the proxy's CA, then launch again.",
        agent = agent.cli_arg()
    )
}

/// Decide whether this launch is in remote mode, from the layered
/// configuration for `cwd` and the `--llm-api-proxy-url` flag (Q5), and
/// refuse a remote-mode launch remote mode cannot serve.
///
/// `Ok(None)` is every non-remote mode (off, or the bare flag's
/// `/prepare-session`), which the caller handles as before.
///
/// Not knowing whether `[llm-proxy]` is set must not silently launch the
/// agent without it, and must not break the ordinary launches that already
/// tolerate a configuration problem either. So when the typed resolution
/// cannot answer (the configuration does not load, or a layer was dropped as
/// invalid under `FileLayerPolicy::IgnoreInvalid`), the raw text of the
/// sources is consulted ([`unresolved_llm_proxy_source`]): the launch is
/// refused only when one of them could configure `[llm-proxy]`, and
/// otherwise proceeds as it did before remote mode existed.
///
/// An agent listed in `llm-proxy.direct-agents` is not in remote mode
/// (`Ok(None)`); with `announce` the launch prints why on stderr (the
/// recorded launcher passes `false`, so the launch it records prints the
/// line once).
///
/// `guest` is the network of the devcontainer or VM guest the agent runs in,
/// `None` for an agent on this host. A guest is served by a guest relay on
/// this host (RLP-AREQ5, decisions Q63-Q66, [`guest`]); a guest that cannot
/// reach it, or an agent the guest cannot yet be given, is refused here.
///
/// `acp_agent_cmd` is the ACP client's bridged command (`--acp-agent-cmd`),
/// which names the agent an `acp` launch is served as (decision Q96,
/// [`acp_bridge`]); other agents ignore it.
pub fn resolve_for_launch(
    cwd: Option<&Path>,
    llm_api_proxy_url: Option<&str>,
    agent: AgentSoftware,
    acp_agent_cmd: Option<&str>,
    guest: Option<&guest::GuestNetwork>,
    announce: bool,
) -> anyhow::Result<Option<RemoteLlmProxyLaunch>> {
    let config = match load_config(cwd) {
        Ok(config) => config,
        Err(error) => {
            if let Some(source) = unresolved_llm_proxy_source(cwd, None) {
                return Err(error.context(format!(
                    "the configuration did not load, and {source} may set [llm-proxy]; the launch \
                     is refused rather than sent to the provider directly. Fix the configuration \
                     so remote LLM proxy mode can be decided"
                )));
            }
            // Remote mode is ruled out: no source mentions `[llm-proxy]`. The
            // launch's other configuration readers already tolerate this.
            tracing::debug!(
                target: "ah::agent::remote_llm_proxy",
                error = %error,
                "configuration did not load; no source mentions [llm-proxy], so remote mode is off"
            );
            return Ok(None);
        }
    };
    let section = config.config.llm_proxy();
    let resolved = match resolve_with(section, llm_api_proxy_url, agent, acp_agent_cmd)? {
        Resolution::Remote(proxy, bridge) => Some((proxy, bridge)),
        Resolution::Direct(note) => {
            if announce {
                announce_direct_launch(&note);
            }
            return Ok(None);
        }
        Resolution::NotRemote => None,
    };
    let Some((proxy, bridge)) = resolved else {
        if let Some(source) = unresolved_llm_proxy_source(cwd, Some(&config)) {
            anyhow::bail!(
                "{source} could not be loaded and may set [llm-proxy]; the launch is refused \
                 rather than sent to the provider directly. Fix that file so remote LLM proxy \
                 mode can be decided"
            );
        }
        return Ok(None);
    };
    refuse_bridge_in_guest(guest.is_some(), bridge.as_ref())?;
    // Decision Q97: on a Windows host, an agent that trusts only the
    // system's certificate store is refused before anything is opened. A
    // guest's agent runs on Linux and is not this host's.
    let served_agent = bridge.as_ref().map_or(agent, |bridge| bridge.agent);
    if guest.is_none() {
        if let Some(refusal) = windows_agent_refusal(served_agent, cfg!(windows)) {
            anyhow::bail!(refusal);
        }
    }
    if let Some(network) = guest {
        let url = proxy.url.origin().to_string();
        network.require_reachable(&url)?;
        guest::require_local_guest_executor(
            std::env::var("AH_VM_SESSION_LAUNCH_URL").ok().as_deref(),
            &url,
        )?;
        guest::require_guest_agent(agent, &url)?;
    }
    let unserved = section.map(|section| section.unserved_agents).unwrap_or_default();
    Ok(Some(RemoteLlmProxyLaunch {
        proxy,
        served_agent,
        bridge,
        config: std::sync::Arc::new(config),
        unserved,
        opened: None,
        llm_policy: None,
        associated_account: None,
        continues_native_session: None,
        forked_from: None,
        manager_feed: None,
        selection_strategy: None,
        prefix_normalization: None,
        selected: None,
        #[cfg(target_os = "linux")]
        linux_sandbox_route: std::sync::OnceLock::new(),
        connect_retry: ConnectRetry::new(),
    }))
}

/// Decision Q96: a devcontainer or VM guest's executor daemon builds the
/// agent's launch itself, and its ACP client launch is not given the bridged
/// agent's placeholders, so the ACP client is refused in a guest before the
/// guest boots.
fn refuse_bridge_in_guest(
    in_guest: bool,
    bridge: Option<&acp_bridge::AcpBridge>,
) -> anyhow::Result<()> {
    match bridge {
        Some(bridge) if in_guest => anyhow::bail!(
            "remote LLM proxy mode cannot yet serve the ACP client (bridged to `{}`) in a \
             devcontainer or VM guest; the launch is refused rather than sent to the provider \
             directly. Launch `ah {}` in the guest, or run the ACP client on this host",
            bridge.command,
            bridge.agent.cli_arg()
        ),
        _ => Ok(()),
    }
}

/// Open the launch's capture session now, before the agent is prepared, so
/// the launch knows the account the proxy host bound it to
/// ([`RemoteLlmProxyLaunch::selected_account`]) and fails before the agent
/// starts on any refusal. The request carries `account` (`--account`), the
/// session's policy and its affinity hint
/// ([`RemoteLlmProxyLaunch::with_session_context`];
/// `specs/Remote-LLM-Proxy-Account-Selection.md`).
///
/// Decision Q31: with `llm-proxy.unserved-agents = "direct"` and no
/// `--account`, a `remote_proxy_no_account` answer ([`falls_back_when_unserved`])
/// is `Ok(None)`, a direct launch (announced on stderr when `announce`). A
/// policy refusal (`disjoint-repository-llm-policy`) never falls back. Any
/// other failure fails the launch here.
///
/// When the recorded launcher already opened the session
/// ([`RECORD_LLM_PROXY_ENV`]) nothing is asked and the launch is returned
/// unchanged; it joins that session.
pub async fn open_capture_session(
    mut launch: RemoteLlmProxyLaunch,
    session_id: Option<&str>,
    account: Option<&str>,
    announce: bool,
) -> anyhow::Result<Option<RemoteLlmProxyLaunch>> {
    // The served agent: for the ACP client, the bridged one (decision Q96),
    // whose account the proxy host selects and whose traffic it attributes.
    let agent = launch.served_agent;
    let params = capture_params(
        &launch,
        agent,
        &session_id
            .map(str::to_string)
            .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4())),
        account,
    );
    // FM-AREQ36: a launch that joins its recorder's capture session needs the
    // Manager's feed stage in that session's request; one opened without it
    // would run the baseline with no stage.
    let unfed_join = match (launch.manager_feed.as_ref(), joined_capture_session()) {
        (Some(spec), Some(joined)) => {
            joined.url == launch.proxy.url.origin()
                && !joined_session_carries(&joined, "manager_feed", spec)
        }
        _ => false,
    };
    if unfed_join {
        anyhow::bail!(
            "--manager-feed: the capture session this launch joins was opened without the \
             Manager's feed stage, and a baseline without its stage would make model turns"
        );
    }
    // FM-AREQ37: and likewise the prefix-normalization stage.
    let unnormalized_join = match (
        launch.prefix_normalization.as_ref(),
        joined_capture_session(),
    ) {
        (Some(spec), Some(joined)) => {
            joined.url == launch.proxy.url.origin()
                && !joined_session_carries(&joined, "prefix_normalization", spec)
        }
        _ => false,
    };
    if unnormalized_join {
        anyhow::bail!(
            "--prefix-normalization: the capture session this launch joins was opened without \
             the Manager's prefix-normalization stage"
        );
    }
    if launch.opened.is_some()
        || joined_capture_session().is_some_and(|joined| joined.url == launch.proxy.url.origin())
    {
        return Ok(Some(launch));
    }
    let client = RemoteProxyClient::for_config(launch.proxy.clone(), &launch.config)
        .context("prepare the remote LLM proxy client")?
        .with_connect_retry(launch.connect_retry.clone());
    let mut params = params;
    let prepared = client.prepare(&params).await;
    // ASTR-AREQ1: a host that predates strategies refuses the strategy as an
    // unknown field, and opened nothing; the launch does not run on another
    // strategy instead.
    if let (Err(error), Some(strategy)) = (&prepared, params.selection_strategy.as_deref()) {
        if refused_for_its_strategy(&params, error) {
            return Err(unserved_strategy_error(strategy, launch.proxy.url.origin()));
        }
    }
    // Decision Q119 and ABG-M1: a proxy host that predates
    // `continues_native_session` or `forked_from` refuses it as an unknown
    // field, and opened nothing. The session is then opened without them, on
    // whatever account that proxy selects (a fork child still sends the
    // device's inherited hint): the launch loses the prompt cache, not its
    // start.
    if prepared
        .as_ref()
        .is_err_and(|error| retries_without_continuation(&params, error))
    {
        tracing::warn!(
            component = "ah-cli",
            operation = "remote_llm_proxy_capture_session",
            proxy = %launch.proxy.url.origin(),
            continues_native_session = params.continues_native_session.as_deref().unwrap_or(""),
            forked_from = params.forked_from.as_deref().unwrap_or(""),
            "the remote LLM proxy refused the capture-session request as invalid; it may \
             predate decision Q119 or ABG-M1 and not take the conversation this launch \
             continues or the parent it was forked from, so the request is sent once more \
             without them, and the launch may get another account than the one that holds the \
             prompt cache"
        );
        // The relay's capture-session request (`prepare_relay`, its
        // re-registration) is built from the launch again: it must be the
        // request this proxy accepted.
        launch.continues_native_session = None;
        launch.forked_from = None;
    }
    let prepared = retry_once_without_hints(&mut params, prepared, |params| {
        let client = &client;
        async move { client.prepare(&params).await }
    })
    .await;
    match prepared {
        Ok(prepared) => {
            let issued = prepared.capture_session;
            log_capture_session_opened(launch.proxy.url.origin(), &issued);
            // The issue's "say that it changes the account": a continuation
            // the proxy did not bind by its conversation (no record yet, or
            // the record's account is limited or no longer permitted) may
            // start without the conversation's prompt cache.
            if let Some(conversation) = params.continues_native_session.as_deref() {
                let kept = matches!(
                    issued.selection_reason.as_deref(),
                    Some("native_session_affinity" | "session_affinity" | "named" | "only_account")
                );
                if !kept {
                    tracing::warn!(
                        component = "ah-cli",
                        operation = "remote_llm_proxy_capture_session",
                        native_session_id = %conversation,
                        account = issued.account.as_deref().unwrap_or(""),
                        selection_reason = issued.selection_reason.as_deref().unwrap_or(""),
                        "the launch continues an agent conversation, but the remote LLM proxy \
                         did not bind it to the account that served the conversation (none is \
                         recorded, or that account cannot be used now): its prompt cache may \
                         not be reused"
                    );
                }
            }
            launch.selected =
                issued.account.clone().map(|account| (account, issued.selection_reason.clone()));
            launch.opened = Some(RecordedLlmProxy {
                url: prepared.proxy_url,
                capture_session_id: issued.capture_session_id,
                placeholder: issued
                    .placeholder
                    .as_ref()
                    .map(serde_json::to_value)
                    .transpose()
                    .context("serialise the placeholder descriptor")?,
                capture_request: Some(request_body(&params)?),
            });
            Ok(Some(launch))
        }
        Err(error)
            if launch.unserved == UnservedAgents::Direct
                && params.account.is_none()
                && falls_back_when_unserved(&error) =>
        {
            if announce {
                announce_direct_launch(&unserved_agent_note(agent, &launch.proxy));
            }
            Ok(None)
        }
        Err(error) => Err(anyhow::anyhow!(
            "the remote LLM proxy {} cannot be used, so the agent is not started (there is no \
             fallback to direct provider access for this failure): {error}",
            launch.proxy.url
        )),
    }
}

/// The `selection_strategy` a remote-mode launch sends the proxy host: the
/// name of `--accounts-strategy` when it is one that orders the host's scored
/// choice differently (`highest-limit`, `round-robin`;
/// `specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1, "How a strategy
/// name travels").
///
/// `None` for the default strategy (`balanced`, with `auto` as its alias,
/// which is what a request that names none gets), for `default` (the device's
/// own prompting rule, which remote mode never runs) and for a named account
/// (`--account`), which is step 1 of the selection and takes no strategy. So a
/// launch that asks for none of these sends the request a proxy host that
/// predates strategies accepts.
pub(crate) fn wire_strategy(
    strategy: Option<ah_credentials::SelectionStrategy>,
    account: Option<&str>,
) -> Option<String> {
    use ah_credentials::SelectionStrategy;
    match strategy {
        Some(served @ (SelectionStrategy::HighestLimit | SelectionStrategy::RoundRobin))
            if account.is_none() =>
        {
            Some(served.as_cli_str().to_string())
        }
        _ => None,
    }
}

/// Whether the proxy host refused a capture-session request that named a
/// strategy because it does not know strategies: a host that predates
/// ASTR-AREQ1 refuses the unknown `selection_strategy` field as an invalid
/// request. The launch is then refused naming the strategy
/// (`remote_proxy_unknown_strategy`), because opening the session without it
/// would run on the scored selection's account without saying so.
fn refused_for_its_strategy(
    params: &CaptureSessionParams,
    error: &crate::llm_proxy_client::RemoteProxyClientError,
) -> bool {
    params.selection_strategy.is_some() && refused_as_invalid_request(error)
}

/// The launch's refusal when the proxy host serves no strategies.
fn unserved_strategy_error(strategy: &str, proxy: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "remote_proxy_unknown_strategy: --accounts-strategy {strategy} cannot be served by the \
         remote LLM proxy host {proxy}, which predates selection strategies and serves only \
         balanced (auto is its alias); name an account with --account, choose balanced, or \
         update the proxy host"
    )
}

/// Log the account the proxy host bound the launch's capture session to, once,
/// when the session is opened (`specs/Remote-LLM-Proxy-Account-Selection.md`
/// § Affinity, the operator's log). The launch runs in this `ah` process, so
/// the line lands in its log (`agent-harbor.log`); the proxy's journal has the
/// matching `issued capture session` line under the same ids. The account's
/// label and the ids only: the placeholder descriptor and the device token are
/// never logged.
fn log_capture_session_opened(proxy: &str, issued: &llm_api_proxy::remote::CaptureSessionIssued) {
    tracing::info!(
        target: "ah::agent::remote_llm_proxy",
        ah_session_id = %issued.ah_session_id,
        capture_session_id = %issued.capture_session_id,
        agent = %issued.agent,
        // A proxy that predates account selection names no account: the
        // host's default serves the session.
        account = %issued.account.as_deref().unwrap_or("<proxy host default>"),
        selection_reason = %issued.selection_reason.as_deref().unwrap_or("unknown"),
        proxy = %proxy,
        "the remote LLM proxy bound the launch to an account"
    );
}

/// What [`resolve_with`] decided for one launch.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Resolution {
    /// Not remote mode (off, or the bare flag's `/prepare-session`).
    NotRemote,
    /// Remote mode is on, but `llm-proxy.direct-agents` lists the agent
    /// (decision Q31): it launches directly. The line to print.
    Direct(String),
    /// Remote mode, with the ACP client's bridged agent (decision Q96).
    Remote(RemoteLlmProxy, Option<acp_bridge::AcpBridge>),
}

/// [`resolve_for_launch`] over an already-loaded section, for tests.
///
/// For the ACP client (decision Q96) the bridged agent is resolved from
/// `acp_agent_cmd` once remote mode is on: `direct-agents` listing `acp`
/// or the bridged agent launches it directly; an unresolvable bridge, or
/// one remote mode does not serve, is refused naming the command and the
/// served set; otherwise the bridged agent's own refusals apply.
fn resolve_with(
    section: Option<&ah_config_types::llm_proxy::LlmProxyConfig>,
    llm_api_proxy_url: Option<&str>,
    agent: AgentSoftware,
    acp_agent_cmd: Option<&str>,
) -> anyhow::Result<Resolution> {
    let mode = select_llm_proxy_mode(section, llm_api_proxy_url)
        .context("the [llm-proxy] configuration or --llm-api-proxy-url is invalid")?;
    let LlmProxyMode::Remote(proxy) = mode else {
        return Ok(Resolution::NotRemote);
    };
    let launches_directly =
        |agent: AgentSoftware| section.is_some_and(|section| section.launches_directly(agent));
    // Decision Q31: a listed agent is not routed, so none of the refusals of
    // routed launches below applies to it.
    if launches_directly(agent) {
        return Ok(Resolution::Direct(direct_agent_note(agent, &proxy)));
    }
    let bridge = match agent {
        AgentSoftware::Acp => {
            let bridge = acp_bridge::resolve(acp_agent_cmd).map_err(|refusal| {
                anyhow::anyhow!(
                    "remote LLM proxy mode ([llm-proxy] url {}) cannot launch the ACP client: {}. \
                     The launch is refused rather than sent to the provider directly; list `acp` \
                     in llm-proxy.direct-agents to run it with this device's own login.",
                    proxy.url,
                    refusal.reason()
                )
            })?;
            // The bridged agent's traffic is that agent's: an operator who
            // keeps the agent off the proxy keeps its ACP bridge off too.
            if launches_directly(bridge.agent) {
                return Ok(Resolution::Direct(format!(
                    "{} (the ACP client bridges to it with `{}`)",
                    direct_agent_note(bridge.agent, &proxy),
                    bridge.command
                )));
            }
            Some(bridge)
        }
        _ => None,
    };
    let served = bridge.as_ref().map_or(agent, |bridge| bridge.agent);
    if let Some(reason) = unsupported_agent_reason(served) {
        anyhow::bail!(
            "remote LLM proxy mode ([llm-proxy] url {}) cannot launch `{}`: {reason}. The launch \
             is refused rather than sent to the provider directly; remove [llm-proxy] url from \
             the configuration to run this agent without the proxy.",
            proxy.url,
            served.cli_arg()
        );
    }
    Ok(Resolution::Remote(proxy, bridge))
}

/// The agent adapter's view of a remote-mode launch: the placeholder
/// credential, so the adapter does not demand a real one, and no credential
/// copying, so no adapter seeds the session home from the developer's own
/// agent login (the proxy injects the real credential). Some adapters skip
/// the copy when an API key is configured and others do not, so the copy is
/// turned off explicitly. The caller also builds the configuration without
/// the device's stored-account projection.
pub fn launch_config(config: AgentLaunchConfig) -> AgentLaunchConfig {
    config.placeholder_api_key(PROXY_PLACEHOLDER_API_KEY).copy_credentials(false)
}

/// Whether configuration text could set the `[llm-proxy]` section: a plain
/// substring test on the key's spellings, deliberately loose (a comment or an
/// unrelated value that mentions it also counts), because it only decides
/// whether to refuse a launch whose configuration could not be resolved.
fn mentions_llm_proxy(text: &str) -> bool {
    text.contains("llm-proxy") || text.contains("llm_proxy")
}

/// When the typed configuration cannot say whether `[llm-proxy]` is set,
/// name a source that could set it, or `None` when every source rules it out.
///
/// - `loaded` is `None` when the configuration did not load at all: every
///   file the resolution reads is consulted (system, user, repository,
///   repository-user, the workspace file), and any `AH_LLM_PROXY*`
///   environment variable counts.
/// - `loaded` is `Some` when it loaded but dropped invalid layers: only those
///   layers are consulted (every other layer was read and did not set it).
///
/// A file that cannot be read at all is treated as not mentioning the
/// section. The loader already keeps launches working past an unreadable
/// layer (an administrator's `0600` system file must not deny the CLI to
/// every user), and refusing here would undo that for every launch.
fn unresolved_llm_proxy_source(
    cwd: Option<&Path>,
    loaded: Option<&crate::config::ConfigResult>,
) -> Option<String> {
    let file_mentions =
        |path: &Path| std::fs::read_to_string(path).is_ok_and(|text| mentions_llm_proxy(&text));
    match loaded {
        Some(config) => config.layer_errors.iter().find_map(|error| {
            if error.kind != config_core::LayerLoadErrorKind::Invalid {
                return None;
            }
            let mentions = if error.scope == config_core::Scope::WorkspaceFile {
                config
                    .workspace
                    .as_ref()
                    .and_then(|resolution| resolution.source.layer())
                    .is_some_and(|layer| mentions_llm_proxy(&layer.contents))
            } else {
                file_mentions(&error.path)
            };
            mentions.then(|| format!("the invalid configuration file {}", error.path.display()))
        }),
        None => {
            if let Some((name, _)) = std::env::vars_os().find(|(name, _)| {
                name.to_str().is_some_and(|name| name.starts_with("AH_LLM_PROXY"))
            }) {
                return Some(format!(
                    "the environment variable {}",
                    name.to_string_lossy()
                ));
            }
            let paths = config_core::paths::discover_paths(cwd);
            let files = [
                Some(paths.system),
                Some(paths.user),
                paths.repo,
                paths.repo_user,
            ];
            if let Some(path) = files.into_iter().flatten().find(|path| file_mentions(path)) {
                return Some(format!("the configuration file {}", path.display()));
            }
            let start = cwd.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok());
            let workspace = start.as_deref().and_then(crate::config::WorkspaceResolution::detect);
            workspace.and_then(|resolution| {
                let layer = resolution.source.layer()?;
                mentions_llm_proxy(&layer.contents)
                    .then(|| format!("the workspace configuration file {}", layer.origin))
            })
        }
    }
}

fn load_config(cwd: Option<&Path>) -> anyhow::Result<crate::config::ConfigResult> {
    let cwd = cwd.map(|cwd| cwd.to_string_lossy().into_owned());
    crate::config::load_config(cwd.as_deref(), None, None)
        .context("load the configuration to decide whether the remote LLM proxy is in use")
}

/// Everything the relay needs, obtained before the agent starts.
struct PreparedRelay {
    url: String,
    ca_path: PathBuf,
    ca_sha256: String,
    token: crate::llm_proxy_client::DeviceProxyToken,
    capture_session_id: String,
    /// The capture-session request body the session was opened with, which
    /// the relay sends again when the proxy closes the session while the
    /// agent runs (LRC-AREQ5 of `specs/LLM-Request-Capture.md`). A joined
    /// session's is the one its opener handed on, so the replacement names
    /// the same AH session even when no session id was given.
    capture_request: serde_json::Value,
    /// For an account whose login the proxy holds, the shape of the
    /// placeholder login the agent runs with (`held_placeholder`).
    placeholder: Option<PlaceholderDescriptor>,
}

impl PreparedRelay {
    /// What the relay replaces a closed capture session with (LRC-AREQ5):
    /// the request the session was opened with and the placeholder
    /// descriptor the agent's login is written from.
    fn capture_session_replay(
        &self,
    ) -> anyhow::Result<llm_api_proxy::remote::relay::CaptureSessionReplay> {
        let placeholder = self
            .placeholder
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .context("serialise the placeholder descriptor")?;
        llm_api_proxy::remote::relay::CaptureSessionReplay::new(&self.capture_request, placeholder)
            .context("the capture-session request")
    }
}

/// Where a remote-mode launch runs its relay, and so the credential shim the
/// relay runs beside the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayPlacement {
    /// On this host, without a sandbox.
    Host,
    /// Inside the Linux namespace sandbox, with the agent: the relay, and the
    /// shim in it, see the agent's filesystem as the agent does.
    LinuxNamespaceSandbox,
    /// Inside another sandbox (macOS Seatbelt, a Windows job object), whose
    /// placement of the shim is the open Q2 of
    /// `specs/3rd-Party-Agents/Credential-Switching-Shim.md`: no shim, the
    /// session's switches are substituted.
    OtherSandbox,
    /// On a native Windows host without a sandbox (decision Q97). Q2 is open
    /// for Windows as a whole, so no shim runs here either: the session's
    /// switches are substituted.
    WindowsHost,
}

impl RelayPlacement {
    /// Where the relay of a launch runs: `sandboxed` is the launch's
    /// sandbox, `linux_namespace_sandbox` whether that sandbox is the Linux
    /// namespace sandbox (`--sandbox-type local` on Linux), and `windows`
    /// whether this is a native Windows host. Platform-independent so every
    /// platform's answer is tested everywhere; the launch passes
    /// `cfg!(windows)`.
    pub fn for_launch(sandboxed: bool, linux_namespace_sandbox: bool, windows: bool) -> Self {
        match (sandboxed, linux_namespace_sandbox) {
            (false, _) if windows => Self::WindowsHost,
            (false, _) => Self::Host,
            (true, true) => Self::LinuxNamespaceSandbox,
            (true, false) => Self::OtherSandbox,
        }
    }

    /// Why the credential shim cannot run beside the relay here, if it
    /// cannot (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`
    /// § Sandboxes and Q2).
    const fn shim_refusal(self) -> Option<&'static str> {
        match self {
            Self::Host | Self::LinuxNamespaceSandbox => None,
            Self::OtherSandbox => Some("sandbox_placement_unsupported"),
            Self::WindowsHost => Some("windows_placement_unsupported"),
        }
    }
}

/// How the agent of a session holds its placeholder login, as the
/// credential shim would have to rewrite it.
pub(crate) struct ShimLogin<'a> {
    /// The login's placeholder descriptor.
    pub(crate) descriptor: &'a PlaceholderDescriptor,
    /// How the launch hands the login to the agent.
    pub(crate) delivery: ah_credentials::switch_strategy::LoginDelivery,
    /// The agent's configuration root holding the login file, when the
    /// launch made one.
    pub(crate) root: Option<(PathBuf, ah_credentials::switch_shim::ConfigRoot)>,
}

/// The [`ShimLogin`] of `agent`'s launch: Goose reads its ChatGPT login from
/// the session's `GOOSE_PATH_ROOT`; grok reads its OIDC login from the
/// session's `GROK_HOME` and Claude Code its claude.ai login from the
/// secure-storage directory `CLAUDE_SECURESTORAGE_CONFIG_DIR` names (both the
/// directory [`held_placeholder::write_placeholder_home`] made); OpenCode is
/// handed its login in `OPENCODE_AUTH_CONTENT` (G5), which it prefers to its
/// `auth.json` (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` Q4,
/// measured 2026-10-27); every other agent has no login the shim can write.
fn shim_login<'a>(
    agent: AgentSoftware,
    descriptor: Option<&'a PlaceholderDescriptor>,
    placeholder_home: Option<&held_placeholder::PlaceholderHome>,
    session_home: Option<&Path>,
) -> Option<ShimLogin<'a>> {
    use ah_credentials::switch_shim::ConfigRoot;
    use ah_credentials::switch_strategy::LoginDelivery;
    let descriptor = descriptor?;
    Some(match agent {
        AgentSoftware::Goose => ShimLogin {
            descriptor,
            delivery: LoginDelivery::NativeFile,
            root: placeholder_home.map(|home| (home.dir.clone(), ConfigRoot::GoosePathRoot)),
        },
        AgentSoftware::Opencode => ShimLogin {
            descriptor,
            delivery: LoginDelivery::Environment,
            root: session_home.map(|home| (home.to_path_buf(), ConfigRoot::Home)),
        },
        AgentSoftware::Grok => ShimLogin {
            descriptor,
            delivery: LoginDelivery::NativeFile,
            root: placeholder_home.map(|home| (home.dir.clone(), ConfigRoot::GrokHome)),
        },
        AgentSoftware::Claude => ShimLogin {
            descriptor,
            delivery: LoginDelivery::NativeFile,
            root: placeholder_home.map(|home| (home.dir.clone(), ConfigRoot::ClaudeSecureStorage)),
        },
        _ => ShimLogin {
            descriptor,
            delivery: LoginDelivery::NativeFile,
            root: None,
        },
    })
}

/// Whether `agent` gets a credential shim at all before its version is
/// known: a strategy that may write its login, a placement the shim can
/// run in, and a placeholder login. Only then is the agent asked its
/// version.
fn may_run_credential_shim(
    agent: AgentSoftware,
    placement: RelayPlacement,
    login: Option<&ShimLogin<'_>>,
) -> bool {
    ah_credentials::switch_strategy::StrategyTable::measured().may_write_native_login(agent)
        && placement.shim_refusal().is_none()
        && login.is_some()
}

/// Whether M1′ (a `401` after the shim rewrote the login, decision Q1 of
/// `specs/3rd-Party-Agents/Credential-Switching.md`) may be planned on this
/// host: Linux only. Every M1′ measurement ran on Linux; on macOS Claude Code
/// reads its login from the Keychain item named after its secure-storage
/// directory before the file (decision Q40), so a rewritten file would not
/// be what it re-reads on the `401`, and Q2 of the shim spec (macOS Seatbelt,
/// Windows) is open. Elsewhere Claude Code and grok stay substituted.
const M1_PRIME_ON_THIS_HOST: bool = cfg!(target_os = "linux");

/// Decide whether the session runs a credential shim
/// (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Components): only
/// when the agent's measured strategy at `version`, with the way the launch
/// delivers its login, writes a native login (M1, M1′), the shim can write
/// this agent's login, and the relay runs where the shim may (`placement`).
/// The reason, otherwise; the session's account switches are then
/// substituted (M6), as without a shim.
pub(crate) fn plan_credential_shim(
    agent: AgentSoftware,
    version: Option<&str>,
    placement: RelayPlacement,
    login: Option<ShimLogin<'_>>,
) -> Result<llm_api_proxy::remote::shim_link::CredentialShimLaunch, &'static str> {
    plan_credential_shim_on(agent, version, placement, login, M1_PRIME_ON_THIS_HOST)
}

/// [`plan_credential_shim`] on a host where M1′ is (`m1_prime_host`) or is
/// not ([`M1_PRIME_ON_THIS_HOST`]) planned, so every platform's answer is
/// tested everywhere.
fn plan_credential_shim_on(
    agent: AgentSoftware,
    version: Option<&str>,
    placement: RelayPlacement,
    login: Option<ShimLogin<'_>>,
    m1_prime_host: bool,
) -> Result<llm_api_proxy::remote::shim_link::CredentialShimLaunch, &'static str> {
    use ah_credentials::switch_strategy::{StrategySelection, StrategyTable};
    let table = StrategyTable::measured();
    if !table.may_write_native_login(agent) {
        return Err("strategy_substitution");
    }
    if let Some(refusal) = placement.shim_refusal() {
        return Err(refusal);
    }
    let login = login.ok_or("no_placeholder_login")?;
    // The proxy accepts only 1-128 printable characters without whitespace
    // as the attach request's version (`ShimAttachRequest::parse`) and
    // refuses any other for good; a version it would refuse runs no shim
    // rather than one whose link can never attach.
    let version = version.map(str::trim).filter(|version| {
        !version.is_empty()
            && version.len() <= 128
            && version.bytes().all(|byte| byte.is_ascii_graphic())
    });
    let version = version.ok_or("unknown_version")?;
    let strategy = table.lookup_for_delivery(agent, Some(version), login.delivery);
    if !strategy.writes_native_login() {
        return Err(match strategy.selection {
            StrategySelection::Measured => "strategy_substitution",
            other => other.as_str(),
        });
    }
    if strategy.answers_with_credential_error() && !m1_prime_host {
        return Err("credential_error_platform_unsupported");
    }
    let (root, layout) = login.root.ok_or("no_configuration_root")?;
    // The shim writes only the logins whose native-file switch was measured
    // (OpenCode's and Goose's ChatGPT logins, Claude Code's claude.ai and
    // grok's OIDC logins).
    if ah_credentials::switch_shim::placeholder_switch_files(
        agent,
        layout,
        login.descriptor,
        chrono::Utc::now(),
    )
    .is_none()
    {
        return Err("no_native_login_writer");
    }
    Ok(llm_api_proxy::remote::shim_link::CredentialShimLaunch {
        agent,
        version: version.to_string(),
        root,
        layout,
    })
}

/// [`plan_credential_shim`] for a launch, asking `version_source` the agent's
/// version only when the answer can matter; logs the decision. Without a
/// version source (an ACP adapter that is not the agent's own CLI, decision
/// Q96) the version is unknown and no shim runs.
async fn credential_shim_for_launch(
    version_source: Option<&dyn AgentExecutor>,
    agent_software: AgentSoftware,
    placement: RelayPlacement,
    login: Option<ShimLogin<'_>>,
) -> Option<llm_api_proxy::remote::shim_link::CredentialShimLaunch> {
    let version = if may_run_credential_shim(agent_software, placement, login.as_ref()) {
        match version_source {
            None => {
                tracing::info!(
                    agent = agent_software.cli_arg(),
                    "the agent runs behind an adapter whose version is not the agent's, so no \
                     credential shim runs beside it"
                );
                None
            }
            Some(source) => source
                .detect_version()
                .await
                .map_err(|error| {
                    tracing::info!(
                        agent = agent_software.cli_arg(),
                        %error,
                        "the agent's version is unknown, so no credential shim runs beside it"
                    );
                })
                .ok()
                .map(|version| version.version),
        }
    } else {
        None
    };
    match plan_credential_shim(agent_software, version.as_deref(), placement, login) {
        Ok(launch) => {
            tracing::info!(
                agent = agent_software.cli_arg(),
                version = %launch.version,
                "the session's account switches reach the agent through its own login: a \
                 credential shim runs beside it"
            );
            Some(launch)
        }
        Err(reason) => {
            tracing::info!(
                agent = agent_software.cli_arg(),
                reason,
                "no credential shim runs beside the agent; its account switches are substituted"
            );
            None
        }
    }
}

/// The OpenCode provider of `session`'s placeholder login (decision Q106),
/// when `session` is a capture session on the proxy at `url` (the check
/// [`prepare_relay`] makes before joining it) and its descriptor names a
/// login OpenCode uses. A malformed descriptor names none here;
/// [`prepare_relay`] refuses it when the relay is prepared.
fn session_opencode_provider(url: &str, session: Option<RecordedLlmProxy>) -> Option<String> {
    let session = session.filter(|session| session.url == url)?;
    let descriptor: PlaceholderDescriptor = serde_json::from_value(session.placeholder?).ok()?;
    descriptor.opencode_provider().map(str::to_string)
}

/// Obtain the verified CA, the device token and a capture session for
/// `launch` — or join `joined`, a capture session the recorded launcher
/// opened for the same proxy.
async fn prepare_relay(
    launch: &RemoteLlmProxyLaunch,
    params: &CaptureSessionParams,
    joined: Option<RecordedLlmProxy>,
) -> anyhow::Result<PreparedRelay> {
    let client = RemoteProxyClient::for_config(launch.proxy.clone(), &launch.config)
        .context("prepare the remote LLM proxy client")?
        .with_connect_retry(launch.connect_retry.clone());
    let url = launch.proxy.url.origin().to_string();
    let failed = |error: crate::llm_proxy_client::RemoteProxyClientError| {
        anyhow::anyhow!(
            "the remote LLM proxy {url} cannot be used, so the agent is not started (there is no \
             fallback to direct provider access): {error}"
        )
    };
    match joined.filter(|joined| joined.url == url) {
        Some(joined) => {
            let (ca, token) = client.verified_ca_and_token().await.map_err(failed)?;
            // The recorded launcher received the session's placeholder
            // descriptor and handed it on; a malformed one fails the launch
            // rather than starting the agent without its login.
            let placeholder = joined
                .placeholder
                .map(serde_json::from_value::<PlaceholderDescriptor>)
                .transpose()
                .context("the recorded launch handed on an unreadable placeholder descriptor")?;
            Ok(PreparedRelay {
                url,
                ca_path: ca.path,
                ca_sha256: ca.sha256,
                token,
                capture_session_id: joined.capture_session_id,
                capture_request: match joined.capture_request {
                    Some(request) => request,
                    None => request_body(params)?,
                },
                placeholder,
            })
        }
        None => {
            let prepared = client.prepare(params).await.map_err(failed)?;
            log_capture_session_opened(&url, &prepared.capture_session);
            Ok(PreparedRelay {
                url,
                ca_path: prepared.ca.path,
                ca_sha256: prepared.ca.sha256,
                token: prepared.token,
                capture_session_id: prepared.capture_session.capture_session_id,
                capture_request: request_body(params)?,
                placeholder: prepared.capture_session.placeholder,
            })
        }
    }
}

/// The capture-session request for this launch.
fn capture_params(
    launch: &RemoteLlmProxyLaunch,
    agent: AgentSoftware,
    session_id: &str,
    account: Option<&str>,
) -> CaptureSessionParams {
    CaptureSessionParams {
        continues_native_session: launch.continues_native_session.clone(),
        forked_from: launch.forked_from.clone(),
        manager_feed: launch.manager_feed.clone(),
        selection_strategy: launch.selection_strategy.clone(),
        prefix_normalization: launch.prefix_normalization.clone(),
        ..session_params(
            agent,
            session_id,
            account,
            launch.associated_account.as_deref(),
            launch.llm_policy.as_ref(),
        )
    }
}

/// The agent conversation a launch of `agent` with the operator's
/// passthrough arguments `args` continues, for `continues_native_session`
/// (decision Q119): Claude Code's `--resume <id>` (in place or with
/// `--fork-session`), Codex's `resume|fork <id>` (also under `exec`). `None`
/// for every other launch and agent.
pub fn continued_native_session(agent: AgentSoftware, args: &[String]) -> Option<String> {
    match agent {
        AgentSoftware::Claude => ah_agents::passthrough_args::claude_continued_session_id(args),
        AgentSoftware::Codex => ah_agents::passthrough_args::codex_continued_session_id(args),
        _ => None,
    }
}

/// Whether `error` is the proxy refusing a capture-session request as
/// invalid: what a proxy host older than decision Q119 answers a request
/// that carries `continues_native_session`, a field it does not know.
fn refused_as_invalid_request(error: &crate::llm_proxy_client::RemoteProxyClientError) -> bool {
    matches!(
        error,
        crate::llm_proxy_client::RemoteProxyClientError::ProxyRefused { status: 400, code, .. }
            if code == INVALID_CAPTURE_SESSION_REQUEST_CODE
    )
}

/// Whether the capture session a recorder opened (and this launch joins) was
/// opened with exactly `spec` in its request's `field` (`manager_feed`,
/// `prefix_normalization`).
fn joined_session_carries<T: serde::de::DeserializeOwned + PartialEq>(
    joined: &RecordedLlmProxy,
    field: &str,
    spec: &T,
) -> bool {
    joined
        .capture_request
        .as_ref()
        .and_then(|request| request.get(field))
        .and_then(|carried| serde_json::from_value::<T>(carried.clone()).ok())
        .is_some_and(|carried| &carried == spec)
}

/// Whether the capture-session request is sent once more without the
/// conversation it continues and the parent it was forked from, after the
/// proxy refused it as invalid (decision Q119, ABG-M1). Never for a launch
/// that carries the Manager's feed spec:
/// a fork opened on another account than its baseline's loses the cache the
/// stage keeps, and a proxy that does not take the spec must fail the launch,
/// not run a baseline that makes model turns.
fn retries_without_continuation(
    params: &CaptureSessionParams,
    error: &crate::llm_proxy_client::RemoteProxyClientError,
) -> bool {
    (params.continues_native_session.is_some() || params.forked_from.is_some())
        && params.manager_feed.is_none()
        && params.prefix_normalization.is_none()
        && refused_as_invalid_request(error)
}

/// The answer to one capture-session opening.
type RetryAnswer = Result<
    crate::llm_proxy_client::PreparedRemoteProxy,
    crate::llm_proxy_client::RemoteProxyClientError,
>;

/// Decision Q119 and ABG-M1: when `first` is the refusal of a proxy that
/// predates `continues_native_session` or `forked_from`
/// ([`retries_without_continuation`]), clear both from `params` and ask
/// `prepare` exactly once more; otherwise return `first` as it is. The
/// second answer is final, whatever it is: there is no further retry.
async fn retry_once_without_hints<F, Fut>(
    params: &mut CaptureSessionParams,
    first: RetryAnswer,
    mut prepare: F,
) -> RetryAnswer
where
    F: FnMut(CaptureSessionParams) -> Fut,
    Fut: std::future::Future<Output = RetryAnswer>,
{
    if !first.as_ref().is_err_and(|error| retries_without_continuation(params, error)) {
        return first;
    }
    params.continues_native_session = None;
    params.forked_from = None;
    prepare(params.clone()).await
}

/// The proxy's refusal code for a capture-session request it cannot read
/// (`llm_api_proxy::remote::CaptureSessionError::InvalidRequest`).
const INVALID_CAPTURE_SESSION_REQUEST_CODE: &str = "remote_proxy_invalid_capture_session_request";

/// The JSON body of the capture-session request `params`, as the proxy
/// receives it.
fn request_body(params: &CaptureSessionParams) -> anyhow::Result<serde_json::Value> {
    serde_json::to_value(params).context("serialise the capture-session request")
}

/// [`capture_params`] from its parts: blank names are dropped, and a policy
/// that restricts nothing is not sent.
fn session_params(
    agent: AgentSoftware,
    session_id: &str,
    account: Option<&str>,
    associated_account: Option<&str>,
    llm_policy: Option<&ah_credentials::remote_policy::PortableRepoLlmPolicy>,
) -> CaptureSessionParams {
    let trimmed = |value: Option<&str>| {
        value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string)
    };
    CaptureSessionParams {
        ah_session_id: session_id.to_string(),
        agent: agent.cli_arg().to_string(),
        account: trimmed(account),
        associated_account: trimmed(associated_account),
        llm_policy: llm_policy.filter(|policy| policy.restricts()).cloned(),
        // Set by [`capture_params`] from the launch's arguments.
        continues_native_session: None,
        forked_from: None,
        manager_feed: None,
        selection_strategy: None,
        prefix_normalization: None,
    }
}

/// The capture session a recorded launcher opened for this launch, if the
/// recorder environment names one ([`RECORD_LLM_PROXY_ENV`]).
fn joined_capture_session() -> Option<RecordedLlmProxy> {
    std::env::var(RECORD_LLM_PROXY_ENV)
        .ok()
        .as_deref()
        .and_then(RecordedLlmProxy::parse)
}

/// What a recorded launch's capture session carries about the conversation the
/// launch belongs to.
#[derive(Debug, Default)]
pub struct RecordedContinuation {
    /// The agent conversation the passthrough arguments continue
    /// ([`continued_native_session`]; decision Q119).
    pub continues_native_session: Option<String>,
    /// The Manager's feed stage for the launch (FM-AREQ36).
    pub manager_feed: Option<ah_domain_types::manager_feed::ManagerFeedSpec>,
}

/// For a recorded launch: when remote mode applies, open the capture session
/// now, before the recorder starts, and return the [`RECORD_LLM_PROXY_ENV`]
/// value for the recorder (its session metadata) and for the inner launch
/// (which joins the session). `Ok(None)` when remote mode does not apply.
///
/// Any failure fails the launch here, before anything is recorded or started.
pub async fn prepare_recorded_launch(
    cwd: Option<&Path>,
    llm_api_proxy_url: Option<&str>,
    agent: AgentSoftware,
    guest: Option<&guest::GuestNetwork>,
    session_id: &str,
    account: Option<&str>,
    continuation: RecordedContinuation,
) -> anyhow::Result<Option<RecordedRemoteLaunch>> {
    // The launch the recorder runs makes the same decisions and prints the
    // Q31 lines, so they are not printed here. The recorded launchers are
    // the direct launchers (`ah <agent>`), none of which is the ACP client,
    // so no bridged command is resolved here.
    let Some(launch) = resolve_for_launch(cwd, llm_api_proxy_url, agent, None, guest, false)?
    else {
        return Ok(None);
    };
    // The session's repository LLM policy goes with the capture session the
    // inner launch joins (RLP-AREQ6); a disjoint policy fails here.
    let start = match cwd {
        Some(cwd) => cwd.to_path_buf(),
        None => std::env::current_dir().context("reading the working directory")?,
    };
    let llm_policy = crate::agent::repo_llm_policy::resolve_launch_remote_policy(
        &start,
        &crate::agent::repo_llm_policy::process_credentials_config()?,
    )
    .await?;
    // RAR-AREQ6, decision Q119: the conversation the operator's passthrough
    // arguments continue goes with the capture session the inner launch
    // joins, so the joined session is bound to that conversation's account.
    let launch = launch
        .with_session_context(llm_policy, None)
        .with_continued_native_session(continuation.continues_native_session)
        // FM-AREQ36: the inner launch joins this session, so the Manager's
        // feed stage is named here or nowhere.
        .with_manager_feed(continuation.manager_feed);
    let Some(launch) = open_capture_session(launch, Some(session_id), account, false).await? else {
        return Ok(None);
    };
    let prepared = prepare_relay(
        &launch,
        &capture_params(&launch, launch.served_agent, session_id, account),
        launch.opened.clone(),
    )
    .await?;
    let env_value = RecordedLlmProxy {
        url: prepared.url,
        capture_session_id: prepared.capture_session_id,
        placeholder: prepared
            .placeholder
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .context("serialise the placeholder descriptor")?,
        capture_request: Some(prepared.capture_request),
    }
    .to_env_value();
    Ok(Some(RecordedRemoteLaunch {
        env_value,
        usage_feed: hub_usage_feed(&launch),
    }))
}

/// The hub's feed of the remote proxy's usage records for a launch in remote
/// mode (LRC-AREQ1): read from the hub that vouches for the proxy, with this
/// device's credential for it. A hub the launch cannot address leaves the
/// recorder on the transcript fallback; it never fails the launch.
fn hub_usage_feed(
    launch: &RemoteLlmProxyLaunch,
) -> Option<ah_tui::live_usage_feed::RemoteUsageFeed> {
    // The account popup reads the daemon's relay when it relays this hub
    // (RA-M3, daemon_account_source.rs); the launch's hub is the one
    // RemoteProxyClient::for_config resolves.
    let launch_server = launch
        .proxy
        .server
        .clone()
        .or_else(|| crate::login::resolve_server(None, &launch.config).ok());
    let relay_hub = launch_server
        .as_deref()
        .and_then(|server| daemon_account_source::relay_hub_for_launch(server, &launch.config));
    match RemoteProxyClient::for_config(launch.proxy.clone(), &launch.config) {
        Ok(client) => Some(ah_tui::live_usage_feed::RemoteUsageFeed(
            std::sync::Arc::new(
                usage_feed::HubUsageSource::new(client.server_target().rest_client().clone())
                    .with_daemon_relay(relay_hub),
            ),
        )),
        Err(error) => {
            tracing::warn!(%error, "no hub usage feed for this launch; usage figures fall back to the transcript");
            None
        }
    }
}

/// The hub's usage feed for a recording started as `ah agent record` (the
/// REST executor's recorder and the other launchers that run the recorder
/// as its own command; LRC-AREQ1), whose recorded command is an `agent`
/// launch that decides remote mode itself: the feed of the hub that vouches
/// for the remote proxy when the configuration seen from `cwd` puts `agent`
/// in remote mode, `None` otherwise.
///
/// The recorder only reads usage here, so it decides nothing for the launch:
/// a configuration that cannot be resolved (which the recorded launch then
/// refuses itself) gives no feed, and so does a launch routed by an explicit
/// `--llm-api-proxy-url` the recorder cannot see. Without a feed the
/// recorder counts the session's usage from the agent's transcript, marked
/// partial.
pub fn recorder_usage_feed(
    cwd: Option<&Path>,
    agent: AgentSoftware,
) -> Option<ah_tui::live_usage_feed::RemoteUsageFeed> {
    match resolve_for_launch(cwd, None, agent, None, None, false) {
        Ok(Some(launch)) => {
            tracing::info!(
                proxy = %launch.proxy.url,
                "the recorder reads the remote proxy's usage records from its hub"
            );
            hub_usage_feed(&launch)
        }
        Ok(None) => None,
        Err(error) => {
            tracing::debug!(%error, "remote mode undecided for the recorder's usage feed");
            None
        }
    }
}

/// What [`prepare_recorded_launch`] prepared for the recorder.
pub struct RecordedRemoteLaunch {
    /// The [`RECORD_LLM_PROXY_ENV`] value (session metadata, and the capture
    /// session the inner launch joins).
    pub env_value: String,
    /// The hub's feed of the remote proxy's usage records (LRC-AREQ1).
    pub usage_feed: Option<ah_tui::live_usage_feed::RemoteUsageFeed>,
}

/// Prepare the agent and wrap it in the device relay
/// (`llm-api-proxy raw-tls-mitm-launch --remote-proxy`).
///
/// Returns the relay command, ready to run in place of the agent. Its
/// `--out-dir` is the launch's artifact directory, which the sandbox
/// launchers make visible to the relay; the credential FIFO lives there until
/// the relay drains and unlinks it.
///
/// `placement` says where the relay runs. Inside the Linux namespace sandbox
/// with the agent, the relay dials the proxy where
/// `RemoteLlmProxyLaunch::resolve_linux_sandbox_route` says: a proxy on this
/// host's loopback at the sandbox's gateway, one named by a host name at the
/// address this host resolves it to (`LinuxSandboxRoute::dial`).
///
/// `launched_agent` is the agent `agent` launches. For the ACP client
/// (decision Q96) the agent the launch is prepared as (its capture session,
/// placeholders, trust variables and credential shim) is the bridged agent
/// the launch was resolved with, which runs as the ACP client's child and
/// inherits the relay's environment; `agent` still builds the ACP client's
/// own command.
pub async fn prepare_agent_command(
    launch: &RemoteLlmProxyLaunch,
    agent: &dyn AgentExecutor,
    launched_agent: AgentSoftware,
    config: AgentLaunchConfig,
    session_id: Option<&str>,
    account: Option<&str>,
    placement: RelayPlacement,
) -> anyhow::Result<tokio::process::Command> {
    // The served agent (decision Q96): the launched one, or the ACP client's
    // bridged agent, refused when the launch was resolved for another.
    let agent_software = launch.served_agent_for(launched_agent)?;
    let bridge = launch.bridge.as_ref();
    let in_linux_namespace_sandbox = placement == RelayPlacement::LinuxNamespaceSandbox;
    let session_id = session_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
    // The proxy is prepared first: a refused token, a fingerprint mismatch or
    // an unreachable proxy fails the launch before the agent is even built.
    let relay = prepare_relay(
        launch,
        &capture_params(launch, agent_software, &session_id, account),
        launch.opened.clone().or_else(joined_capture_session),
    )
    .await?;
    // RLP-AREQ2 / Q11: an agent that verifies only against the system trust
    // settings is launched only when they trust the CA it will see.
    let ca_pem = std::fs::read_to_string(&relay.ca_path)
        .with_context(|| format!("read the verified proxy CA {}", relay.ca_path.display()))?;
    let system_trust = crate::health::proxy_trust::system_trust::production();
    require_system_trust(
        agent_software,
        cfg!(target_os = "macos"),
        &ca_pem,
        system_trust.as_deref(),
    )?;
    let proxy_bin = crate::agent_launchers::find_llm_api_proxy_bin().context(
        "the remote LLM proxy needs the llm-api-proxy helper (next to ah, on PATH, or \
         AH_LLM_API_PROXY_BIN), and it was not found",
    )?;
    // A login the proxy holds: the agent runs with a placeholder login of its
    // own format and no API key (`held_placeholder`). The descriptor is
    // checked before the agent is prepared.
    if let Some(descriptor) = &relay.placeholder {
        descriptor.validate_for(agent_software).context(
            "the remote LLM proxy described a held login this agent cannot use; the launch is \
             refused",
        )?;
    }
    // Amp (G6) needs no placeholder login: the remote-mode placeholder in
    // `AMP_API_KEY`, which every launch sets ([`agent_environment_overrides`])
    // and which Amp prefers to its saved accounts, keeps the device's Amp
    // from refreshing anything. Its descriptor only names the session-scoped
    // hosts the relay forwards.
    let login_placeholder = relay
        .placeholder
        .as_ref()
        .filter(|descriptor| writes_login_placeholder(descriptor));
    let config = match login_placeholder {
        Some(_) => held_placeholder::held_login_config(config),
        None => config,
    };
    let mut config = descriptor_config(agent_software, config, relay.placeholder.as_ref());
    // A placeholder login the agent takes in its environment (OpenCode's
    // `OPENCODE_AUTH_CONTENT`, Claude Code's `CLAUDE_CODE_OAUTH_TOKEN` on a
    // static subscription token). Claude Code's is also named in the
    // launch, so its adapter sees the session's credential: it then
    // projects nothing else and its non-interactive preflight passes.
    let env_login = match login_placeholder {
        Some(descriptor)
            if held_placeholder::login_is_environment_only(agent_software, descriptor) =>
        {
            Some(held_placeholder::placeholder_login_env(
                agent_software,
                descriptor,
                chrono::Utc::now(),
            )?)
        }
        _ => None,
    };
    if agent_software == AgentSoftware::Claude {
        for (var, value) in env_login.iter().flatten() {
            config = config.env(*var, value.clone());
        }
    }
    let out_dir = crate::agent_launchers::request_capture_out_dir(agent_software, &session_id);
    // As before a local launch makes its directory: this one is under the same
    // root.
    crate::agent_launchers::sweep_closed_capture_dirs();
    // Created owner-only before anything is written into it (a held login's
    // placeholder, cursor-agent's configuration), decision Q115.
    llm_api_proxy::capture_dir::create_private_dir_all(&out_dir)
        .with_context(|| format!("create the launch's directory {}", out_dir.display()))?;
    // The session home, for an agent whose login lives in it.
    let session_home = config.uses_isolated_home().then(|| config.home_dir.clone());
    // Claude Code's placeholder lives in a directory of its own (its
    // secure-storage directory), which needs nothing from the prepared
    // command but the session `HOME`: it is written before the launch is
    // prepared and named in the launch, so the adapter sees the session's
    // login (Q40).
    let early_placeholder_home = match login_placeholder {
        Some(descriptor) if agent_software == AgentSoftware::Claude && env_login.is_none() => {
            let mut session = std::process::Command::new(agent_software.cli_arg());
            if config.uses_isolated_home() {
                session.env("HOME", &config.home_dir);
            }
            let home = held_placeholder::write_placeholder_home(
                &session,
                agent_software,
                descriptor,
                &out_dir,
                chrono::Utc::now(),
            )?;
            for (var, value) in &home.vars {
                config = config.env(*var, value.to_string_lossy().into_owned());
            }
            Some(home)
        }
        _ => None,
    };
    // The ACP client (decision Q96) runs the bridged agent with the session
    // home as its `HOME` (`--session-home`) and otherwise its own
    // environment, which is the relay's: the bridged agent's configuration
    // directories are found as they would be in that environment.
    let bridged_home = bridge.map(|_| config.home_dir.clone());
    let mut prepared = agent.prepare_launch(config).await?;
    ah_agents::prompt_stdin::mark_agent_launch(prepared.as_std_mut());
    let bridged_view =
        bridged_home.as_deref().map(|home| bridged_agent_view(prepared.as_std(), home));
    // The process whose environment locates the agent's configuration: the
    // prepared agent, or the ACP client's bridged agent.
    let agent_process: &std::process::Command =
        bridged_view.as_ref().unwrap_or_else(|| prepared.as_std());
    // OpenCode reads its placeholder from `OPENCODE_AUTH_CONTENT` (G5), and
    // Claude Code on a static subscription token from
    // `CLAUDE_CODE_OAUTH_TOKEN`, so they need no session-scoped directory;
    // the other agents read theirs from one.
    let (placeholder_home, placeholder_env) = match login_placeholder {
        Some(_) if early_placeholder_home.is_some() => (early_placeholder_home, Vec::new()),
        Some(_) if env_login.is_some() => (None, env_login.unwrap_or_default()),
        Some(descriptor) => (
            Some(held_placeholder::write_placeholder_home(
                agent_process,
                agent_software,
                descriptor,
                &out_dir,
                chrono::Utc::now(),
            )?),
            Vec::new(),
        ),
        None => (None, Vec::new()),
    };
    // ACS-AREQ1: a shim beside the agent, when its strategy writes its login.
    // The agent's version selects its strategy. The ACP client's own version
    // is not the bridged agent's: that is asked of the agent's own CLI when
    // the bridge runs it directly, and is otherwise unknown (no shim).
    let bridged_version_source = bridge
        .and_then(|bridge| bridge.agent_binary.clone())
        .map(ah_agents::acp::AcpAgent::with_binary);
    let version_source: Option<&dyn AgentExecutor> = match bridge {
        Some(_) => bridged_version_source.as_ref().map(|source| source as &dyn AgentExecutor),
        None => Some(agent),
    };
    let credential_shim = credential_shim_for_launch(
        version_source,
        agent_software,
        placement,
        shim_login(
            agent_software,
            login_placeholder,
            placeholder_home.as_ref(),
            session_home.as_deref(),
        ),
    )
    .await;
    // cursor-agent runs its agent turn over HTTP/1.1 through the proxy
    // (decision Q45): a configuration directory of the session's own.
    let agent_env: Vec<(&'static str, std::ffi::OsString)> =
        if agent_software == AgentSoftware::CursorCli {
            let dir = cursor_session_config_dir(agent_process, &out_dir)?;
            vec![(CURSOR_CONFIG_DIR_ENV, dir.into_os_string())]
        } else {
            Vec::new()
        };
    // Resolved now, on this host, and kept for the sandbox's allowlist
    // (decision Q93).
    #[cfg(target_os = "linux")]
    let dial = match in_linux_namespace_sandbox {
        true => launch.resolve_linux_sandbox_route().await?.dial,
        false => None,
    };
    #[cfg(not(target_os = "linux"))]
    let dial = {
        let _ = in_linux_namespace_sandbox;
        None
    };
    wrap_in_relay(
        &prepared,
        agent_software,
        &relay,
        &proxy_bin,
        RelaySite {
            out_dir: &out_dir,
            dial,
            inside_local_sandbox: in_linux_namespace_sandbox,
        },
        PlaceholderLaunch {
            home: placeholder_home.as_ref(),
            env: &placeholder_env,
            agent_env: &agent_env,
            credential_shim: credential_shim.as_ref(),
            bridged: bridge.is_some(),
        },
    )
}

/// Whether the agent of a session with `descriptor` runs with a placeholder
/// **login** (a file, `OPENCODE_AUTH_CONTENT` or, for Claude Code on a
/// static subscription token, `CLAUDE_CODE_OAUTH_TOKEN` written from it), in
/// place of every credential variable. Amp, and
/// the endpoint-bound keys of Goose, Qwen Code and Copilot (G9), run with
/// the remote-mode placeholder key in the environment instead; their
/// descriptor names the provider, endpoint or session-scoped host only.
fn writes_login_placeholder(descriptor: &PlaceholderDescriptor) -> bool {
    !matches!(
        descriptor,
        PlaceholderDescriptor::Amp { .. }
            | PlaceholderDescriptor::GooseKey { .. }
            | PlaceholderDescriptor::QwenKey { .. }
            | PlaceholderDescriptor::Copilot {}
    )
}

/// G9 (decisions Q53, Q54 and Q57): point the adapter at the account's
/// provider or endpoint before the agent is prepared, so its own arguments
/// (`--provider`, `--model`, `--openai-base-url`) follow the account rather
/// than the device's configuration.
///
/// - **Goose on a key:** `GOOSE_PROVIDER` is the account's provider; without
///   a `--model` the account's recorded model, else Agent Harbor's default
///   for that provider (the device's own `GOOSE_MODEL` may belong to another
///   provider).
/// - **Goose on a held ChatGPT or SuperGrok login:** Goose's `chatgpt_codex`
///   or `xai_oauth` provider; without a `--model` Agent Harbor's default for
///   OpenAI or xAI.
/// - **Qwen Code:** the account's base URL (the adapter then runs Qwen Code in
///   its `openai` auth type against it); without a `--model` the account's
///   recorded model.
fn descriptor_config(
    agent: AgentSoftware,
    config: AgentLaunchConfig,
    descriptor: Option<&PlaceholderDescriptor>,
) -> AgentLaunchConfig {
    let chosen = config.model.clone().filter(|model| !model.trim().is_empty());
    let goose = |config: AgentLaunchConfig, provider: &str, model: String| {
        config
            .env("GOOSE_PROVIDER", provider.to_string())
            .model(chosen.clone().unwrap_or(model))
    };
    match (agent, descriptor) {
        (AgentSoftware::Goose, Some(PlaceholderDescriptor::GooseKey { provider, model })) => {
            let model = model
                .clone()
                .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model(provider));
            goose(config, provider, model)
        }
        (AgentSoftware::Goose, Some(PlaceholderDescriptor::CodexChatgpt { .. })) => goose(
            config,
            ah_credentials::goose_login::CHATGPT_PROVIDER,
            ah_domain_types::model_defaults::provider_model("openai"),
        ),
        (AgentSoftware::Goose, Some(PlaceholderDescriptor::GrokOidc { .. })) => goose(
            config,
            ah_credentials::goose_login::XAI_PROVIDER,
            ah_domain_types::model_defaults::provider_model("xai"),
        ),
        (AgentSoftware::Qwen, Some(PlaceholderDescriptor::QwenKey { base_url, model })) => {
            let mut config = config;
            config.api_server = Some(base_url.clone());
            match (chosen, model) {
                (None, Some(model)) => config.model(model.clone()),
                _ => config,
            }
        }
        _ => config,
    }
}

/// How the agent of a session with a placeholder login is given it: a
/// session-scoped configuration directory (Codex, grok, agy) or variables
/// (OpenCode's `OPENCODE_AUTH_CONTENT`). Both empty without one.
struct PlaceholderLaunch<'a> {
    home: Option<&'a held_placeholder::PlaceholderHome>,
    env: &'a [(&'static str, String)],
    /// Variables the agent needs in remote mode whatever its account
    /// (cursor-agent's session-scoped configuration directory, Q45).
    agent_env: &'a [(&'static str, std::ffi::OsString)],
    /// The credential shim the relay runs beside the agent, if any
    /// ([`plan_credential_shim`]).
    credential_shim: Option<&'a llm_api_proxy::remote::shim_link::CredentialShimLaunch>,
    /// Whether the prepared command is the ACP client bridging to the agent
    /// (decision Q96), whose arguments are the client's, not the agent's.
    bridged: bool,
}

/// The bridged agent of an ACP client launch (decision Q96) as the
/// placeholder and configuration helpers must see it: the ACP client's
/// prepared environment, with the session home `home` as its `HOME`, which
/// `ah tui acp-client --session-home` gives the agent it spawns. Only its
/// environment is read; it is never run.
fn bridged_agent_view(prepared: &std::process::Command, home: &Path) -> std::process::Command {
    let mut view = std::process::Command::new(prepared.get_program());
    for (key, value) in prepared.get_envs() {
        match value {
            Some(value) => view.env(key, value),
            None => view.env_remove(key),
        };
    }
    view.env("HOME", home);
    view
}

/// The session-scoped hosts ([`ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS`])
/// the relay must forward to the proxy for a session with `placeholder`: the
/// ones the placeholder login needs, none without one.
fn session_scoped_hosts(placeholder: Option<&PlaceholderDescriptor>) -> Vec<&'static str> {
    placeholder
        .map(|placeholder| placeholder.proxy_hosts())
        .unwrap_or_default()
        .into_iter()
        .filter(|host| ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(host))
        .collect()
}

/// Decision Q104: a remote-mode Claude Code does not update itself.
/// `DISABLE_AUTOUPDATER=1` is Claude Code's documented switch
/// (<https://code.claude.com/docs/en/settings#environment-variables>; read
/// from the bundle of 2.1.312, where it outranks `autoUpdates` in
/// `~/.claude.json`, which a native install ignores when
/// `autoUpdatesProtectedForNative` is set). It is set in the launch's
/// environment only, never in the user's settings. The proxy's handling of a
/// Claude Code session (its placeholder logins, the path allowlist, the
/// credential-switching strategy, which is measured per version) is known for
/// the versions it was read from and measured on; an update the agent
/// installs mid-session, or for the next session, moves it to a version
/// nobody checked, outside the fleet's pin. Updating stays the operator's
/// decision (`claude update`, the package manager, the fleet pin).
pub(crate) const CLAUDE_AUTOUPDATER_DISABLED: (&str, Option<&str>) =
    ("DISABLE_AUTOUPDATER", Some("1"));

/// The variables every remote-mode Claude Code launch removes besides the
/// credential variables (decision Q44, read from Claude Code 2.1.300): each
/// takes Claude Code's requests somewhere other than `api.anthropic.com`
/// through the device relay, or authenticates them with something other than
/// the session's placeholder.
///
/// - Another provider (`CLAUDE_CODE_USE_*`: Bedrock, Vertex, Foundry, the
///   gateway login, Mantle, Anthropic on AWS or Google Cloud), with its base
///   URL and credentials. A third-party provider also switches the claude.ai
///   login off.
/// - Another endpoint or transport: `ANTHROPIC_BASE_URL` (the inference
///   client), `CLAUDE_CODE_API_BASE_URL` (the Files API and other calls),
///   `ANTHROPIC_UNIX_SOCKET` (every API request over a Unix socket, which
///   also makes Claude Code ignore its stored login), and Claude Code's own
///   proxy variables, which outrank the relay's `HTTPS_PROXY`.
/// - Other credentials: the gateway, WebSocket and session-ingress tokens,
///   the cloud session's access token, a host-supplied credential
///   (`CLAUDE_CODE_HOST_AUTH_ENV_VAR` names the variable that holds it;
///   `CLAUDE_CODE_HOST_CREDS_FILE`, `CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST`),
///   workload identity federation (which Claude Code prefers to the claude.ai
///   login), trusted-device and bridge tokens and the background auth
///   snapshot.
///
/// None of these is needed in remote mode, where the proxy presents the
/// account; removing one never hands the device a credential.
const CLAUDE_REMOTE_ROUTING_REMOVALS: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_BEDROCK_MANTLE_BASE_URL",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_AWS_BASE_URL",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_API_BASE_URL",
    "ANTHROPIC_UNIX_SOCKET",
    "CLAUDE_CODE_HTTP_PROXY",
    "CLAUDE_CODE_HTTPS_PROXY",
    "CLAUDE_CODE_PROXY_URL",
    "CLAUDE_CODE_GATEWAY_TOKEN",
    "CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR",
    "CLAUDE_SESSION_INGRESS_TOKEN_FILE",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_HOST_AUTH_ENV_VAR",
    "CLAUDE_CODE_HOST_CREDS_FILE",
    "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ANTHROPIC_FEDERATION_RULE_ID",
    "CLAUDE_TRUSTED_DEVICE_TOKEN",
    "CLAUDE_BRIDGE_OAUTH_TOKEN",
    "CLAUDE_BG_AUTH_SNAPSHOT_PATH",
];

/// The variables every remote-mode `cursor-agent` launch removes besides the
/// credential variables (decision Q45, read from cursor-agent 2026.10.14):
/// each points it at another API or website origin than the one the relay
/// routes to the proxy (`CURSOR_API_BASE_URL` for its sign-in and API-key
/// exchange, `CURSOR_API_ENDPOINT` for its API client, `CURSOR_WEBSITE_URL`
/// for its browser login).
const CURSOR_REMOTE_ROUTING_REMOVALS: &[&str] = &[
    "CURSOR_API_BASE_URL",
    "CURSOR_API_ENDPOINT",
    "CURSOR_WEBSITE_URL",
];

/// The variables every remote-mode Gemini CLI launch removes besides the
/// credential variables (decision Q48, read from Gemini CLI 0.64's
/// `contentGenerator.ts`, `code_assist/oauth2.ts`, `code_assist/server.ts`
/// and `utils/paths.ts`): each takes its requests to another endpoint or
/// authenticates them with something other than the session's account.
///
/// - Another endpoint: `GOOGLE_GEMINI_BASE_URL` (the Gemini API, or a
///   gateway auth type), `CODE_ASSIST_ENDPOINT` and `CODE_ASSIST_API_VERSION`
///   (Code Assist).
/// - Another auth type or credential: `GOOGLE_GENAI_USE_VERTEXAI` (Vertex
///   AI), `GOOGLE_GENAI_USE_GCA` with `GOOGLE_CLOUD_ACCESS_TOKEN` (an access
///   token used in place of the stored login), `GOOGLE_APPLICATION_CREDENTIALS`
///   (an Application Default Credentials file Gemini CLI also tries),
///   `GEMINI_CLI_USE_COMPUTE_ADC` and `CLOUD_SHELL` (the metadata server's
///   credentials), `GEMINI_FORCE_ENCRYPTED_FILE_STORAGE` (a login store other
///   than `oauth_creds.json`).
/// - Another home: `GEMINI_CLI_HOME`, which Gemini CLI reads its settings
///   and login from instead of `HOME`; a Google-login session sets it again
///   to its session-scoped home.
const GEMINI_REMOTE_ROUTING_REMOVALS: &[&str] = &[
    "GOOGLE_GEMINI_BASE_URL",
    "CODE_ASSIST_ENDPOINT",
    "CODE_ASSIST_API_VERSION",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GOOGLE_GENAI_USE_GCA",
    "GOOGLE_CLOUD_ACCESS_TOKEN",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GEMINI_CLI_USE_COMPUTE_ADC",
    "CLOUD_SHELL",
    "GEMINI_FORCE_ENCRYPTED_FILE_STORAGE",
    "GEMINI_CLI_HOME",
];

/// The variables every remote-mode Goose launch removes besides the
/// credential variables (decision Q53, read from Goose 1.50.1): OpenAI's
/// alternative base URL and path, which outrank `OPENAI_HOST` in the
/// adapter, and the root that relocates Goose's configuration (the adapter
/// removes it too).
const GOOSE_REMOTE_ROUTING_REMOVALS: &[&str] = &[
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "OPENAI_BASE_PATH",
    "GOOSE_PATH_ROOT",
];

/// Goose's switch that keeps its secrets in `secrets.yaml` rather than the OS
/// keyring (Goose 1.50.1 `config/base.rs`).
const GOOSE_DISABLE_KEYRING_ENV: &str = "GOOSE_DISABLE_KEYRING";

/// The variables every remote-mode Qwen Code launch removes (decision Q54,
/// read from Qwen Code 0.23.4): `QWEN_OAUTH` selects the discontinued Qwen
/// OAuth and `DASHSCOPE_PROXY_BASE_URL` names another DashScope endpoint.
const QWEN_REMOTE_ROUTING_REMOVALS: &[&str] = &["QWEN_OAUTH", "DASHSCOPE_PROXY_BASE_URL"];

/// The variables every remote-mode Copilot CLI launch removes (decision
/// Q55, read from Copilot CLI 1.0.40): its other GitHub token sources (an
/// askpass helper, HMAC and Copilot API tokens), its GitHub and API host
/// overrides, the GitHub MCP server override, and its bring-your-own-key
/// provider (which would take the session to another endpoint and is not
/// served).
const COPILOT_REMOTE_ROUTING_REMOVALS: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITHUB_COPILOT_TOKEN",
    "GITHUB_ASKPASS",
    "CAPI_HMAC_KEY",
    "COPILOT_HMAC_KEY",
    "GITHUB_COPILOT_API_TOKEN",
    "COPILOT_API_URL",
    "COPILOT_GH_HOST",
    "GH_HOST",
    "COPILOT_DEBUG_GITHUB_API_URL",
    "GITHUB_MCP_URL_OVERRIDE",
    "COPILOT_OFFLINE",
    "COPILOT_PROVIDER_BASE_URL",
    "COPILOT_PROVIDER_TYPE",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
];

/// The Copilot CLI flag a remote-mode launch adds: Copilot's built-in GitHub
/// MCP server presents the account's token to `api.githubcopilot.com/mcp`,
/// which acts on the account's repositories; the proxy refuses that path
/// (decision Q42), and the flag keeps Copilot from trying.
const COPILOT_DISABLE_BUILTIN_MCPS: &str = "--disable-builtin-mcps";

/// cursor-agent's credential-store selector (`AGENT_CLI_CREDENTIAL_STORE`:
/// `file`, `memory`, else the platform default, the macOS Keychain or
/// `$XDG_CONFIG_HOME/cursor/auth.json`).
const CURSOR_CREDENTIAL_STORE_ENV: &str = "AGENT_CLI_CREDENTIAL_STORE";
/// The in-memory store: nothing is read from or written to the device.
const CURSOR_MEMORY_CREDENTIAL_STORE: &str = "memory";

/// cursor-agent's configuration directory override (`CURSOR_CONFIG_DIR`,
/// else `$XDG_CONFIG_HOME/cursor`, else `~/.cursor`; cursor-agent
/// 2026.10.14 `cursor-config/dist/paths.js`).
const CURSOR_CONFIG_DIR_ENV: &str = "CURSOR_CONFIG_DIR";
/// cursor-agent's configuration file in that directory.
const CURSOR_CLI_CONFIG_FILE: &str = "cli-config.json";
/// cursor-agent's file credential store (`$XDG_CONFIG_HOME/cursor/auth.json`).
const CURSOR_AUTH_FILE: &str = "auth.json";

/// The value `cmd` gives its child for `name`: its own setting (`None` when
/// it removes the variable), else this process's.
fn command_env(cmd: &std::process::Command, name: &str) -> Option<std::ffi::OsString> {
    match cmd.get_envs().find(|(key, _)| *key == std::ffi::OsStr::new(name)) {
        Some((_, value)) => value.map(std::ffi::OsStr::to_os_string),
        None => std::env::var_os(name),
    }
    .filter(|value| !value.is_empty())
}

/// Decision Q45: the session-scoped configuration directory a remote-mode
/// cursor-agent runs with, `<out_dir>/cursor-config` (mode `0700`).
///
/// cursor-agent's agent turn is an HTTP/2 bidirectional stream
/// (`agent.v1.AgentService/Run`) unless `network.useHttp1ForAgent` is set,
/// when it is a server stream plus unary appends on `api2.cursor.sh`
/// (`RunSSE`, `BidiAppend`), which the proxy forwards request by request.
/// Over HTTP/2 the request side never ends during the turn, which the proxy
/// cannot forward, and Cursor's server may also name other agent hosts for
/// it. Cursor documents the setting for proxies; this directory sets it
/// without touching the configuration the agent normally reads: every entry
/// of that directory (`CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`,
/// else `$HOME/.cursor`, as the launch's environment names them) is linked,
/// and `cli-config.json` is a copy with the setting forced on and the fields
/// cursor-agent requires filled in when missing (an invalid file is
/// discarded by cursor-agent, which then runs with its HTTP/2 default).
/// Changes the agent makes to its configuration during the session stay in
/// the copy.
fn cursor_session_config_dir(
    prepared: &std::process::Command,
    out_dir: &Path,
) -> anyhow::Result<PathBuf> {
    let source = command_env(prepared, CURSOR_CONFIG_DIR_ENV)
        .map(PathBuf::from)
        .or_else(|| {
            command_env(prepared, "XDG_CONFIG_HOME").map(|xdg| Path::new(&xdg).join("cursor"))
        })
        .or_else(|| {
            command_env(prepared, "HOME")
                .map(PathBuf::from)
                .or_else(dirs::home_dir)
                .map(|home| home.join(".cursor"))
        });
    let dir = out_dir.join("cursor-config");
    if dir.symlink_metadata().is_ok() {
        // A relaunch of the session: start afresh (links are removed, never
        // followed).
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("remove the previous {}", dir.display()))?;
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {}", dir.display()))?;
    }
    let mut config = serde_json::Map::new();
    if let Some(source) = source.as_deref().filter(|source| source.is_dir()) {
        for entry in std::fs::read_dir(source)
            .with_context(|| format!("read cursor-agent's configuration {}", source.display()))?
            .flatten()
        {
            let name = entry.file_name();
            // cursor-agent's file credential store lives here on Linux; the
            // session uses the in-memory one and gets no link to it.
            if name == std::ffi::OsStr::new(CURSOR_AUTH_FILE) {
                continue;
            }
            if name == std::ffi::OsStr::new(CURSOR_CLI_CONFIG_FILE) {
                if let Some(object) = std::fs::read_to_string(entry.path())
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .and_then(|value| value.as_object().cloned())
                {
                    config = object;
                }
                continue;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(entry.path(), dir.join(&name)).with_context(|| {
                format!("link {} into {}", entry.path().display(), dir.display())
            })?;
        }
    }
    config.entry("version").or_insert_with(|| serde_json::json!(1));
    config
        .entry("editor")
        .or_insert_with(|| serde_json::json!({ "vimMode": false }));
    config
        .entry("permissions")
        .or_insert_with(|| serde_json::json!({ "allow": [], "deny": [] }));
    let network = config.entry("network").or_insert_with(|| serde_json::json!({}));
    if !network.is_object() {
        *network = serde_json::json!({});
    }
    network["useHttp1ForAgent"] = serde_json::Value::Bool(true);
    let path = dir.join(CURSOR_CLI_CONFIG_FILE);
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(config))
        .context("serialise cursor-agent's configuration")?;
    std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict {}", path.display()))?;
    }
    Ok(dir)
}

/// grok's extra root bundle variable (grok 1.0.52, `xai-grok-extra-ca`).
pub(crate) const GROK_EXTRA_CA_BUNDLE_ENV: &str = "GROK_EXTRA_CA_BUNDLE";

/// Where a launch's relay runs ([`wrap_in_relay`]).
struct RelaySite<'a> {
    /// The launch's directory (the relay's `--out-dir`).
    out_dir: &'a Path,
    /// Where the relay opens its connection to the remote proxy, when that is
    /// not the proxy URL's own address (`--remote-proxy-dial`).
    dial: Option<std::net::SocketAddr>,
    /// The relay runs inside the Linux namespace sandbox
    /// ([`RelayPlacement::LinuxNamespaceSandbox`]), which seals the
    /// recorder's notification socket directory read-only.
    inside_local_sandbox: bool,
}

/// Build the relay command around the prepared agent command.
// Off Unix and Windows the credential hand-off refuses the launch before the
// relay is built, so everything after it is unreachable there.
#[cfg_attr(not(any(unix, windows)), allow(unreachable_code, unused_variables))]
fn wrap_in_relay(
    prepared: &tokio::process::Command,
    agent: AgentSoftware,
    relay: &PreparedRelay,
    proxy_bin: &str,
    site: RelaySite<'_>,
    placeholder: PlaceholderLaunch<'_>,
) -> anyhow::Result<tokio::process::Command> {
    let RelaySite {
        out_dir,
        dial,
        inside_local_sandbox,
    } = site;
    let PlaceholderLaunch {
        home: placeholder_home,
        env: placeholder_env,
        agent_env,
        credential_shim,
        bridged,
    } = placeholder;
    llm_api_proxy::capture_dir::create_private_dir_all(out_dir)
        .with_context(|| format!("create the relay's directory {}", out_dir.display()))?;
    // The relay and the agent read the CA from the launch's directory, which
    // every substrate makes visible; the relay re-checks its fingerprint.
    let ca_copy = out_dir.join("verified-proxy-ca.pem");
    std::fs::copy(&relay.ca_path, &ca_copy)
        .with_context(|| format!("copy the verified proxy CA to {}", ca_copy.display()))?;
    // The shim's per-session key goes to the relay on the same pipe as the
    // device token, never to the agent's environment; the relay hands it to
    // the shim and, on its authenticated link, to the proxy.
    #[cfg(any(unix, windows))]
    let shim_key = credential_shim.map(|_| ah_credentials::switch_shim::ShimKey::generate());
    #[cfg(unix)]
    let fifo: std::ffi::OsString =
        llm_api_proxy::remote::relay::create_credential_fifo_with_shim_key(
            out_dir,
            &relay.capture_session_id,
            relay.token.expose(),
            shim_key.as_ref(),
        )
        .context("hand the device token to the relay")?
        .into();
    // Windows (decision Q97): a named pipe with an owner-only DACL that this
    // process serves once; its name takes the FIFO's place.
    #[cfg(windows)]
    let fifo: std::ffi::OsString = llm_api_proxy::remote::relay::create_credential_pipe(
        &relay.capture_session_id,
        relay.token.expose(),
        shim_key.as_ref(),
    )
    .context("hand the device token to the relay")?
    .into();
    #[cfg(not(any(unix, windows)))]
    let fifo: std::ffi::OsString = {
        let _ = (&relay.token, &relay.capture_session_id);
        anyhow::bail!(
            "remote LLM proxy mode hands the device token to its relay on a named pipe, which \
             this build supports on Unix and Windows only; the launch is refused rather than \
             sent to the provider directly"
        );
    };

    let std_prepared = prepared.as_std();
    let mut args: Vec<std::ffi::OsString> = vec![
        "raw-tls-mitm-launch".into(),
        "--out-dir".into(),
        out_dir.into(),
        "--inherit-child-stdio".into(),
        "--remote-proxy".into(),
        relay.url.clone().into(),
        "--remote-proxy-ca".into(),
        ca_copy.clone().into(),
        "--remote-proxy-ca-sha256".into(),
        relay.ca_sha256.clone().into(),
        "--remote-proxy-credential-fifo".into(),
        fifo,
    ];
    if let Some(dial) = dial {
        args.push("--remote-proxy-dial".into());
        args.push(dial.to_string().into());
    }
    // LRC-AREQ5 (specs/LLM-Request-Capture.md): when the proxy closes the
    // capture session while the agent runs, the relay opens a new one with
    // the same request. It holds no secret; the relay reads it before the
    // agent starts.
    let replay_file = out_dir.join(llm_api_proxy::remote::relay::CAPTURE_SESSION_REQUEST_FILE_NAME);
    std::fs::write(
        &replay_file,
        relay.capture_session_replay()?.to_file_bytes()?,
    )
    .with_context(|| format!("write the capture-session replay {}", replay_file.display()))?;
    args.push("--remote-proxy-capture-session-request".into());
    args.push(replay_file.into());
    // specs/LLM-Traffic-Sources.md: the relay reports the session's traffic
    // sources (the proxy's request records, its own tunnel records) to the
    // recorder over the same notification endpoint a capture wrapper uses.
    // The relay never runs under Seatbelt (decision Q93 refuses remote mode
    // there), so it is unsandboxed or in the Linux namespace sandbox.
    let sandbox = if inside_local_sandbox {
        crate::agent_launchers::WrapperSandbox::LinuxNamespace
    } else {
        crate::agent_launchers::WrapperSandbox::None
    };
    if let Some((socket, sink)) = crate::agent_launchers::request_capture_notification_endpoint(
        &relay.capture_session_id,
        sandbox,
    ) {
        if let Some(socket) = socket {
            args.push("--notification-socket".into());
            args.push(socket.into());
        }
        if let Some(sink) = sink {
            args.push("--notification-sink".into());
            args.push(sink.into());
        }
    }
    // Google's OAuth and API hosts reach the proxy only for a session whose
    // placeholder needs them (agy's Google login, decision Q32); every other
    // session's processes keep reaching them directly.
    for host in session_scoped_hosts(relay.placeholder.as_ref()) {
        args.push("--remote-proxy-session-host".into());
        args.push(host.into());
    }
    if let Some(shim) = credential_shim {
        args.push("--remote-proxy-credential-shim-root".into());
        args.push(shim.root.clone().into());
        args.push("--remote-proxy-credential-shim-layout".into());
        args.push(llm_api_proxy::remote::shim_link::layout_arg(shim.layout).into());
        args.push("--remote-proxy-credential-shim-agent".into());
        args.push(shim.agent.cli_arg().into());
        args.push("--remote-proxy-credential-shim-version".into());
        args.push(shim.version.clone().into());
    }
    // The same per-agent trust variables as the local launch.
    let trust = llm_api_proxy::trust_env::TrustEnvFlags::for_agent(agent);
    for (enabled, flag) in [
        (trust.node_extra_ca, "--inject-node-extra-ca"),
        (trust.curl_ca, "--inject-curl-ca"),
        (trust.codex_ca, "--inject-codex-ca"),
        (trust.goose_ca, "--inject-goose-ca"),
    ] {
        if enabled {
            args.push(flag.into());
        }
    }
    // As the local launch does for a native agent: the relay starts the
    // agent itself, so the command-trace skip guard is stripped from it.
    args.push("--strip-cmdtrace-skip-guard".into());
    args.push("--".into());
    args.push(std_prepared.get_program().to_os_string());
    let agent_args: Vec<std::ffi::OsString> =
        std_prepared.get_args().map(std::ffi::OsStr::to_os_string).collect();
    // Codex on a held login runs in the session-scoped directory, whose
    // linked `hooks.json` / `config.toml` are new paths to Codex's hook
    // trust: the user's trust is carried there (decision Q101). An ACP
    // client's arguments are the client's own, never Codex's: its bridged
    // Codex gets the trust in the bridge's `CODEX_CONFIG` instead (decision
    // Q127, below).
    // Codex on a held login with its WebSocket transport off: the HTTP-only
    // provider `prepare_launch` bound to the prepared directory's login (none,
    // or the device's own) is bound to the placeholder login instead, which
    // only now exists.
    let mut codex_provider_env = Vec::new();
    let agent_args = match placeholder_home {
        Some(home) if agent == AgentSoftware::Codex && !bridged => {
            let agent_args =
                match ah_agents::codex::bind_http_provider_to_login(&agent_args, &home.dir)
                    .context("bind Codex's HTTP-only provider to the held login")?
                {
                    Some(bound) => {
                        codex_provider_env = bound.env;
                        bound.args
                    }
                    None => agent_args,
                };
            held_placeholder::codex_args_with_carried_hook_trust(std_prepared, home, agent_args)
        }
        _ => agent_args,
    };
    args.extend(agent_args);
    // Copilot is never an ACP client's bridged agent (decision Q96), whose
    // arguments would be the client's; the flag is the agent's own.
    if agent == AgentSoftware::Copilot && !bridged {
        args.push(COPILOT_DISABLE_BUILTIN_MCPS.into());
    }

    let mut relay_command = tokio::process::Command::new(proxy_bin);
    relay_command.args(args);
    if let Some(cwd) = std_prepared.get_current_dir() {
        relay_command.current_dir(cwd);
    }
    // The relay exports, so it gets the telemetry vendors' credentials an agent
    // launch withheld from its own environment, and removes them from the agent
    // it starts (`llm_api_proxy::otel`).
    relay_command.envs(crate::telemetry::withheld_vendor_credentials());
    for (key, value) in std_prepared.get_envs() {
        match value {
            Some(value) => relay_command.env(key, value),
            None => relay_command.env_remove(key),
        };
    }
    for (key, value) in agent_environment_overrides(agent) {
        match value {
            Some(value) => relay_command.env(key, value),
            None => relay_command.env_remove(key),
        };
    }
    // G3: grok 1.0.52's own extra-CA loader (`xai-grok-extra-ca`) adds the
    // roots of `GROK_EXTRA_CA_BUNDLE` (or `SSL_CERT_FILE`) to its HTTP
    // client on every platform, independent of the platform verifier, so
    // grok trusts the proxy's CA per process on macOS too. The variable is
    // set to the CA, so a bundle the operator exported cannot take its place.
    if agent == AgentSoftware::Grok {
        relay_command.env(GROK_EXTRA_CA_BUNDLE_ENV, &ca_copy);
    }
    // Goose's `GOOSE_CA_CERT_PATH` (decision Q53) comes from its trust flags
    // (`--inject-goose-ca` above), which the relay applies to the agent.
    // A held login: no credential variable at all (Codex would prefer an
    // API key over the placeholder login), and the agent reads its
    // configuration from the session-scoped directory holding it, or, for
    // OpenCode, its logins from the placeholder variables.
    if placeholder_home.is_some() || !placeholder_env.is_empty() {
        for key in held_placeholder::held_login_environment_removals(agent) {
            relay_command.env_remove(key);
        }
    }
    if let Some(home) = placeholder_home {
        for (var, value) in &home.vars {
            relay_command.env(var, value);
        }
    }
    for (var, value) in placeholder_env {
        relay_command.env(var, value);
    }
    for (var, value) in codex_provider_env {
        relay_command.env(var, value);
    }
    // An ACP client whose agent is Codex bridged through `codex-acp`
    // (decision Q96): the bridge takes Codex's configuration from its
    // `CODEX_CONFIG` object, which it sends with every thread, so the user's
    // hook trust travels there (decision Q127). The relay starts the client
    // with this environment, and the client starts the bridge with it.
    if let Some(home) = placeholder_home.filter(|_| agent == AgentSoftware::Codex && bridged) {
        if let Some(config) =
            held_placeholder::codex_acp_config_with_carried_hook_trust(std_prepared, home)
        {
            relay_command.env(ah_agents::codex_hook_trust::CODEX_ACP_CONFIG_ENV, config);
        }
    }
    for (var, value) in agent_env {
        relay_command.env(var, value);
    }
    Ok(relay_command)
}

/// The environment changes a remote-mode launch makes on top of the agent
/// adapter's (Q12), in order: every provider credential the operator
/// exported is removed (whatever agent it belongs to), the agent's own
/// credential variables are set to the placeholder, the recorder hand-off
/// variable is dropped, and the launch is marked as already wrapped so a
/// nested launch does not wrap it again.
fn agent_environment_overrides(agent: AgentSoftware) -> Vec<(&'static str, Option<&'static str>)> {
    let mut overrides: Vec<(&'static str, Option<&'static str>)> =
        AGENT_CREDENTIAL_ENV_VARS.iter().map(|name| (*name, None)).collect();
    // OpenCode's whole login store, when the operator exported it; an
    // OpenCode placeholder login (G5) sets it again afterwards.
    overrides.push((ah_credentials::opencode_login::AUTH_CONTENT_ENV, None));
    // Amp's server: the proxy serves `ampcode.com` (G6), so an exported
    // `AMP_URL` naming another server would take the device's Amp around
    // it with the placeholder key.
    if agent == AgentSoftware::Amp {
        overrides.push((ah_credentials::amp_login::AMP_URL_ENV, None));
    }
    // Claude Code's provider, endpoint, transport and other credential
    // variables (decision Q44): each would take the session around the
    // proxy or off the account it serves.
    if agent == AgentSoftware::Claude {
        overrides.extend(CLAUDE_REMOTE_ROUTING_REMOVALS.iter().map(|name| (*name, None)));
        // Decision Q104: the session keeps the version it was launched at
        // (`CLAUDE_AUTOUPDATER_DISABLED`).
        overrides.push(CLAUDE_AUTOUPDATER_DISABLED);
    }
    // cursor-agent (decision Q45): its endpoint variables would take it
    // around the proxy, and its credential store is the in-memory one, so it
    // neither reads the device's own Cursor login (file or macOS Keychain)
    // nor writes the placeholder token the proxy answers its exchange with.
    // Gemini CLI (decision Q48): its endpoint, auth-type and home variables
    // would take the session around the proxy or off its account.
    if agent == AgentSoftware::Gemini {
        overrides.extend(GEMINI_REMOTE_ROUTING_REMOVALS.iter().map(|name| (*name, None)));
    }
    if agent == AgentSoftware::CursorCli {
        overrides.extend(CURSOR_REMOTE_ROUTING_REMOVALS.iter().map(|name| (*name, None)));
        overrides.push((
            CURSOR_CREDENTIAL_STORE_ENV,
            Some(CURSOR_MEMORY_CREDENTIAL_STORE),
        ));
    }
    for role in launch_credential_roles(agent.cli_arg()) {
        // Claude Code's goes to `ANTHROPIC_AUTH_TOKEN`, so an interactive
        // launch does not stop at "Do you want to use this API key?"
        // (`CredentialRole::placeholder_vars`).
        for var in role.placeholder_vars() {
            overrides.push((var, Some(PROXY_PLACEHOLDER_API_KEY)));
        }
    }
    match agent {
        // Goose (decision Q53): every served provider's key variable holds
        // the placeholder (the account's provider, `GOOSE_PROVIDER`, picks
        // one), every provider host variable its default, so a host or key
        // of the device's Goose configuration cannot take the session
        // around the proxy, and Goose keeps its secrets out of the OS
        // keyring, which holds the device's own keys.
        AgentSoftware::Goose => {
            for provider in ah_credentials::endpoint_keys::GooseProvider::ALL {
                overrides.push((provider.key_env(), Some(PROXY_PLACEHOLDER_API_KEY)));
                let (host_env, default) = provider.host_env();
                overrides.push((host_env, Some(default)));
            }
            overrides.extend(GOOSE_REMOTE_ROUTING_REMOVALS.iter().map(|name| (*name, None)));
            overrides.push((GOOSE_DISABLE_KEYRING_ENV, Some("1")));
        }
        // Qwen Code (decision Q54): its OAuth switch and DashScope proxy
        // variable would take the session off the account's endpoint.
        AgentSoftware::Qwen => {
            overrides.extend(QWEN_REMOTE_ROUTING_REMOVALS.iter().map(|name| (*name, None)));
        }
        // Copilot CLI (decision Q55): only the placeholder token, which
        // Copilot sends to `api.githubcopilot.com` without contacting
        // `api.github.com`; its other token, host and provider variables
        // are removed (they come after the role placeholders above, so they
        // win).
        AgentSoftware::Copilot => {
            overrides.extend(COPILOT_REMOTE_ROUTING_REMOVALS.iter().map(|name| (*name, None)));
            overrides.push((
                ah_credentials::copilot_login::TOKEN_ENV,
                Some(ah_credentials::copilot_login::PLACEHOLDER_TOKEN),
            ));
        }
        _ => {}
    }
    overrides.push((RECORD_LLM_PROXY_ENV, None));
    overrides.push(("AH_REQUEST_CAPTURE_ACTIVE", Some("1")));
    overrides
}

#[cfg(test)]
mod tests {
    //! No mocks: pure decisions over real configuration types. The launch end
    //! to end is `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`.

    use super::*;
    use ah_config_types::llm_proxy::LlmProxyConfig;

    /// ASTR-AREQ1: a launch that chose `highest-limit` or `round-robin` sends
    /// the name to the proxy host; `balanced`, its alias `auto`, `default`, a
    /// named account and no strategy at all send none, which is the request a
    /// host that predates strategies accepts.
    #[test]
    fn a_launch_sends_the_strategies_the_host_orders_by_and_no_other() {
        use ah_credentials::SelectionStrategy as S;
        for (strategy, name) in [
            (S::HighestLimit, "highest-limit"),
            (S::RoundRobin, "round-robin"),
        ] {
            assert_eq!(wire_strategy(Some(strategy), None).as_deref(), Some(name));
            // A named account is step 1 and takes no strategy.
            assert_eq!(wire_strategy(Some(strategy), Some("work")), None);
        }
        for unsent in [
            None,
            Some(S::Balanced),
            Some(S::Default),
            "auto".parse::<S>().ok(),
        ] {
            assert_eq!(wire_strategy(unsent, None), None, "{unsent:?}");
        }
        let params = CaptureSessionParams {
            selection_strategy: wire_strategy(Some(S::RoundRobin), None),
            ..session_params(AgentSoftware::Claude, "s", None, None, None)
        };
        assert_eq!(
            serde_json::to_value(&params).expect("json")["selection_strategy"],
            "round-robin"
        );
        assert!(
            serde_json::to_value(session_params(AgentSoftware::Claude, "s", None, None, None))
                .expect("json")
                .get("selection_strategy")
                .is_none()
        );
    }

    /// ASTR-AREQ1: a host that predates strategies refuses the strategy field
    /// as an unknown one; the launch is then refused naming the strategy (and
    /// is never opened without it), where a refusal of anything else is not
    /// taken for it.
    #[test]
    fn a_host_that_predates_strategies_refuses_the_launch_naming_the_strategy() {
        let refused = |status: u16, code: &str| {
            crate::llm_proxy_client::RemoteProxyClientError::ProxyRefused {
                status,
                code: code.to_string(),
                message: None,
            }
        };
        let with = CaptureSessionParams {
            selection_strategy: Some("highest-limit".to_string()),
            ..session_params(AgentSoftware::Claude, "s", None, None, None)
        };
        let without = session_params(AgentSoftware::Claude, "s", None, None, None);
        let invalid = refused(400, INVALID_CAPTURE_SESSION_REQUEST_CODE);
        assert!(refused_for_its_strategy(&with, &invalid));
        assert!(!refused_for_its_strategy(&without, &invalid));
        assert!(!refused_for_its_strategy(
            &with,
            &refused(403, "remote_proxy_capture_session_rejected")
        ));
        let message =
            unserved_strategy_error("highest-limit", "https://proxy.example.com:18443").to_string();
        assert!(
            message.starts_with("remote_proxy_unknown_strategy:"),
            "{message}"
        );
        assert!(
            message.contains("--accounts-strategy highest-limit"),
            "{message}"
        );
        assert!(message.contains("balanced"), "{message}");
    }

    fn section(url: &str) -> LlmProxyConfig {
        LlmProxyConfig {
            url: Some(url.to_string()),
            server: Some("home".to_string()),
            ca_sha256: None,
            allow_plain_http: false,
            persist_usage: false,
            usage_retention_days: None,
            capture_dir: None,
            capture_max_bytes: None,
            capture_total_max_bytes: None,
            capture_retention_days: None,
            request_fixtures: false,
            direct_agents: Vec::new(),
            unserved_agents: Default::default(),
        }
    }

    /// Q106: the provider a remote-mode OpenCode's model is chosen for comes
    /// from the placeholder login of the capture session the launch opened
    /// or joins on the same proxy: `openai` for a held ChatGPT (Codex) login,
    /// `xai` for a held SuperGrok (grok) login, the gateway of a Zen key;
    /// none for a session on another proxy, without a descriptor or with one
    /// OpenCode cannot use.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_provider_follows_the_sessions_placeholder_login() {
        let url = "https://proxy.example.com:18443";
        let session = |url: &str, placeholder: Option<serde_json::Value>| {
            Some(RecordedLlmProxy {
                url: url.to_string(),
                capture_session_id: "cs-1".to_string(),
                placeholder,
                capture_request: None,
            })
        };
        let codex = serde_json::json!({"shape": "codex-chatgpt", "account_id": "acct"});
        let grok = serde_json::json!({
            "shape": "grok-oidc", "issuer": "https://auth.x.ai", "client_id": "fake"
        });
        let zen = serde_json::json!({"shape": "opencode-key", "provider": "opencode"});
        let agy = serde_json::json!({"shape": "agy-google", "auth_method": "consumer"});
        assert_eq!(
            session_opencode_provider(url, session(url, Some(codex.clone()))).as_deref(),
            Some("openai")
        );
        assert_eq!(
            session_opencode_provider(url, session(url, Some(grok))).as_deref(),
            Some("xai")
        );
        assert_eq!(
            session_opencode_provider(url, session(url, Some(zen))).as_deref(),
            Some("opencode")
        );
        assert_eq!(
            session_opencode_provider(url, session(url, Some(agy))),
            None
        );
        assert_eq!(session_opencode_provider(url, session(url, None)), None);
        assert_eq!(
            session_opencode_provider(url, session("https://other.example.com", Some(codex))),
            None
        );
        assert_eq!(session_opencode_provider(url, None), None);
    }

    /// Decision Q106 as amended: a session on an OpenCode account that is a
    /// provider API key names that provider through its `opencode-key`
    /// descriptor, so `remote_proxy_model` pins `<provider>/<built-in model>`
    /// as it does for a held ChatGPT login (`ah_agents::opencode_model_for_provider`
    /// has a built-in model for each of these providers; the real-OpenCode run is
    /// `e2e_real_opencode_on_an_api_key_account_runs_the_keys_provider`).
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_provider_follows_an_api_key_accounts_session() {
        let url = "https://proxy.example.com:18443";
        for provider in ah_credentials::opencode_login::PROVIDER_KEY_PROVIDERS {
            let session = Some(RecordedLlmProxy {
                url: url.to_string(),
                capture_session_id: "cs-key".to_string(),
                placeholder: Some(
                    serde_json::json!({"shape": "opencode-key", "provider": provider}),
                ),
                capture_request: None,
            });
            assert_eq!(
                session_opencode_provider(url, session).as_deref(),
                Some(provider),
                "{provider}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn remote_mode_follows_q5_and_refuses_unsupported_agents() {
        let config = section("https://proxy.example.com:18443");
        let Resolution::Remote(launch, None) =
            resolve_with(Some(&config), None, AgentSoftware::Claude, None).expect("resolves")
        else {
            panic!("remote mode");
        };
        assert_eq!(launch.url.origin(), "https://proxy.example.com:18443");
        assert_eq!(launch.server.as_deref(), Some("home"));

        // No section: off; a bare flag: /prepare-session, both handled by the caller.
        assert_eq!(
            resolve_with(None, None, AgentSoftware::Claude, None).expect("off"),
            Resolution::NotRemote
        );
        assert_eq!(
            resolve_with(
                None,
                Some("http://127.0.0.1:1"),
                AgentSoftware::Claude,
                None
            )
            .expect("prepare-session"),
            Resolution::NotRemote
        );
        // A non-https flag under a configured section is refused (no fallback).
        assert!(
            resolve_with(
                Some(&config),
                Some("http://127.0.0.1:1"),
                AgentSoftware::Claude,
                None
            )
            .is_err()
        );

        // Q11 as amended by RLP-AREQ2: agy resolves to remote mode on every
        // platform; on macOS the launch then requires the proxy CA's system
        // trust (`require_system_trust`).
        assert!(matches!(
            resolve_with(Some(&config), None, AgentSoftware::AntiGravity, None).expect("agy"),
            Resolution::Remote(..)
        ));
        for agent in [AgentSoftware::Acp, AgentSoftware::CloudCodex] {
            assert!(resolve_with(Some(&config), None, agent, None).is_err());
        }
        // Decision Q47: the Cursor GUI is refused, naming why and what to
        // use instead; the Cursor CLI is served.
        let gui = resolve_with(Some(&config), None, AgentSoftware::Cursor, None)
            .expect_err("the Cursor GUI is refused")
            .to_string();
        assert!(
            gui.contains("running Cursor application") && gui.contains("direct-agents"),
            "{gui}"
        );
        assert!(matches!(
            resolve_with(Some(&config), None, AgentSoftware::CursorCli, None).expect("cursor-cli"),
            Resolution::Remote(..)
        ));
        // Decision Q56: the Antigravity GUI is refused alike, naming why and
        // what to use instead; agy (the CLI) is served.
        let gui = resolve_with(Some(&config), None, AgentSoftware::Antigravity, None)
            .expect_err("the Antigravity GUI is refused")
            .to_string();
        assert!(
            gui.contains("running Antigravity application")
                && gui.contains("`agy`")
                && gui.contains("direct-agents"),
            "{gui}"
        );
    }

    /// Decision Q31: a listed agent is not routed, so even the launches remote
    /// mode refuses (the ACP client without a bridge it serves) launch
    /// directly, with the line naming the agent, the key and the proxy.
    #[test]
    #[serial_test::parallel(env)]
    fn direct_agents_launch_directly_before_any_remote_refusal() {
        let mut config = section("https://proxy.example.com:18443");
        config.direct_agents = vec!["agy".into(), "acp".into()];
        for agent in [AgentSoftware::AntiGravity, AgentSoftware::Acp] {
            let Resolution::Direct(note) =
                resolve_with(Some(&config), None, agent, None).expect("not refused")
            else {
                panic!("{agent:?} launches directly");
            };
            assert!(note.contains(agent.cli_arg()), "{note}");
            assert!(note.contains("llm-proxy.direct-agents"), "{note}");
            assert!(note.contains("https://proxy.example.com:18443"), "{note}");
        }
        assert!(matches!(
            resolve_with(Some(&config), None, AgentSoftware::Claude, None).expect("claude"),
            Resolution::Remote(..)
        ));
    }

    /// Decision Q96: the ACP client is served as the agent its
    /// `--acp-agent-cmd` bridges to, in each form that names a served agent.
    #[test]
    #[serial_test::parallel(env)]
    fn the_acp_client_is_served_as_its_bridged_agent() {
        let config = section("https://proxy.example.com:18443");
        for (command, served) in [
            ("claude-code-acp", AgentSoftware::Claude),
            ("/opt/agents/bin/claude-agent-acp", AgentSoftware::Claude),
            (
                "npx -y @zed-industries/claude-code-acp",
                AgentSoftware::Claude,
            ),
            ("codex-acp", AgentSoftware::Codex),
            (
                "bunx @zed-industries/codex-acp@latest",
                AgentSoftware::Codex,
            ),
            ("opencode acp", AgentSoftware::Opencode),
            ("grok agent stdio", AgentSoftware::Grok),
        ] {
            let resolved = resolve_with(Some(&config), None, AgentSoftware::Acp, Some(command))
                .unwrap_or_else(|error| panic!("{command}: {error:#}"));
            let Resolution::Remote(proxy, Some(bridge)) = resolved else {
                panic!("{command}: remote mode with a bridge, got {resolved:?}");
            };
            assert_eq!(proxy.url.origin(), "https://proxy.example.com:18443");
            assert_eq!(bridge.agent, served, "{command}");
            assert_eq!(bridge.command, command);
        }
        // Another agent's launch is not given a bridge, whatever the flag.
        assert!(matches!(
            resolve_with(
                Some(&config),
                None,
                AgentSoftware::Claude,
                Some("codex-acp")
            )
            .expect("claude"),
            Resolution::Remote(_, None)
        ));
    }

    /// Decision Q96: an ACP client launch whose bridge names no served agent
    /// is refused, naming the command, the served set and the way to run it
    /// without the proxy; an agent remote mode does not serve behind the ACP
    /// client is refused naming `ah <agent>`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_acp_client_without_a_served_bridge_is_refused() {
        let config = section("https://proxy.example.com:18443");
        for command in [
            None,
            Some("mock-agent --scenario s.yaml"),
            Some("ah claude"),
        ] {
            let refusal = resolve_with(Some(&config), None, AgentSoftware::Acp, command)
                .expect_err("refused")
                .to_string();
            assert!(
                refusal.contains("cannot launch the ACP client"),
                "{refusal}"
            );
            assert!(
                refusal.contains("https://proxy.example.com:18443"),
                "{refusal}"
            );
            assert!(refusal.contains("llm-proxy.direct-agents"), "{refusal}");
            assert!(
                refusal.contains("claude-code-acp")
                    && refusal.contains("codex-acp")
                    && refusal.contains("opencode acp")
                    && refusal.contains("grok agent stdio"),
                "{refusal}"
            );
            if let Some(command) = command.filter(|command| !command.starts_with("ah ")) {
                assert!(refusal.contains(command), "{refusal}");
            }
        }
        for (command, agent) in [
            ("goose acp", "goose"),
            ("gemini --experimental-acp", "gemini"),
            ("copilot --acp", "copilot"),
        ] {
            let refusal = resolve_with(Some(&config), None, AgentSoftware::Acp, Some(command))
                .expect_err(command)
                .to_string();
            assert!(
                refusal.contains(command) && refusal.contains(&format!("`ah {agent}`")),
                "{refusal}"
            );
        }
    }

    /// Decision Q96 with Q31: `direct-agents` listing the bridged agent keeps
    /// its ACP bridge off the proxy too; listing `acp` keeps every bridge off,
    /// resolvable or not.
    #[test]
    #[serial_test::parallel(env)]
    fn direct_agents_apply_to_the_bridged_agent() {
        let mut config = section("https://proxy.example.com:18443");
        config.direct_agents = vec!["codex".into()];
        let Resolution::Direct(note) =
            resolve_with(Some(&config), None, AgentSoftware::Acp, Some("codex-acp"))
                .expect("not refused")
        else {
            panic!("the bridge to a listed agent launches directly");
        };
        assert!(
            note.contains("codex is listed in llm-proxy.direct-agents")
                && note.contains("codex-acp"),
            "{note}"
        );
        assert!(matches!(
            resolve_with(
                Some(&config),
                None,
                AgentSoftware::Acp,
                Some("claude-code-acp")
            )
            .expect("claude bridge"),
            Resolution::Remote(_, Some(_))
        ));
        config.direct_agents = vec!["acp".into()];
        for command in [Some("codex-acp"), Some("mock-agent"), None] {
            assert!(matches!(
                resolve_with(Some(&config), None, AgentSoftware::Acp, command)
                    .expect("not refused"),
                Resolution::Direct(_)
            ));
        }
    }

    /// Decision Q96: the ACP client is refused in a devcontainer or VM guest,
    /// naming the bridge and `ah <agent>`; other guests are left to the guest
    /// checks.
    #[test]
    #[serial_test::parallel(env)]
    fn the_acp_client_is_refused_in_a_guest() {
        let bridge = acp_bridge::resolve(Some("codex-acp")).expect("bridge");
        let refusal = refuse_bridge_in_guest(true, Some(&bridge)).expect_err("guest").to_string();
        assert!(
            refusal.contains("codex-acp") && refusal.contains("`ah codex`"),
            "{refusal}"
        );
        refuse_bridge_in_guest(false, Some(&bridge)).expect("host");
        refuse_bridge_in_guest(true, None).expect("no bridge");
    }

    /// Decision Q96: the bridged agent's configuration is located in the
    /// ACP client's environment with the session home as `HOME`, as
    /// `ah tui acp-client --session-home` runs it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_bridged_agent_view_has_the_session_home() {
        let mut prepared = std::process::Command::new("ah");
        prepared
            .env("HOME", "/caller-home")
            .env("CODEX_HOME", "/session/.codex")
            .env_remove("XAI_API_KEY");
        let view = bridged_agent_view(&prepared, Path::new("/session"));
        let envs: std::collections::BTreeMap<_, _> = view
            .get_envs()
            .map(|(key, value)| (key.to_os_string(), value.map(std::ffi::OsStr::to_os_string)))
            .collect();
        assert_eq!(envs[std::ffi::OsStr::new("HOME")], Some("/session".into()));
        assert_eq!(
            envs[std::ffi::OsStr::new("CODEX_HOME")],
            Some("/session/.codex".into())
        );
        assert_eq!(envs[std::ffi::OsStr::new("XAI_API_KEY")], None);
    }
    /// RLP-AREQ2 (Q11 as amended): on macOS, agy is launched only when the
    /// system trust settings trust the proxy's CA; otherwise the refusal
    /// names the repair command. Other agents and other platforms are not
    /// checked, and the check never changes the trust.
    #[test]
    #[serial_test::parallel(env)]
    fn agy_on_macos_requires_the_system_trust_of_the_proxy_ca() {
        use crate::health::proxy_trust::system_trust::{
            SessionSignals, SystemTrust, TrustCallError, TrustState,
        };

        struct Fixed(Result<TrustState, String>, std::sync::Mutex<usize>);
        impl SystemTrust for Fixed {
            fn state(&self, _der: &[u8]) -> Result<TrustState, String> {
                self.0.clone()
            }
            fn trust(&self, _pem: &str, _sha: &str) -> Result<(), TrustCallError> {
                *self.1.lock().expect("lock") += 1;
                Ok(())
            }
            fn untrust(&self, _pem: &str, _sha: &str) -> Result<(), TrustCallError> {
                *self.1.lock().expect("lock") += 1;
                Ok(())
            }
            fn session(&self) -> SessionSignals {
                SessionSignals::default()
            }
        }
        let names: Vec<llm_api_proxy::remote::ca::PublicName> =
            vec!["proxy.example.com".parse().expect("name")];
        let pem = llm_api_proxy::remote::ca::generate("test", &names).expect("CA").cert_pem;
        let agy = AgentSoftware::AntiGravity;

        let trusted = Fixed(Ok(TrustState::Trusted), Default::default());
        require_system_trust(agy, true, &pem, Some(&trusted)).expect("trusted CA launches");

        for state in [
            Ok(TrustState::NotTrusted),
            Ok(TrustState::Denied),
            Err("broken".into()),
        ] {
            let trust = Fixed(state, Default::default());
            let error = require_system_trust(agy, true, &pem, Some(&trust)).expect_err("refused");
            assert!(
                error.to_string().contains("ah health fix-proxy-trust"),
                "{error}"
            );
            assert_eq!(
                *trust.1.lock().expect("lock"),
                0,
                "a launch never changes trust"
            );
        }
        let error = require_system_trust(agy, true, &pem, None).expect_err("no trust probe");
        assert!(
            error.to_string().contains("ah health fix-proxy-trust"),
            "{error}"
        );

        let untrusted = Fixed(Ok(TrustState::NotTrusted), Default::default());
        require_system_trust(agy, false, &pem, Some(&untrusted)).expect("not checked on Linux");
        require_system_trust(AgentSoftware::Claude, true, &pem, Some(&untrusted))
            .expect("per-process trust serves Claude");
    }

    /// Decision Q31: of every refusal a capture-session request can meet,
    /// only `remote_proxy_no_account` falls back to a direct launch.
    #[test]
    #[serial_test::parallel(env)]
    fn only_an_unserved_agent_falls_back() {
        use crate::llm_proxy_client::{RemoteProxyClientError, TokenRefusal};
        let refused = |code: &str| RemoteProxyClientError::ProxyRefused {
            status: 502,
            code: code.to_string(),
            message: None,
        };
        assert!(falls_back_when_unserved(&refused(NO_ACCOUNT_CODE)));
        for code in [
            "remote_proxy_account_not_found",
            "remote_proxy_account_inactive",
            "remote_proxy_account_locked",
            "remote_proxy_unsupported_credential",
            "remote_proxy_provider_not_routed",
            "remote_proxy_rotating_credential_unsupported",
            "remote_proxy_credential_store_unavailable",
            "remote_proxy_ca_rotation_required",
            "remote_proxy_held_credential_needs_login",
            "remote_proxy_held_credential_reuse_detected",
            "remote_proxy_held_credential_refresh_unavailable",
            "remote_proxy_google_login_needs_login",
            "remote_proxy_google_login_refresh_unavailable",
            "remote_proxy_invalid_capture_session_request",
            // RLP-AREQ6: a policy that admits no proxy account never
            // becomes a direct launch.
            "disjoint-repository-llm-policy",
            "Bad Gateway",
        ] {
            assert!(!falls_back_when_unserved(&refused(code)), "{code}");
        }
        for error in [
            RemoteProxyClientError::TokenRefused(TokenRefusal::StoredTokenRefused {
                token_id: "tok-1".into(),
            }),
            RemoteProxyClientError::ProxyUnreachable {
                proxy: "https://proxy.example.com".into(),
                detail: "connection refused".into(),
            },
            RemoteProxyClientError::FingerprintMismatch {
                proxy: "https://proxy.example.com".into(),
                served: "a".into(),
                reported: "b".into(),
            },
            RemoteProxyClientError::PlainHttpRefused {
                server: "http://hub.example.com".into(),
            },
            RemoteProxyClientError::NotRegistered {
                server: "https://hub.example.com".into(),
            },
        ] {
            assert!(!falls_back_when_unserved(&error), "{error}");
        }
    }

    /// Decision Q48: a Gemini CLI launch removes its endpoint, auth-type and
    /// home variables, and a Google-login placeholder routes the Google
    /// hosts for its session like agy's.
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_launches_drop_their_routing_variables_and_route_the_google_hosts() {
        let overrides = agent_environment_overrides(AgentSoftware::Gemini);
        for name in GEMINI_REMOTE_ROUTING_REMOVALS {
            assert!(overrides.contains(&(*name, None)), "{name} is removed");
        }
        assert!(overrides.contains(&("GEMINI_API_KEY", Some(PROXY_PLACEHOLDER_API_KEY))));
        assert!(
            !agent_environment_overrides(AgentSoftware::Codex)
                .iter()
                .any(|(name, _)| *name == "GOOGLE_GEMINI_BASE_URL")
        );
        let mut hosts = session_scoped_hosts(Some(&PlaceholderDescriptor::gemini_google()));
        hosts.sort_unstable();
        assert_eq!(hosts, vec!["oauth2.googleapis.com", "www.googleapis.com"]);
    }

    /// Decision Q32: only an agy Google placeholder makes the relay forward
    /// Google's token endpoint and identity host; every other session
    /// tunnels them from the device.
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_google_placeholder_routes_the_google_hosts() {
        assert!(session_scoped_hosts(None).is_empty());
        let codex = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None,
        };
        assert!(session_scoped_hosts(Some(&codex)).is_empty());
        let mut agy = session_scoped_hosts(Some(&PlaceholderDescriptor::agy_google()));
        agy.sort_unstable();
        assert_eq!(agy, vec!["oauth2.googleapis.com", "www.googleapis.com"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launch_config_sets_the_placeholder_and_copies_no_device_credential() {
        let base = AgentLaunchConfig::new(std::env::temp_dir())
            .api_key("sk-ant-api03-fake-device-key")
            .copy_credentials(true);
        let config = launch_config(base);
        assert_eq!(config.api_key.as_deref(), Some(PROXY_PLACEHOLDER_API_KEY));
        assert!(config.api_key_is_placeholder);
        assert!(
            !config.copy_credentials,
            "no adapter may copy the developer's login"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn llm_proxy_mentions_are_detected_in_every_spelling() {
        assert!(mentions_llm_proxy(
            "[llm-proxy]\nurl = \"https://proxy.example.com\"\n"
        ));
        assert!(mentions_llm_proxy(
            "llm-proxy.url = \"https://proxy.example.com\"\n"
        ));
        assert!(mentions_llm_proxy("[\"llm_proxy\"]\n"));
        assert!(!mentions_llm_proxy("[sandbox]\nmode = \"auto\"\n[broken\n"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn environment_overrides_scrub_every_credential_and_set_the_placeholder() {
        let overrides = agent_environment_overrides(AgentSoftware::Claude);
        for name in AGENT_CREDENTIAL_ENV_VARS {
            assert!(
                overrides.contains(&(*name, None)),
                "{name} is removed from the agent environment"
            );
        }
        // The last word on ANTHROPIC_AUTH_TOKEN is the placeholder: in
        // ANTHROPIC_API_KEY an interactive Claude Code would stop at "Do you
        // want to use this API key?" (FC4 UXFIX, HL15).
        let last = overrides
            .iter()
            .rev()
            .find(|(name, _)| *name == "ANTHROPIC_AUTH_TOKEN")
            .expect("ANTHROPIC_AUTH_TOKEN");
        assert_eq!(last.1, Some(PROXY_PLACEHOLDER_API_KEY));
        // Claude's other credential forms stay removed.
        for name in ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"] {
            let last = overrides.iter().rev().find(|(n, _)| *n == name).expect(name);
            assert_eq!(last.1, None, "{name} stays removed");
        }
        assert!(overrides.contains(&(RECORD_LLM_PROXY_ENV, None)));
        // Decision Q44: Claude Code's routing variables are removed and never
        // set again, whatever the adapter set before them.
        for name in [
            "ANTHROPIC_UNIX_SOCKET",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_API_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
            "CLAUDE_CODE_USE_GATEWAY",
            "CLAUDE_CODE_USE_MANTLE",
            "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
            "CLAUDE_CODE_HOST_AUTH_ENV_VAR",
            "CLAUDE_CODE_HTTPS_PROXY",
        ] {
            assert!(
                CLAUDE_REMOTE_ROUTING_REMOVALS.contains(&name),
                "{name} is listed"
            );
            let last = overrides.iter().rev().find(|(n, _)| *n == name).expect(name);
            assert_eq!(last.1, None, "{name} is removed for Claude Code");
        }
        let codex = agent_environment_overrides(AgentSoftware::Codex);
        assert!(
            !codex.iter().any(|(name, _)| *name == "ANTHROPIC_UNIX_SOCKET"),
            "only Claude Code's launch removes Claude Code's routing variables"
        );
        for name in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            let last = codex.iter().rev().find(|(n, _)| *n == name).expect(name);
            assert_eq!(last.1, Some(PROXY_PLACEHOLDER_API_KEY));
        }
        // Decision Q45: cursor-agent exchanges the placeholder key (the one
        // the proxy answers), its token never reaches a credential store of
        // the device, and its endpoint variables are removed.
        let cursor = agent_environment_overrides(AgentSoftware::CursorCli);
        let last = |name: &str| cursor.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| *v);
        assert_eq!(
            last("CURSOR_API_KEY"),
            Some(Some(PROXY_PLACEHOLDER_API_KEY))
        );
        assert_eq!(
            PROXY_PLACEHOLDER_API_KEY,
            ah_credentials::cursor_login::PLACEHOLDER_API_KEY,
            "the proxy answers the exchange of exactly the placeholder the launch sets"
        );
        assert_eq!(last("CURSOR_AUTH_TOKEN"), Some(None));
        assert_eq!(last("AGENT_CLI_CREDENTIAL_STORE"), Some(Some("memory")));
        for name in [
            "CURSOR_API_BASE_URL",
            "CURSOR_API_ENDPOINT",
            "CURSOR_WEBSITE_URL",
        ] {
            assert_eq!(last(name), Some(None), "{name} is removed for cursor-agent");
        }
        assert!(
            !codex.iter().any(|(name, _)| *name == "AGENT_CLI_CREDENTIAL_STORE"),
            "only cursor-agent's launch selects its credential store"
        );
    }

    /// Decision Q104: a remote-mode Claude Code launch disables Claude Code's
    /// auto-updater in its own environment (the last word, so an exported
    /// `DISABLE_AUTOUPDATER=0` cannot turn it back on), and no other agent's
    /// launch sets Claude Code's variable.
    #[test]
    #[serial_test::parallel(env)]
    fn claude_remote_launch_disables_the_auto_updater() {
        let overrides = agent_environment_overrides(AgentSoftware::Claude);
        let last = overrides
            .iter()
            .rev()
            .find(|(name, _)| *name == "DISABLE_AUTOUPDATER")
            .expect("DISABLE_AUTOUPDATER is set");
        assert_eq!(last.1, Some("1"));
        for agent in [
            AgentSoftware::Codex,
            AgentSoftware::Grok,
            AgentSoftware::Opencode,
        ] {
            assert!(
                !agent_environment_overrides(agent)
                    .iter()
                    .any(|(name, _)| *name == "DISABLE_AUTOUPDATER"),
                "{agent:?}"
            );
        }
    }

    /// G9 (decisions Q53-Q55): a remote Goose launch carries the placeholder
    /// in every served provider's key variable and the default host in
    /// every host variable, keeps Goose off the OS keyring; a Qwen Code
    /// launch drops its OAuth and DashScope overrides; a Copilot launch runs
    /// on the `openshell:resolve:env:` placeholder only, every other token
    /// and host variable removed after the role placeholders.
    #[test]
    #[serial_test::parallel(env)]
    fn g9_environment_overrides_point_each_agent_at_the_proxy() {
        let last = |overrides: &[(&'static str, Option<&'static str>)], name: &str| {
            overrides.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| *v)
        };
        let goose = agent_environment_overrides(AgentSoftware::Goose);
        for provider in ah_credentials::endpoint_keys::GooseProvider::ALL {
            assert_eq!(
                last(&goose, provider.key_env()),
                Some(Some(PROXY_PLACEHOLDER_API_KEY)),
                "{provider:?}"
            );
            let (host_env, default) = provider.host_env();
            assert_eq!(last(&goose, host_env), Some(Some(default)), "{host_env}");
        }
        for name in ["OPENAI_BASE_URL", "OPENAI_API_BASE", "OPENAI_BASE_PATH"] {
            assert_eq!(last(&goose, name), Some(None), "{name}");
        }
        assert_eq!(last(&goose, "GOOSE_DISABLE_KEYRING"), Some(Some("1")));
        // Every other agent's credential is still removed.
        assert_eq!(last(&goose, "GH_TOKEN"), Some(None));

        let qwen = agent_environment_overrides(AgentSoftware::Qwen);
        assert_eq!(last(&qwen, "QWEN_OAUTH"), Some(None));
        assert_eq!(last(&qwen, "DASHSCOPE_PROXY_BASE_URL"), Some(None));
        assert_eq!(
            last(&qwen, "OPENAI_API_KEY"),
            Some(Some(PROXY_PLACEHOLDER_API_KEY))
        );

        let copilot = agent_environment_overrides(AgentSoftware::Copilot);
        assert_eq!(
            last(&copilot, "COPILOT_GITHUB_TOKEN"),
            Some(Some(ah_credentials::copilot_login::PLACEHOLDER_TOKEN))
        );
        for name in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "COPILOT_PROVIDER_API_KEY",
            "COPILOT_PROVIDER_BASE_URL",
            "COPILOT_API_URL",
            "GH_HOST",
            "COPILOT_GH_HOST",
            "GITHUB_ASKPASS",
            "GITHUB_MCP_URL_OVERRIDE",
        ] {
            assert_eq!(
                last(&copilot, name),
                Some(None),
                "{name} is removed for Copilot"
            );
        }
        // Only the agent's own launch carries its overrides.
        assert!(
            last(
                &agent_environment_overrides(AgentSoftware::Codex),
                "GOOSE_DISABLE_KEYRING"
            )
            .is_none()
        );
    }

    /// G9 (decisions Q53, Q54): the descriptor points the adapter at the
    /// account's provider or endpoint; an explicit `--model` wins over the
    /// account's, which wins over Agent Harbor's default for the provider.
    #[test]
    #[serial_test::parallel(env)]
    fn endpoint_key_descriptors_configure_the_adapter() {
        let base = || AgentLaunchConfig::new(std::env::temp_dir());
        let goose = PlaceholderDescriptor::GooseKey {
            provider: "anthropic".into(),
            model: Some("claude-sonnet-4-5".into()),
        };
        let config = descriptor_config(AgentSoftware::Goose, base(), Some(&goose));
        assert_eq!(config.model.as_deref(), Some("claude-sonnet-4-5"));
        assert!(
            config
                .env_vars
                .iter()
                .any(|(name, value)| name == "GOOSE_PROVIDER" && value == "anthropic")
        );
        let chosen = descriptor_config(
            AgentSoftware::Goose,
            base().model("claude-opus-4-1"),
            Some(&goose),
        );
        assert_eq!(chosen.model.as_deref(), Some("claude-opus-4-1"));
        let bare = PlaceholderDescriptor::GooseKey {
            provider: "xai".into(),
            model: None,
        };
        assert_eq!(
            descriptor_config(AgentSoftware::Goose, base(), Some(&bare)).model,
            Some(ah_domain_types::model_defaults::provider_model("xai"))
        );

        let qwen = PlaceholderDescriptor::QwenKey {
            base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".into(),
            model: Some("qwen3-coder-plus".into()),
        };
        let config = descriptor_config(AgentSoftware::Qwen, base(), Some(&qwen));
        assert_eq!(
            config.api_server.as_deref(),
            Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1")
        );
        assert_eq!(config.model.as_deref(), Some("qwen3-coder-plus"));
        // No descriptor, or a login's: unchanged.
        let untouched = descriptor_config(
            AgentSoftware::Copilot,
            base(),
            Some(&PlaceholderDescriptor::Copilot {}),
        );
        assert!(untouched.api_server.is_none() && untouched.model.is_none());
        for descriptor in [&goose, &qwen, &PlaceholderDescriptor::Copilot {}] {
            assert!(!writes_login_placeholder(descriptor));
        }
        assert!(writes_login_placeholder(
            &PlaceholderDescriptor::gemini_google()
        ));
        // Q99: Claude Code's static subscription token replaces the
        // credential variables as a login does (in its environment).
        assert!(writes_login_placeholder(
            &PlaceholderDescriptor::ClaudeOauthToken {}
        ));

        // Decision Q57: a Goose session on a held ChatGPT or SuperGrok login
        // runs Goose's `chatgpt_codex` or `xai_oauth` provider; the same
        // descriptor leaves another agent's configuration alone.
        let chatgpt = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None,
        };
        let config = descriptor_config(AgentSoftware::Goose, base(), Some(&chatgpt));
        assert!(
            config
                .env_vars
                .iter()
                .any(|(name, value)| name == "GOOSE_PROVIDER" && value == "chatgpt_codex")
        );
        assert_eq!(
            config.model,
            Some(ah_domain_types::model_defaults::provider_model("openai"))
        );
        let grok = PlaceholderDescriptor::GrokOidc {
            issuer: "https://auth.x.ai".into(),
            client_id: "client".into(),
        };
        assert!(
            descriptor_config(AgentSoftware::Goose, base(), Some(&grok))
                .env_vars
                .iter()
                .any(|(name, value)| name == "GOOSE_PROVIDER" && value == "xai_oauth")
        );
        let codex = descriptor_config(AgentSoftware::Codex, base(), Some(&chatgpt));
        assert!(codex.env_vars.is_empty() && codex.model.is_none());
        assert!(writes_login_placeholder(&chatgpt));
    }

    /// Decision Q45: cursor-agent's session configuration directory forces
    /// the HTTP/1.1 agent transport over the agent's own configuration,
    /// keeps its other settings, links its other entries (never its file
    /// credential store), leaves the original untouched, and starts afresh
    /// on a relaunch.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn cursor_session_config_dir_forces_http1_and_keeps_the_agent_configuration() {
        let temp = tempfile::tempdir().expect("tempdir");
        let source = temp.path().join("home/.config/cursor");
        std::fs::create_dir_all(&source).expect("source");
        let original = serde_json::json!({
            "version": 1,
            "editor": { "vimMode": true },
            "permissions": { "allow": ["Shell(ls)"], "deny": [] },
            "approvalMode": "allowlist",
            "network": { "useHttp1ForAgent": false },
        });
        std::fs::write(source.join("cli-config.json"), original.to_string()).expect("config");
        std::fs::write(source.join("mcp-approvals.json"), "{}").expect("approvals");
        std::fs::write(source.join("auth.json"), r#"{"accessToken":"fake"}"#).expect("auth");
        let out = temp.path().join("relay-out");
        let mut prepared = std::process::Command::new("cursor-agent");
        prepared.env("XDG_CONFIG_HOME", temp.path().join("home/.config"));
        prepared.env_remove("CURSOR_CONFIG_DIR");

        for _ in 0..2 {
            let dir = cursor_session_config_dir(&prepared, &out).expect("session dir");
            assert_eq!(dir, out.join("cursor-config"));
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&dir).expect("dir").permissions().mode() & 0o777,
                0o700
            );
            let config: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(dir.join("cli-config.json")).expect("copy"),
            )
            .expect("json");
            assert_eq!(config["network"]["useHttp1ForAgent"], true);
            assert_eq!(config["editor"]["vimMode"], true);
            assert_eq!(config["permissions"]["allow"][0], "Shell(ls)");
            assert_eq!(config["approvalMode"], "allowlist");
            assert_eq!(
                std::fs::read_link(dir.join("mcp-approvals.json")).expect("link"),
                source.join("mcp-approvals.json")
            );
            assert!(dir.join("auth.json").symlink_metadata().is_err());
        }
        let untouched: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(source.join("cli-config.json")).expect("original"),
        )
        .expect("json");
        assert_eq!(untouched, original);

        // No configuration at all: the fields cursor-agent requires.
        let empty = temp.path().join("empty-relay-out");
        let mut bare = std::process::Command::new("cursor-agent");
        bare.env("CURSOR_CONFIG_DIR", temp.path().join("missing"));
        let dir = cursor_session_config_dir(&bare, &empty).expect("session dir");
        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("cli-config.json")).expect("config"),
        )
        .expect("json");
        assert_eq!(
            config,
            serde_json::json!({
                "version": 1,
                "editor": { "vimMode": false },
                "permissions": { "allow": [], "deny": [] },
                "network": { "useHttp1ForAgent": true },
            })
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn linux_sandbox_route_admits_only_the_proxy() {
        use ah_config_types::llm_proxy::LlmProxyUrl;
        let gateway_route = LinuxSandboxRoute {
            egress_hosts: vec!["10.0.2.2".to_string()],
            host_loopback_ports: vec![18443],
            dial: Some("10.0.2.2:18443".parse().expect("addr")),
            egress_port_restrictions: Vec::new(),
        };
        // An address is reached at that address, for the proxy's port only;
        // nothing is resolved.
        let literal = LlmProxyUrl::parse("https://192.0.2.10:18443").expect("url");
        assert_eq!(
            linux_sandbox_route_for(&literal, &[]).expect("route"),
            LinuxSandboxRoute {
                egress_hosts: vec!["192.0.2.10".to_string()],
                host_loopback_ports: Vec::new(),
                dial: None,
                egress_port_restrictions: vec!["192.0.2.10:18443".parse().expect("addr")],
            }
        );
        for local in [
            "https://localhost:18443",
            "https://127.0.0.1:18443",
            "https://[::1]:18443",
        ] {
            let url = LlmProxyUrl::parse(local).expect("url");
            assert_eq!(
                linux_sandbox_route_for(&url, &[]).expect("route"),
                gateway_route,
                "{local}"
            );
        }
        // The slirp uplink carries IPv4 only: an IPv6 proxy has no route, and
        // the launch says so instead of the relay answering `502`.
        let v6 = LlmProxyUrl::parse("https://[2001:db8::10]:18443").expect("url");
        let error = linux_sandbox_route_for(&v6, &[]).expect_err("IPv6 has no route");
        assert!(error.to_string().contains("IPv4 only"), "{error:#}");
    }

    /// Decision Q93: a proxy named by a host name is dialled at the address
    /// this host resolved the name to, and the allowlist admits that address
    /// for the proxy's port only (with the name, which keeps the sandbox on
    /// its filtering resolver); before Q93 the route named only the host,
    /// which the sandboxed relay had to resolve itself and could not reach
    /// (FC8).
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn linux_sandbox_route_dials_the_address_this_host_resolved() {
        use ah_config_types::llm_proxy::LlmProxyUrl;
        use std::net::IpAddr;
        let url = LlmProxyUrl::parse("https://proxy-host.test:18443").expect("url");
        let v4: IpAddr = "192.0.2.10".parse().expect("ip");
        let other_v4: IpAddr = "198.51.100.7".parse().expect("ip");
        let v6: IpAddr = "2001:db8::10".parse().expect("ip");
        let expected = LinuxSandboxRoute {
            egress_hosts: vec!["192.0.2.10".to_string(), "proxy-host.test".to_string()],
            host_loopback_ports: Vec::new(),
            dial: Some("192.0.2.10:18443".parse().expect("addr")),
            egress_port_restrictions: vec!["192.0.2.10:18443".parse().expect("addr")],
        };
        assert_eq!(
            linux_sandbox_route_for(&url, &[v4]).expect("route"),
            expected
        );
        // One address only, the first IPv4 one the resolver listed, wherever
        // it listed it: the allowlist never widens to every address of the
        // name.
        assert_eq!(
            linux_sandbox_route_for(&url, &[v6, v4, other_v4]).expect("route"),
            expected
        );
        // IPv6 addresses only: no route through the IPv4-only uplink.
        let error = linux_sandbox_route_for(&url, &[v6]).expect_err("IPv6 only");
        assert!(
            error.to_string().contains("proxy-host.test")
                && error.to_string().contains("IPv4 only"),
            "{error:#}"
        );
        // A name this host resolves to its own loopback is the gateway route.
        let gateway_route = LinuxSandboxRoute {
            egress_hosts: vec!["10.0.2.2".to_string()],
            host_loopback_ports: vec![18443],
            dial: Some("10.0.2.2:18443".parse().expect("addr")),
            egress_port_restrictions: Vec::new(),
        };
        for loopback in [
            vec!["127.0.0.1".parse().expect("ip")],
            vec![v6, "127.0.0.1".parse().expect("ip")],
            vec!["::1".parse().expect("ip")],
        ] {
            assert_eq!(
                linux_sandbox_route_for(&url, &loopback).expect("route"),
                gateway_route,
                "{loopback:?}"
            );
        }
        // An unresolved name has no route: never the bare name, which the
        // sandboxed relay could not reach.
        let error = linux_sandbox_route_for(&url, &[]).expect_err("unresolved");
        assert!(error.to_string().contains("proxy-host.test"), "{error:#}");
    }

    /// Decision Q93, macOS: a sandboxed remote launch without
    /// `--allow-network` is refused naming both ways out; with either, it is
    /// not.
    #[test]
    #[serial_test::parallel(env)]
    fn macos_seatbelt_refuses_only_a_sandboxed_launch_without_network() {
        let refusal = macos_seatbelt_refusal(true, false).expect("refused");
        assert!(
            refusal.contains("--allow-network") && refusal.contains("--no-sandbox"),
            "{refusal}"
        );
        assert_eq!(macos_seatbelt_refusal(true, true), None);
        assert_eq!(macos_seatbelt_refusal(false, false), None);
    }

    /// Decision Q97: the default Windows sandbox's `loopback_only` policy
    /// leaves the relay no route to the proxy, so a sandboxed launch
    /// without `--allow-network` is refused naming both ways out; with
    /// `--allow-network` or without the sandbox it is not.
    #[test]
    #[serial_test::parallel(env)]
    fn windows_job_object_refuses_only_a_sandboxed_launch_without_network() {
        let refusal = windows_job_object_refusal(true, false).expect("refused");
        assert!(
            refusal.contains("Windows sandbox")
                && refusal.contains("--allow-network")
                && refusal.contains("--no-sandbox"),
            "{refusal}"
        );
        assert_eq!(windows_job_object_refusal(true, true), None);
        assert_eq!(windows_job_object_refusal(false, false), None);
    }

    /// Decision Q97: on Windows only the agents that trust nothing but the
    /// system's certificate store (agy) are refused, naming the agent and
    /// `direct-agents`; every agent that takes the CA per process is served,
    /// and nothing is refused on another platform.
    #[test]
    #[serial_test::parallel(env)]
    fn windows_refuses_only_the_agents_that_trust_only_the_system_store() {
        let refusal = windows_agent_refusal(AgentSoftware::AntiGravity, true).expect("refused");
        assert!(
            refusal.contains("`agy`")
                && refusal.contains("Windows certificate store")
                && refusal.contains("llm-proxy.direct-agents"),
            "{refusal}"
        );
        for agent in AgentSoftware::all() {
            assert_eq!(
                windows_agent_refusal(*agent, false),
                None,
                "{agent:?} is never refused off Windows here"
            );
            assert_eq!(
                windows_agent_refusal(*agent, true).is_some(),
                verifies_only_against_system_trust(*agent),
                "{agent:?}"
            );
        }
        for served in [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Grok,
            AgentSoftware::Opencode,
            AgentSoftware::Goose,
        ] {
            assert_eq!(windows_agent_refusal(served, true), None, "{served:?}");
        }
    }

    /// Decision Q97: where the relay runs, per platform and sandbox, and
    /// that no credential shim runs on Windows with or without a sandbox
    /// (Credential-Switching-Shim.md Q2 is open for Windows).
    #[test]
    #[serial_test::parallel(env)]
    fn relay_placement_runs_no_shim_on_windows() {
        assert_eq!(
            RelayPlacement::for_launch(false, false, false),
            RelayPlacement::Host
        );
        assert_eq!(
            RelayPlacement::for_launch(true, true, false),
            RelayPlacement::LinuxNamespaceSandbox
        );
        assert_eq!(
            RelayPlacement::for_launch(true, false, false),
            RelayPlacement::OtherSandbox
        );
        assert_eq!(
            RelayPlacement::for_launch(false, false, true),
            RelayPlacement::WindowsHost
        );
        assert_eq!(
            RelayPlacement::for_launch(true, false, true),
            RelayPlacement::OtherSandbox
        );
        assert_eq!(RelayPlacement::Host.shim_refusal(), None);
        assert_eq!(RelayPlacement::LinuxNamespaceSandbox.shim_refusal(), None);
        assert_eq!(
            RelayPlacement::OtherSandbox.shim_refusal(),
            Some("sandbox_placement_unsupported")
        );
        assert_eq!(
            RelayPlacement::WindowsHost.shim_refusal(),
            Some("windows_placement_unsupported")
        );
    }

    /// RLP-AREQ6 and decision Q34: the capture-session request carries the
    /// session's restricting policy and its affinity hint (a session under a
    /// policy is no longer refused); blank names and a policy that restricts
    /// nothing are not sent, and none of it is an account the device holds.
    #[test]
    #[serial_test::parallel(env)]
    fn capture_session_requests_carry_the_policy_and_the_affinity_hint() {
        use ah_credentials::remote_policy::{PortableRepoConstraint, PortableRepoLlmPolicy};
        let governed = PortableRepoLlmPolicy {
            repositories: vec![PortableRepoConstraint {
                id: "company-repo".into(),
                allowed_providers: Some(vec!["anthropic".into()]),
                account_sets: vec![vec!["work".into()]],
            }],
            preferred_accounts: vec!["work".into()],
        };
        let params = session_params(
            AgentSoftware::Claude,
            "01J-session",
            None,
            Some("work"),
            Some(&governed),
        );
        let json = serde_json::to_value(&params).expect("json");
        assert_eq!(json["associated_account"], "work");
        assert_eq!(json["llm_policy"]["repositories"][0]["id"], "company-repo");
        assert!(json.get("account").is_none(), "{json}");

        let open = PortableRepoLlmPolicy {
            repositories: vec![PortableRepoConstraint {
                id: "oss".into(),
                ..PortableRepoConstraint::default()
            }],
            preferred_accounts: Vec::new(),
        };
        let params = session_params(AgentSoftware::Claude, "s", Some(" "), Some(""), Some(&open));
        let json = serde_json::to_value(&params).expect("json");
        assert_eq!(
            json,
            serde_json::json!({"ah_session_id": "s", "agent": "claude"}),
            "nothing restricting or named is sent"
        );
    }

    /// Decision Q119: a launch whose passthrough arguments continue an agent
    /// conversation names it; any other launch, and an agent the proxy has
    /// no conversation header for, sends no field (the request an older
    /// proxy accepts). Only the proxy's invalid-request refusal is taken for
    /// an older proxy.
    /// ABG-M1: a fork child's opening names its parent's AH session id as
    /// `forked_from` (never sent without one, so a request without it is the
    /// one an older proxy accepts), and a proxy that refuses the field as
    /// invalid is asked once more without it, as for a continuation.
    #[test]
    fn a_fork_child_names_its_parent() {
        use crate::llm_proxy_client::RemoteProxyClientError;
        let params = |parent: Option<&str>| CaptureSessionParams {
            forked_from: parent.map(str::to_string),
            ..session_params(AgentSoftware::Claude, "child", None, Some("alpha"), None)
        };
        let body = serde_json::to_value(params(Some("parent-1"))).expect("json");
        assert_eq!(body["forked_from"], "parent-1");
        assert_eq!(
            body["associated_account"], "alpha",
            "the inherited hint still goes"
        );
        let plain = serde_json::to_value(params(None)).expect("json");
        assert!(plain.get("forked_from").is_none(), "{plain}");

        let invalid = RemoteProxyClientError::ProxyRefused {
            status: 400,
            code: INVALID_CAPTURE_SESSION_REQUEST_CODE.to_string(),
            message: None,
        };
        assert!(retries_without_continuation(
            &params(Some("parent-1")),
            &invalid
        ));
        assert!(
            !retries_without_continuation(&params(None), &invalid),
            "nothing to drop: the refusal stands"
        );
        let other = RemoteProxyClientError::ProxyRefused {
            status: 502,
            code: "remote_proxy_no_account".to_string(),
            message: None,
        };
        assert!(!retries_without_continuation(
            &params(Some("parent-1")),
            &other
        ));
    }

    /// ABG-M1: against a proxy that refuses `forked_from` as unknown (one
    /// older than it), the device asks exactly once more, without the hints,
    /// and the second answer is final even when it is another refusal.
    /// Control: a first answer that is not that refusal is used as it is,
    /// with no second request.
    #[tokio::test]
    async fn an_older_proxys_refusal_is_retried_exactly_once_without_the_hints() {
        use crate::llm_proxy_client::RemoteProxyClientError;
        let refusal = || RemoteProxyClientError::ProxyRefused {
            status: 400,
            code: INVALID_CAPTURE_SESSION_REQUEST_CODE.to_string(),
            message: None,
        };
        let sent = std::sync::Mutex::new(Vec::<CaptureSessionParams>::new());
        let mut params = CaptureSessionParams {
            forked_from: Some("parent-1".to_string()),
            ..session_params(AgentSoftware::Claude, "child", None, Some("alpha"), None)
        };
        let answer = retry_once_without_hints(&mut params, Err(refusal()), |params| {
            sent.lock().expect("sent").push(params);
            async move { Err(refusal()) }
        })
        .await;
        let sent = sent.into_inner().expect("sent");
        assert_eq!(
            sent.len(),
            1,
            "exactly one request after the first: {sent:?}"
        );
        assert!(sent[0].forked_from.is_none(), "the retry drops forked_from");
        assert_eq!(
            sent[0].associated_account.as_deref(),
            Some("alpha"),
            "the hint stays"
        );
        assert!(params.forked_from.is_none());
        assert!(
            matches!(
                answer,
                Err(RemoteProxyClientError::ProxyRefused { status: 400, .. })
            ),
            "the second refusal is final"
        );

        // Control: any other first answer is used as it is.
        let mut asked = 0;
        let mut params = CaptureSessionParams {
            forked_from: Some("parent-1".to_string()),
            ..session_params(AgentSoftware::Claude, "child", None, None, None)
        };
        let other = RemoteProxyClientError::ProxyRefused {
            status: 502,
            code: "remote_proxy_no_account".to_string(),
            message: None,
        };
        let answer = retry_once_without_hints(&mut params, Err(other), |_| {
            asked += 1;
            async move { Err(refusal()) }
        })
        .await;
        assert_eq!(asked, 0, "no second request for another refusal");
        assert!(matches!(
            answer,
            Err(RemoteProxyClientError::ProxyRefused { status: 502, .. })
        ));
        assert_eq!(
            params.forked_from.as_deref(),
            Some("parent-1"),
            "nothing dropped"
        );
    }

    #[test]
    fn a_continuation_names_its_native_conversation() {
        use crate::llm_proxy_client::RemoteProxyClientError;
        const ID: &str = "4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11";
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
        assert_eq!(
            continued_native_session(
                AgentSoftware::Claude,
                &args(&["--resume", ID, "--fork-session"])
            )
            .as_deref(),
            Some(ID)
        );
        assert_eq!(
            continued_native_session(AgentSoftware::Codex, &args(&["exec", "fork", ID, "q"]))
                .as_deref(),
            Some(ID)
        );
        assert_eq!(
            continued_native_session(
                AgentSoftware::Claude,
                &args(&["-p", "q", "--session-id", ID])
            ),
            None
        );
        assert_eq!(
            continued_native_session(AgentSoftware::Opencode, &args(&["--resume", ID])),
            None
        );

        let body = |conversation: Option<&str>| {
            let params = CaptureSessionParams {
                continues_native_session: conversation.map(str::to_string),
                ..session_params(AgentSoftware::Claude, "s", None, None, None)
            };
            serde_json::to_value(&params).expect("json")
        };
        assert_eq!(body(Some(ID))["continues_native_session"], ID);
        assert!(body(None).get("continues_native_session").is_none());

        let refused = |status: u16, code: &str| RemoteProxyClientError::ProxyRefused {
            status,
            code: code.to_string(),
            message: None,
        };
        assert!(refused_as_invalid_request(&refused(
            400,
            "remote_proxy_invalid_capture_session_request"
        )));
        assert!(!refused_as_invalid_request(&refused(400, "Bad Request")));
        assert!(!refused_as_invalid_request(&refused(
            502,
            "remote_proxy_no_account"
        )));
    }

    /// ACS-AREQ1 phase 2: which remote-mode launches run a credential shim
    /// beside the agent, and why the others substitute.
    mod credential_shim {
        use super::*;
        use ah_credentials::switch_shim::ConfigRoot;
        use ah_credentials::switch_strategy::LoginDelivery;

        fn chatgpt() -> PlaceholderDescriptor {
            PlaceholderDescriptor::CodexChatgpt {
                account_id: Some("acct-test".to_string()),
                plan_type: None,
            }
        }

        fn login(
            descriptor: &PlaceholderDescriptor,
            delivery: LoginDelivery,
            layout: ConfigRoot,
        ) -> ShimLogin<'_> {
            ShimLogin {
                descriptor,
                delivery,
                root: Some((PathBuf::from("/session/root"), layout)),
            }
        }

        /// Goose on a held ChatGPT login is M1: unsandboxed and in the
        /// Linux namespace sandbox (where the relay, and the shim in it,
        /// share the agent's view of its files) the shim runs, rooted at
        /// the session's `GOOSE_PATH_ROOT`.
        #[test]
        #[serial_test::parallel(env)]
        fn goose_on_a_chatgpt_login_runs_a_shim_where_its_relay_runs() {
            let descriptor = chatgpt();
            for placement in [RelayPlacement::Host, RelayPlacement::LinuxNamespaceSandbox] {
                let launch = plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.50.1"),
                    placement,
                    Some(login(
                        &descriptor,
                        LoginDelivery::NativeFile,
                        ConfigRoot::GoosePathRoot,
                    )),
                )
                .expect("a shim runs");
                assert_eq!(launch.agent, AgentSoftware::Goose);
                assert_eq!(launch.version, "1.50.1");
                assert_eq!(launch.root, PathBuf::from("/session/root"));
                assert_eq!(launch.layout, ConfigRoot::GoosePathRoot);
            }
        }

        /// Decision Q97: a Windows host without a sandbox runs no shim
        /// either (Q2 of the shim spec is open for Windows as a whole); the
        /// agent whose shim would run on Linux is substituted.
        #[test]
        #[serial_test::parallel(env)]
        fn a_windows_host_falls_back_to_substitution() {
            let descriptor = chatgpt();
            let goose = login(
                &descriptor,
                LoginDelivery::NativeFile,
                ConfigRoot::GoosePathRoot,
            );
            assert!(!may_run_credential_shim(
                AgentSoftware::Goose,
                RelayPlacement::WindowsHost,
                Some(&goose),
            ));
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.50.1"),
                    RelayPlacement::WindowsHost,
                    Some(goose),
                )
                .unwrap_err(),
                "windows_placement_unsupported"
            );
        }

        /// Q2 of the shim spec: a sandbox whose shim placement is not
        /// settled (macOS Seatbelt, a Windows job object) runs no shim, and
        /// the session is substituted, before the agent is even asked its
        /// version.
        #[test]
        #[serial_test::parallel(env)]
        fn another_sandbox_falls_back_to_substitution() {
            let descriptor = chatgpt();
            let goose = login(
                &descriptor,
                LoginDelivery::NativeFile,
                ConfigRoot::GoosePathRoot,
            );
            assert!(!may_run_credential_shim(
                AgentSoftware::Goose,
                RelayPlacement::OtherSandbox,
                Some(&goose),
            ));
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.50.1"),
                    RelayPlacement::OtherSandbox,
                    Some(goose),
                )
                .unwrap_err(),
                "sandbox_placement_unsupported"
            );
        }

        /// Q4, measured 2026-10-27: a remote-mode OpenCode launch hands the
        /// login in `OPENCODE_AUTH_CONTENT`, which OpenCode 1.19.0 prefers
        /// to a rewritten `auth.json`, so it runs no shim (M6) and no `503`
        /// is spent on a switch it would not see.
        #[test]
        #[serial_test::parallel(env)]
        fn opencode_with_its_login_in_the_environment_is_substituted() {
            let descriptor = chatgpt();
            let delivered = shim_login(
                AgentSoftware::Opencode,
                Some(&descriptor),
                None,
                Some(Path::new("/session/home")),
            )
            .expect("a login");
            assert_eq!(delivered.delivery, LoginDelivery::Environment);
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Opencode,
                    Some("1.19.0"),
                    RelayPlacement::Host,
                    Some(delivered),
                )
                .unwrap_err(),
                "login_in_environment"
            );
        }

        #[test]
        #[serial_test::parallel(env)]
        fn agents_and_versions_without_a_native_login_plan_are_substituted() {
            let descriptor = chatgpt();
            let file = || login(&descriptor, LoginDelivery::NativeFile, ConfigRoot::Home);
            // Measured M6.
            for (agent, version) in [
                (AgentSoftware::Codex, "0.162.1"),
                (AgentSoftware::Gemini, "0.64.0"),
            ] {
                assert_eq!(
                    plan_credential_shim(agent, Some(version), RelayPlacement::Host, Some(file()))
                        .unwrap_err(),
                    "strategy_substitution",
                    "{agent:?}"
                );
            }
            // An unmeasured or unknown Goose version.
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.99.0"),
                    RelayPlacement::Host,
                    Some(file()),
                )
                .unwrap_err(),
                "unmeasured_version"
            );
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    None,
                    RelayPlacement::Host,
                    Some(file())
                )
                .unwrap_err(),
                "unknown_version"
            );
            // A version the proxy's attach request would refuse for good
            // (whitespace inside, or too long) runs no shim either.
            let long = "1".repeat(129);
            for version in ["1.50.1 (build 7)", "1.50.1\tx", long.as_str()] {
                assert_eq!(
                    plan_credential_shim(
                        AgentSoftware::Goose,
                        Some(version),
                        RelayPlacement::Host,
                        Some(file()),
                    )
                    .unwrap_err(),
                    "unknown_version",
                    "{version:?}"
                );
            }
            // No placeholder login (an API key account): nothing to write.
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.50.1"),
                    RelayPlacement::Host,
                    None,
                )
                .unwrap_err(),
                "no_placeholder_login"
            );
            // Goose on a held SuperGrok login: no measured native-file switch.
            let grok = PlaceholderDescriptor::GrokOidc {
                issuer: "https://auth.x.ai".to_string(),
                client_id: "client".to_string(),
            };
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.50.1"),
                    RelayPlacement::Host,
                    Some(login(
                        &grok,
                        LoginDelivery::NativeFile,
                        ConfigRoot::GoosePathRoot
                    )),
                )
                .unwrap_err(),
                "no_native_login_writer"
            );
            // Claude Code with another agent's placeholder: no writer.
            assert_eq!(
                plan_credential_shim_on(
                    AgentSoftware::Claude,
                    Some("2.1.300"),
                    RelayPlacement::Host,
                    Some(login(
                        &grok,
                        LoginDelivery::NativeFile,
                        ConfigRoot::ClaudeSecureStorage
                    )),
                    true,
                )
                .unwrap_err(),
                "no_native_login_writer"
            );
        }

        fn claude() -> PlaceholderDescriptor {
            PlaceholderDescriptor::ClaudeAiOauth {
                scopes: Vec::new(),
                subscription_type: None,
                rate_limit_tier: None,
            }
        }

        fn grok() -> PlaceholderDescriptor {
            PlaceholderDescriptor::GrokOidc {
                issuer: "https://auth.x.ai".to_string(),
                client_id: "client".to_string(),
            }
        }

        /// Decision Q1 (M1′): Claude Code and grok on a held login run a
        /// shim on a Linux host, unsandboxed or in the Linux namespace
        /// sandbox, rooted at the directory the launch wrote their
        /// placeholder into (Claude Code's secure-storage directory, grok's
        /// `GROK_HOME`), for their measured versions.
        #[test]
        #[serial_test::parallel(env)]
        fn claude_code_and_grok_run_a_shim_for_m1_prime_on_linux() {
            for (agent, descriptor, version, layout) in [
                (
                    AgentSoftware::Claude,
                    claude(),
                    "2.1.300",
                    ConfigRoot::ClaudeSecureStorage,
                ),
                (
                    AgentSoftware::Claude,
                    claude(),
                    "2.1.140",
                    ConfigRoot::ClaudeSecureStorage,
                ),
                (AgentSoftware::Grok, grok(), "1.0.52", ConfigRoot::GrokHome),
                (AgentSoftware::Grok, grok(), "0.2.82", ConfigRoot::GrokHome),
            ] {
                let home = held_placeholder::PlaceholderHome {
                    dir: PathBuf::from("/session/held-login"),
                    vars: Vec::new(),
                };
                let delivered =
                    shim_login(agent, Some(&descriptor), Some(&home), None).expect("a login");
                assert_eq!(delivered.delivery, LoginDelivery::NativeFile);
                assert_eq!(
                    delivered.root,
                    Some((PathBuf::from("/session/held-login"), layout))
                );
                for placement in [RelayPlacement::Host, RelayPlacement::LinuxNamespaceSandbox] {
                    let delivered =
                        shim_login(agent, Some(&descriptor), Some(&home), None).expect("a login");
                    let launch = plan_credential_shim_on(
                        agent,
                        Some(version),
                        placement,
                        Some(delivered),
                        true,
                    )
                    .unwrap_or_else(|reason| panic!("{agent:?} {version}: {reason}"));
                    assert_eq!(launch.agent, agent);
                    assert_eq!(launch.version, version);
                    assert_eq!(launch.layout, layout);
                    assert_eq!(launch.root, PathBuf::from("/session/held-login"));
                }
                // Without the session directory there is no root.
                let rootless = shim_login(agent, Some(&descriptor), None, None).expect("a login");
                assert_eq!(
                    plan_credential_shim_on(
                        agent,
                        Some(version),
                        RelayPlacement::Host,
                        Some(rootless),
                        true
                    )
                    .unwrap_err(),
                    "no_configuration_root"
                );
            }
        }

        /// M1′ stays off on macOS and Windows (Claude Code reads its
        /// Keychain item first on macOS; Q2 of the shim spec is open), in a
        /// sandbox whose shim placement is not settled, and for versions
        /// outside the measured ranges: those sessions are substituted.
        #[test]
        #[serial_test::parallel(env)]
        fn m1_prime_is_substituted_off_linux_and_outside_the_measured_versions() {
            for (agent, descriptor, version, layout) in [
                (
                    AgentSoftware::Claude,
                    claude(),
                    "2.1.300",
                    ConfigRoot::ClaudeSecureStorage,
                ),
                (AgentSoftware::Grok, grok(), "1.0.52", ConfigRoot::GrokHome),
            ] {
                let file = || login(&descriptor, LoginDelivery::NativeFile, layout);
                assert_eq!(
                    plan_credential_shim_on(
                        agent,
                        Some(version),
                        RelayPlacement::Host,
                        Some(file()),
                        false
                    )
                    .unwrap_err(),
                    "credential_error_platform_unsupported",
                    "{agent:?} off Linux"
                );
                assert_eq!(
                    plan_credential_shim_on(
                        agent,
                        Some(version),
                        RelayPlacement::WindowsHost,
                        Some(file()),
                        false
                    )
                    .unwrap_err(),
                    "windows_placement_unsupported"
                );
                assert_eq!(
                    plan_credential_shim_on(
                        agent,
                        Some(version),
                        RelayPlacement::OtherSandbox,
                        Some(file()),
                        true
                    )
                    .unwrap_err(),
                    "sandbox_placement_unsupported"
                );
            }
            for (agent, descriptor, version, layout) in [
                (
                    AgentSoftware::Claude,
                    claude(),
                    "2.1.317",
                    ConfigRoot::ClaudeSecureStorage,
                ),
                (AgentSoftware::Grok, grok(), "1.0.70", ConfigRoot::GrokHome),
            ] {
                assert_eq!(
                    plan_credential_shim_on(
                        agent,
                        Some(version),
                        RelayPlacement::Host,
                        Some(login(&descriptor, LoginDelivery::NativeFile, layout)),
                        true
                    )
                    .unwrap_err(),
                    "unmeasured_version",
                    "{agent:?} {version}"
                );
            }
            // This host's own answer.
            assert_eq!(M1_PRIME_ON_THIS_HOST, cfg!(target_os = "linux"));
        }

        /// Goose's login lives in the session `GOOSE_PATH_ROOT` the launch
        /// wrote; without one there is no root to write.
        #[test]
        #[serial_test::parallel(env)]
        fn goose_is_rooted_at_its_session_path_root() {
            let descriptor = chatgpt();
            let home = held_placeholder::PlaceholderHome {
                dir: PathBuf::from("/session/goose-root"),
                vars: Vec::new(),
            };
            let goose = shim_login(AgentSoftware::Goose, Some(&descriptor), Some(&home), None)
                .expect("a login");
            assert_eq!(goose.delivery, LoginDelivery::NativeFile);
            assert_eq!(
                goose.root,
                Some((
                    PathBuf::from("/session/goose-root"),
                    ConfigRoot::GoosePathRoot
                ))
            );
            let rootless =
                shim_login(AgentSoftware::Goose, Some(&descriptor), None, None).expect("a login");
            assert_eq!(
                plan_credential_shim(
                    AgentSoftware::Goose,
                    Some("1.50.1"),
                    RelayPlacement::Host,
                    Some(rootless),
                )
                .unwrap_err(),
                "no_configuration_root"
            );
            assert!(shim_login(AgentSoftware::Goose, None, Some(&home), None).is_none());
        }
    }

    /// The Manager feed spec rides the capture-session request, and the Q119
    /// retry without the conversation is never taken for a launch that carries
    /// it: a fork on another account than its baseline's would lose the cache
    /// the feed stage exists to keep, and a proxy that refuses the spec fails
    /// the launch.
    #[test]
    fn a_manager_feed_is_sent_and_never_retried_away() {
        let spec = ah_domain_types::manager_feed::ManagerFeedSpec::from_json(
            r#"{"role":"fork","baseline_conversation":"4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11","state_dir":"/var/lib/ah/feed/c"}"#,
        )
        .expect("spec");
        let params = CaptureSessionParams {
            manager_feed: Some(spec.clone()),
            continues_native_session: Some("4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11".into()),
            ..session_params(AgentSoftware::Claude, "s", None, None, None)
        };
        let body = serde_json::to_value(&params).expect("json");
        assert_eq!(body["manager_feed"]["role"], "fork");
        assert!(
            serde_json::to_value(session_params(AgentSoftware::Claude, "s", None, None, None))
                .expect("json")
                .get("manager_feed")
                .is_none()
        );
        let refused = crate::llm_proxy_client::RemoteProxyClientError::ProxyRefused {
            status: 400,
            code: INVALID_CAPTURE_SESSION_REQUEST_CODE.to_string(),
            message: None,
        };
        assert!(!retries_without_continuation(&params, &refused));
        let normalized = CaptureSessionParams {
            manager_feed: None,
            prefix_normalization: Some(
                ah_domain_types::prefix_normalization::PrefixNormalizationSpec::agy_in_process_fork(
                ),
            ),
            ..params.clone()
        };
        assert!(!retries_without_continuation(&normalized, &refused));
        let plain = CaptureSessionParams {
            manager_feed: None,
            ..params
        };
        assert!(retries_without_continuation(&plain, &refused));
    }

    /// A launch that joins a capture session its recorder opened must find the
    /// Manager's feed spec in that session's request: a session opened
    /// without it would run the baseline with no stage.
    #[test]
    fn a_joined_capture_session_must_carry_the_manager_feed() {
        let spec = ah_domain_types::manager_feed::ManagerFeedSpec::from_json(
            r#"{"role":"baseline","baseline_conversation":"4f1c2d8e-0b7a-4c55-9a39-1f0e6d2b7c11","state_dir":"/var/lib/ah/feed/c"}"#,
        )
        .expect("spec");
        let other = ah_domain_types::manager_feed::ManagerFeedSpec {
            role: ah_domain_types::manager_feed::ManagerFeedRole::Fork,
            ..spec.clone()
        };
        let joined = |request: Option<serde_json::Value>| RecordedLlmProxy {
            url: "https://proxy.example".into(),
            capture_session_id: "cs_1".into(),
            placeholder: None,
            capture_request: request,
        };
        let with = |feed: &ah_domain_types::manager_feed::ManagerFeedSpec| {
            Some(serde_json::json!({ "agent": "claude", "manager_feed": feed }))
        };
        assert!(joined_session_carries(
            &joined(with(&spec)),
            "manager_feed",
            &spec
        ));
        assert!(!joined_session_carries(
            &joined(with(&other)),
            "manager_feed",
            &spec
        ));
        assert!(!joined_session_carries(
            &joined(Some(serde_json::json!({ "agent": "claude" }))),
            "manager_feed",
            &spec
        ));
        assert!(!joined_session_carries(
            &joined(None),
            "manager_feed",
            &spec
        ));
    }

    /// The prefix-normalization spec rides the capture-session request
    /// (FM-AREQ37), and a launch that joins a capture session its recorder
    /// opened must find the same spec in that session's request.
    #[test]
    fn a_prefix_normalization_is_sent_and_a_joined_session_must_carry_it() {
        use ah_domain_types::prefix_normalization::{PrefixNormalizationSpec, PrefixRule};
        let spec = PrefixNormalizationSpec::agy_in_process_fork();
        let params = CaptureSessionParams {
            prefix_normalization: Some(spec.clone()),
            ..session_params(AgentSoftware::AntiGravity, "s", None, None, None)
        };
        let body = serde_json::to_value(&params).expect("json");
        assert_eq!(
            body["prefix_normalization"]["rules"],
            serde_json::json!(["agy_conversation_id", "agy_fork_notice"])
        );
        assert!(
            serde_json::to_value(session_params(
                AgentSoftware::AntiGravity,
                "s",
                None,
                None,
                None
            ))
            .expect("json")
            .get("prefix_normalization")
            .is_none()
        );
        let joined = |request: Option<serde_json::Value>| RecordedLlmProxy {
            url: "https://proxy.example".into(),
            capture_session_id: "cs_1".into(),
            placeholder: None,
            capture_request: request,
        };
        let with = |carried: &PrefixNormalizationSpec| {
            Some(serde_json::json!({ "agent": "agy", "prefix_normalization": carried }))
        };
        let fewer = PrefixNormalizationSpec {
            rules: vec![PrefixRule::AgyConversationId],
        };
        assert!(joined_session_carries(
            &joined(with(&spec)),
            "prefix_normalization",
            &spec
        ));
        assert!(!joined_session_carries(
            &joined(with(&fewer)),
            "prefix_normalization",
            &spec
        ));
        assert!(!joined_session_carries(
            &joined(Some(serde_json::json!({ "agent": "agy" }))),
            "prefix_normalization",
            &spec
        ));
    }
}

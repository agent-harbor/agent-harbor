// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The necessary services of a session in the Linux local sandbox: its
//! upstream LLM and the Agent Harbor REST server
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7, "Necessary
//! services"). The sandbox arranges that each is reachable as exactly that
//! service, through the slirp uplink, and nothing else of the host's loopback
//! is opened for them. `ah agent start` applies these to a Linux launch; they
//! are re-exported from [`super::start`].
//!
//! The session's telemetry is not a service of its own: the configured OTLP
//! collector is never reachable from the sandbox. What the processes inside
//! export leaves through the REST server's session listener, authenticated as
//! the session, and the daemon forwards it to the session's collector
//! ([`carry_session_telemetry`]).

/// Whether `url` names the host's loopback interface: a loopback IP literal
/// or `localhost`. Inside the sandbox's network namespace such a URL would
/// name the sandbox's own loopback, not the host's.
#[cfg(target_os = "linux")]
pub(crate) fn url_names_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// `target` rewritten to the slirp host address, with the host port it then
/// reaches, when it is an `http`/`https` URL on the host's loopback;
/// otherwise `None` (it is left as it is).
#[cfg(target_os = "linux")]
fn loopback_target_through_slirp(target: &str) -> Option<(String, u16)> {
    let mut url = url::Url::parse(target.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url_names_loopback(&url) {
        return None;
    }
    let port = url.port_or_known_default()?;
    url.set_host(Some(&sandbox_core::SLIRP_HOST_ADDR.to_string())).ok()?;
    let mut rewritten = url.to_string();
    // `Url` serialises a bare origin with a trailing `/`; the route keeps the
    // spelling it was given, so `http://h:p` stays a base without a path.
    if !target.trim().ends_with('/') && url.path() == "/" && url.query().is_none() {
        rewritten.pop();
    }
    Some((rewritten, port))
}

/// The session's upstream LLM as the capture wrapper reaches it from a Linux
/// local sandbox: a necessary service of the session
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7, "Necessary
/// services").
///
/// The capture wrapper runs inside the sandbox and connects to its route
/// upstreams and custom backends (`--route HOST=URL[,backend=URL]` before the
/// wrapper's `--`) itself. One on the host's loopback (a local LLM proxy, a
/// test's scenario server) would be the sandbox's own empty loopback there,
/// so with a slirp uplink each is rewritten in `args` to the slirp host
/// address, and its port is returned for the launch to name as a host-loopback
/// exception: exactly that port, nothing else of the host's loopback. A route
/// elsewhere is ordinary egress under the sandbox's network policy and is left
/// alone. Without an uplink nothing on the host is reachable, and nothing is
/// rewritten.
#[cfg(target_os = "linux")]
pub fn sandbox_capture_route_access(args: &mut [String], slirp_uplink: bool) -> Vec<u16> {
    let mut ports = Vec::new();
    if !slirp_uplink {
        return ports;
    }
    let Some(wrapper) = args.iter().position(|arg| arg == "raw-tls-mitm-launch") else {
        return ports;
    };
    let options = &mut args[wrapper + 1..];
    let end = options.iter().position(|arg| arg == "--").unwrap_or(options.len());
    let options = &mut options[..end];
    for index in 1..options.len() {
        if options[index - 1] != "--route" {
            continue;
        }
        // Grammar: `llm-api-proxy`'s `parse_mitm_routes`.
        let Some((host, targets)) = options[index].split_once('=') else {
            continue;
        };
        let (upstream, backend) = match targets.split_once(",backend=") {
            Some((upstream, backend)) => (upstream, Some(backend)),
            None => (targets, None),
        };
        let mut through = |target: &str| match loopback_target_through_slirp(target) {
            Some((rewritten, port)) => {
                if !ports.contains(&port) {
                    ports.push(port);
                }
                rewritten
            }
            None => target.to_string(),
        };
        let mut route = format!("{host}={}", through(upstream));
        if let Some(backend) = backend {
            route.push_str(",backend=");
            route.push_str(&through(backend));
        }
        options[index] = route;
    }
    ports
}

/// The `AH_SDK_BASE_URL` a Linux local sandbox gives its session: the REST
/// server, a necessary service of the session, as the session reaches it
/// from inside (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7,
/// "Necessary services").
///
/// The main REST port is never opened to a sandbox: on a single-user daemon
/// its other routes take the tenant-zero path without authentication. The
/// session reaches the server through the daemon's token-only session
/// listener instead, which serves the same application and admits only a
/// session capability token or an SDK token (`session_listener_gate`), so
/// every call is authenticated as the session. `sandbox_session_url` is that
/// listener as the sandbox reaches it (the `AH_DAEMON_SESSION_URL` of
/// [`sandbox_daemon_session_access`], already a per-port exception); the SDK
/// base URL is the listener's `…/api/v1` too.
///
/// `launch_value` is the `AH_SDK_BASE_URL` the launch carries, if any. One on
/// the host's loopback names this host's REST server, which the sandbox can
/// reach only as its session listener, so it is replaced. One elsewhere (a
/// remote server) is not this host's, and is left alone (`None`). With no
/// reachable session listener there is nothing to give.
#[cfg(target_os = "linux")]
pub fn sandbox_sdk_base_url(
    launch_value: Option<&str>,
    sandbox_session_url: Option<&str>,
) -> Option<String> {
    let names_another_server =
        launch_value.map(str::trim).filter(|value| !value.is_empty()).is_some_and(
            |value| !matches!(url::Url::parse(value), Ok(url) if url_names_loopback(&url)),
        );
    if names_another_server {
        return None;
    }
    sandbox_session_url
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

/// The `AH_TELEMETRY_RELAY` a Linux local sandbox gives its session: the
/// session listener's telemetry ingest, the only way telemetry leaves the
/// sandbox (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7, "Necessary
/// services"; `specs/OpenTelemetry-Observability-Export.md` § "Exporter
/// Lifecycle", "Telemetry from inside a sandbox").
///
/// The configured OTLP collector is not a service of the session: it is
/// never opened to the sandbox, on the host's loopback or elsewhere. A
/// process inside that exports (the request-capture wrapper) sends OTLP/HTTP
/// to the daemon's session listener instead, authenticated with the
/// session's capability token (`AH_SESSION_TOKEN`, already in the sandbox),
/// and the daemon forwards it to the session's own collector
/// (`ah_otel::relay`). `sandbox_session_url` is the listener as the sandbox
/// reaches it (the `AH_DAEMON_SESSION_URL` of `sandbox_daemon_session_access`,
/// present only with the session's token and a slirp uplink); the relay is
/// its `…/api/v1/telemetry/otel/ingest`. With no reachable listener there is
/// no relay, and nothing inside the sandbox can export.
#[cfg(target_os = "linux")]
pub fn sandbox_telemetry_relay(sandbox_session_url: Option<&str>) -> Option<String> {
    let url = sandbox_session_url.map(str::trim).filter(|url| !url.is_empty())?;
    let root = ah_rest_server::data_auth::session_listener_root(url).ok()?;
    let path = ah_rest_server::data_auth::SESSION_TELEMETRY_INGEST_PATH;
    Some(format!("{}{}", root.trim_end_matches('/'), path))
}

/// The variables that carry a session's telemetry into a Linux local
/// sandbox with its relay: the `[telemetry.otel]` table (`AH_TELEMETRY_OTEL`)
/// and the session's trace context (`AH_TRACEPARENT`, `AH_TRACESTATE`). None
/// holds a secret; the vendor credentials stay out
/// (`build_sandbox_process_environment`).
#[cfg(target_os = "linux")]
pub const SANDBOX_TELEMETRY_VARIABLES: [&str; 3] = [
    ah_otel::TELEMETRY_OTEL_ENV,
    ah_otel::trace_context::AH_TRACEPARENT_ENV,
    ah_otel::trace_context::AH_TRACESTATE_ENV,
];

/// Carry the session's telemetry into the sandbox environment `env_vars`:
/// `AH_TELEMETRY_RELAY` ([`sandbox_telemetry_relay`] of `session_url`) and,
/// with it, the [`SANDBOX_TELEMETRY_VARIABLES`] as `lookup` (this process's
/// environment) holds them, so the exporting processes inside (the capture
/// wrapper) install their exporter as they do outside a sandbox and export
/// through the relay. Every one of them is replaced, never taken from the
/// launch's own entries. With no relay none is set: nothing inside the
/// sandbox can reach a collector, and nothing exports there.
#[cfg(target_os = "linux")]
pub fn carry_session_telemetry(
    env_vars: &mut Vec<(String, String)>,
    session_url: Option<&str>,
    lookup: impl Fn(&str) -> Option<String>,
) {
    let relay_env = ah_otel::relay::TELEMETRY_RELAY_ENV;
    env_vars.retain(|(key, _)| {
        key != relay_env && !SANDBOX_TELEMETRY_VARIABLES.contains(&key.as_str())
    });
    let Some(relay) = sandbox_telemetry_relay(session_url) else {
        return;
    };
    env_vars.push((relay_env.to_string(), relay));
    for name in SANDBOX_TELEMETRY_VARIABLES {
        if let Some(value) = lookup(name).filter(|value| !value.trim().is_empty()) {
            env_vars.push((name.to_string(), value));
        }
    }
}

// The sandbox's uplink and egress allowlist, which the necessary services
// above extend (moved from `start.rs`, which is at the large-file limit).

/// EG3: assemble the sandbox's deny-by-default base egress allowlist.
///
/// The list is the third-party-Extension-declared MCP hosts (`extras_hosts`) plus —
/// whenever the egress firewall will actually be active — the agent's own LLM
/// endpoint host(s) (`llm_hosts`). When the firewall is inactive the LLM hosts
/// are NOT added, so a plain open-network launch is never silently forced onto
/// the deny-by-default dynamic path (a non-empty host list is one of the two
/// triggers for that path; see `sandbox_core::process` `dynamic` gating).
///
/// `firewall_active` mirrors that gate: true when a resolver control channel is
/// wired (`--allow-dynamic-domains`) or an Extension already declared egress hosts.
#[cfg(target_os = "linux")]
pub(crate) fn assemble_base_egress_allowlist(
    extras_hosts: &[String],
    llm_hosts: &[String],
    firewall_active: bool,
) -> Vec<String> {
    let mut hosts: Vec<String> = extras_hosts.to_vec();
    if firewall_active {
        for llm_host in llm_hosts {
            if !hosts.iter().any(|existing| existing.eq_ignore_ascii_case(llm_host)) {
                hosts.push(llm_host.clone());
            }
        }
    }
    hosts
}

/// Resolve the uplink and deny-by-default allowlists for a Linux agent sandbox.
///
/// A network-isolated coding agent still needs to reach its own model endpoint.
/// Giving the namespace an unrestricted slirp uplink would also let agent tools
/// reach arbitrary hosts, so restricted launches enable the uplink only together
/// with an nftables allowlist. Hostnames use the DNS-informed dynamic allowlist;
/// IP-literal endpoints (notably hermetic test proxies) use the static IP list
/// because an IP-literal connection performs no DNS lookup that could populate
/// the dynamic sets.
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SandboxEgressPlan {
    pub(crate) allow_internet: bool,
    pub(crate) allowlist_hosts: Vec<String>,
    pub(crate) allowlist_ips: Vec<std::net::IpAddr>,
}

#[cfg(target_os = "linux")]
pub(crate) fn sandbox_egress_plan(
    unrestricted_network: bool,
    resolver_control_active: bool,
    extras_hosts: &[String],
    llm_hosts: &[String],
) -> SandboxEgressPlan {
    let firewall_active =
        !unrestricted_network || resolver_control_active || !extras_hosts.is_empty();
    let combined = assemble_base_egress_allowlist(extras_hosts, llm_hosts, firewall_active);

    let mut allowlist_hosts = Vec::new();
    let mut allowlist_ips = Vec::new();
    for host in combined {
        match host.parse::<std::net::IpAddr>() {
            Ok(ip) if !allowlist_ips.contains(&ip) => allowlist_ips.push(ip),
            Ok(_) => {}
            Err(_) => allowlist_hosts.push(host),
        }
    }

    // A resolver control channel itself activates the dynamic firewall even
    // before the first domain grant. Otherwise a restricted launch only gets a
    // slirp uplink when at least one concrete destination can be enforced.
    let enforceable_firewall =
        resolver_control_active || !allowlist_hosts.is_empty() || !allowlist_ips.is_empty();

    SandboxEgressPlan {
        allow_internet: unrestricted_network || enforceable_firewall,
        allowlist_hosts,
        allowlist_ips,
    }
}

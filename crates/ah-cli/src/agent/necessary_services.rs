// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The necessary services of a session in the Linux local sandbox: its
//! upstream LLM and the Agent Harbor REST server
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7, "Necessary
//! services"). The sandbox arranges that each is reachable as exactly that
//! service, through the slirp uplink, and nothing else of the host's loopback
//! is opened for them. `ah agent start` applies these to a Linux launch; they
//! are re-exported from [`super::start`].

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

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The credential shim's link between the device relay and the remote proxy
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Components and
//! § Remote mode, ACS-AREQ1).
//!
//! In remote mode the shim runs inside the device relay
//! (`raw-tls-mitm-launch --remote-proxy`): the process `ah agent start`
//! starts in the agent's place, as the agent's user, in the agent's sandbox,
//! which starts the agent and ends with it. The relay opens one connection
//! of its own to the remote proxy for the shim, on the same TLS trust and
//! with the same device credential as its provider tunnels:
//!
//! ```text
//! POST /.well-known/agent-harbor/credential-shim HTTP/1.1
//! Proxy-Authorization: Basic base64(<capture-session-id>:<device token>)
//! Connection: Upgrade
//! Upgrade: agent-harbor-credential-shim/1
//! Content-Type: application/json
//!
//! {"agent": "goose", "version": "1.50.1", "root": "goose-path-root", "key": "<shim key>"}
//! ```
//!
//! The proxy authenticates it like every request (the token, then the
//! capture session bound to the device and token), checks the agent is the
//! session's and that its strategy writes a native login, and answers
//! `101 Switching Protocols`. From then on the connection carries the shim
//! protocol of [`ah_credentials::switch_shim`]: the proxy sends one order per
//! line, the shim answers each. The proxy attaches the channel to the
//! capture session and detaches it when the connection ends (the agent
//! exited, the relay ended, the session was closed).
//!
//! The per-session key ([`ShimKey`]) comes from `ah agent start` on the
//! credential pipe the relay already drains for the device token, so it is
//! never in an argument or an environment variable, and reaches the proxy
//! only inside this authenticated TLS connection. A guest relay
//! ([`super::relay::DeviceRelay::bind_for_guest`]) never opens such a link,
//! and nothing a guest or an agent sends a relay can reach this path: a relay
//! forwards `CONNECT`s to provider hosts only, with its own head.

use std::path::PathBuf;

use ah_credentials::switch_shim::{ConfigRoot, ShimKey};
use ah_domain_types::AgentSoftware;
use serde::{Deserialize, Serialize};

/// The remote proxy's path a relay opens its shim link on.
pub const CREDENTIAL_SHIM_PATH: &str = "/.well-known/agent-harbor/credential-shim";

/// The `Upgrade` protocol token of a shim link (RFC 9110 §7.8).
pub const CREDENTIAL_SHIM_PROTOCOL: &str = "agent-harbor-credential-shim/1";

/// The largest attach request the proxy reads.
pub const MAX_ATTACH_REQUEST_BYTES: usize = 4096;

/// The body of the request that opens a shim link: what the proxy side
/// needs to know about the shim, besides the session the request
/// authenticates for. `Debug` never shows the key.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShimAttachRequest {
    /// The agent the shim runs beside (its `cli_arg`).
    pub agent: String,
    /// The version the agent reported to the launch.
    pub version: String,
    /// Where the launch rooted the agent's configuration.
    pub root: ConfigRoot,
    /// The session's shim key, which every order carries.
    pub key: ShimKey,
}

impl std::fmt::Debug for ShimAttachRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShimAttachRequest")
            .field("agent", &self.agent)
            .field("version", &self.version)
            .field("root", &self.root)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl ShimAttachRequest {
    /// Parse an attach request body: JSON of at most
    /// [`MAX_ATTACH_REQUEST_BYTES`]. The error never quotes the body (it
    /// holds the key).
    pub fn parse(body: &[u8]) -> Result<Self, &'static str> {
        if body.len() > MAX_ATTACH_REQUEST_BYTES {
            return Err("the attach request is too large");
        }
        let request: Self = serde_json::from_slice(body)
            .map_err(|_| "the attach request is not {agent, version, root, key} JSON")?;
        // The version is logged and recorded in the session's events: 1-128
        // printable characters without whitespace, as agents print theirs.
        let printable = |text: &str, max: usize| {
            !text.is_empty()
                && text.len() <= max
                && text.bytes().all(|byte| byte.is_ascii_graphic())
        };
        if !printable(&request.version, 128) {
            return Err("the attach request names no agent version");
        }
        if !printable(&request.agent, 64) {
            return Err("the attach request names no agent");
        }
        Ok(request)
    }
}

/// What the launcher tells the relay about the shim it runs beside the
/// agent (`raw-tls-mitm-launch --remote-proxy-credential-shim-*`); the key
/// comes on the credential pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialShimLaunch {
    /// The agent.
    pub agent: AgentSoftware,
    /// The version the agent reported.
    pub version: String,
    /// The agent's configuration root on this device: the session home,
    /// Goose's session-scoped `GOOSE_PATH_ROOT`, grok's `GROK_HOME` or
    /// Claude Code's secure-storage directory.
    pub root: PathBuf,
    /// Which of these `root` is.
    pub layout: ConfigRoot,
}

impl CredentialShimLaunch {
    /// The attach request for this launch with `key`.
    pub fn attach_request(&self, key: ShimKey) -> ShimAttachRequest {
        ShimAttachRequest {
            agent: self.agent.cli_arg().to_string(),
            version: self.version.clone(),
            root: self.layout,
            key,
        }
    }
}

/// Parse a `--remote-proxy-credential-shim-layout` value.
pub fn parse_layout(text: &str) -> Option<ConfigRoot> {
    match text.trim() {
        "home" => Some(ConfigRoot::Home),
        "goose-path-root" => Some(ConfigRoot::GoosePathRoot),
        "grok-home" => Some(ConfigRoot::GrokHome),
        "claude-secure-storage" => Some(ConfigRoot::ClaudeSecureStorage),
        _ => None,
    }
}

/// The `--remote-proxy-credential-shim-layout` value of `layout`.
pub fn layout_arg(layout: ConfigRoot) -> &'static str {
    match layout {
        ConfigRoot::Home => "home",
        ConfigRoot::GoosePathRoot => "goose-path-root",
        ConfigRoot::GrokHome => "grok-home",
        ConfigRoot::ClaudeSecureStorage => "claude-secure-storage",
    }
}

/// Whether a refusal of a link with `status` is final for the session: an
/// authentication or a request the proxy will refuse again. Any other
/// failure (the proxy unreachable or restarting, `5xx`) is retried while
/// the agent runs.
pub fn refusal_is_final(status: u16) -> bool {
    (400..500).contains(&status) && status != 408 && status != 429
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attach_request_round_trips_and_never_shows_its_key() {
        let key = ShimKey::generate();
        let launch = CredentialShimLaunch {
            agent: AgentSoftware::Goose,
            version: "1.50.1".to_string(),
            root: PathBuf::from("/tmp/root"),
            layout: ConfigRoot::GoosePathRoot,
        };
        let request = launch.attach_request(key.clone());
        let body = serde_json::to_vec(&request).expect("serialise");
        let parsed = ShimAttachRequest::parse(&body).expect("parse");
        assert_eq!(parsed.agent, "goose");
        assert_eq!(parsed.version, "1.50.1");
        assert_eq!(parsed.root, ConfigRoot::GoosePathRoot);
        assert!(parsed.key.matches(&key));
        let shown = format!("{parsed:?}");
        assert!(shown.contains("<redacted>"));
        let text = serde_json::to_string(&key).expect("key text");
        assert!(!shown.contains(text.trim_matches('"')));
    }

    #[test]
    fn malformed_attach_requests_are_refused_without_quoting_them() {
        for body in [
            &b"not json"[..],
            br#"{"agent":"goose","version":"1.50.1","root":"home"}"#,
            br#"{"agent":"goose","version":"1.50.1","root":"home","key":"k","extra":1}"#,
            br#"{"agent":"goose","version":" ","root":"home","key":"k"}"#,
            br#"{"agent":"goose","version":"1.50.1\nforged","root":"home","key":"k"}"#,
            br#"{"agent":"","version":"1.50.1","root":"home","key":"k"}"#,
            br#"{"agent":"goose","version":"1.50.1","root":"elsewhere","key":"k"}"#,
        ] {
            let error = ShimAttachRequest::parse(body).expect_err("refused");
            assert!(!error.contains("1.50.1"), "{error}");
        }
        let large = vec![b' '; MAX_ATTACH_REQUEST_BYTES + 1];
        assert!(ShimAttachRequest::parse(&large).is_err());
    }

    #[test]
    fn layouts_round_trip_and_final_refusals_are_classified() {
        for layout in [
            ConfigRoot::Home,
            ConfigRoot::GoosePathRoot,
            ConfigRoot::GrokHome,
            ConfigRoot::ClaudeSecureStorage,
        ] {
            assert_eq!(parse_layout(layout_arg(layout)), Some(layout));
        }
        assert_eq!(parse_layout("elsewhere"), None);
        for status in [400, 401, 403, 404, 405, 407, 409] {
            assert!(refusal_is_final(status), "{status}");
        }
        for status in [408, 429, 500, 502, 503] {
            assert!(!refusal_is_final(status), "{status}");
        }
    }
}

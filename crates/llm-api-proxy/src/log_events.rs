// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM proxy's key log events (specs/Fleet-Observability.md § 3.5): what
//! an operator needs from its log to tell which proxy is running, whether it
//! is open to the network, and who it turned away. Each is one function, so
//! every mode logs an event with the same name and fields.

use std::net::SocketAddr;

use crate::build_info::BuildInfo;

/// `llm_proxy_started`: the proxy is listening. `mode` is the subcommand
/// (`proxy`, `serve-remote`, `raw-tls-mitm`); `admin_enabled` is whether it
/// serves its admin surface (`/status`, `/metrics`).
pub fn log_started(mode: &str, listen: &SocketAddr, admin_enabled: bool) {
    let build = BuildInfo::current();
    tracing::info!(
        event = "llm_proxy_started",
        version = build.version,
        commit = %build.commit,
        listen = %listen,
        mode,
        admin_enabled,
        "the LLM proxy is listening"
    );
}

/// `llm_proxy_slots_lowered`: WARN when the process may open fewer
/// descriptors than its connection slots need, so it serves with fewer slots.
/// `error` is why the limit could not be raised, when raising it failed.
pub fn log_slots_lowered(
    descriptors: u64,
    needed: u64,
    max_connections: usize,
    max_unadmitted_connections: usize,
    error: Option<&std::io::Error>,
) {
    tracing::warn!(
        event = "llm_proxy_slots_lowered",
        descriptors,
        needed,
        max_connections,
        max_unadmitted_connections,
        error = error.map(tracing::field::display),
        "the descriptor limit is too low for every connection slot; serving with fewer"
    );
}

/// `llm_proxy_exposed`: WARN when the proxy listens beyond loopback with a
/// provider key and no client authentication, so anyone who can reach the
/// address spends that key. Returns whether it warned.
pub fn warn_if_exposed(
    mode: &str,
    listen: &SocketAddr,
    provider_key_configured: bool,
    client_authentication: bool,
) -> bool {
    let exposed = !listen.ip().is_loopback() && provider_key_configured && !client_authentication;
    if exposed {
        tracing::warn!(
            event = "llm_proxy_exposed",
            listen = %listen,
            mode,
            "the LLM proxy listens beyond loopback with a provider key and no client \
             authentication: anyone who can reach this address can use the key"
        );
    }
    exposed
}

/// How a refused client's credential is named in the log: the first 8 hex
/// characters of its SHA-256 digest, never the credential itself.
pub fn credential_digest(sha256_hex: &str) -> &str {
    sha256_hex.get(..8).unwrap_or(sha256_hex)
}

/// Who a refused request came from, as far as the proxy knows.
#[derive(Debug, Clone, Copy)]
pub enum RefusedClient<'a> {
    /// The credential resolved to this device.
    Device(&'a str),
    /// The credential did not resolve; the full lowercase hex SHA-256 of it.
    CredentialSha256(&'a str),
    /// No credential was presented, or none could be read.
    NoCredential,
}

/// How a field the proxy cannot know is logged (specs/Fleet-Observability.md
/// § 3.1).
const NOT_REPORTED: &str = "not reported";

/// `llm_proxy_request_refused`: WARN for an unauthenticated or unauthorized
/// client. `reason` is a fixed snake_case code, never caller text.
pub fn log_request_refused(peer: &SocketAddr, reason: &str, client: RefusedClient<'_>) {
    match client {
        RefusedClient::Device(device_id) => tracing::warn!(
            event = "llm_proxy_request_refused",
            peer = %peer,
            reason,
            device_id,
            "refused a client request"
        ),
        RefusedClient::CredentialSha256(sha256_hex) => tracing::warn!(
            event = "llm_proxy_request_refused",
            peer = %peer,
            reason,
            credential_digest = credential_digest(sha256_hex),
            "refused a client request"
        ),
        // § 3.1: a field the proxy cannot know is "not reported".
        RefusedClient::NoCredential => tracing::warn!(
            event = "llm_proxy_request_refused",
            peer = %peer,
            reason,
            credential_digest = NOT_REPORTED,
            "refused a client request"
        ),
    }
}

/// `llm_proxy_fell_through`: a request for a model a local backend serves
/// went to a cloud provider because no local backend for it was available.
pub fn log_fell_through(request_id: &str, model: &str, provider: &str) {
    tracing::warn!(
        event = "llm_proxy_fell_through",
        request_id,
        model,
        provider,
        "no local backend for the model was available; the request went to a cloud provider"
    );
}

/// `llm_proxy_model_unpriced`: WARN the first time an exchange of `model`
/// could not be priced (`specs/Remote-LLM-Proxy-Usage-Metrics.md`
/// § Unpriced models in the log). `model` is already bounded by the caller; `provider` is the
/// closed `provider` label. Nothing else of the request is logged.
pub fn log_model_unpriced(model: &str, provider: &str) {
    tracing::warn!(
        event = "llm_proxy_model_unpriced",
        model,
        provider,
        "an exchange of this model could not be priced; the price table may lack its row"
    );
}

/// `llm_proxy_unpriced_models_capped`: WARN once, when a further unpriced
/// model name would pass the `logged` names already logged; no unpriced
/// name is logged after it until the proxy restarts (spec § Design:
/// unpriced models in the log).
pub fn log_unpriced_models_capped(logged: usize) {
    tracing::warn!(
        event = "llm_proxy_unpriced_models_capped",
        logged,
        "more models could not be priced; their names are no longer logged"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn logged(run: impl FnOnce()) -> String {
        let log = Captured::default();
        let subscriber =
            tracing_subscriber::fmt().with_writer(log.clone()).with_ansi(false).finish();
        tracing::subscriber::with_default(subscriber, run);
        let text = String::from_utf8_lossy(&log.0.lock().expect("log lock")).into_owned();
        text
    }

    #[test]
    fn the_start_names_the_build_the_address_and_the_mode() {
        let addr: SocketAddr = "127.0.0.1:18081".parse().expect("addr");
        let text = logged(|| log_started("proxy", &addr, true));
        assert!(text.contains(" INFO "), "{text}");
        assert!(text.contains("event=\"llm_proxy_started\""), "{text}");
        assert!(
            text.contains(&format!("version=\"{}\"", BuildInfo::current().version)),
            "{text}"
        );
        assert!(text.contains("commit="), "{text}");
        assert!(text.contains("listen=127.0.0.1:18081"), "{text}");
        assert!(
            text.contains("mode=\"proxy\"") && text.contains("admin_enabled=true"),
            "{text}"
        );
    }

    #[test]
    fn only_an_open_key_beyond_loopback_is_exposed() {
        let open: SocketAddr = "0.0.0.0:18081".parse().expect("addr");
        let loopback: SocketAddr = "127.0.0.1:18081".parse().expect("addr");
        let text = logged(|| {
            assert!(warn_if_exposed("proxy", &open, true, false));
            assert!(!warn_if_exposed("proxy", &loopback, true, false));
            assert!(!warn_if_exposed("proxy", &open, false, false));
            assert!(!warn_if_exposed("serve-remote", &open, true, true));
        });
        assert_eq!(text.matches("llm_proxy_exposed").count(), 1, "{text}");
        assert!(
            text.contains(" WARN ") && text.contains("listen=0.0.0.0:18081"),
            "{text}"
        );
    }

    #[test]
    fn a_refusal_names_the_device_or_a_digest_prefix_never_the_credential() {
        let peer: SocketAddr = "192.0.2.7:5555".parse().expect("addr");
        let sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let text = logged(|| {
            log_request_refused(&peer, "unknown", RefusedClient::CredentialSha256(sha));
            log_request_refused(&peer, "not_permitted", RefusedClient::Device("dev-1"));
            log_request_refused(&peer, "missing", RefusedClient::NoCredential);
        });
        let lines: Vec<&str> =
            text.lines().filter(|line| line.contains("llm_proxy_request_refused")).collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(
            lines
                .iter()
                .all(|line| line.contains(" WARN ") && line.contains("peer=192.0.2.7:5555"))
        );
        assert!(
            lines[0].contains("credential_digest=\"01234567\""),
            "{}",
            lines[0]
        );
        assert!(
            !text.contains("89abcdef01"),
            "only the prefix is logged: {text}"
        );
        assert!(lines[1].contains("device_id=\"dev-1\""), "{}", lines[1]);
        assert!(
            lines[2].contains("credential_digest=\"not reported\""),
            "{}",
            lines[2]
        );
    }
}

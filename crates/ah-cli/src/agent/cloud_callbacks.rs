// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Guest callback addresses and the server TLS pin for cloud VM launches.
//!
//! A cloud guest dials the server back over the network, so the loopback
//! URLs the daemon knows itself by are of no use to it. A cloud launch
//! therefore derives the guest's server and fleet URLs from the configured
//! public address of the server (`cloud.public-address`, see
//! `specs/Configuration.md` and `specs/Cloud-VM-Adapters.md` § "The in-tree
//! AWS EC2 adapter"): the daemon's own URLs with their host replaced, scheme
//! and port kept. A launch with no public address configured is refused,
//! naming the setting, rather than shipping a loopback URL the guest can
//! never reach.
//!
//! The launch also carries the server TLS pin the guest checks before it
//! sends its enrollment token: the SHA-256 of the leaf certificate (DER) of
//! the daemon's fleet listener, the one TLS endpoint a guest dials
//! (`Cloud-VM-Bootstrap-Wire.md` §2/§5; the in-guest check is
//! `ah_cloud_bootstrap::pickup_client`). It is derived from the certificate
//! the listener serves ([`ServerLeafCertificate`], kept current across
//! rotations), and a launch with no pin is refused before any cloud call.

use std::ffi::OsStr;
use std::sync::{Arc, RwLock};

use ah_rest_server::vm_session_launcher::VmLaunchSpec;

/// The setting naming the server's public address.
pub const PUBLIC_ADDRESS_KEY: &str = "cloud.public-address";

/// [`PUBLIC_ADDRESS_KEY`] as a JSON pointer into the merged configuration.
pub const PUBLIC_ADDRESS_POINTER: &str = "/cloud/public-address";

/// The variable that overrides [`PUBLIC_ADDRESS_KEY`] for the daemon process.
pub const PUBLIC_ADDRESS_ENV: &str = "AH_CLOUD_PUBLIC_ADDRESS";

/// The leaf certificate the daemon's fleet listener currently serves, shared
/// between the listener (which sets it at start and on every rotation) and
/// the cloud launcher (which derives the guests' pin from it).
#[derive(Debug, Clone, Default)]
pub struct ServerLeafCertificate(Arc<RwLock<Option<Vec<u8>>>>);

impl ServerLeafCertificate {
    /// Record the certificate now being served (DER).
    pub fn set(&self, der: Option<Vec<u8>>) {
        *self.0.write().unwrap_or_else(|p| p.into_inner()) = der;
    }

    /// The pin of the certificate now being served, if one is known.
    pub fn pin(&self) -> Option<String> {
        self.0
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_deref()
            .map(ah_cloud_bootstrap::tls_leaf_pin_sha256)
    }
}

/// What a cloud launch needs to address its guest's callbacks.
#[derive(Debug, Clone, Default)]
pub struct CloudCallbackSettings {
    /// The host name or IP address guests reach the server at.
    pub public_address: Option<String>,
    /// The fleet listener's current certificate.
    pub server_leaf: ServerLeafCertificate,
}

impl CloudCallbackSettings {
    /// The settings from the host's own configuration layers (system, user,
    /// environment; never a workspace's) and [`PUBLIC_ADDRESS_ENV`]. Read per
    /// launch, so a changed setting applies to the next launch. A malformed
    /// value is logged and treated as unset, which refuses the launch with
    /// the reason.
    pub fn from_host(server_leaf: ServerLeafCertificate) -> Self {
        let env = std::env::var_os(PUBLIC_ADDRESS_ENV);
        let config = match crate::config::load_host_config() {
            Ok(result) => result.resolved_json,
            Err(err) => {
                tracing::warn!(error = %err, "host configuration did not load; {PUBLIC_ADDRESS_KEY} reads as unset");
                serde_json::Value::Null
            }
        };
        let public_address = match public_address_from(env.as_deref(), &config) {
            Ok(address) => address,
            Err(err) => {
                tracing::warn!(error = %err, "ignoring an invalid {PUBLIC_ADDRESS_KEY}");
                None
            }
        };
        Self {
            public_address,
            server_leaf,
        }
    }
}

/// The public address `environment` (the override variable) or `config` (the
/// merged host configuration) names. It must be a bare host name or IP
/// address that a remote guest can reach: no scheme, port or path, and not a
/// loopback, unspecified or link-local address.
pub fn public_address_from(
    environment: Option<&OsStr>,
    config: &serde_json::Value,
) -> Result<Option<String>, String> {
    let (raw, from) = match environment.map(|v| v.to_string_lossy().trim().to_string()) {
        Some(value) if !value.is_empty() => (value, PUBLIC_ADDRESS_ENV),
        _ => match config.pointer(PUBLIC_ADDRESS_POINTER) {
            None | Some(serde_json::Value::Null) => return Ok(None),
            Some(serde_json::Value::String(s)) if s.trim().is_empty() => return Ok(None),
            Some(serde_json::Value::String(s)) => (s.trim().to_string(), PUBLIC_ADDRESS_KEY),
            Some(other) => {
                return Err(format!(
                    "{PUBLIC_ADDRESS_KEY} must be a string, not {other}"
                ));
            }
        },
    };
    validate_public_address(&raw).map_err(|why| format!("{from} = \"{raw}\": {why}"))?;
    Ok(Some(raw))
}

fn validate_public_address(raw: &str) -> Result<(), String> {
    let bare = raw.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        let unusable = ip.is_loopback()
            || ip.is_unspecified()
            || match ip {
                std::net::IpAddr::V4(v4) => v4.is_link_local(),
                std::net::IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
            };
        if unusable {
            return Err(
                "a loopback, unspecified or link-local address is not reachable from a cloud guest"
                    .into(),
            );
        }
        return Ok(());
    }
    match url::Host::parse(raw) {
        Ok(url::Host::Domain(domain)) if !domain.contains(['/', ':', '@']) => {
            if domain.eq_ignore_ascii_case("localhost") {
                return Err("localhost is not reachable from a cloud guest".into());
            }
            Ok(())
        }
        _ => Err("expected a host name or IP address (no scheme, port or path)".into()),
    }
}

/// `url` with its host replaced by `address`, scheme and port kept.
fn with_host(url: &str, address: &str) -> Result<String, String> {
    let mut parsed = url::Url::parse(url).map_err(|e| format!("daemon URL `{url}`: {e}"))?;
    let host = if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]")
    } else {
        address.to_string()
    };
    parsed
        .set_host(Some(&host))
        .map_err(|e| format!("cannot put `{address}` into `{url}`: {e}"))?;
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

/// The launch spec a cloud guest is given: server and fleet URLs on the
/// public address, and the derived server TLS pin. Refuses, naming the
/// setting, when no public address is configured, and refuses when no pin
/// can be derived (the guest would send its token unpinned).
pub fn derive_cloud_callbacks(
    spec: &VmLaunchSpec,
    settings: &CloudCallbackSettings,
) -> Result<VmLaunchSpec, String> {
    let Some(address) = settings.public_address.as_deref() else {
        return Err(format!(
            "cloud launch for '{}' refused: no public address is configured for this server, \
             so the guest could not call back. Set `{PUBLIC_ADDRESS_KEY}` (or {PUBLIC_ADDRESS_ENV}) \
             to the host name or IP address cloud guests reach this server at.",
            spec.vm_name
        ));
    };
    let mut out = spec.clone();
    out.server_url = with_host(&spec.server_url, address)?;
    out.fleet_url = spec.fleet_url.as_deref().map(|url| with_host(url, address)).transpose()?;
    // The pin of the certificate the fleet listener serves now; a pin the
    // caller supplied is used only when the daemon knows no certificate.
    let pin = settings
        .server_leaf
        .pin()
        .or_else(|| Some(spec.server_ca_pin_sha256.trim().to_string()).filter(|p| !p.is_empty()));
    let Some(pin) = pin else {
        return Err(format!(
            "cloud launch for '{}' refused: no server TLS pin. The guest checks the server's \
             certificate against this pin before it sends its enrollment token; run the server \
             with its fleet listener (`ah server start`) so the pin can be derived from the \
             certificate it serves.",
            spec.vm_name
        ));
    };
    out.server_ca_pin_sha256 = pin;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_address_validation() {
        let ok = |v: &str| public_address_from(None, &json!({"cloud": {"public-address": v}}));
        assert_eq!(
            ok("ah.example.net").unwrap().as_deref(),
            Some("ah.example.net")
        );
        assert_eq!(ok("203.0.113.7").unwrap().as_deref(), Some("203.0.113.7"));
        assert_eq!(ok("2001:db8::7").unwrap().as_deref(), Some("2001:db8::7"));
        for bad in [
            "127.0.0.1",
            "localhost",
            "0.0.0.0",
            "::1",
            "169.254.1.1",
            "https://x",
            "x:443",
            "a/b",
        ] {
            assert!(ok(bad).is_err(), "{bad} must be refused");
        }
        assert_eq!(ok("").unwrap(), None);
        assert_eq!(public_address_from(None, &json!({})).unwrap(), None);
        let env = std::ffi::OsString::from("env.example.net");
        assert_eq!(
            public_address_from(
                Some(&env),
                &json!({"cloud": {"public-address": "cfg.example.net"}})
            )
            .unwrap()
            .as_deref(),
            Some("env.example.net"),
            "the variable overrides the key"
        );
    }

    #[test]
    fn with_host_keeps_scheme_and_port() {
        assert_eq!(
            with_host("http://127.0.0.1:43123", "ah.example.net").unwrap(),
            "http://ah.example.net:43123"
        );
        assert_eq!(
            with_host("https://[::1]:4433/", "2001:db8::7").unwrap(),
            "https://[2001:db8::7]:4433"
        );
    }
}

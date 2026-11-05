// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The exact-host rule for an egress allowlist entry, shared by the connector
//! manifest validator (`ah-extensions`) and the credential broker
//! (`ah-credential-broker`), so the broker re-applies to a sealed policy
//! precisely the rule the manifest was validated with and the two cannot
//! drift.

/// The longest DNS name, in bytes, an `allowed_egress_hosts` entry may have
/// (RFC 1035 §2.3.4).
pub const MAX_HOSTNAME_LEN: usize = 253;
/// The longest DNS label, in bytes (RFC 1035 §2.3.4).
pub const MAX_HOSTNAME_LABEL_LEN: usize = 63;

/// Validate one `allowed_egress_hosts` entry: the exact DNS name that a
/// credential may be released to, matched against the TLS SNI and HTTP `Host`
/// of an outbound request (`specs/Department-SaaS-Connectors.md`
/// §"Out-of-Process Refresh & Destination-Locked Injection").
///
/// The rules are deliberately stricter than DNS itself, because the entry is a
/// security allowlist compared by string equality:
///
/// - lowercase ASCII letters, digits and `-` in dot-separated labels (an
///   internationalized name is written in its `xn--` form), so one host has
///   one spelling;
/// - at least two labels, so a bare `localhost` or intranet short name cannot
///   be listed, and a last label that is not all digits, so an IPv4 literal
///   (which has no SNI) cannot be listed;
/// - no scheme, path, query, userinfo or port (`https://api.stripe.com`,
///   `api.stripe.com/v1`, `api.stripe.com:443` are URLs or authorities, not
///   hosts), no wildcard (`*.stripe.com` would release a credential to any
///   subdomain, including one an attacker can register), no empty label
///   (leading, trailing or doubled dot) and no `${options.…}` reference;
/// - labels of 1 to 63 bytes that neither start nor end with `-`, and a whole
///   name of at most 253 bytes.
///
/// Reusable by the credential broker, which enforces the same allowlist.
///
/// # Errors
///
/// A human-readable reason the entry is not a valid egress host.
pub fn validate_egress_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("is empty".to_string());
    }
    if host.len() > MAX_HOSTNAME_LEN {
        return Err(format!(
            "is {} bytes long; a host name is at most {MAX_HOSTNAME_LEN}",
            host.len()
        ));
    }
    if host.contains("://") {
        return Err("includes a URL scheme; list the bare host name".to_string());
    }
    if host.contains('/') || host.contains('?') || host.contains('#') {
        return Err("includes a path or query; list the bare host name".to_string());
    }
    if host.contains('@') {
        return Err("includes userinfo; list the bare host name".to_string());
    }
    if host.contains(':') {
        return Err("includes a port or is an IPv6 literal; list the bare host name".to_string());
    }
    if host.contains('*') {
        return Err(
            "includes a wildcard; a credential is released only to an exact host name".to_string(),
        );
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.iter().any(|label| label.is_empty()) {
        return Err("has an empty label (leading, trailing or doubled '.')".to_string());
    }
    for label in &labels {
        if label.len() > MAX_HOSTNAME_LABEL_LEN {
            return Err(format!(
                "has the label '{label}' of {} bytes; a label is at most {MAX_HOSTNAME_LABEL_LEN}",
                label.len()
            ));
        }
        if !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err(format!(
                "has the label '{label}' with characters other than lowercase ASCII letters, \
                 digits and '-'"
            ));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(format!(
                "has the label '{label}' starting or ending with '-'"
            ));
        }
    }
    if labels.len() < 2 {
        return Err("is a single label; list a fully qualified host name".to_string());
    }
    let last = labels.last().copied().unwrap_or_default();
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return Err("looks like an IP address; list a DNS host name".to_string());
    }
    Ok(())
}

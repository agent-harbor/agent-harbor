// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The exact-host rule for an egress allowlist entry, shared by the connector
//! manifest validator (`ah-extensions`) and the credential broker
//! (`ah-credential-broker`), so the broker re-applies to a sealed policy
//! precisely the rule the manifest was validated with and the two cannot
//! drift. The name rule of a broker placeholder's components lives here for
//! the same reason.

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

/// The longest service or credential name a broker placeholder
/// (`ah_broker_ref:<svc>:<cred>`) may carry.
pub const MAX_BROKER_REF_COMPONENT_LEN: usize = 64;

/// Whether `name` can be one component of a broker placeholder
/// `ah_broker_ref:<svc>:<cred>`: 1 to [`MAX_BROKER_REF_COMPONENT_LEN`] ASCII
/// letters, digits, `_` and `-`.
///
/// The alphabet has no `:` (the placeholder's own separator), no `.` (a
/// trailing sentence period must not become part of a credential name) and no
/// whitespace, so a placeholder's extent in a header value is unambiguous.
///
/// It is the one rule for every name a placeholder carries: the broker parses
/// placeholders with it (`ah-credential-broker`), `ah credentials add
/// --service` checks the service and credential names it seals with it, and
/// the manifest validator (`ah-extensions`) checks a connector's declared
/// `[[credentials]]` `service` and `name` with it, so a manifest cannot
/// declare a credential the vault and the broker would not accept
/// (`specs/Department-SaaS-Connectors.md` § "Extension Manifest Schema").
pub fn is_valid_broker_ref_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_BROKER_REF_COMPONENT_LEN
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The prefix of a broker placeholder, the only text a sandbox holds in place
/// of a connector secret (`specs/Department-SaaS-Connectors.md` § "Vault
/// Sealing & OAuth2 Flows", item 3).
pub const BROKER_REF_PREFIX: &str = "ah_broker_ref:";

/// The placeholder `ah_broker_ref:<service>:<credential>`, or `None` when
/// either name is not a placeholder component
/// ([`is_valid_broker_ref_component`]). The broker parses exactly this shape
/// (`ah-credential-broker`'s `BrokerRef::placeholder` renders the same text).
pub fn broker_placeholder(service: &str, credential: &str) -> Option<String> {
    (is_valid_broker_ref_component(service) && is_valid_broker_ref_component(credential))
        .then(|| format!("{BROKER_REF_PREFIX}{service}:{credential}"))
}

/// How a sealed service credential was stored, as far as its host list is
/// concerned (`specs/Department-SaaS-Connectors.md` § "Vault Sealing & OAuth2
/// Flows").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SealedCredentialShape {
    /// An OAuth bundle: its hosts are the bundle's `oauth.allowed_egress_hosts`,
    /// which sign-in always fills.
    OAuthBundle,
    /// A static `api_key` / `bearer_token`: its hosts are the payload's
    /// top-level `allowed_egress_hosts`, which `--egress-host` may leave empty.
    Static,
}

/// The hosts the egress broker releases a sealed service credential to: the
/// hosts that **both** the credential's sealed list and the connector
/// manifest's `[connector_policy] allowed_egress_hosts` name, so neither list
/// can widen the other (`specs/Department-SaaS-Connectors.md` § "Vault Sealing
/// & OAuth2 Flows", item 1).
///
/// - `manifest` is `None` when no manifest list applies (a credential bound
///   outside a connector): the sealed list alone.
/// - A static credential sealed with no list takes the manifest's list, and
///   with neither list it is released nowhere. An OAuth bundle always carries
///   its own list, so an empty one is released nowhere.
///
/// The result keeps the sealed list's order (the manifest's, when it is the
/// manifest's list) without duplicates. An empty result means the credential
/// can be released to no host: the broker refuses to bind it, and the REST
/// credential status reports it with no intersected host. Both call this one
/// function so that what the status reports is what the broker does.
pub fn credential_release_hosts(
    shape: SealedCredentialShape,
    sealed: &[String],
    manifest: Option<&[String]>,
) -> Vec<String> {
    let chosen: Vec<&String> = match (shape, manifest) {
        (SealedCredentialShape::Static, Some(manifest)) if sealed.is_empty() => {
            manifest.iter().collect()
        }
        (_, Some(manifest)) => sealed.iter().filter(|host| manifest.contains(host)).collect(),
        (_, None) => sealed.iter().collect(),
    };
    let mut hosts: Vec<String> = Vec::with_capacity(chosen.len());
    for host in chosen {
        if !hosts.contains(host) {
            hosts.push(host.clone());
        }
    }
    hosts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(hosts: &[&str]) -> Vec<String> {
        hosts.iter().map(|host| (*host).to_string()).collect()
    }

    /// Every case of the release rule, against the documented outcome: the
    /// intersection in the sealed list's order, a static credential with no
    /// sealed list taking the manifest's, an OAuth bundle never doing so, and
    /// no list at all releasing nowhere.
    #[test]
    fn credential_release_hosts_intersects_the_sealed_and_manifest_lists() {
        use SealedCredentialShape::{OAuthBundle, Static};
        let manifest = list(&[
            "sheets.googleapis.com",
            "www.googleapis.com",
            "docs.googleapis.com",
        ]);
        let sealed = list(&[
            "docs.googleapis.com",
            "evil.example.com",
            "www.googleapis.com",
        ]);
        for shape in [OAuthBundle, Static] {
            assert_eq!(
                credential_release_hosts(shape, &sealed, Some(&manifest)),
                list(&["docs.googleapis.com", "www.googleapis.com"]),
                "{shape:?}: only hosts in both lists, in the sealed order"
            );
            assert_eq!(
                credential_release_hosts(shape, &sealed, None),
                sealed,
                "{shape:?}: no manifest list leaves the sealed list"
            );
            assert!(
                credential_release_hosts(shape, &list(&["other.example.com"]), Some(&manifest))
                    .is_empty(),
                "{shape:?}: disjoint lists release nowhere"
            );
        }
        assert_eq!(
            credential_release_hosts(Static, &[], Some(&manifest)),
            manifest,
            "a static credential sealed with no list takes the manifest's"
        );
        assert!(
            credential_release_hosts(OAuthBundle, &[], Some(&manifest)).is_empty(),
            "an OAuth bundle never borrows the manifest's list"
        );
        assert!(credential_release_hosts(Static, &[], None).is_empty());
        assert_eq!(
            credential_release_hosts(
                Static,
                &list(&["api.stripe.com", "api.stripe.com"]),
                Some(&list(&["api.stripe.com"]))
            ),
            list(&["api.stripe.com"]),
            "duplicates are folded"
        );
    }
}

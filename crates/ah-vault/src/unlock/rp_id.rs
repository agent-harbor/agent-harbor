// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebAuthn **RP-ID separation** for the vault-unlock credential (TPWI M9,
//! deliverable 1).
//!
//! The vault-unlock passkey and the authorization-assertion passkey are **two
//! credentials under two RP IDs**, not one credential with two uses. That is not
//! a style preference: WebAuthn requires a `navigator.credentials.get()`'s
//! `rpId` to be *equal to, or a registrable domain suffix of*, the caller
//! origin's effective domain ([WebAuthn L3 §5.1.4.1 step
//! 8](https://www.w3.org/TR/webauthn-3/#sctn-discover-from-external-source),
//! which defers to the HTML "is a registrable domain suffix of or is equal to"
//! algorithm). So a credential registered under `vault.agent-harbor.com` can
//! **never** be asserted by script running on `agent-harbor.com` or
//! `embed.agent-harbor.com` — the browser refuses before any user gesture. The
//! "one passkey, two uses" framing is mechanically impossible, which is why the
//! spec retracted it.
//!
//! This module is the *checkable* form of that rule inside `ah-vault`:
//!
//! - [`RpId`] is a parsed, normalized RP ID — there is no way to build one from
//!   an empty string, a trailing-dot spelling, or a bare public suffix.
//! - [`RpId::is_assertable_from`] implements the registrable-domain-suffix test
//!   **label-wise**, never with `str::ends_with`: `evilagent-harbor.com` *is* a
//!   string suffix match for `agent-harbor.com` and is **not** a domain suffix
//!   match, and a rule that cannot tell those apart is not a boundary.
//! - [`CredentialRole`] pins each role to exactly one RP ID, and
//!   [`CredentialRegistry`] refuses to register one credential id in both roles.
//!
//! ## What this module does *not* claim
//!
//! RP-ID separation stops *sibling* web origins. It does **not** stop
//! `vault.agent-harbor.com` itself, because that origin is AH-served — see
//! [`super::client_root`] and [`super::device_secret`] for the second factor
//! that carries the actual operator-non-exfiltration weight.

use crate::error::{Result, VaultError};

/// The RP ID the **vault-unlock** credential is registered under.
///
/// Deliberately *not* a registrable suffix of [`AUTHORIZATION_RP_ID`] — it is a
/// strictly longer name, so the containment runs the other way and the web
/// application origins cannot assert it.
pub const VAULT_RP_ID: &str = "vault.agent-harbor.com";

/// The RP ID the **authorization-assertion** credential (TPWI Transport B) is
/// registered under. Mirrors `ah_platform_api::third_party::transport_b::
/// credential::AUTHORIZATION_RP_ID`; the two constants are asserted equal by the
/// cross-repo test rather than shared, because the crates do not depend on each
/// other.
pub const AUTHORIZATION_RP_ID: &str = "agent-harbor.com";

/// Web application origins that exist under [`AUTHORIZATION_RP_ID`] and must
/// **never** be able to assert [`VAULT_RP_ID`]. Used as the hostile-origin
/// corpus by the M9 regression tests; kept here so a new AH web host added later
/// is added in one place and immediately swept.
pub const WEB_APPLICATION_HOSTS: &[&str] = &[
    "agent-harbor.com",
    "www.agent-harbor.com",
    "embed.agent-harbor.com",
    "app.agent-harbor.com",
    "static.agent-harbor.com",
    "callback.agent-harbor.com",
    "byos.agent-harbor.com",
];

/// A parsed, normalized WebAuthn RP ID (a domain, never a scheme or a port).
///
/// Normalization is ASCII-lowercasing plus removal of a single trailing dot, so
/// `VAULT.Agent-Harbor.COM.` and `vault.agent-harbor.com` are the same value.
/// Case folding happens **here**, once, so no comparison downstream needs to be
/// case-insensitive — a comparison that is case-insensitive at the *use* site is
/// a comparison somebody can quietly relax.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RpId(String);

impl RpId {
    /// Parse and normalize an RP ID.
    ///
    /// Refused: the empty string, anything with a scheme/port/path separator,
    /// any label that is empty (`a..b`, `.a`, `a.`+dot already stripped), any
    /// non-LDH character, and a **bare public suffix** (a single label such as
    /// `com`). The single-label rule is the minimal honest approximation of the
    /// Public Suffix List; see the module-level residual note in the milestone
    /// entry — it is a floor, not a PSL implementation.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.strip_suffix('.').unwrap_or(raw);
        if trimmed.is_empty() {
            return Err(VaultError::RpIdSeparation(
                "an RP ID must not be empty".to_string(),
            ));
        }
        if trimmed.len() > 253 {
            return Err(VaultError::RpIdSeparation(format!(
                "RP ID `{raw}` exceeds the 253-character DNS name limit"
            )));
        }
        let lowered = trimmed.to_ascii_lowercase();
        // A URL, an origin, a port or a path is not a domain. Catching these
        // explicitly keeps "https://vault.agent-harbor.com" from silently
        // becoming a label set that no real origin can ever match.
        for bad in ['/', ':', '?', '#', '@', '\\', ' '] {
            if lowered.contains(bad) {
                return Err(VaultError::RpIdSeparation(format!(
                    "RP ID `{raw}` is not a bare domain (contains `{bad}`); a WebAuthn RP ID \
                     carries no scheme, port or path"
                )));
            }
        }
        let labels: Vec<&str> = lowered.split('.').collect();
        if labels.len() < 2 {
            return Err(VaultError::RpIdSeparation(format!(
                "RP ID `{raw}` is a single label; a bare public suffix is never a valid RP ID \
                 because every site under it could claim it"
            )));
        }
        for label in &labels {
            if label.is_empty() {
                return Err(VaultError::RpIdSeparation(format!(
                    "RP ID `{raw}` has an empty label"
                )));
            }
            if label.len() > 63 {
                return Err(VaultError::RpIdSeparation(format!(
                    "RP ID `{raw}` has a label longer than 63 characters"
                )));
            }
            if !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(VaultError::RpIdSeparation(format!(
                    "RP ID `{raw}` has a label with a non-LDH character"
                )));
            }
        }
        Ok(Self(lowered))
    }

    /// The vault-unlock RP ID ([`VAULT_RP_ID`]).
    ///
    /// Infallible by construction: the constant is parsed here and the parse is
    /// asserted by the unit tests, so a typo in the constant is a test failure
    /// rather than a runtime `unwrap`.
    pub fn vault() -> Self {
        Self::parse(VAULT_RP_ID).expect("VAULT_RP_ID is a valid RP ID")
    }

    /// The authorization-assertion RP ID ([`AUTHORIZATION_RP_ID`]).
    pub fn authorization() -> Self {
        Self::parse(AUTHORIZATION_RP_ID).expect("AUTHORIZATION_RP_ID is a valid RP ID")
    }

    /// The normalized spelling.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The RP ID's labels, most-significant last (`["vault", "agent-harbor",
    /// "com"]`).
    fn labels(&self) -> Vec<&str> {
        self.0.split('.').collect()
    }

    /// Whether a caller whose origin has the effective domain `effective_domain`
    /// may claim **this** RP ID in a `get()` / `create()`.
    ///
    /// The rule is HTML's "is a registrable domain suffix of or is equal to":
    /// this RP ID must equal the caller's effective domain, or be a
    /// **label-aligned** suffix of it. Implemented over label vectors precisely
    /// so that:
    ///
    /// | caller effective domain    | this RP ID            | verdict | why a string suffix test is wrong |
    /// |----------------------------|-----------------------|---------|-----------------------------------|
    /// | `evilagent-harbor.com`     | `agent-harbor.com`    | false   | `ends_with` says **true** |
    /// | `agent-harbor.com.evil.net`| `agent-harbor.com`    | false   | the RP ID is a *prefix* here |
    /// | `embed.agent-harbor.com`   | `vault.agent-harbor.com` | false | the containment runs the wrong way |
    /// | `vault.agent-harbor.com`   | `vault.agent-harbor.com` | true  | equality |
    ///
    /// A malformed or empty `effective_domain` is `false`, never an error: this
    /// predicate is a security verdict and "we could not tell" must not be
    /// indistinguishable from "allowed".
    pub fn is_assertable_from(&self, effective_domain: &str) -> bool {
        let Ok(caller) = Self::parse(effective_domain) else {
            return false;
        };
        let rp = self.labels();
        let host = caller.labels();
        if rp.len() > host.len() {
            return false;
        }
        // Compare label-by-label from the right (most significant first).
        host[host.len() - rp.len()..] == rp[..]
    }

    /// The inverse of [`is_assertable_from`](Self::is_assertable_from), phrased
    /// as the refusal the vault raises. Separately callable so a test can feed it
    /// an origin that *should* pass and observe it not firing.
    pub fn require_assertable_from(&self, effective_domain: &str) -> Result<()> {
        if self.is_assertable_from(effective_domain) {
            Ok(())
        } else {
            Err(VaultError::RpIdSeparation(format!(
                "origin with effective domain `{effective_domain}` cannot assert RP ID `{}`: a \
                 WebAuthn RP ID must be equal to, or a registrable domain suffix of, the caller's \
                 effective domain",
                self.0
            )))
        }
    }
}

impl std::fmt::Display for RpId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

// =============================================================================
// Two passkeys, two roles
// =============================================================================

/// What a passkey is **for**. Each role is pinned to exactly one RP ID, and the
/// enum is closed, so "which RP ID does this role use" has one answer that lives
/// in one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CredentialRole {
    /// The vault-unlock credential: RP ID [`VAULT_RP_ID`], evaluates the vault
    /// PRF, never used to authorize anything.
    VaultUnlock,
    /// The authorization-assertion credential (TPWI Transport B): RP ID
    /// [`AUTHORIZATION_RP_ID`], signs authorization-request hashes, never
    /// evaluates the vault PRF.
    Authorization,
}

impl CredentialRole {
    /// The one RP ID this role is registered under.
    pub fn rp_id(self) -> RpId {
        match self {
            Self::VaultUnlock => RpId::vault(),
            Self::Authorization => RpId::authorization(),
        }
    }

    /// The stable label used in errors and on disk.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VaultUnlock => "vault-unlock",
            Self::Authorization => "authorization",
        }
    }
}

/// A registered passkey, as the vault records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredCredential {
    /// What the credential is for.
    pub role: CredentialRole,
    /// The RP ID it was registered under. Kept alongside `role` rather than
    /// derived from it so a mismatch is *representable* and therefore
    /// **checkable** — [`CredentialRegistry::register`] is what refuses one.
    pub rp_id: RpId,
    /// The credential id (base64url in production; opaque here).
    pub credential_id: String,
}

/// The vault's view of which passkeys exist, and the invariant "two passkeys,
/// not one with two uses".
///
/// The registry is deliberately tiny: it exists to make three refusals
/// expressible — a role registered under the wrong RP ID, one credential id
/// claimed by both roles, and a lookup for a role that was never registered.
#[derive(Clone, Debug, Default)]
pub struct CredentialRegistry {
    credentials: Vec<RegisteredCredential>,
}

impl CredentialRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a credential for a role.
    ///
    /// Refuses when the RP ID is not the role's RP ID, and when the credential
    /// id is already registered under the *other* role — the literal encoding of
    /// "two passkeys, not one with two uses". Re-registering the same id for the
    /// same role replaces it (re-enrollment on the same authenticator).
    pub fn register(&mut self, credential: RegisteredCredential) -> Result<()> {
        let expected = credential.role.rp_id();
        if credential.rp_id != expected {
            return Err(VaultError::RpIdSeparation(format!(
                "the `{}` credential must be registered under RP ID `{}`, not `{}`",
                credential.role.as_str(),
                expected,
                credential.rp_id
            )));
        }
        if let Some(clash) = self
            .credentials
            .iter()
            .find(|c| c.credential_id == credential.credential_id && c.role != credential.role)
        {
            return Err(VaultError::RpIdSeparation(format!(
                "credential id `{}` is already registered for role `{}`; the vault-unlock and \
                 authorization passkeys must be two separate credentials, because a single \
                 credential would have to live under a single RP ID and RP-ID separation is the \
                 only barrier the browser enforces",
                credential.credential_id,
                clash.role.as_str()
            )));
        }
        self.credentials.retain(|c| {
            !(c.role == credential.role && c.credential_id == credential.credential_id)
        });
        self.credentials.push(credential);
        Ok(())
    }

    /// Every credential registered for a role.
    pub fn for_role(&self, role: CredentialRole) -> Vec<&RegisteredCredential> {
        self.credentials.iter().filter(|c| c.role == role).collect()
    }

    /// Look a credential up by id, returning its role.
    pub fn role_of(&self, credential_id: &str) -> Option<CredentialRole> {
        self.credentials
            .iter()
            .find(|c| c.credential_id == credential_id)
            .map(|c| c.role)
    }

    /// How many credentials are registered.
    pub fn len(&self) -> usize {
        self.credentials.len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.credentials.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rp_id_constants_parse_and_are_distinct() {
        assert_eq!(RpId::vault().as_str(), "vault.agent-harbor.com");
        assert_eq!(RpId::authorization().as_str(), "agent-harbor.com");
        assert_ne!(RpId::vault(), RpId::authorization());
        // The whole design rests on the vault RP ID being *longer*: containment
        // must run from vault → authorization and never the other way.
        assert!(
            RpId::authorization().is_assertable_from(VAULT_RP_ID),
            "the vault origin could claim the authorization RP ID (it is a suffix)"
        );
        assert!(
            !RpId::vault().is_assertable_from(AUTHORIZATION_RP_ID),
            "the authorization origin must NOT be able to claim the vault RP ID"
        );
    }

    #[test]
    fn rp_id_parse_refuses_degenerate_spellings() {
        for bad in [
            "",
            ".",
            "com",
            "localhost",
            "agent-harbor..com",
            ".agent-harbor.com",
            "https://vault.agent-harbor.com",
            "vault.agent-harbor.com:443",
            "vault.agent-harbor.com/unlock",
            "vault.agent harbor.com",
            "vault.agent_harbor.com",
        ] {
            assert!(
                RpId::parse(bad).is_err(),
                "RpId::parse({bad:?}) must be refused"
            );
        }
        // A single trailing dot is the absolute-name spelling of the same name.
        assert_eq!(
            RpId::parse("VAULT.Agent-Harbor.COM.").expect("normalizes"),
            RpId::vault()
        );

        // Two of the guards are *subsumed* for their own inputs — the empty
        // string is also caught by the single-label rule, and a URL is also
        // caught by the LDH rule — so "is it refused?" cannot tell whether those
        // guards are still there. Pin the message each one produces, which is
        // also what a caller actually reads.
        let by_guard = |raw: &str, expected: &str| {
            let err = RpId::parse(raw).expect_err("must be refused");
            assert!(
                err.to_string().contains(expected),
                "RpId::parse({raw:?}) must be refused by the `{expected}` guard, got: {err}"
            );
        };
        by_guard("", "must not be empty");
        by_guard(".", "must not be empty");
        by_guard(
            "https://vault.agent-harbor.com",
            "is not a bare domain (contains `/`)",
        );
        by_guard(
            "vault.agent-harbor.com:443",
            "is not a bare domain (contains `:`)",
        );
        by_guard("com", "is a single label");
        by_guard("agent-harbor..com", "has an empty label");
        by_guard("vault.agent_harbor.com", "non-LDH character");
        by_guard(
            &format!("{}.com", "a".repeat(64)),
            "label longer than 63 characters",
        );
        by_guard(
            &format!("{}com", "a.".repeat(200)),
            "exceeds the 253-character DNS name limit",
        );
    }

    /// The degrade axis for [`RpId::is_assertable_from`]: every row here is a
    /// case a `str::ends_with`, a `contains`, a prefix test or a
    /// case-sensitive comparison gets wrong.
    #[test]
    fn registrable_domain_suffix_is_label_aligned() {
        let vault = RpId::vault();
        let authz = RpId::authorization();

        // Equality.
        assert!(vault.is_assertable_from("vault.agent-harbor.com"));
        // Case variance is normalized, not ignored at the comparison.
        assert!(vault.is_assertable_from("VAULT.AGENT-HARBOR.COM"));
        // A subdomain of the RP ID may claim it.
        assert!(vault.is_assertable_from("unlock.vault.agent-harbor.com"));

        // `ends_with` would accept this. It is a different registrable domain.
        assert!(
            !authz.is_assertable_from("evilagent-harbor.com"),
            "a string-suffix match is not a domain-suffix match"
        );
        // The RP ID appears as a *prefix* of the caller; `contains` would accept.
        assert!(
            !authz.is_assertable_from("agent-harbor.com.attacker.example"),
            "the RP ID must be a suffix of the caller, not a prefix"
        );
        // Off-by-one-label in the other direction.
        assert!(!vault.is_assertable_from("agent-harbor.com"));
        assert!(!vault.is_assertable_from("vault.agent-harbor.co"));
        assert!(!vault.is_assertable_from("vaultagent-harbor.com"));
        // Unparseable / empty inputs are a refusal, not an accept.
        assert!(!vault.is_assertable_from(""));
        assert!(!vault.is_assertable_from("com"));
        assert!(!vault.is_assertable_from("https://vault.agent-harbor.com"));

        // The whole web-application corpus, swept.
        for host in WEB_APPLICATION_HOSTS {
            assert!(
                !vault.is_assertable_from(host),
                "web host {host} must not be able to assert the vault RP ID"
            );
            assert!(
                authz.is_assertable_from(host),
                "web host {host} is under the authorization RP ID (fixture sanity: if this \
                 fails the corpus is not actually RP-valid and the negative above proves nothing)"
            );
        }
    }

    #[test]
    fn require_assertable_from_fires_and_does_not_over_fire() {
        let vault = RpId::vault();
        // Does not over-fire: the legitimate origin passes.
        vault
            .require_assertable_from("vault.agent-harbor.com")
            .expect("the vault origin may assert its own RP ID");
        let err = vault
            .require_assertable_from("embed.agent-harbor.com")
            .expect_err("a sibling web origin must be refused");
        let text = err.to_string();
        assert!(
            text.contains("embed.agent-harbor.com")
                && text.contains("vault.agent-harbor.com")
                && text.contains("registrable domain suffix"),
            "refusal text must name both sides and the rule, got: {text}"
        );
    }

    #[test]
    fn registry_enforces_two_passkeys_not_one() {
        let mut reg = CredentialRegistry::new();
        reg.register(RegisteredCredential {
            role: CredentialRole::VaultUnlock,
            rp_id: RpId::vault(),
            credential_id: "cred-vault".into(),
        })
        .expect("vault credential under the vault RP ID is accepted");
        reg.register(RegisteredCredential {
            role: CredentialRole::Authorization,
            rp_id: RpId::authorization(),
            credential_id: "cred-authz".into(),
        })
        .expect("authorization credential under the authorization RP ID is accepted");
        assert_eq!(reg.len(), 2);
        assert_eq!(reg.role_of("cred-vault"), Some(CredentialRole::VaultUnlock));
        assert_eq!(
            reg.role_of("cred-authz"),
            Some(CredentialRole::Authorization)
        );

        // One credential id in both roles is the retracted "one passkey, two
        // uses" model, and is refused.
        let err = reg
            .register(RegisteredCredential {
                role: CredentialRole::Authorization,
                rp_id: RpId::authorization(),
                credential_id: "cred-vault".into(),
            })
            .expect_err("one credential in two roles must be refused");
        assert!(
            err.to_string().contains("two separate credentials"),
            "got: {err}"
        );

        // A role under the wrong RP ID is refused in both directions.
        for (role, wrong) in [
            (CredentialRole::VaultUnlock, RpId::authorization()),
            (CredentialRole::Authorization, RpId::vault()),
        ] {
            let err = reg
                .register(RegisteredCredential {
                    role,
                    rp_id: wrong.clone(),
                    credential_id: format!("cred-{}", wrong.as_str()),
                })
                .expect_err("wrong RP ID for the role must be refused");
            assert!(
                err.to_string().contains(role.rp_id().as_str()),
                "the refusal must name the RP ID the role requires, got: {err}"
            );
        }

        // Re-registering the same id for the same role is re-enrollment.
        reg.register(RegisteredCredential {
            role: CredentialRole::VaultUnlock,
            rp_id: RpId::vault(),
            credential_id: "cred-vault".into(),
        })
        .expect("re-enrollment replaces");
        assert_eq!(reg.len(), 2, "re-enrollment must not duplicate");
    }
}

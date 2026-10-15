// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbound-email **address model** (Inbound Email **M1**).
//!
//! Agents receive mail at mailboxes Agent Harbor owns, one dedicated mail domain
//! per deployment with flat local parts (`specs/Communication-Channels.md`
//! §"Inbound email: agent mailboxes"):
//!
//! ```text
//! {user-slug}.{purpose}@{mail-domain}        e.g. alice.manager@mail.agent-harbor.com
//!                                                 alice.login-<token>@mail.agent-harbor.com
//! ```
//!
//! This module owns the format in both directions:
//!
//! - [`AddressTemplate`] — where a deployment's addresses live. Built from the
//!   `[inbound-email]` configuration section ([`AddressTemplate::from_config`]):
//!   either a bare mail domain (`{slug}.{purpose}@<domain>`) or a self-hosted
//!   template — with slug, slug-less (`{purpose}@ah.example.com`) or
//!   plus-addressing on an existing mailbox (`agents+{slug}.{purpose}@example.com`).
//! - [`AddressTemplate::render`] mints an address from a [`UserSlug`] and a
//!   [`Purpose`]; [`AddressTemplate::parse`] turns an envelope recipient back
//!   into a [`ParsedInboundAddress`] (slug, purpose name, token).
//!
//! The rules enforced here, all from the spec:
//!
//! - slugs and purpose names are `[a-z0-9-]`; `.` separates slug and purpose, so
//!   the first `.` of the slot always splits the local part unambiguously;
//! - comparison is case-insensitive — everything is normalised to lowercase on
//!   the way in, so `ALICE.Manager@Mail.Example.COM` parses equal to the minted
//!   form;
//! - the local part stays within 64 octets
//!   ([RFC 5321 §4.5.3.1.1](https://www.rfc-editor.org/rfc/rfc5321#section-4.5.3.1.1));
//! - purposes that carry credentials embed a high-entropy, rotatable token —
//!   `login-<token>` — so the address is unguessable. Guessable purposes (such as
//!   `manager`) are acceptable only where the handler also authenticates the
//!   sender.
//!
//! The login token is 128 bits from the thread-local CSPRNG, encoded as
//! lowercase base32hex without padding
//! ([RFC 4648 §7](https://www.rfc-editor.org/rfc/rfc4648#section-7)): 26
//! characters drawn from `[0-9a-v]`, which keeps it inside the slug/purpose
//! charset and leaves room for the slug within the 64-octet local part
//! (`<slug>.login-<26 chars>` admits slugs up to 31 characters under the
//! default template).

use std::fmt;
use std::str::FromStr;

use ah_config_types::inbound_email::InboundEmailConfig;
use rand::RngCore;

/// Maximum length of an email local part, in octets
/// ([RFC 5321 §4.5.3.1.1](https://www.rfc-editor.org/rfc/rfc5321#section-4.5.3.1.1)).
pub const MAX_LOCAL_PART_LEN: usize = 64;

/// Maximum length of a domain name, in octets
/// ([RFC 1035 §2.3.4](https://www.rfc-editor.org/rfc/rfc1035#section-2.3.4)
/// less the root label).
const MAX_DOMAIN_LEN: usize = 253;

/// Maximum length of one DNS label, in octets
/// ([RFC 1035 §2.3.4](https://www.rfc-editor.org/rfc/rfc1035#section-2.3.4)).
const MAX_DOMAIN_LABEL_LEN: usize = 63;

/// The purpose name of the credential-bearing login purpose (`login-<token>`).
pub const LOGIN_PURPOSE: &str = "login";

/// Entropy of a minted login token, in bytes (128 bits).
pub const LOGIN_TOKEN_BYTES: usize = 16;

/// Length of an encoded login token: 128 bits in base32hex without padding.
pub const LOGIN_TOKEN_LEN: usize = 26;

/// The `{slug}` template placeholder.
const SLUG_PLACEHOLDER: &str = "slug";

/// The `{purpose}` template placeholder.
const PURPOSE_PLACEHOLDER: &str = "purpose";

/// Why an inbound address, slug, purpose or template was rejected.
///
/// Messages never include a login token: an address that failed to parse may
/// still carry one, and these errors end up in logs and audit records.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InboundAddressError {
    /// A user slug was empty.
    #[error("user slug is empty")]
    EmptySlug,
    /// A user slug contained a character outside `[a-z0-9-]`.
    #[error("user slug contains {found:?}; slugs are limited to [a-z0-9-]")]
    InvalidSlug {
        /// The first offending character.
        found: char,
    },
    /// A purpose was empty.
    #[error("purpose is empty")]
    EmptyPurpose,
    /// A purpose name contained a character outside `[a-z0-9-]`.
    #[error("purpose contains {found:?}; purposes are limited to [a-z0-9-]")]
    InvalidPurpose {
        /// The first offending character.
        found: char,
    },
    /// A guessable purpose name collided with a credential-bearing purpose,
    /// which must be minted with a token instead.
    #[error("purpose {name:?} is reserved for credential-bearing addresses and needs a token")]
    ReservedPurpose {
        /// The reserved purpose name.
        name: String,
    },
    /// A credential-bearing purpose carried a missing or malformed token.
    #[error(
        "the {purpose:?} purpose needs a {LOGIN_TOKEN_LEN}-character base32hex token \
         (`{purpose}-<token>`)"
    )]
    InvalidToken {
        /// The credential-bearing purpose whose token was rejected.
        purpose: String,
    },
    /// The local part exceeds [`MAX_LOCAL_PART_LEN`] octets.
    #[error("local part is {length} octets; RFC 5321 allows at most {MAX_LOCAL_PART_LEN}")]
    LocalPartTooLong {
        /// The offending length in octets.
        length: usize,
    },
    /// The address has no `@`.
    #[error("address has no '@'")]
    MissingAt,
    /// The address is not on this deployment's inbound mail domain.
    #[error("address domain {found:?} is not the inbound mail domain {expected:?}")]
    DomainMismatch {
        /// The configured inbound mail domain.
        expected: String,
        /// The domain the address carried.
        found: String,
    },
    /// The local part does not start with the template's plus-addressing
    /// mailbox prefix.
    #[error("local part does not start with the mailbox prefix {expected:?}")]
    PrefixMismatch {
        /// The configured prefix (e.g. `agents+`).
        expected: String,
    },
    /// The template has a slug slot but the local part has no `.` separating
    /// slug and purpose.
    #[error("local part has no '.' separating the user slug from the purpose")]
    MissingSeparator,
    /// The template has a slug slot but no slug was supplied when minting.
    #[error("the address template has a {{slug}} placeholder but no user slug was given")]
    MissingSlug,
    /// A configured mail domain is not a valid DNS name.
    #[error("invalid inbound mail domain {domain:?}: {reason}")]
    InvalidDomain {
        /// The rejected domain (lowercased).
        domain: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// An address template is malformed.
    #[error("invalid inbound address template {template:?}: {reason}")]
    InvalidTemplate {
        /// The rejected template, as configured.
        template: String,
        /// Why it was rejected.
        reason: String,
    },
    /// Both `inbound-email.mail-domain` and `inbound-email.address-template`
    /// are set, so the address shape is ambiguous.
    #[error(
        "inbound-email.mail-domain and inbound-email.address-template are mutually \
         exclusive; set exactly one"
    )]
    ConflictingConfig,
}

impl From<InboundAddressError> for crate::Error {
    fn from(err: InboundAddressError) -> Self {
        crate::Error::Validation(err.to_string())
    }
}

/// Check that `value` is non-empty `[a-z0-9-]`, reporting the first offending
/// character through `invalid`. Shared by slugs and purpose names so the two
/// charsets cannot drift apart.
fn check_charset(
    value: &str,
    empty: InboundAddressError,
    invalid: fn(char) -> InboundAddressError,
) -> Result<(), InboundAddressError> {
    if value.is_empty() {
        return Err(empty);
    }
    match value.chars().find(|c| !matches!(c, 'a'..='z' | '0'..='9' | '-')) {
        Some(found) => Err(invalid(found)),
        None => Ok(()),
    }
}

/// A validated user slug: non-empty, `[a-z0-9-]`, stored lowercase.
///
/// Input is lowercased before validation, because address comparison is
/// case-insensitive: `UserSlug::new("Alice")` is the slug `alice`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UserSlug(String);

impl UserSlug {
    /// Validate and normalise a user slug.
    pub fn new(slug: &str) -> Result<Self, InboundAddressError> {
        let slug = slug.to_ascii_lowercase();
        check_charset(&slug, InboundAddressError::EmptySlug, |found| {
            InboundAddressError::InvalidSlug { found }
        })?;
        Ok(Self(slug))
    }

    /// The slug as it appears in an address.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UserSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for UserSlug {
    type Err = InboundAddressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// A secret, high-entropy token embedded in a credential-bearing purpose.
///
/// `Debug` redacts the value: the token is what makes the address unguessable,
/// so it must not leak through incidental logging
/// (`specs/Email-Login-Link-Forwarding.md` §"Threat model").
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LoginToken(String);

impl LoginToken {
    /// Mint a fresh token: [`LOGIN_TOKEN_BYTES`] bytes from the thread-local
    /// CSPRNG, base32hex-encoded (lowercase, no padding).
    pub fn generate() -> Self {
        let mut bytes = [0u8; LOGIN_TOKEN_BYTES];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(data_encoding::BASE32_DNSSEC.encode(&bytes))
    }

    /// Validate an encoded token taken from an address. The input must already
    /// be lowercase; it must decode to exactly [`LOGIN_TOKEN_BYTES`] bytes, which
    /// also rejects non-canonical trailing bits.
    fn parse(encoded: &str, purpose: &str) -> Result<Self, InboundAddressError> {
        let invalid = || InboundAddressError::InvalidToken {
            purpose: purpose.to_string(),
        };
        if encoded.len() != LOGIN_TOKEN_LEN {
            return Err(invalid());
        }
        match data_encoding::BASE32_DNSSEC.decode(encoded.as_bytes()) {
            Ok(bytes) if bytes.len() == LOGIN_TOKEN_BYTES => Ok(Self(encoded.to_string())),
            _ => Err(invalid()),
        }
    }

    /// The encoded token. Callers handle it as a secret.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LoginToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginToken(<redacted>)")
    }
}

/// What an inbound address is for — the `{purpose}` part of the local part.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Purpose {
    /// A guessable purpose such as `manager`. Handlers for these must also
    /// authenticate the sender (allowlist, DKIM/DMARC).
    Named(String),
    /// The credential-bearing login purpose, `login-<token>`, handled by the
    /// single-use correlation engine ([`crate::email_link`]).
    Login(LoginToken),
}

impl Purpose {
    /// A guessable purpose. The name is lowercased and must be `[a-z0-9-]`; the
    /// credential-bearing names (`login`, `login-…`) are refused so a
    /// credential purpose can never be minted without its token.
    pub fn named(name: &str) -> Result<Self, InboundAddressError> {
        let name = name.to_ascii_lowercase();
        check_charset(&name, InboundAddressError::EmptyPurpose, |found| {
            InboundAddressError::InvalidPurpose { found }
        })?;
        if is_login_purpose(&name) {
            return Err(InboundAddressError::ReservedPurpose { name });
        }
        Ok(Self::Named(name))
    }

    /// A login purpose with a freshly minted token.
    pub fn fresh_login() -> Self {
        Self::Login(LoginToken::generate())
    }

    /// Parse the purpose part of a local part (case-insensitive).
    pub fn parse(purpose: &str) -> Result<Self, InboundAddressError> {
        let purpose = purpose.to_ascii_lowercase();
        if is_login_purpose(&purpose) {
            let token = purpose
                .strip_prefix(LOGIN_PURPOSE)
                .and_then(|rest| rest.strip_prefix('-'))
                .unwrap_or_default();
            return LoginToken::parse(token, LOGIN_PURPOSE).map(Self::Login);
        }
        Self::named(&purpose)
    }

    /// The purpose name without its token (`manager`, `login`).
    pub fn name(&self) -> &str {
        match self {
            Self::Named(name) => name,
            Self::Login(_) => LOGIN_PURPOSE,
        }
    }

    /// The secret token of a credential-bearing purpose.
    pub fn token(&self) -> Option<&LoginToken> {
        match self {
            Self::Named(_) => None,
            Self::Login(token) => Some(token),
        }
    }
}

/// Whether a (lowercase) purpose string belongs to the login purpose family:
/// exactly `login`, or `login-` followed by anything.
fn is_login_purpose(purpose: &str) -> bool {
    purpose
        .strip_prefix(LOGIN_PURPOSE)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

impl fmt::Display for Purpose {
    /// Renders the purpose as it appears in the local part, **including** a
    /// login token.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => f.write_str(name),
            Self::Login(token) => write!(f, "{LOGIN_PURPOSE}-{}", token.as_str()),
        }
    }
}

/// An inbound address decomposed by [`AddressTemplate::parse`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedInboundAddress {
    /// The user slug, or `None` under a slug-less template.
    pub slug: Option<UserSlug>,
    /// The purpose, with its token when credential-bearing.
    pub purpose: Purpose,
}

impl ParsedInboundAddress {
    /// The purpose name without its token.
    pub fn purpose_name(&self) -> &str {
        self.purpose.name()
    }

    /// The secret token, when the purpose is credential-bearing.
    pub fn token(&self) -> Option<&LoginToken> {
        self.purpose.token()
    }
}

/// Where a deployment's inbound addresses live: an optional plus-addressing
/// mailbox prefix, an optional `{slug}.` slot, the `{purpose}`, and the mail
/// domain.
///
/// Template grammar (case-insensitive; stored lowercase):
///
/// ```text
/// template := [ mailbox "+" ] [ "{slug}." ] "{purpose}" "@" domain
/// mailbox  := [a-z0-9_-] runs separated by single dots
/// domain   := DNS name of [a-z0-9-] labels (IDNs in their A-label form)
/// ```
///
/// So the accepted variants are exactly those of the spec:
/// `{slug}.{purpose}@ah.example.com`, `{purpose}@ah.example.com` (single-user,
/// slug-less) and `agents+{slug}.{purpose}@example.com` (plus-addressing on an
/// existing mailbox; `agents+{purpose}@example.com` combines both). Any other
/// literal text, an unknown placeholder, or a `{purpose}` that is missing or not
/// last in the local part is refused.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AddressTemplate {
    /// The plus-addressing prefix including its trailing `+`, or empty.
    mailbox_prefix: String,
    /// Whether local parts carry a `{slug}.` slot.
    with_slug: bool,
    /// The mail domain, lowercase.
    domain: String,
}

/// One lexical piece of a template's local part.
#[derive(Debug, PartialEq, Eq)]
enum TemplatePiece<'a> {
    Literal(&'a str),
    Slug,
    Purpose,
}

impl AddressTemplate {
    /// The hosted-platform shape: `{slug}.{purpose}@<mail_domain>`.
    pub fn for_mail_domain(mail_domain: &str) -> Result<Self, InboundAddressError> {
        Ok(Self {
            mailbox_prefix: String::new(),
            with_slug: true,
            domain: validate_domain(mail_domain)?,
        })
    }

    /// Parse a template such as `"agents+{slug}.{purpose}@example.com"`.
    pub fn parse_template(template: &str) -> Result<Self, InboundAddressError> {
        let invalid = |reason: &str| InboundAddressError::InvalidTemplate {
            template: template.to_string(),
            reason: reason.to_string(),
        };
        let normalized = template.to_ascii_lowercase();
        let (local, domain) = normalized
            .rsplit_once('@')
            .ok_or_else(|| invalid("missing '@' before the mail domain"))?;
        if local.contains('@') {
            return Err(invalid("more than one '@'"));
        }
        if domain.contains(['{', '}']) {
            return Err(invalid("placeholders are not allowed in the mail domain"));
        }
        let domain = validate_domain(domain)?;

        let pieces = lex_template(local).map_err(|reason| invalid(&reason))?;
        let count = |wanted: &TemplatePiece<'_>| pieces.iter().filter(|p| *p == wanted).count();
        match count(&TemplatePiece::Purpose) {
            0 => return Err(invalid("missing the {purpose} placeholder")),
            1 => {}
            _ => return Err(invalid("{purpose} appears more than once")),
        }
        if count(&TemplatePiece::Slug) > 1 {
            return Err(invalid("{slug} appears more than once"));
        }
        // `{purpose}` closes the local part: nothing may follow it.
        let Some((TemplatePiece::Purpose, before)) = pieces.split_last() else {
            return Err(invalid("{purpose} must end the local part"));
        };
        let (prefix, with_slug) = match before {
            [] => ("", false),
            [TemplatePiece::Literal(prefix)] => (*prefix, false),
            [TemplatePiece::Slug, TemplatePiece::Literal(".")] => ("", true),
            [
                TemplatePiece::Literal(prefix),
                TemplatePiece::Slug,
                TemplatePiece::Literal("."),
            ] => (*prefix, true),
            _ if count(&TemplatePiece::Slug) == 1 => {
                return Err(invalid(
                    "{slug} must be followed directly by '.' and then {purpose}",
                ));
            }
            _ => return Err(invalid("unexpected text before {purpose}")),
        };
        if !prefix.is_empty() && !is_plus_mailbox_prefix(prefix) {
            return Err(invalid(
                "literal text before the placeholders must be a plus-addressing mailbox \
                 prefix such as 'agents+'",
            ));
        }
        Ok(Self {
            mailbox_prefix: prefix.to_string(),
            with_slug,
            domain,
        })
    }

    /// Build the template from the `[inbound-email]` configuration section.
    ///
    /// Returns `Ok(None)` when neither key is set (the deployment has no inbound
    /// mailboxes) and [`InboundAddressError::ConflictingConfig`] when both are.
    pub fn from_config(config: &InboundEmailConfig) -> Result<Option<Self>, InboundAddressError> {
        match (&config.mail_domain, &config.address_template) {
            (Some(_), Some(_)) => Err(InboundAddressError::ConflictingConfig),
            (Some(domain), None) => Self::for_mail_domain(domain).map(Some),
            (None, Some(template)) => Self::parse_template(template).map(Some),
            (None, None) => Ok(None),
        }
    }

    /// Build the template from a resolved `config-core` configuration (the
    /// `inbound-email` section), mirroring
    /// [`crate::config::CredentialsConfig::from_resolved_config`]. An absent
    /// (or JSON `null`) section yields `Ok(None)`; a malformed one is a
    /// configuration error rather than a silent default.
    pub fn from_resolved_config(resolved_json: &serde_json::Value) -> crate::Result<Option<Self>> {
        let Some(section) = resolved_json.get("inbound-email").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let config: InboundEmailConfig = serde_json::from_value(section.clone())
            .map_err(|e| crate::Error::Config(format!("inbound-email: {e}")))?;
        Self::from_config(&config).map_err(|e| crate::Error::Config(e.to_string()))
    }

    /// Whether local parts carry a `{slug}.` slot.
    pub fn has_slug(&self) -> bool {
        self.with_slug
    }

    /// The mail domain (lowercase).
    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// The plus-addressing mailbox prefix including its trailing `+`, or `""`.
    pub fn mailbox_prefix(&self) -> &str {
        &self.mailbox_prefix
    }

    /// Mint the address for `slug` and `purpose`.
    ///
    /// A slug-less template ignores `slug` (a single-user deployment drops it,
    /// so callers need not know the deployment's shape); a template with a slug
    /// slot requires one. Fails when the local part would exceed
    /// [`MAX_LOCAL_PART_LEN`] octets.
    pub fn render(
        &self,
        slug: Option<&UserSlug>,
        purpose: &Purpose,
    ) -> Result<String, InboundAddressError> {
        let mut local = self.mailbox_prefix.clone();
        if self.with_slug {
            let slug = slug.ok_or(InboundAddressError::MissingSlug)?;
            local.push_str(slug.as_str());
            local.push('.');
        }
        local.push_str(&purpose.to_string());
        if local.len() > MAX_LOCAL_PART_LEN {
            return Err(InboundAddressError::LocalPartTooLong {
                length: local.len(),
            });
        }
        Ok(format!("{local}@{}", self.domain))
    }

    /// Parse an envelope recipient into its slug, purpose and token.
    ///
    /// Comparison is case-insensitive. The address must be on this template's
    /// domain, start with its mailbox prefix, and fit the 64-octet local-part
    /// limit; the slug and purpose must satisfy their charsets.
    pub fn parse(&self, address: &str) -> Result<ParsedInboundAddress, InboundAddressError> {
        let address = address.to_ascii_lowercase();
        let (local, domain) = address.rsplit_once('@').ok_or(InboundAddressError::MissingAt)?;
        if domain != self.domain {
            return Err(InboundAddressError::DomainMismatch {
                expected: self.domain.clone(),
                found: domain.to_string(),
            });
        }
        if local.len() > MAX_LOCAL_PART_LEN {
            return Err(InboundAddressError::LocalPartTooLong {
                length: local.len(),
            });
        }
        let rest = local.strip_prefix(self.mailbox_prefix.as_str()).ok_or_else(|| {
            InboundAddressError::PrefixMismatch {
                expected: self.mailbox_prefix.clone(),
            }
        })?;
        let (slug, purpose) = if self.with_slug {
            // Slugs cannot contain '.', so the first '.' is the separator.
            let (slug, purpose) =
                rest.split_once('.').ok_or(InboundAddressError::MissingSeparator)?;
            (Some(UserSlug::new(slug)?), purpose)
        } else {
            (None, rest)
        };
        Ok(ParsedInboundAddress {
            slug,
            purpose: Purpose::parse(purpose)?,
        })
    }
}

impl fmt::Display for AddressTemplate {
    /// Renders the template in its configuration form.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.mailbox_prefix)?;
        if self.with_slug {
            write!(f, "{{{SLUG_PLACEHOLDER}}}.")?;
        }
        write!(f, "{{{PURPOSE_PLACEHOLDER}}}@{}", self.domain)
    }
}

impl FromStr for AddressTemplate {
    type Err = InboundAddressError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_template(s)
    }
}

/// Split a template local part into literal text and placeholders. Returns a
/// human-readable reason on malformed braces or an unknown placeholder.
fn lex_template(local: &str) -> Result<Vec<TemplatePiece<'_>>, String> {
    let mut pieces = Vec::new();
    let mut rest = local;
    while !rest.is_empty() {
        match rest.find(['{', '}']) {
            None => {
                pieces.push(TemplatePiece::Literal(rest));
                break;
            }
            Some(at) => {
                if at > 0 {
                    pieces.push(TemplatePiece::Literal(&rest[..at]));
                }
                let tail = &rest[at..];
                if tail.starts_with('}') {
                    return Err("unmatched '}'".to_string());
                }
                let close = tail.find('}').ok_or_else(|| "unclosed '{'".to_string())?;
                let name = &tail[1..close];
                pieces.push(match name {
                    SLUG_PLACEHOLDER => TemplatePiece::Slug,
                    PURPOSE_PLACEHOLDER => TemplatePiece::Purpose,
                    other => {
                        return Err(format!(
                            "unknown placeholder {{{other}}}; only {{slug}} and {{purpose}} \
                             are supported"
                        ));
                    }
                });
                rest = &tail[close + 1..];
            }
        }
    }
    Ok(pieces)
}

/// Whether `prefix` is `<mailbox>+`: a non-empty mailbox of `[a-z0-9_-]` runs
/// separated by single dots (an RFC 5322 dot-atom restricted to a safe subset),
/// followed by the RFC 5233 sub-address separator.
fn is_plus_mailbox_prefix(prefix: &str) -> bool {
    let Some(mailbox) = prefix.strip_suffix('+') else {
        return false;
    };
    !mailbox.is_empty()
        && mailbox.split('.').all(|run| {
            !run.is_empty() && run.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
        })
}

/// Validate a mail domain as a DNS host name and return it lowercased.
fn validate_domain(domain: &str) -> Result<String, InboundAddressError> {
    let domain = domain.to_ascii_lowercase();
    let invalid = |reason| InboundAddressError::InvalidDomain {
        domain: domain.clone(),
        reason,
    };
    if domain.is_empty() {
        return Err(invalid("the domain is empty"));
    }
    if domain.len() > MAX_DOMAIN_LEN {
        return Err(invalid("the domain is longer than 253 octets"));
    }
    for label in domain.split('.') {
        if label.is_empty() {
            return Err(invalid("the domain has an empty label"));
        }
        if label.len() > MAX_DOMAIN_LABEL_LEN {
            return Err(invalid("a label is longer than 63 octets"));
        }
        if !label.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-')) {
            return Err(invalid("labels are limited to [a-z0-9-]"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(invalid("a label starts or ends with '-'"));
        }
    }
    Ok(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexer_splits_literals_and_placeholders() {
        assert_eq!(
            lex_template("agents+{slug}.{purpose}").unwrap(),
            vec![
                TemplatePiece::Literal("agents+"),
                TemplatePiece::Slug,
                TemplatePiece::Literal("."),
                TemplatePiece::Purpose,
            ]
        );
        assert!(lex_template("{purpose").unwrap_err().contains("unclosed"));
        assert!(lex_template("purpose}").unwrap_err().contains("unmatched"));
    }

    #[test]
    fn plus_mailbox_prefix_shape() {
        assert!(is_plus_mailbox_prefix("agents+"));
        assert!(is_plus_mailbox_prefix("ops.agents_1-x+"));
        assert!(!is_plus_mailbox_prefix("agents"));
        assert!(!is_plus_mailbox_prefix("+"));
        assert!(!is_plus_mailbox_prefix(".agents+"));
        assert!(!is_plus_mailbox_prefix("a..b+"));
        assert!(!is_plus_mailbox_prefix("a+b+"));
    }

    #[test]
    fn domain_validation() {
        assert_eq!(
            validate_domain("Mail.Example.COM").unwrap(),
            "mail.example.com"
        );
        assert!(validate_domain("").is_err());
        assert!(validate_domain("a..b").is_err());
        assert!(validate_domain("-a.example").is_err());
        assert!(validate_domain("a_b.example").is_err());
        assert!(validate_domain(&format!("{}.example", "a".repeat(64))).is_err());
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sender authentication for inbound mail: DKIM verification
//! ([RFC 6376](https://www.rfc-editor.org/rfc/rfc6376)) and DMARC identifier
//! alignment ([RFC 7489](https://www.rfc-editor.org/rfc/rfc7489)).
//!
//! This is the shared downstream step of every inbound-mail backend that
//! hands Agent Harbor the raw RFC 5322 message: the provider-neutral inbound
//! message API, and the relay / IMAP sources when they move onto the same path
//! (`specs/Communication-Channels.md` §"Inbound email: agent mailboxes").
//! Agent Harbor verifies DKIM itself rather than trusting an upstream
//! provider's verdict, because forwarders and adapters are not trusted to
//! assert who sent a message.
//!
//! # Policy
//!
//! A message is **authenticated** when
//!
//! 1. its header section has exactly one `From:` field naming exactly one
//!    mailbox with a domain (the RFC5322.From domain DMARC authenticates,
//!    [RFC 7489 §6.6.1](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.1)),
//!    and
//! 2. at least one `DKIM-Signature` whose `d=` domain is *aligned* with that
//!    domain verifies.
//!
//! The authenticated identity is the `From:` domain. SPF plays no part: mail
//! reaches Agent Harbor through forwarders and adapters, so neither the
//! connecting IP nor the envelope sender belongs to the author, and DMARC can
//! pass only through aligned DKIM.
//!
//! A passing signature with a body-length tag (`l=`) covers only a prefix of
//! the body, so whatever follows it is unauthenticated. Such a message is
//! still `Authenticated` (it passes DKIM and DMARC and is never dropped on
//! `p=reject`), flagged `body_length_limited`, and
//! [`MailAuthentication::authenticated_domain`] — the identity handlers trust
//! — is `None` for it.
//!
//! Alignment follows the domain's DMARC `adkim=` tag: relaxed when the domain
//! publishes no policy, strict when the policy lookup failed transiently (an
//! `adkim=s` cannot be ruled out). Strict alignment requires `d=` to equal the
//! `From:` domain.
//!
//! Relaxed alignment is defined over organizational domains
//! ([RFC 7489 §3.2](https://www.rfc-editor.org/rfc/rfc7489#section-3.2)),
//! which takes a public-suffix list to compute. Without one, this
//! implementation accepts only the subset that cannot let one party
//! authenticate as another: `d=` equals the `From:` domain, or is a parent of
//! it with at least two labels. Whoever controls a parent zone can delegate the
//! child to itself and sign it with strict alignment anyway, so this grants a
//! signer nothing it does not already hold. The opposite direction is **not**
//! accepted: a subdomain may belong to someone else when the `From:` domain is
//! a public suffix (`user.duckdns.org` signing for `duckdns.org`, a customer
//! bucket under a hosting domain), and accepting it would let that party
//! authenticate as the parent. Sibling subdomains are not aligned either.
//!
//! The subset is narrower than DMARC, so a message left unauthenticated here
//! may still pass DMARC at a receiver with a public-suffix list (a Mailgun-style
//! `d=mg.example.com` signing `From: …@example.com`). Such a message must not
//! be dropped on a guess: when a signature's `d=` shares the `From:` domain's
//! last two labels without being accepted as aligned, or the message carries
//! more signatures than are evaluated, a `p=reject` disposition is lowered to
//! `quarantine` (delivered, marked unauthenticated).
//!
//! The DMARC policy is discovered at `_dmarc.<From domain>` and, when none is
//! published there, by walking up the parent domains (the DNS tree walk of
//! DMARCbis, `draft-ietf-dmarc-dmarcbis` §4.10, bounded to
//! [`MAX_DMARC_TREE_WALK`] queries); a record found at a parent applies its
//! `sp=` action. An unauthenticated message carries the disposition the policy
//! asks for ([`DmarcVerdict`]): `Reject` messages are dropped by the caller,
//! everything else is delivered marked unauthenticated, and handlers that act
//! on mail (login links, sender-allowlisted purposes) refuse unauthenticated
//! messages.
//!
//! A transient DNS failure while fetching an aligned signature's key, when no
//! other aligned signature passed, is reported as
//! [`MailAuthError::TempError`] so the caller can ask the sender to retry
//! (RFC 6376 §6.1.2 TEMPFAIL) instead of downgrading the message.

use std::sync::Arc;

use cfdkim::dns::Lookup;
use mailparse::{MailAddr, MailHeaderMap};

use super::client::EmailError;
use super::dkim::{DkimDomainOutcome, verify_signatures_for_domain};
use super::dmarc::{
    DmarcAlignment, DmarcLookup, DmarcOverride, DmarcPolicy, DmarcVerdict, evaluate_dmarc_verdict,
    lookup_dmarc_record,
};

/// The most `DKIM-Signature` header fields a message may carry for them to be
/// evaluated. RFC 6376 §6.1 lets a verifier limit the signatures it evaluates.
/// `cfdkim` fetches a key and hashes the whole body for every signature of a
/// domain, so a message with more fields than this is not evaluated at all
/// ([`UnauthenticatedReason::TooManyDkimSignatures`]) rather than costing an
/// attacker-chosen number of DNS queries and body hashes.
pub const MAX_DKIM_SIGNATURES: usize = 8;

/// The most `_dmarc` TXT queries one policy discovery makes (the From domain
/// plus its parents), matching the DMARCbis tree-walk bound.
pub const MAX_DMARC_TREE_WALK: usize = 8;

/// The verdict of verifying the signatures of one aligned signing domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DkimSignatureCheck {
    /// The signature's `d=` domain (lowercase).
    pub domain: String,
    /// The verification outcome.
    pub outcome: DkimCheckOutcome,
}

/// Outcome of one [`DkimSignatureCheck`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DkimCheckOutcome {
    /// A signature for the domain verified.
    Pass,
    /// Every signature for the domain failed; the reason is diagnostic text
    /// (never message content).
    Fail(String),
    /// The key could not be fetched because DNS failed transiently.
    TempError(String),
}

/// Where a DMARC policy was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDmarcPolicy {
    /// The domain whose `_dmarc` record published the policy: the From domain
    /// itself or one of its parents.
    pub record_domain: String,
    /// The published policy.
    pub policy: DmarcPolicy,
}

/// Why a message is not authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnauthenticatedReason {
    /// The header section does not have exactly one `From:` field naming
    /// exactly one mailbox with a domain.
    NoSingleFromDomain,
    /// The message carries no `DKIM-Signature` header field.
    NoDkimSignature,
    /// No `DKIM-Signature` names a domain aligned with the `From:` domain.
    NoAlignedDkimSignature,
    /// Aligned signatures are present and none verified (for example, the
    /// body or a signed header was altered after signing).
    AlignedDkimFailed,
    /// The message carries more than [`MAX_DKIM_SIGNATURES`]
    /// `DKIM-Signature` fields; none was evaluated.
    TooManyDkimSignatures,
}

impl UnauthenticatedReason {
    /// A stable, lowercase identifier for logs and audit records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoSingleFromDomain => "no_single_from_domain",
            Self::NoDkimSignature => "no_dkim_signature",
            Self::NoAlignedDkimSignature => "no_aligned_dkim_signature",
            Self::AlignedDkimFailed => "aligned_dkim_failed",
            Self::TooManyDkimSignatures => "too_many_dkim_signatures",
        }
    }
}

/// The authentication verdict for a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailAuthVerdict {
    /// An aligned DKIM signature verified; `domain` is the authenticated
    /// RFC5322.From domain (lowercase).
    Authenticated {
        /// The authenticated From domain.
        domain: String,
        /// Whether a signature of the passing signing domain carries a
        /// body-length tag (`l=`,
        /// [RFC 6376 §3.5](https://www.rfc-editor.org/rfc/rfc6376#section-3.5)).
        /// Such a signature covers only a prefix of the body, so content
        /// after it may have been appended by anyone who relayed the message
        /// ([RFC 6376 §8.2](https://www.rfc-editor.org/rfc/rfc6376#section-8.2)).
        /// The message still passes DKIM and DMARC (it is not dropped on
        /// `p=reject`), but [`MailAuthentication::authenticated_domain`] does
        /// not vouch for it.
        body_length_limited: bool,
    },
    /// The message is not authenticated.
    Unauthenticated {
        /// Why.
        reason: UnauthenticatedReason,
        /// What the From domain's DMARC policy asks a receiver to do with
        /// it. [`DmarcVerdict::Pass`] when no policy applies (no From domain,
        /// no published record, or `p=none`, which is also what `pct=`
        /// sampling leaves of `p=quarantine`). It never makes the message
        /// authenticated.
        disposition: DmarcVerdict,
    },
}

/// The full result of [`InboundMailAuthenticator::authenticate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailAuthentication {
    /// The RFC5322.From domain (lowercase), when the message has exactly one.
    pub from_domain: Option<String>,
    /// The checks of the aligned signing domains, in header order.
    pub dkim: Vec<DkimSignatureCheck>,
    /// The From domain's DMARC policy, when one was found.
    pub dmarc_policy: Option<DiscoveredDmarcPolicy>,
    /// The alignment mode that was applied.
    pub alignment: DmarcAlignment,
    /// The verdict.
    pub verdict: MailAuthVerdict,
}

impl MailAuthentication {
    /// The From domain authenticated over the **whole** message, or `None`
    /// when the message is not authenticated or its passing signature covers
    /// only a prefix of the body (`l=`, see
    /// [`MailAuthVerdict::Authenticated::body_length_limited`]). This is the
    /// value `email_link::InboundEmail::authenticated_domain` carries, and the
    /// only one a handler that acts on message content may trust.
    pub fn authenticated_domain(&self) -> Option<&str> {
        match &self.verdict {
            MailAuthVerdict::Authenticated {
                domain,
                body_length_limited: false,
            } => Some(domain),
            MailAuthVerdict::Authenticated { .. } | MailAuthVerdict::Unauthenticated { .. } => None,
        }
    }

    /// A stable, lowercase label of the verdict for logs and audit records:
    /// `authenticated`, `body_length_limited` or `unauthenticated`.
    pub fn verdict_label(&self) -> &'static str {
        match &self.verdict {
            MailAuthVerdict::Authenticated {
                body_length_limited: false,
                ..
            } => "authenticated",
            MailAuthVerdict::Authenticated { .. } => "body_length_limited",
            MailAuthVerdict::Unauthenticated { .. } => "unauthenticated",
        }
    }

    /// Whether the message passed DKIM only through a signature limited to a
    /// prefix of the body (`l=`).
    pub fn body_length_limited(&self) -> bool {
        matches!(
            self.verdict,
            MailAuthVerdict::Authenticated {
                body_length_limited: true,
                ..
            }
        )
    }

    /// Whether the From domain's DMARC policy asks for the message to be
    /// rejected.
    pub fn dmarc_rejects(&self) -> bool {
        matches!(
            self.verdict,
            MailAuthVerdict::Unauthenticated {
                disposition: DmarcVerdict::Reject,
                ..
            }
        )
    }
}

/// Errors from [`InboundMailAuthenticator::authenticate`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MailAuthError {
    /// The bytes are not a parseable RFC 5322 message with a header section.
    #[error("malformed message: {0}")]
    Malformed(String),
    /// Verification could not complete because DNS failed transiently; the
    /// message should be retried later.
    #[error("temporary authentication failure: {0}")]
    TempError(String),
}

/// Verifies DKIM and DMARC alignment for raw inbound messages.
///
/// DNS is behind [`cfdkim::dns::Lookup`], the TXT-lookup seam DKIM key
/// retrieval already uses: production builds it from the system resolver
/// ([`Self::with_system_dns`]); tests answer from fixture records.
#[derive(Clone)]
pub struct InboundMailAuthenticator {
    resolver: Arc<dyn Lookup>,
}

impl std::fmt::Debug for InboundMailAuthenticator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboundMailAuthenticator").finish_non_exhaustive()
    }
}

impl InboundMailAuthenticator {
    /// An authenticator answering DNS through `resolver`.
    pub fn new(resolver: Arc<dyn Lookup>) -> Self {
        Self { resolver }
    }

    /// An authenticator using the system DNS configuration.
    pub fn with_system_dns() -> Result<Self, EmailError> {
        let resolver = trust_dns_resolver::TokioAsyncResolver::tokio_from_system_conf()
            .map_err(|e| EmailError::Invalid(format!("DNS resolver init: {e}")))?;
        Ok(Self::new(cfdkim::dns::from_tokio_resolver(resolver)))
    }

    /// An authenticator for a host without a usable DNS configuration: every
    /// lookup fails transiently with `reason`, so every message that needs a
    /// key is reported as [`MailAuthError::TempError`] (and retried by its
    /// sender) instead of being downgraded to unauthenticated.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::new(Arc::new(UnavailableDns {
            reason: reason.into(),
        }))
    }

    /// Authenticate `raw`, an RFC 5322 message exactly as received.
    pub async fn authenticate(&self, raw: &[u8]) -> Result<MailAuthentication, MailAuthError> {
        let parsed =
            mailparse::parse_mail(raw).map_err(|e| MailAuthError::Malformed(e.to_string()))?;
        if parsed.headers.is_empty() {
            return Err(MailAuthError::Malformed(
                "the message has no header fields".to_string(),
            ));
        }

        let Some(from_domain) = single_from_domain(&parsed) else {
            return Ok(MailAuthentication {
                from_domain: None,
                dkim: Vec::new(),
                dmarc_policy: None,
                alignment: DmarcAlignment::Relaxed,
                verdict: MailAuthVerdict::Unauthenticated {
                    reason: UnauthenticatedReason::NoSingleFromDomain,
                    disposition: DmarcVerdict::Pass,
                },
            });
        };

        let (dmarc_policy, alignment) = match self.discover_dmarc_policy(&from_domain).await {
            PolicyDiscovery::Found(found) => {
                let alignment = found.policy.adkim;
                (Some(found), alignment)
            }
            PolicyDiscovery::NotFound => (None, DmarcAlignment::Relaxed),
            // Without the record, `adkim=s` cannot be ruled out: align
            // strictly so a transient failure never widens what passes.
            PolicyDiscovery::TempError => (None, DmarcAlignment::Strict),
        };

        if parsed.headers.get_all_headers("DKIM-Signature").len() > MAX_DKIM_SIGNATURES {
            return Ok(unauthenticated(
                from_domain,
                Vec::new(),
                dmarc_policy,
                alignment,
                UnauthenticatedReason::TooManyDkimSignatures,
                true,
            ));
        }

        let signing_domains = signing_domains(&parsed);
        let aligned: Vec<String> = signing_domains
            .iter()
            .filter(|d| is_aligned(d, &from_domain, alignment))
            .cloned()
            .collect();
        // A signer this implementation does not align, but which a receiver
        // with a public-suffix list might (module documentation).
        let alignment_uncertain = alignment == DmarcAlignment::Relaxed
            && signing_domains.iter().any(|d| {
                !is_aligned(d, &from_domain, alignment)
                    && may_share_organizational_domain(d, &from_domain)
            });

        let mut checks = Vec::with_capacity(aligned.len());
        for domain in aligned {
            let outcome =
                match verify_signatures_for_domain(&parsed, &domain, Arc::clone(&self.resolver))
                    .await
                {
                    DkimDomainOutcome::Pass => DkimCheckOutcome::Pass,
                    DkimDomainOutcome::Fail(reason) => DkimCheckOutcome::Fail(reason),
                    DkimDomainOutcome::TempError(reason) => DkimCheckOutcome::TempError(reason),
                    // The domain was taken from a DKIM-Signature header, so
                    // "no signature" means none of them was usable.
                    DkimDomainOutcome::NoSignature => {
                        DkimCheckOutcome::Fail("no usable signature".to_string())
                    }
                };
            let passed = outcome == DkimCheckOutcome::Pass;
            checks.push(DkimSignatureCheck { domain, outcome });
            if passed {
                break;
            }
        }

        if let Some(passed) = checks.iter().find(|c| c.outcome == DkimCheckOutcome::Pass) {
            let body_length_limited = signs_body_prefix_only(&parsed, &passed.domain);
            return Ok(MailAuthentication {
                from_domain: Some(from_domain.clone()),
                dkim: checks,
                dmarc_policy,
                alignment,
                verdict: MailAuthVerdict::Authenticated {
                    domain: from_domain,
                    body_length_limited,
                },
            });
        }
        if let Some(temp) = checks.iter().find_map(|c| match &c.outcome {
            DkimCheckOutcome::TempError(reason) => Some(reason.clone()),
            _ => None,
        }) {
            return Err(MailAuthError::TempError(temp));
        }

        let reason = if signing_domains.is_empty() {
            UnauthenticatedReason::NoDkimSignature
        } else if checks.is_empty() {
            UnauthenticatedReason::NoAlignedDkimSignature
        } else {
            UnauthenticatedReason::AlignedDkimFailed
        };
        Ok(unauthenticated(
            from_domain,
            checks,
            dmarc_policy,
            alignment,
            reason,
            alignment_uncertain,
        ))
    }

    /// Find the DMARC policy that governs `from_domain`: its own record, else
    /// the nearest parent's. A transient failure ends the walk: the message is
    /// then judged by strictly aligned DKIM alone and, if unauthenticated, is
    /// delivered marked as such rather than rejected on a guess.
    async fn discover_dmarc_policy(&self, from_domain: &str) -> PolicyDiscovery {
        let mut domain = from_domain;
        for _ in 0..MAX_DMARC_TREE_WALK {
            match lookup_dmarc_record(domain, self.resolver.as_ref()).await {
                DmarcLookup::Found(policy) => {
                    return PolicyDiscovery::Found(DiscoveredDmarcPolicy {
                        record_domain: domain.to_string(),
                        policy,
                    });
                }
                DmarcLookup::TempError(reason) => {
                    tracing::debug!(domain, reason, "DMARC policy lookup failed transiently");
                    return PolicyDiscovery::TempError;
                }
                DmarcLookup::NotFound => {}
            }
            // Walk to the parent, but never query a single-label name (a TLD).
            match domain.split_once('.') {
                Some((_, parent)) if parent.contains('.') => domain = parent,
                _ => return PolicyDiscovery::NotFound,
            }
        }
        PolicyDiscovery::NotFound
    }
}

/// Outcome of [`InboundMailAuthenticator::discover_dmarc_policy`].
enum PolicyDiscovery {
    /// A policy governs the From domain.
    Found(DiscoveredDmarcPolicy),
    /// Neither the From domain nor a parent publishes a policy.
    NotFound,
    /// A lookup failed transiently; whether a policy exists is unknown.
    TempError,
}

/// The result for a message that is not authenticated. The disposition is
/// what the governing policy asks for (`sp=` when the record was found at a
/// parent); `uncertain` lowers a `reject` to `quarantine` because DMARC might
/// pass the message where this implementation cannot tell (module
/// documentation).
fn unauthenticated(
    from_domain: String,
    checks: Vec<DkimSignatureCheck>,
    dmarc_policy: Option<DiscoveredDmarcPolicy>,
    alignment: DmarcAlignment,
    reason: UnauthenticatedReason,
    uncertain: bool,
) -> MailAuthentication {
    let disposition = match &dmarc_policy {
        Some(found) => {
            let effective = if found.record_domain == from_domain {
                found.policy.clone()
            } else {
                found.policy.for_subdomain()
            };
            match evaluate_dmarc_verdict(false, &effective, DmarcOverride::Enforce) {
                DmarcVerdict::Reject if uncertain => DmarcVerdict::Quarantine,
                verdict => verdict,
            }
        }
        None => DmarcVerdict::Pass,
    };
    MailAuthentication {
        from_domain: Some(from_domain),
        dkim: checks,
        dmarc_policy,
        alignment,
        verdict: MailAuthVerdict::Unauthenticated {
            reason,
            disposition,
        },
    }
}

/// DNS stand-in behind [`InboundMailAuthenticator::unavailable`].
struct UnavailableDns {
    reason: String,
}

impl Lookup for UnavailableDns {
    fn lookup_txt<'a>(
        &'a self,
        _name: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<Vec<String>, cfdkim::DKIMError>> {
        let reason = self.reason.clone();
        Box::pin(async move { Err(cfdkim::DKIMError::KeyUnavailable(reason)) })
    }
}

/// The RFC5322.From domain, when the header section has exactly one `From:`
/// field naming exactly one mailbox whose address has a non-empty domain.
fn single_from_domain(parsed: &mailparse::ParsedMail<'_>) -> Option<String> {
    let from_headers = parsed.headers.get_all_headers("From");
    let [from] = from_headers.as_slice() else {
        return None;
    };
    let addresses = mailparse::addrparse_header(from).ok()?;
    let [MailAddr::Single(mailbox)] = addresses.as_slice() else {
        return None;
    };
    let (_, domain) = mailbox.addr.rsplit_once('@')?;
    normalize_domain(domain)
}

/// Lowercase a DNS domain, drop one trailing dot, and refuse anything that is
/// not a plausible host name (empty labels, characters outside LDH).
fn normalize_domain(domain: &str) -> Option<String> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let plausible = !domain.is_empty()
        && domain.len() <= 253
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    plausible.then_some(domain)
}

/// The distinct `d=` domains of the first [`MAX_DKIM_SIGNATURES`]
/// `DKIM-Signature` header fields, in header order (the caller has already
/// refused messages with more). Signatures whose tag list does not parse or has
/// no `d=` are skipped; `cfdkim` reports them as failures if they are ever
/// verified.
fn signing_domains(parsed: &mailparse::ParsedMail<'_>) -> Vec<String> {
    let mut domains: Vec<String> = Vec::new();
    for header in parsed
        .headers
        .get_all_headers("DKIM-Signature")
        .into_iter()
        .take(MAX_DKIM_SIGNATURES)
    {
        let value = String::from_utf8_lossy(header.get_value_raw()).into_owned();
        let Ok((_, tags)) = cfdkim::parse_tag_list(&value) else {
            continue;
        };
        let Some(domain) =
            tags.iter().find(|t| t.name == "d").and_then(|t| normalize_domain(&t.value))
        else {
            continue;
        };
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    domains
}

/// Whether any of the evaluated `DKIM-Signature` fields of `signing_domain`
/// carries a body-length tag (`l=`).
///
/// `cfdkim` reports only that *a* signature of the domain verified, not which
/// one, so the check is conservative: when the domain has several signatures
/// and any of them is length-limited, the verified one may be that one. A
/// precise answer — whether `l=` happens to cover the whole canonicalized body
/// — would need the body canonicalization `cfdkim` keeps private; legitimate
/// senders rarely use `l=` (RFC 6376 §8.2 discourages it), so the narrower
/// rule costs little.
fn signs_body_prefix_only(parsed: &mailparse::ParsedMail<'_>, signing_domain: &str) -> bool {
    parsed
        .headers
        .get_all_headers("DKIM-Signature")
        .into_iter()
        .take(MAX_DKIM_SIGNATURES)
        .any(|header| {
            let value = String::from_utf8_lossy(header.get_value_raw()).into_owned();
            let Ok((_, tags)) = cfdkim::parse_tag_list(&value) else {
                return false;
            };
            let signs_domain = tags
                .iter()
                .find(|t| t.name == "d")
                .and_then(|t| normalize_domain(&t.value))
                .is_some_and(|d| d == signing_domain);
            signs_domain && tags.iter().any(|t| t.name == "l")
        })
}

/// DKIM identifier alignment of `signing_domain` with `from_domain` under
/// `mode`. Relaxed accepts only `signing_domain` equal to, or a parent (of at
/// least two labels) of, `from_domain` — never a subdomain of it (module
/// documentation).
fn is_aligned(signing_domain: &str, from_domain: &str, mode: DmarcAlignment) -> bool {
    if signing_domain == from_domain {
        return true;
    }
    mode == DmarcAlignment::Relaxed
        && signing_domain.contains('.')
        && from_domain
            .strip_suffix(signing_domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Whether the two domains end in the same two labels, so that they may share
/// an organizational domain at a receiver with a public-suffix list. Only
/// used to avoid dropping mail on a guess, never to authenticate it.
fn may_share_organizational_domain(a: &str, b: &str) -> bool {
    match (last_two_labels(a), last_two_labels(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// The last two labels of `domain` (`example.com` of `a.example.com`), or
/// `None` for a single-label name.
fn last_two_labels(domain: &str) -> Option<&str> {
    let mut dots = domain.rmatch_indices('.');
    dots.next()?;
    Some(match dots.next() {
        Some((index, _)) => &domain[index + 1..],
        None => domain,
    })
}

#[cfg(test)]
mod tests_unit {
    use super::*;

    #[test]
    fn relaxed_alignment_accepts_equal_and_parent_signers_only() {
        let relaxed = DmarcAlignment::Relaxed;
        assert!(is_aligned("example.com", "example.com", relaxed));
        // d= a parent of the From domain: the parent zone controls the child.
        assert!(is_aligned("example.com", "mail.example.com", relaxed));
        assert!(is_aligned("example.com", "a.b.example.com", relaxed));
        // d= a subdomain of the From domain: may belong to someone else when
        // the From domain is a public suffix, so never aligned here.
        assert!(!is_aligned("mail.example.com", "example.com", relaxed));
        assert!(!is_aligned("user.duckdns.org", "duckdns.org", relaxed));
        assert!(!is_aligned("a.example.com", "b.example.com", relaxed));
        // A single-label parent (a TLD) never aligns, nor a suffix that is not
        // a label boundary, nor an unrelated domain.
        assert!(!is_aligned("com", "example.com", relaxed));
        assert!(!is_aligned("ample.com", "example.com", relaxed));
        assert!(!is_aligned("evil.com", "example.com", relaxed));
        assert!(!is_aligned("example.com", "evil.com", relaxed));
        assert!(!is_aligned("com", "evil.com", relaxed));
    }

    #[test]
    fn strict_alignment_requires_identical_domains() {
        let strict = DmarcAlignment::Strict;
        assert!(is_aligned("example.com", "example.com", strict));
        assert!(!is_aligned("example.com", "mail.example.com", strict));
        assert!(!is_aligned("mail.example.com", "example.com", strict));
    }

    #[test]
    fn organizational_domain_guess_compares_the_last_two_labels() {
        assert!(may_share_organizational_domain(
            "mg.example.com",
            "example.com"
        ));
        assert!(may_share_organizational_domain(
            "a.example.com",
            "b.example.com"
        ));
        assert!(!may_share_organizational_domain(
            "example.com",
            "example.org"
        ));
        assert!(!may_share_organizational_domain("com", "com"));
        assert_eq!(last_two_labels("a.b.example.com"), Some("example.com"));
        assert_eq!(last_two_labels("example.com"), Some("example.com"));
        assert_eq!(last_two_labels("localhost"), None);
    }

    #[test]
    fn single_from_domain_requires_exactly_one_mailbox() {
        let one = mailparse::parse_mail(b"From: Alice <alice@Example.COM.>\r\n\r\nbody").unwrap();
        assert_eq!(single_from_domain(&one).as_deref(), Some("example.com"));

        let two_fields =
            mailparse::parse_mail(b"From: a@example.com\r\nFrom: b@evil.com\r\n\r\nbody").unwrap();
        assert_eq!(single_from_domain(&two_fields), None);

        let two_mailboxes =
            mailparse::parse_mail(b"From: a@example.com, b@evil.com\r\n\r\nbody").unwrap();
        assert_eq!(single_from_domain(&two_mailboxes), None);

        let none = mailparse::parse_mail(b"Subject: hi\r\n\r\nbody").unwrap();
        assert_eq!(single_from_domain(&none), None);
    }

    #[test]
    fn body_length_tag_is_detected_for_the_signing_domain_only() {
        let raw = "DKIM-Signature: v=1; a=rsa-sha256; d=Example.COM; s=s; l=12; h=from; bh=x; b=y\r\n\
                   DKIM-Signature: v=1; a=rsa-sha256; d=other.example; s=s; h=from; bh=x; b=y\r\n\
                   From: a@example.com\r\n\r\nbody";
        let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
        assert!(signs_body_prefix_only(&parsed, "example.com"));
        assert!(!signs_body_prefix_only(&parsed, "other.example"));
        assert!(!signs_body_prefix_only(&parsed, "unrelated.example"));
    }

    #[test]
    fn signing_domains_are_distinct_and_bounded() {
        let mut raw = String::new();
        for i in 0..(MAX_DKIM_SIGNATURES + 4) {
            raw.push_str(&format!(
                "DKIM-Signature: v=1; a=rsa-sha256; d=d{i}.example; s=s; h=from; bh=x; b=y\r\n"
            ));
        }
        raw.push_str("DKIM-Signature: v=1; a=rsa-sha256; d=D0.Example; s=s; h=from; bh=x; b=y\r\n");
        raw.push_str("From: a@example.com\r\n\r\nbody");
        let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
        let domains = signing_domains(&parsed);
        assert_eq!(domains.len(), MAX_DKIM_SIGNATURES);
        assert_eq!(domains[0], "d0.example");
    }

    /// Answers TXT queries from a fixed table; any other name has no record
    /// (`NoKeyForSignature`, what the production resolver reports for
    /// NXDOMAIN), so no DKIM key and no parent policy exist.
    struct FixtureDns(Vec<(&'static str, String)>);

    impl Lookup for FixtureDns {
        fn lookup_txt<'a>(
            &'a self,
            name: &'a str,
        ) -> futures::future::BoxFuture<'a, Result<Vec<String>, cfdkim::DKIMError>> {
            let records: Vec<String> = self
                .0
                .iter()
                .filter(|(n, _)| *n == name)
                .map(|(_, record)| record.clone())
                .collect();
            Box::pin(async move {
                if records.is_empty() {
                    Err(cfdkim::DKIMError::NoKeyForSignature)
                } else {
                    Ok(records)
                }
            })
        }
    }

    /// Authenticate an unsigned message from `example.com`, whose DMARC
    /// record is `record`. DKIM cannot pass, so DMARC fails.
    async fn authenticate_unsigned_under(record: &str) -> MailAuthentication {
        let dns = FixtureDns(vec![("_dmarc.example.com", record.to_string())]);
        InboundMailAuthenticator::new(Arc::new(dns))
            .authenticate(
                b"From: Alice <alice@example.com>\r\nTo: bot@agents.example.net\r\n\
                  Subject: hi\r\nMessage-ID: <642@example.com>\r\n\r\nhello\r\n",
            )
            .await
            .expect("an unsigned message is judged, not an error")
    }

    /// RFC 7489 §6.6.4 at the gate (audit-mgr #642): a `pct=0` sample lowers
    /// the disposition one step, `reject` to `quarantine` and `quarantine` to
    /// what `p=none` gets, and the message stays unauthenticated either way.
    /// The disposition only says how the message is delivered; no `pct`
    /// value turns a DMARC failure into an authenticated sender.
    #[tokio::test]
    async fn pct_zero_lowers_the_disposition_one_step_and_never_authenticates() {
        let reject = authenticate_unsigned_under("v=DMARC1; p=reject; pct=0").await;
        let quarantine = authenticate_unsigned_under("v=DMARC1; p=quarantine; pct=0").await;
        let none = authenticate_unsigned_under("v=DMARC1; p=none").await;

        assert_eq!(
            reject.verdict,
            MailAuthVerdict::Unauthenticated {
                reason: UnauthenticatedReason::NoDkimSignature,
                disposition: DmarcVerdict::Quarantine,
            }
        );
        assert!(!reject.dmarc_rejects());
        assert_eq!(quarantine.verdict, none.verdict);
        for auth in [&reject, &quarantine, &none] {
            assert_eq!(auth.authenticated_domain(), None);
            assert_eq!(auth.verdict_label(), "unauthenticated");
        }
    }
}

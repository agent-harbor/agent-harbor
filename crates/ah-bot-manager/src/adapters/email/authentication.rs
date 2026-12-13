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
//!    domain verifies, and
//! 3. every header field name is an RFC 5322 field name (no whitespace or
//!    control character before the colon: `mail-parser`, which handlers read
//!    the message with, takes `From :` for `From:`, while the signature
//!    verifier does not see it at all), and
//! 4. every line of the header section ends in CRLF and the section ends
//!    where the signature's body hash starts (`cfdkim` hashes the body from
//!    the first CRLFCRLF of the message, while `mailparse` and `mail-parser`
//!    start it after the first blank line, which may end in a bare LF: text
//!    put between the two would be read as the body under a signature that
//!    never covered it), and
//! 5. `mail-parser` reads the same header fields, by name and in order, as
//!    `mailparse` and `cfdkim` do (a value `mail-parser` misreads can swallow
//!    the line below it: a letter in the time-zone position of a `Date:` or
//!    `Resent-Date:` takes the line's CRLF as part of the zone, so the next
//!    field — a signed `To:`, say — is invisible to the handlers while the
//!    signature covers it).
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

use super::client::{DkimVerification, EmailError};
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
    /// A header field name of the message is not an RFC 5322 field name
    /// (whitespace or a control character in it, as in `From :`): parsers
    /// disagree on which field it is, so a signature cannot vouch for what a
    /// handler reads. No signature was evaluated.
    MalformedHeaderField,
    /// The header section holds a line ending other than CRLF, or does not
    /// end where the DKIM body hash starts: the signature and the handlers
    /// would read different bodies
    /// ([`has_header_body_separator_mismatch`]). No signature was evaluated.
    HeaderBodySeparatorMismatch,
    /// `mail-parser`, which handlers read the message with, does not read the
    /// header fields `mailparse` and the signature verifier read, by name and
    /// in order ([`has_header_field_disagreement`]): a field a signature
    /// covers may be invisible to the handlers, or the reverse. No signature
    /// was evaluated.
    HeaderFieldsDisagree,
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
            Self::MalformedHeaderField => "malformed_header_field",
            Self::HeaderBodySeparatorMismatch => "header_body_separator_mismatch",
            Self::HeaderFieldsDisagree => "header_fields_disagree",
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
        /// no published record, or `p=none`).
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

    /// The chat-channel DKIM verdict of `raw` for `sender`, the `From:`
    /// mailbox a handler will act on (as `mail-parser` reads it into
    /// `ParsedEmail::from`), with what its passing signature authenticates:
    /// [`super::dkim::verify_dkim_detailed_with_resolver`] over this
    /// authenticator's DNS.
    ///
    /// [`Self::authenticate`] vouches for the `From:` domain only, as
    /// `mailparse` reads it and with relaxed alignment; a handler that acts
    /// for a mailbox (the Email Channel's bound senders and commands) needs
    /// this verdict instead, whose `Pass` requires a verifying signature of
    /// `sender`'s own domain and the message's one `From:` mailbox to be
    /// `sender`. Where the two parsers read different senders, it is not a
    /// `Pass`.
    pub async fn verify_sender(&self, raw: &[u8], sender: &str) -> DkimVerification {
        super::dkim::verify_dkim_detailed_with_resolver(raw, sender, Arc::clone(&self.resolver))
            .await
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
        // A field `mail-parser` reads under a name `mailparse` and `cfdkim`
        // do not (`From :`) can carry a `From:` or `To:` no signature covers
        // into what the handlers read (`has_malformed_field_name`). Possibly
        // legitimate obsolete syntax, so a `p=reject` is lowered as for an
        // uncertain alignment rather than dropping the message.
        if has_malformed_field_name(&parsed) {
            return Ok(unauthenticated(
                from_domain,
                Vec::new(),
                dmarc_policy,
                alignment,
                UnauthenticatedReason::MalformedHeaderField,
                true,
            ));
        }
        // A header section that the parsers end at a bare-LF blank line while
        // `cfdkim` hashes the body from a later CRLFCRLF lets text no
        // signature covers be read as the body
        // (`has_header_body_separator_mismatch`). Mail stored with bare LF
        // line endings is malformed in transit rather than forged, so a
        // `p=reject` is lowered as for a malformed field name.
        if has_header_body_separator_mismatch(&parsed) {
            return Ok(unauthenticated(
                from_domain,
                Vec::new(),
                dmarc_policy,
                alignment,
                UnauthenticatedReason::HeaderBodySeparatorMismatch,
                true,
            ));
        }
        // A header section `mail-parser` reads as other fields than
        // `mailparse` and `cfdkim` do can hide a signed field from the
        // handlers, or show them one no signature covers
        // (`has_header_field_disagreement`). A misread value is as likely a
        // sender's malformed field as a forgery, so a `p=reject` is lowered
        // as for a malformed field name.
        if has_header_field_disagreement(&parsed) {
            return Ok(unauthenticated(
                from_domain,
                Vec::new(),
                dmarc_policy,
                alignment,
                UnauthenticatedReason::HeaderFieldsDisagree,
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
pub(crate) fn single_from_domain(parsed: &mailparse::ParsedMail<'_>) -> Option<String> {
    let address = single_from_address(parsed)?;
    let (_, domain) = address.rsplit_once('@')?;
    normalize_domain(domain)
}

/// The RFC5322.From mailbox (`local@domain`, normalized by
/// [`normalize_mailbox`]), when the header section has exactly one `From:`
/// field naming exactly one mailbox.
pub(crate) fn single_from_mailbox(parsed: &mailparse::ParsedMail<'_>) -> Option<String> {
    normalize_mailbox(&single_from_address(parsed)?)
}

/// The address of the one mailbox the header section's one `From:` field
/// names, as `mailparse` reads it.
fn single_from_address(parsed: &mailparse::ParsedMail<'_>) -> Option<String> {
    let from_headers = parsed.headers.get_all_headers("From");
    let [from] = from_headers.as_slice() else {
        return None;
    };
    let addresses = mailparse::addrparse_header(from).ok()?;
    let [MailAddr::Single(mailbox)] = addresses.as_slice() else {
        return None;
    };
    Some(mailbox.addr.clone())
}

/// A mailbox address compared as one identity: the local part lowercased,
/// the domain normalized by [`normalize_domain`]. `None` when either part is
/// empty or the domain is not a plausible host name.
pub(crate) fn normalize_mailbox(address: &str) -> Option<String> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    if local.is_empty() {
        return None;
    }
    Some(format!(
        "{}@{}",
        local.to_ascii_lowercase(),
        normalize_domain(domain)?
    ))
}

/// Whether a header field name of the message's header section is not an
/// RFC 5322 field name: one or more printable US-ASCII characters other than
/// the colon (`ftext`,
/// [RFC 5322 §3.6.8](https://www.rfc-editor.org/rfc/rfc5322#section-3.6.8)).
///
/// `mailparse` keeps a field's name as written up to the colon, so
/// `From : x` is the field `"From "`, which neither `cfdkim` (it selects
/// the fields a signature covers by exact name) nor a `From:` lookup sees,
/// while `mail-parser` strips the whitespace and reads it as `From:` (the
/// obsolete syntax of RFC 5322 §4.5 allows whitespace before the colon). A
/// field added to a signed message that way is read as the sender by one
/// parser and is invisible to the signature checked by the other, so such a
/// message is never authenticated. A line without a colon is a field whose
/// name holds the line's `CR`, and is caught too.
pub(crate) fn has_malformed_field_name(parsed: &mailparse::ParsedMail<'_>) -> bool {
    parsed.headers.iter().any(|header| {
        let name = header.get_key_raw();
        name.is_empty() || !name.iter().all(|&b| (33..=126).contains(&b) && b != b':')
    })
}

/// Whether the message's header section holds a line ending other than CRLF,
/// or ends anywhere but where the DKIM body hash starts.
///
/// `cfdkim` hashes as the body everything after the first CRLFCRLF of the raw
/// message (`cfdkim` 0.3 `hash::get_body`), or nothing when there is none.
/// `mailparse` (`parse_headers`) and `mail-parser`
/// (`MessageStream::parse_headers`) end the header section at the first blank
/// line, which they accept terminated by a bare LF. A message signed with
/// CRLF line endings can therefore be rewritten as `H LF T CRLF CRLF B`: both
/// parsers read the original header section `H` (the signature, the `From:`
/// and every other check pass) and a body starting with `T`, while the body
/// hash covers only `B`, which is unchanged. Whoever holds the message can put
/// any text `T` at the top of the body a handler reads.
///
/// So the section must use CRLF line endings throughout (RFC 5322 §2.1: every
/// line ends in CRLF; RFC 5322 §2.2 allows no bare CR or LF in a header
/// field), and the offset at which `mailparse` and `mail-parser` each start
/// the body must be the offset `cfdkim` starts it at. The parsers are asked
/// rather than assumed, so a difference in how either reads the section is
/// refused, not trusted.
pub(crate) fn has_header_body_separator_mismatch(parsed: &mailparse::ParsedMail<'_>) -> bool {
    let raw = parsed.raw_bytes;
    let header_section = parsed.get_headers().get_raw_bytes();
    // Every CR starts a CRLF and every LF ends one.
    let crlf_only = header_section.iter().enumerate().all(|(index, &byte)| match byte {
        b'\r' => header_section.get(index + 1) == Some(&b'\n'),
        b'\n' => index > 0 && header_section[index - 1] == b'\r',
        _ => true,
    });
    if !crlf_only {
        return true;
    }
    let hashed_body_start =
        raw.windows(4).position(|w| w == b"\r\n\r\n").map_or(raw.len(), |at| at + 4);
    let read_body_start = mail_parser::MessageParser::default()
        .parse(raw)
        .map(|message| message.root_part().raw_body_offset() as usize);
    hashed_body_start != header_section.len() || read_body_start != Some(header_section.len())
}

/// Whether `mail-parser` reads other header fields from the message's header
/// section than `mailparse` does — and so than `cfdkim`, which selects the
/// fields a signature covers from `mailparse`'s list: a different number of
/// fields, or a different name at any position (names compared
/// case-insensitively, RFC 5322 §1.2.2).
///
/// Both parsers end a field at a line break not followed by whitespace
/// (RFC 5322 §2.2.3), but `mail-parser` reads each value with a parser for its
/// kind of field, and one that consumes past the line break hides the next
/// field from `mail-parser` alone. `mail-parser` 0.11's date parser does: a
/// letter where the time zone belongs (`Resent-Date: Mon, 1 Jan 2024 00:00:00
/// +A`, or an obsolete military zone `Z` ending the line) starts an obsolete
/// zone name (RFC 5322 §4.3), of which it takes the next two bytes unchecked —
/// the line's CRLF — and the field below becomes part of the date. Put above
/// a signed `To:`, after a `To:` of someone's choosing, such a field leaves the
/// signature covering the original `To:` while the handlers read the added
/// one. The parsers are compared rather than that one defect patched, so a
/// value either of them misreads that way is refused, not trusted.
///
/// Run after [`has_malformed_field_name`]: every name is then printable
/// US-ASCII without a colon, which `mail-parser` keeps as written (a field it
/// does not know) or spells canonically (one it does), so comparing the names
/// case-insensitively is exact.
pub(crate) fn has_header_field_disagreement(parsed: &mailparse::ParsedMail<'_>) -> bool {
    let Some(message) = mail_parser::MessageParser::default().parse(parsed.raw_bytes) else {
        return true;
    };
    let Some(root) = message.parts.first() else {
        return true;
    };
    let read = root.headers.iter().map(|field| field.name().to_ascii_lowercase());
    let signed = parsed.headers.iter().map(|header| header.get_key_ref().to_ascii_lowercase());
    !read.eq(signed)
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
pub(crate) fn signs_body_prefix_only(
    parsed: &mailparse::ParsedMail<'_>,
    signing_domain: &str,
) -> bool {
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
    fn single_from_mailbox_is_normalized() {
        let one = mailparse::parse_mail(b"From: Alice <Alice@Example.COM.>\r\n\r\nbody").unwrap();
        assert_eq!(
            single_from_mailbox(&one).as_deref(),
            Some("alice@example.com")
        );
        let two_fields =
            mailparse::parse_mail(b"From: a@example.com\r\nFrom: b@evil.com\r\n\r\nbody").unwrap();
        assert_eq!(single_from_mailbox(&two_fields), None);
        assert_eq!(normalize_mailbox("@example.com"), None);
        assert_eq!(normalize_mailbox("alice@"), None);
    }

    #[test]
    fn malformed_field_names_are_detected() {
        let well_formed =
            mailparse::parse_mail(b"From: a@example.com\r\nX-Y_z.1: v\r\n\r\nbody").unwrap();
        assert!(!has_malformed_field_name(&well_formed));
        for raw in [
            "From : a@example.com\r\n\r\nbody",
            "From: a@example.com\r\nFr om: b@example.com\r\n\r\nbody",
            "From\t: a@example.com\r\n\r\nbody",
            "From: a@example.com\r\nno colon here\r\n\r\nbody",
        ] {
            let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
            assert!(has_malformed_field_name(&parsed), "{raw:?}");
        }
    }

    /// A header section is accepted only with CRLF line endings throughout
    /// and ending where the body hash starts: a bare-LF blank line above a
    /// later CRLFCRLF, bare-LF line endings, a bare LF ending one field and a
    /// bare CR inside one are refused; CRLF mail, with or without a body and
    /// with bare LFs in the body only, is not (positive controls).
    ///
    /// Falsifying mutation: `has_header_body_separator_mismatch` without its
    /// CRLF-only check — the field with a bare CR in it is accepted (both
    /// parsers and `cfdkim` agree on where its body starts).
    #[test]
    fn header_body_separator_mismatches_are_detected() {
        for raw in [
            "From: a@example.com\r\nSubject: hi\r\n\r\nbody\r\n",
            "From: a@example.com\r\nSubject: hi\r\n\r\nbody\nwith bare LF\r\n\r\nmore",
            "From: a@example.com\r\nSubject: hi\r\n",
        ] {
            let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
            assert!(!has_header_body_separator_mismatch(&parsed), "{raw:?}");
        }
        for raw in [
            // The parsers end the header section at the bare-LF blank line,
            // the body hash starts after the CRLFCRLF below it.
            "From: a@example.com\r\nSubject: hi\r\n\n/unbind\r\n\r\nbody\r\n",
            "From: a@example.com\nSubject: hi\n\nbody\n",
            "From: a@example.com\r\nSubject: hi\n\r\nbody\r\n",
            "From: a@example.com\r\nSubject: hi\rthere\r\n\r\nbody\r\n",
        ] {
            let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
            assert!(has_header_body_separator_mismatch(&parsed), "{raw:?}");
        }
    }

    /// `mail-parser` must read the header fields `mailparse` reads, by name
    /// and in order. A letter in the time zone of a `Resent-Date:` (`+A`) or a
    /// `Date:` (the obsolete military zone `Z` ending the line) makes its date
    /// parser read the line's CRLF and the next field as more of the date, so
    /// that field is missing from what `mail-parser` reads: refused. An
    /// ordinary header section — a folded `Received:` chain, a folded
    /// `DKIM-Signature:`, encoded words, a quoted display name with a comma, a
    /// folded `To:` and `Content-Type:`, an obsolete zone name `mail-parser`
    /// reads whole (`GMT`), unknown `X-` fields and names in another case
    /// than `mail-parser`'s canonical spelling (`Message-Id`, `MIME-version`,
    /// `Content-type`) — is not (positive control).
    ///
    /// Falsifying mutation: `has_header_field_disagreement` comparing the
    /// names case-sensitively — the positive control's `Message-Id:`, which
    /// `mail-parser` spells `Message-ID`, is refused.
    #[test]
    fn header_field_disagreements_are_detected() {
        let agreeing = "Received: from mx.example.net (mx.example.net [192.0.2.1])\r\n\
                        \tby mx.example.org with ESMTPS id abc;\r\n\
                        \tMon, 1 Jan 2024 00:00:00 -0700 (PDT)\r\n\
                        Received: by 192.0.2.7 with SMTP id x; Mon, 1 Jan 2024 00:00:00 +0000\r\n\
                        DKIM-Signature: v=1; a=rsa-sha256; d=example.com; s=s;\r\n\
                        \th=from:to:subject; bh=x; b=y\r\n\
                        From: =?UTF-8?Q?Al=C3=AFce?= <a@example.com>\r\n\
                        To: \"Bot, the\" <bot@acme.com>,\r\n bob@acme.com\r\n\
                        Subject: =?UTF-8?B?aGVsbG8=?=\r\n\
                        Date: Mon, 1 Jan 2024 00:00:00 GMT\r\n\
                        Message-Id: <x@example.com>\r\n\
                        MIME-version: 1.0\r\n\
                        Content-type: text/plain;\r\n\tcharset=utf-8\r\n\
                        X-Mailer: Something 1.0\r\n\
                        x-a-field-name-longer-than-thirty-bytes: v\r\n\
                        \r\n\
                        body\r\n";
        let parsed = mailparse::parse_mail(agreeing.as_bytes()).unwrap();
        assert_eq!(parsed.headers.len(), 12);
        assert!(!has_header_field_disagreement(&parsed));
        for raw in [
            "From: a@example.com\r\nResent-Date: Mon, 1 Jan 2024 00:00:00 +A\r\n\
             To: b@example.com\r\n\r\nbody\r\n",
            "From: a@example.com\r\nDate: Mon, 1 Jan 2024 00:00:00 Z\r\n\
             Subject: hi\r\n\r\nbody\r\n",
        ] {
            let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
            assert!(has_header_field_disagreement(&parsed), "{raw:?}");
        }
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

    /// A bare LF anywhere in the header section is refused, even where both
    /// parsers and the body hash agree on where the body starts (a field
    /// folded at a bare LF); so is a header section that is a bare-LF blank
    /// line, and an empty header section above a later CRLFCRLF, where the
    /// body hash starts below text the parsers read as the body.
    ///
    /// Falsifying mutations: in `has_header_body_separator_mismatch`, the
    /// `b'\n'` arm deleted or its `&&` as `||` (the folded field is
    /// accepted); `index > 0` as `index >= 0` (the bare-LF header section
    /// panics); the two body-offset comparisons joined with `&&` (the empty
    /// header section is accepted).
    #[test]
    fn header_body_separator_mismatch_refuses_every_bare_lf() {
        for raw in [
            "From: a@example.com\r\nSubject: hi\n there\r\n\r\nbody\r\n",
            "\nbody\r\n",
            "\r\n/unbind\r\n\r\nbody\r\n",
        ] {
            let parsed = mailparse::parse_mail(raw.as_bytes()).unwrap();
            assert!(has_header_body_separator_mismatch(&parsed), "{raw:?}");
        }
    }

    /// A domain is lowercased, trimmed and stripped of its trailing dot, and
    /// accepted only as a plausible host name: labels of 1 to 63 letters,
    /// digits, `-` and `_`, at most 253 bytes in all.
    ///
    /// Falsifying mutations: in `normalize_domain`, either `&&` of the
    /// name-level conditions as `||` (the 254-byte name is accepted), either
    /// `&&` of the label conditions as `||` (the 64-byte label, or the empty
    /// one, is accepted), and `b == b'-'` or `b == b'_'` as `!=` (a space is
    /// accepted).
    #[test]
    fn normalize_domain_accepts_plausible_host_names_only() {
        assert_eq!(
            normalize_domain(" Mail-1.Example.COM. ").as_deref(),
            Some("mail-1.example.com")
        );
        assert_eq!(
            normalize_domain("_dmarc.example.com").as_deref(),
            Some("_dmarc.example.com")
        );
        let label = |c: &str, len: usize| c.repeat(len);
        let longest_label = format!("{}.example", label("a", 63));
        assert_eq!(
            normalize_domain(&longest_label).as_deref(),
            Some(longest_label.as_str())
        );
        assert_eq!(
            normalize_domain(&format!("{}.example", label("a", 64))),
            None
        );
        let longest_name = format!(
            "{}.{}.{}.{}",
            label("a", 63),
            label("b", 63),
            label("c", 63),
            label("d", 61)
        );
        assert_eq!(longest_name.len(), 253);
        assert_eq!(
            normalize_domain(&longest_name).as_deref(),
            Some(longest_name.as_str())
        );
        assert_eq!(normalize_domain(&format!("{longest_name}d")), None);
        for domain in [
            "",
            ".",
            "example..com",
            ".example.com",
            "exa mple.com",
            "ex/ample.com",
            "exa:mple.com",
            "ex\u{e4}mple.com",
        ] {
            assert_eq!(normalize_domain(domain), None, "{domain:?}");
        }
    }

    /// Each reason has its stable identifier.
    ///
    /// Falsifying mutations: `UnauthenticatedReason::as_str` returning `""`
    /// or `"xyzzy"`.
    #[test]
    fn unauthenticated_reasons_have_stable_identifiers() {
        for (reason, id) in [
            (
                UnauthenticatedReason::NoSingleFromDomain,
                "no_single_from_domain",
            ),
            (UnauthenticatedReason::NoDkimSignature, "no_dkim_signature"),
            (
                UnauthenticatedReason::NoAlignedDkimSignature,
                "no_aligned_dkim_signature",
            ),
            (
                UnauthenticatedReason::AlignedDkimFailed,
                "aligned_dkim_failed",
            ),
            (
                UnauthenticatedReason::TooManyDkimSignatures,
                "too_many_dkim_signatures",
            ),
            (
                UnauthenticatedReason::MalformedHeaderField,
                "malformed_header_field",
            ),
            (
                UnauthenticatedReason::HeaderBodySeparatorMismatch,
                "header_body_separator_mismatch",
            ),
            (
                UnauthenticatedReason::HeaderFieldsDisagree,
                "header_fields_disagree",
            ),
        ] {
            assert_eq!(reason.as_str(), id);
        }
    }

    /// A message authenticated only through a signature with a body-length
    /// tag passes DKIM, but no domain is vouched for: it is labelled
    /// `body_length_limited` and reports no rejection.
    ///
    /// Falsifying mutation: `MailAuthentication::body_length_limited`
    /// returning `false`.
    #[test]
    fn a_body_length_limited_pass_vouches_for_no_domain() {
        let limited = MailAuthentication {
            from_domain: Some("example.com".to_string()),
            dkim: vec![DkimSignatureCheck {
                domain: "example.com".to_string(),
                outcome: DkimCheckOutcome::Pass,
            }],
            dmarc_policy: None,
            alignment: DmarcAlignment::Relaxed,
            verdict: MailAuthVerdict::Authenticated {
                domain: "example.com".to_string(),
                body_length_limited: true,
            },
        };
        assert!(limited.body_length_limited());
        assert_eq!(limited.authenticated_domain(), None);
        assert_eq!(limited.verdict_label(), "body_length_limited");
        assert!(!limited.dmarc_rejects());
    }

    /// The authenticator's `Debug` names the type and shows nothing of its
    /// resolver.
    ///
    /// Falsifying mutation: `<InboundMailAuthenticator as Debug>::fmt`
    /// writing nothing.
    #[test]
    fn inbound_mail_authenticator_debug_hides_the_resolver() {
        let authenticator = InboundMailAuthenticator::unavailable("no resolver configured");
        assert_eq!(
            format!("{authenticator:?}"),
            "InboundMailAuthenticator { .. }"
        );
    }
}

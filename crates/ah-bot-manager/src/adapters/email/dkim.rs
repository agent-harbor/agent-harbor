// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DKIM verification with a custom resolver seam.
//!
//! The production [`crate::adapters::email::client::RealEmailApiClient`]
//! constructs a real [`trust_dns_resolver::TokioAsyncResolver`] from
//! the system DNS configuration and verifies via
//! [`cfdkim::verify_email_with_resolver`].  Tests instantiate
//! [`StaticDkimResolver`] which returns the fixture's public TXT
//! record for a fixed `selector._domainkey.domain` query, so the unit
//! tests don't depend on any external DNS.

use std::collections::HashMap;
use std::sync::Arc;

use cfdkim::DKIMError;
use cfdkim::dns::Lookup;
use futures::future::BoxFuture;
use slog::Logger;

use super::client::DkimResult;

/// Verify the DKIM signature of `raw` using a caller-supplied resolver.
///
/// `from_domain` is the sender's domain — typically `parsed.from`
/// after the `@` split.  The verification iterates every
/// `DKIM-Signature` header that names `from_domain` in its `d=` tag;
/// returns `Pass` on first success, `Fail` when at least one signature
/// was attempted and all failed, and `Neutral` when no signature
/// named `from_domain` (RFC 6376 §6.1).
///
/// The `None` summary that the public [`DkimResult`] enum exposes is
/// the M1 catch-all for "the email had no DKIM-Signature header at
/// all".  Per the spec, the dispatcher treats `Pass` + `Neutral` +
/// `None` as accept-and-dispatch and `Fail` as drop-with-log.
pub async fn verify_dkim_with_resolver(
    raw: &[u8],
    from_domain: &str,
    resolver: Arc<dyn Lookup>,
) -> DkimResult {
    // Fast path: no DKIM-Signature header at all → DkimResult::None.
    // cfdkim's verify_email_with_resolver returns Neutral when nothing
    // matched, but we want to distinguish the "no signature" path
    // (DkimResult::None) from the "signature present but did not name
    // this from_domain" path (DkimResult::Neutral) so the dispatcher
    // can apply different policies in M2/M3.
    if !has_dkim_signature(raw) {
        return DkimResult::None;
    }

    let parsed = match mailparse::parse_mail(raw) {
        Ok(p) => p,
        Err(_) => return DkimResult::Fail,
    };

    match verify_signatures_for_domain(&parsed, from_domain, resolver).await {
        DkimDomainOutcome::Pass => DkimResult::Pass,
        DkimDomainOutcome::Fail(_) | DkimDomainOutcome::TempError(_) => DkimResult::Fail,
        DkimDomainOutcome::NoSignature => DkimResult::Neutral,
    }
}

/// Result of verifying the `DKIM-Signature` headers that name one signing
/// domain (`d=`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DkimDomainOutcome {
    /// At least one signature for the domain verified
    /// ([RFC 6376 §6.1](https://www.rfc-editor.org/rfc/rfc6376#section-6.1)).
    Pass,
    /// Signatures for the domain were present and none verified; the string
    /// is the verifier's last reason (no key material, no message content).
    Fail(String),
    /// The public key could not be retrieved because DNS failed transiently
    /// (RFC 6376 §6.1.2 TEMPFAIL); the verdict may change on retry.
    TempError(String),
    /// No signature names the domain.
    NoSignature,
}

/// Verify every `DKIM-Signature` header of `parsed` whose `d=` tag is
/// `signing_domain`, using `resolver` for the `<selector>._domainkey.<d>`
/// key records. The single place the email adapter invokes `cfdkim`, shared by
/// the chat-channel path ([`verify_dkim_with_resolver`]) and the inbound-mail
/// authenticator ([`super::authentication`]).
pub async fn verify_signatures_for_domain(
    parsed: &mailparse::ParsedMail<'_>,
    signing_domain: &str,
    resolver: Arc<dyn Lookup>,
) -> DkimDomainOutcome {
    let logger = Logger::root(slog::Discard, slog::o!());
    match cfdkim::verify_email_with_resolver(&logger, signing_domain, parsed, resolver).await {
        Ok(result) => match result.summary() {
            "pass" => DkimDomainOutcome::Pass,
            "fail" => match result.error() {
                // cfdkim reports a transient DNS failure as KeyUnavailable
                // (see `cfdkim::dns::from_tokio_resolver`), but also a key
                // record it cannot decode, which is permanent.
                Some(DKIMError::KeyUnavailable(reason)) if !is_unusable_key_record(&reason) => {
                    DkimDomainOutcome::TempError(reason)
                }
                Some(err) => DkimDomainOutcome::Fail(err.to_string()),
                None => DkimDomainOutcome::Fail("signature did not verify".to_string()),
            },
            _ => DkimDomainOutcome::NoSignature,
        },
        Err(err) => DkimDomainOutcome::Fail(err.to_string()),
    }
}

/// Message prefixes with which `cfdkim` 0.3 reports a published key record it
/// cannot decode as [`DKIMError::KeyUnavailable`] (`cfdkim/src/public_key.rs`).
/// The empty `p=` of a revoked key
/// ([RFC 6376 §3.6.1](https://www.rfc-editor.org/rfc/rfc6376#section-3.6.1))
/// lands here too. These are PERMFAIL (RFC 6376 §6.1.2), not DNS trouble:
/// retrying cannot change them, so they must not be reported as transient.
const UNUSABLE_KEY_RECORD_PREFIXES: &[&str] = &[
    "failed to decode public key",
    "failed to parse public key",
    "failed to convert public key",
];

/// Whether a `KeyUnavailable` reason describes an unusable key record rather
/// than a failed DNS query.
fn is_unusable_key_record(reason: &str) -> bool {
    UNUSABLE_KEY_RECORD_PREFIXES.iter().any(|prefix| reason.starts_with(prefix))
}

/// Quick scan for the DKIM-Signature header.  Avoids paying for a
/// full mailparse round-trip when the email has no signature at all.
fn has_dkim_signature(raw: &[u8]) -> bool {
    // Walk header lines (CR-LF terminated) until the blank line that
    // separates headers from body.  Case-insensitive prefix match on
    // "DKIM-Signature:".
    let mut start = 0usize;
    while start < raw.len() {
        // Find the next CRLF.
        let line_end = match find_subslice(&raw[start..], b"\r\n") {
            Some(idx) => start + idx,
            None => raw.len(),
        };
        let line = &raw[start..line_end];
        if line.is_empty() {
            // Blank line — end of headers.
            return false;
        }
        if line.len() >= 15 && line[..15].eq_ignore_ascii_case(b"DKIM-Signature:") {
            return true;
        }
        start = line_end + 2;
        if start >= raw.len() {
            return false;
        }
    }
    false
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Test-only resolver that returns pre-seeded TXT records for fixed
/// names.  Production code never instantiates this; the
/// [`crate::adapters::email::client::RealEmailApiClient`] constructs
/// a real [`trust_dns_resolver::TokioAsyncResolver`] instead.
///
/// Lookups for names not pre-seeded return [`DKIMError::KeyUnavailable`]
/// — distinct from [`DKIMError::NoKeyForSignature`] which would
/// short-circuit cfdkim into a different `Fail` reason.
#[derive(Debug, Clone, Default)]
pub struct StaticDkimResolver {
    records: HashMap<String, Vec<String>>,
}

impl StaticDkimResolver {
    /// Construct an empty resolver.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed the resolver: `name` is the full DNS query name
    /// (`<selector>._domainkey.<domain>`); `txt_records` is the list
    /// of TXT-record strings that DNS would return for that name.
    pub fn with_record(mut self, name: impl Into<String>, txt_records: Vec<String>) -> Self {
        self.records.insert(name.into(), txt_records);
        self
    }
}

impl Lookup for StaticDkimResolver {
    fn lookup_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<String>, DKIMError>> {
        let result = self
            .records
            .get(name)
            .cloned()
            .ok_or_else(|| DKIMError::KeyUnavailable(format!("no test record for {name}")));
        Box::pin(async move { result })
    }
}

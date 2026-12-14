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
use mailparse::MailHeaderMap;
use slog::Logger;

use super::authentication::MAX_DKIM_SIGNATURES;
use super::client::{DkimResult, DkimVerification};

/// How long one message's DKIM verification may take, all its key lookups
/// included. A verification that has not finished by then is
/// [`DkimResult::TempError`]: the key could not be fetched in time, which
/// may change on retry (RFC 6376 §6.1.2 TEMPFAIL). Bounded so a sender whose
/// DNS answers slowly cannot hold a receiving path for the resolver's full
/// timeout on each of its signatures.
pub const DKIM_VERIFICATION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// Verify the DKIM signature of `raw` using a caller-supplied resolver.
///
/// `sender` is the `From:` mailbox the caller will act on (`local@domain`,
/// as `mail-parser` reads it into `ParsedEmail::from`); its domain is the
/// signing domain verified. The verification iterates every
/// `DKIM-Signature` header that names that domain in its `d=` tag;
/// returns `Pass` on first success, `Fail` when at least one signature
/// was attempted and all failed, and `Neutral` when no signature
/// named the domain (RFC 6376 §6.1).
///
/// A message is not a `Pass` — it is `Fail` — when a header field name is not
/// an RFC 5322 field name (`From :`: the signature and the caller's parser
/// would read different fields, see
/// `authentication::has_malformed_field_name`; no signature is
/// evaluated); when its header section holds a line ending other than CRLF,
/// or does not end where the body hash starts (`cfdkim` hashes the body from
/// the first CRLFCRLF, the parsers read it from the first blank line, which
/// may end in a bare LF: see
/// `authentication::has_header_body_separator_mismatch`; no signature is
/// evaluated); when `mail-parser` reads other header fields than `mailparse`
/// does, by name and in order (a value it misreads past its line break hides
/// the next field from it alone, see
/// `authentication::has_header_field_disagreement`; no signature is
/// evaluated); when it carries more than [`MAX_DKIM_SIGNATURES`]
/// `DKIM-Signature` fields (none is evaluated: each costs a key lookup and a
/// body hash, so their number is bounded as the inbound-mail authenticator
/// bounds it); when its header section does not have exactly one `From:`
/// field naming exactly one mailbox, equal to `sender` (local part and
/// domain compared case-insensitively) — with two, the signature may cover
/// one while the reader is shown the other
/// ([RFC 7489 §6.6.1](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.1)),
/// and with another mailbox of the same domain, the signature vouches for
/// someone else; when it has more than one `Message-ID` field (the signature
/// covers the last, RFC 6376 §5.4.2, while a parser may report another); or
/// when the passing signature covers only a prefix of the body (`l=`). A
/// verification that outlasts [`DKIM_VERIFICATION_DEADLINE`] is
/// `TempError`.
///
/// The `None` summary that the public [`DkimResult`] enum exposes is
/// the M1 catch-all for "the email had no DKIM-Signature header at
/// all".
pub async fn verify_dkim_with_resolver(
    raw: &[u8],
    sender: &str,
    resolver: Arc<dyn Lookup>,
) -> DkimResult {
    // Fast path: no DKIM-Signature header at all → DkimResult::None.
    // cfdkim's verify_email_with_resolver returns Neutral when nothing
    // matched, but we want to distinguish the "no signature" path
    // (DkimResult::None) from the "signature present but did not name
    // the sender's domain" path (DkimResult::Neutral) so the dispatcher
    // can apply different policies in M2/M3.
    if !has_dkim_signature(raw) {
        return DkimResult::None;
    }

    let parsed = match mailparse::parse_mail(raw) {
        Ok(p) => p,
        Err(_) => return DkimResult::Fail,
    };
    verdict_of_parsed(&parsed, sender, resolver).await
}

/// [`verify_dkim_with_resolver`], also reporting, for a `Pass`, the verified
/// `From:` mailbox ([`DkimVerification::from_mailbox`]), the `Message-ID`
/// the passing signature authenticates
/// ([`DkimVerification::signed_message_id`]), whether it authenticates the
/// `Subject:` ([`DkimVerification::subject_signed`]) and whether it
/// authenticates how the body is read as MIME
/// ([`DkimVerification::body_structure_signed`]).
///
/// `cfdkim` reports only that *a* signature of the domain verified, not
/// which. Whether the verifying one lists a field in its `h=` tag is answered
/// by [`verifying_signature_covers`]: when every evaluated signature of the
/// domain lists it, the verifying one does; when only some do, the ones that
/// do are verified again on their own, so a signature added to a captured
/// message can neither take the field for signed nor hide that it is. The
/// `Message-ID` reported is the value of the message's one `Message-ID` field
/// as the verifier read it (`mailparse`, the parse `cfdkim` hashed), never
/// another parser's reading. The `Subject:` counts as signed only when the
/// message has exactly one `Subject:` field: a signature covers the last
/// instance (RFC 6376 §5.4.2) while another parser may read another.
///
/// The body structure counts as signed only when the message has exactly one
/// `Content-Type:` field and at most one `Content-Transfer-Encoding:` field,
/// and a verifying signature of the domain lists both names in `h=` — the
/// latter even when the message has no such field, since a signature that
/// lists an absent field covers its absence (RFC 6376 §5.4). A passing
/// signature authenticates the body's bytes, not how they are read: whoever
/// holds the message can add a top-level `Content-Type: multipart/mixed` with
/// a boundary matching a line of the signed text (`mail-parser` reads the last
/// `Content-Type:`), or a `Content-Transfer-Encoding:` that decodes it into
/// other text, and the body a reader extracts begins wherever they choose.
/// Nor do the two fields bind how the parts beneath them are read when the
/// signature canonicalizes the body `relaxed`: whitespace it ignores can move
/// where a nested part's body starts, so the body structure counts as signed
/// only when the text body reads the same once the body is canonicalized
/// ([`body_reading_survives_relaxed_canonicalization`]).
pub async fn verify_dkim_detailed_with_resolver(
    raw: &[u8],
    sender: &str,
    resolver: Arc<dyn Lookup>,
) -> DkimVerification {
    let unsigned = |result| DkimVerification {
        result,
        from_mailbox: None,
        signed_message_id: None,
        subject_signed: false,
        body_structure_signed: false,
    };
    if !has_dkim_signature(raw) {
        return unsigned(DkimResult::None);
    }
    let Ok(parsed) = mailparse::parse_mail(raw) else {
        return unsigned(DkimResult::Fail);
    };
    let result = verdict_of_parsed(&parsed, sender, Arc::clone(&resolver)).await;
    if result != DkimResult::Pass {
        return unsigned(result);
    }
    // A `Pass` has exactly one `From:` mailbox, equal to `sender`, and at
    // most one `Message-ID` field (`verdict_of_parsed`). The `Message-ID`
    // read is the bottom-most, the instance a signature covers (RFC 6376
    // §5.4.2).
    let from_mailbox = super::authentication::single_from_mailbox(&parsed);
    let from_domain = sender_domain(sender);
    let message_id = parsed
        .headers
        .get_all_headers("Message-ID")
        .last()
        .map(|header| strip_angle_brackets(&header.get_value()).to_string())
        .filter(|id| !id.is_empty());
    let signed_message_id = match message_id {
        Some(message_id) => {
            verifying_signature_covers(raw, &parsed, from_domain, "message-id", &resolver)
                .await
                .then_some(message_id)
        }
        None => None,
    };
    let subject_signed = parsed.headers.get_all_headers("Subject").len() == 1
        && verifying_signature_covers(raw, &parsed, from_domain, "subject", &resolver).await;
    let body_structure_signed = parsed.headers.get_all_headers("Content-Type").len() == 1
        && parsed.headers.get_all_headers("Content-Transfer-Encoding").len() <= 1
        && body_reading_survives_relaxed_canonicalization(raw)
        && verifying_signature_covers_all(
            raw,
            &parsed,
            from_domain,
            &["content-type", "content-transfer-encoding"],
            &resolver,
        )
        .await;
    DkimVerification {
        result,
        from_mailbox,
        signed_message_id,
        subject_signed,
        body_structure_signed,
    }
}

/// Whether a signature of `from_domain` that verifies on `raw` (`parsed` is
/// its parse) lists the header field `field` (lowercase) in its `h=` tag
/// ([`verifying_signature_covers_all`] for the one field).
async fn verifying_signature_covers(
    raw: &[u8],
    parsed: &mailparse::ParsedMail<'_>,
    from_domain: &str,
    field: &str,
    resolver: &Arc<dyn Lookup>,
) -> bool {
    verifying_signature_covers_all(raw, parsed, from_domain, &[field], resolver).await
}

/// Whether one signature of `from_domain` that verifies on `raw` (`parsed` is
/// its parse) lists every header field of `fields` (lowercase) in its `h=`
/// tag. The caller has established that one of the domain's signatures
/// verifies.
///
/// `cfdkim` reports only that *a* signature of the domain verified, not
/// which: when every signature of the domain lists the fields, the verifying
/// one does, and when none does, it does not. When only some do, the message
/// is parsed again with the domain's other `DKIM-Signature` fields removed
/// from its header list (every other domain's are kept: `cfdkim` skips them),
/// and verified again. Asking for several fields at once costs at most one
/// such verification, and requires one signature to list them all.
async fn verifying_signature_covers_all(
    raw: &[u8],
    parsed: &mailparse::ParsedMail<'_>,
    from_domain: &str,
    fields: &[&str],
    resolver: &Arc<dyn Lookup>,
) -> bool {
    let domain_signatures: Vec<bool> = parsed
        .headers
        .get_all_headers("DKIM-Signature")
        .into_iter()
        .filter_map(|header| {
            let tags = signature_tags(header)?;
            signs_domain(&tags, from_domain).then(|| signs_fields(&tags, fields))
        })
        .collect();
    if !domain_signatures.contains(&true) {
        return false;
    }
    if domain_signatures.iter().all(|covers| *covers) {
        return true;
    }
    // `mailparse::ParsedMail` cannot be cloned: parse the bytes `parsed` was
    // read from again, and keep only the domain's signatures that list the
    // fields.
    let Ok(mut covering) = mailparse::parse_mail(raw) else {
        return false;
    };
    covering.headers.retain(|header| {
        if !header.get_key_ref().eq_ignore_ascii_case("DKIM-Signature") {
            return true;
        }
        match signature_tags(header) {
            Some(tags) => !signs_domain(&tags, from_domain) || signs_fields(&tags, fields),
            None => false,
        }
    });
    matches!(
        tokio::time::timeout(
            DKIM_VERIFICATION_DEADLINE,
            verify_signatures_for_domain(&covering, from_domain, Arc::clone(resolver)),
        )
        .await,
        Ok(DkimDomainOutcome::Pass)
    )
}

/// Whether the text body `mail-parser` reads from `raw` — a message whose
/// header section ends at its first CRLFCRLF, as a `Pass` establishes
/// (`authentication::has_header_body_separator_mismatch`) — is the one it
/// reads once the body is canonicalized as DKIM's `relaxed` body
/// canonicalization does
/// ([RFC 6376 §3.4.4](https://www.rfc-editor.org/rfc/rfc6376#section-3.4.4)),
/// up to whitespace within its lines.
///
/// A signature with `c=…/relaxed` hashes the canonical body, so whoever holds
/// the message can change any whitespace the canonicalization discards: a run
/// of spaces and tabs within a line, whitespace ending a line, and so an empty
/// line into one of spaces. The text reads the same, but `mail-parser` may
/// not read the MIME structure below the top-level header section the same: a
/// whitespace-only line right after a nested part's header fields is to it a
/// continuation of the last field, not the blank line that ends them, so the
/// part's first lines are read as header fields (those without a colon are
/// dropped) and its body starts at the next empty line. Below an inline
/// forwarded message's header block (`-------- Forwarded Message --------`,
/// `Subject: …`, `From: …`), that is the first line of the forwarded text,
/// whose author is not the signer. Signing `Content-Type` and
/// `Content-Transfer-Encoding` does not bind it. (At the top level such a line
/// would move the CRLFCRLF the body hash starts after, and fail the signature.)
///
/// Every message a relaxed signature verifies on has the same canonical body,
/// so a body that must read as its canonical form does is read the same
/// whatever whitespace was changed. The texts are compared line by line with
/// runs of whitespace collapsed, leading and trailing whitespace dropped and
/// trailing empty lines ignored, so whitespace the canonicalization changes
/// inside the text itself (the trailing space of a `format=flowed` line, an
/// indentation-only line of HTML) is not a difference: commands are read from
/// trimmed lines. The check applies whatever the signature's `c=`: a `simple`
/// body can fail it only when the sender's own MIME structure depends on such
/// whitespace, and then only its body commands are lost.
fn body_reading_survives_relaxed_canonicalization(raw: &[u8]) -> bool {
    let Some(separator) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        // No body: `cfdkim` hashes none, and none is read.
        return true;
    };
    let body_start = separator + 4;
    let mut canonical = raw[..body_start].to_vec();
    canonical.extend_from_slice(&relaxed_body_whitespace(&raw[body_start..]));
    normalized_text_body(raw) == normalized_text_body(&canonical)
}

/// The text body `mail-parser` reads from `message`, as `ParsedEmail::parse`
/// reads it (`mime` module), normalized by [`normalized_text`].
fn normalized_text_body(message: &[u8]) -> Option<String> {
    let parsed = mail_parser::MessageParser::default().parse(message)?;
    let text = parsed.body_text(0)?;
    Some(normalized_text(&text))
}

/// `body` with its whitespace canonicalized as the `relaxed` body
/// canonicalization of RFC 6376 §3.4.4 does it, as `cfdkim` 0.3 implements it
/// (`canonicalize_body_relaxed`): every tab is a space, every run of spaces
/// one space, and a space before a CRLF is dropped. Trailing empty lines,
/// which both canonicalizations ignore, are kept: removing them moves nothing
/// a reader starts from.
fn relaxed_body_whitespace(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut pending_space = false;
    for (index, &byte) in body.iter().enumerate() {
        if byte == b' ' || byte == b'\t' {
            pending_space = true;
            continue;
        }
        let ends_line = byte == b'\r' && body.get(index + 1) == Some(&b'\n');
        if pending_space && !ends_line {
            out.push(b' ');
        }
        pending_space = false;
        out.push(byte);
    }
    if pending_space {
        out.push(b' ');
    }
    out
}

/// `text` with each line's words joined by one space (leading and trailing
/// whitespace dropped) and trailing empty lines removed: the text as far as
/// whitespace the `relaxed` canonicalization changes can tell.
fn normalized_text(text: &str) -> String {
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// Whether the message's header section has exactly one `From:` field naming
/// exactly one mailbox, and that mailbox is `sender` (both normalized by
/// [`super::authentication::normalize_mailbox`]: the local part and the
/// domain compared case-insensitively).
fn from_is_sender(parsed: &mailparse::ParsedMail<'_>, sender: &str) -> bool {
    match (
        super::authentication::single_from_mailbox(parsed),
        super::authentication::normalize_mailbox(sender),
    ) {
        (Some(from), Some(sender)) => from == sender,
        _ => false,
    }
}

/// The domain of `sender` (after its last `@`), the signing domain whose
/// signatures are verified; empty without an `@`, which no signature names.
fn sender_domain(sender: &str) -> &str {
    sender.trim().rsplit_once('@').map_or("", |(_, domain)| domain)
}

/// A `Message-ID` value without surrounding whitespace and angle brackets,
/// as `ParsedEmail` stores one.
fn strip_angle_brackets(value: &str) -> &str {
    let value = value.trim();
    let value = value.strip_prefix('<').unwrap_or(value);
    value.strip_suffix('>').unwrap_or(value).trim()
}

/// The tag list of a `DKIM-Signature` field, when it parses.
fn signature_tags(header: &mailparse::MailHeader<'_>) -> Option<Vec<cfdkim::Tag>> {
    let value = String::from_utf8_lossy(header.get_value_raw()).into_owned();
    let tags = cfdkim::parse_tag_list(&value).ok().map(|(_, tags)| tags);
    tags
}

/// The value of a signature's tag `name`. `cfdkim` keeps the last of
/// repeated tags, and so does this.
fn tag_value<'a>(tags: &'a [cfdkim::Tag], name: &str) -> Option<&'a str> {
    tags.iter().rev().find(|t| t.name == name).map(|t| t.value.as_str())
}

/// Whether a signature names `from_domain` in `d=`, compared as `cfdkim`
/// selects the signatures it verifies for a domain.
fn signs_domain(tags: &[cfdkim::Tag], from_domain: &str) -> bool {
    tag_value(tags, "d").is_some_and(|d| d.eq_ignore_ascii_case(from_domain))
}

/// Whether a signature's `h=` tag lists the header field `field` (field
/// names compare case-insensitively, RFC 6376 §3.5).
fn signs_field(tags: &[cfdkim::Tag], field: &str) -> bool {
    tag_value(tags, "h")
        .is_some_and(|h| h.split(':').any(|name| name.trim().eq_ignore_ascii_case(field)))
}

/// Whether a signature's `h=` tag lists every header field of `fields`.
fn signs_fields(tags: &[cfdkim::Tag], fields: &[&str]) -> bool {
    fields.iter().all(|field| signs_field(tags, field))
}

/// The verdict of a parsed message that carries at least one
/// `DKIM-Signature` field (the rules of [`verify_dkim_with_resolver`]).
async fn verdict_of_parsed(
    parsed: &mailparse::ParsedMail<'_>,
    sender: &str,
    resolver: Arc<dyn Lookup>,
) -> DkimResult {
    // A field name with whitespace (`From :`) is invisible to `cfdkim` and
    // to the `From:` lookups below, while `mail-parser` — which the caller
    // read `sender` with — takes it for the field: anyone holding a signed
    // message could add a `From :` naming someone else.
    if super::authentication::has_malformed_field_name(parsed) {
        return DkimResult::Fail;
    }
    // `cfdkim` hashes the body from the first CRLFCRLF of the message, while
    // `mailparse` and `mail-parser` start it after the first blank line,
    // which may end in a bare LF: lines put between a bare-LF blank line and
    // the next CRLFCRLF are body to the parsers and header to the body hash,
    // so anyone holding a signed message could put text of their own at the
    // top of the body the caller acts on, under a passing signature.
    if super::authentication::has_header_body_separator_mismatch(parsed) {
        return DkimResult::Fail;
    }
    // A value `mail-parser` misreads past its line break (a letter in the time
    // zone of a `Date:` or `Resent-Date:`) hides the field below it from
    // `mail-parser` alone: put above a signed `To:` or `Subject:`, after one
    // of someone's choosing, it leaves the signature covering the original
    // while the caller reads the added one.
    if super::authentication::has_header_field_disagreement(parsed) {
        return DkimResult::Fail;
    }
    if parsed.headers.get_all_headers("DKIM-Signature").len() > MAX_DKIM_SIGNATURES {
        return DkimResult::Fail;
    }
    let from_domain = sender_domain(sender);
    let outcome = match tokio::time::timeout(
        DKIM_VERIFICATION_DEADLINE,
        verify_signatures_for_domain(parsed, from_domain, resolver),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => return DkimResult::TempError,
    };
    let domain = from_domain.trim().trim_end_matches('.').to_ascii_lowercase();
    match outcome {
        // Two `From:` fields, or one naming several mailboxes or a mailbox
        // other than `sender` (of another domain, or another user of the
        // same one): the signature may cover a `From:` other than the one the
        // message is handled as being from.
        DkimDomainOutcome::Pass if !from_is_sender(parsed, sender) => DkimResult::Fail,
        // A signature covers the last of several `Message-ID` fields (RFC
        // 6376 §5.4.2), while a parser may report another; RFC 5322 §3.6
        // allows one.
        DkimDomainOutcome::Pass if parsed.headers.get_all_headers("Message-ID").len() > 1 => {
            DkimResult::Fail
        }
        // A passing signature with a body-length tag (`l=`) covers only a
        // prefix of the body, so whatever follows it is unauthenticated and
        // anyone holding the message can append to it. The inbound-mail
        // authenticator refuses such a signature as an identity
        // (`authentication` module); the chat-channel verdict does the same,
        // as `Fail`, so no opt-out admits it either.
        DkimDomainOutcome::Pass
            if super::authentication::signs_body_prefix_only(parsed, domain.as_str()) =>
        {
            DkimResult::Fail
        }
        DkimDomainOutcome::Pass => DkimResult::Pass,
        DkimDomainOutcome::Fail(_) => DkimResult::Fail,
        DkimDomainOutcome::TempError(_) => DkimResult::TempError,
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
    // Walk the header lines until the blank line that separates headers from
    // body. A line ends in CRLF, or in a bare LF in mail stored with Unix line
    // endings, which `mailparse` reads too. Case-insensitive prefix match on
    // "DKIM-Signature:".
    for line in raw.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            // Blank line — end of headers.
            return false;
        }
        if line.len() >= 15 && line[..15].eq_ignore_ascii_case(b"DKIM-Signature:") {
            return true;
        }
    }
    false
}

/// Test-only resolver that returns pre-seeded TXT records for fixed
/// names.  Production code never instantiates this; the
/// [`crate::adapters::email::client::RealEmailApiClient`] constructs
/// a real [`trust_dns_resolver::TokioAsyncResolver`] instead.
///
/// Lookups for names not pre-seeded return [`DKIMError::NoKeyForSignature`],
/// what the production resolver returns for NXDOMAIN (a permanent `Fail`).
/// A name seeded with [`Self::with_transient_failure`] fails with
/// [`DKIMError::KeyUnavailable`], a transient resolver failure, so the
/// verdict is [`DkimResult::TempError`].
#[derive(Debug, Clone, Default)]
pub struct StaticDkimResolver {
    records: HashMap<String, Vec<String>>,
    failing: std::collections::HashSet<String>,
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

    /// Make every lookup of `name` fail transiently, as a resolver that
    /// cannot be reached does.
    pub fn with_transient_failure(mut self, name: impl Into<String>) -> Self {
        self.failing.insert(name.into());
        self
    }
}

impl Lookup for StaticDkimResolver {
    fn lookup_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<String>, DKIMError>> {
        let result = if self.failing.contains(name) {
            Err(DKIMError::KeyUnavailable(format!(
                "fixture resolver failure for {name}"
            )))
        } else {
            self.records.get(name).cloned().ok_or(DKIMError::NoKeyForSignature)
        };
        Box::pin(async move { result })
    }
}

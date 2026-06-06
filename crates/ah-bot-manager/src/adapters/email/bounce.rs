// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DSN-format bounce / ARF complaint feedback-loop parser
//! (Email-Channel M2).
//!
//! The dispatcher consults [`parse_bounce`] before invoking the agent:
//! when the parser returns `Some(BounceInfo)`, the dispatcher skips
//! agent invocation, marks `chat_user_bindings.delivery_failed_at` on
//! the failed recipient row (hard bounces + complaints), and logs.
//!
//! ## Detection heuristics (RFC 3464 + RFC 5965)
//!
//! - **From address**: most MTAs set DSNs' `From:` to
//!   `MAILER-DAEMON@<host>` or `postmaster@<host>` (case-insensitive).
//! - **Content-Type**: DSNs ship `multipart/report; report-type=delivery-status`.
//!   ARF complaints ship `multipart/report; report-type=feedback-report`.
//! - **DSN body part**: the second MIME part is `message/delivery-status`
//!   with `Action: failed` + `Status: <class>.<subject>.<detail>` +
//!   `Original-Recipient: rfc822;<addr>` (or `Final-Recipient:`).
//! - **ARF body part**: `message/feedback-report` with
//!   `Feedback-Type: abuse` + `Original-Rcpt-To: <addr>`.
//!
//! ## Scope of M2
//!
//! M2 implements the detection + classification (hard vs. soft) and
//! the outbound-suppression flag.  M3 will add:
//! - Configurable per-tenant soft-bounce policy (default: log only).
//! - Per-recipient reset via a REST endpoint when the operator confirms
//!   the address is reachable again.
//! - Out-of-office / vacation auto-reply detection (currently classified
//!   as inbound and silently dropped by the unbound-sender path; this is
//!   the correct M2 behavior).

use super::mime::ParsedEmail;

/// Classification of a bounce / complaint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BounceKind {
    /// 5.x.x DSN status code (RFC 3463) — permanent delivery failure.
    /// Also covers complaint feedback loops (Feedback-Type: abuse / fraud
    /// / virus).
    Hard,
    /// 4.x.x DSN status code — transient failure (server busy, mailbox
    /// full).  M2 records but does not suppress; M3 may surface in the
    /// operator UI.
    Soft,
}

/// Parsed bounce information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BounceInfo {
    /// The address that failed delivery, normalized to lowercase.  May
    /// be empty when the DSN omitted the Original/Final-Recipient
    /// header (the dispatcher logs and skips suppression in that case).
    pub failed_recipient: String,
    /// Raw DSN status code (e.g. "5.1.1") or empty when not present.
    pub code: String,
    /// Hard / soft classification.
    pub kind: BounceKind,
    /// The Message-ID of the original outbound that bounced, when the
    /// DSN's `message/rfc822` part carries one.  Empty otherwise.
    pub original_message_id: String,
}

/// Detect whether `parsed` is a delivery-status notification (DSN) or
/// an ARF complaint, and extract the bounce info.  Returns `None` when
/// the message is regular inbound traffic.
///
/// This is a structural test on the parsed envelope: we don't need to
/// re-parse the full MIME multipart structure to make the call.  The
/// fields we already extracted in [`ParsedEmail`] (`from`, `subject`,
/// `text_body`) carry enough signal — DSN bodies include the literal
/// `Status:` / `Action:` / `Original-Recipient:` lines as plaintext
/// inside the second MIME part, and our `text_body` extractor reads
/// the first text/plain part (the human-readable explanation), so for
/// machine parsing we re-scan the raw bytes here when needed.
///
/// The dispatcher passes the parsed envelope to keep the call site
/// cheap; for the rare bounce case we accept a second pass through the
/// raw bytes (passed separately) when needed via [`parse_bounce_raw`].
pub fn parse_bounce(parsed: &ParsedEmail) -> Option<BounceInfo> {
    // Cheap signal: DSNs come from MAILER-DAEMON / postmaster.  We
    // also accept the message when:
    //  - the Subject signals (`Undelivered`, `failure notice`, etc.)
    //  - the text body carries `Feedback-Type:` (ARF complaint) or
    //    `Action: failed` / `Status: <class>.x.x` (DSN body lines)
    //
    // The body-line check exists because complaints can come from
    // arbitrary `complaints@isp.example.com` addresses that don't
    // match the MAILER-DAEMON heuristic but DO carry the canonical
    // RFC 5965 fields.
    let is_bounce_signal = is_bounce_sender(&parsed.from)
        || subject_signals_bounce(&parsed.subject)
        || body_signals_bounce(&parsed.text_body);
    if !is_bounce_signal {
        return None;
    }
    // Scan the text body for DSN fields.  Real DSNs carry these
    // verbatim in the human-readable part too (the MTA includes them
    // for the operator to inspect by eye).
    parse_dsn_text(&parsed.text_body)
}

/// True when the body carries the canonical DSN or ARF field
/// signature.
fn body_signals_bounce(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("feedback-type:")
        || (lower.contains("action: failed") && lower.contains("status:"))
}

/// Parse the textual body of a DSN.  Looks for the four canonical DSN
/// fields and (when found) returns a populated `BounceInfo`.
pub fn parse_dsn_text(body: &str) -> Option<BounceInfo> {
    let mut status = String::new();
    let mut action = String::new();
    let mut recipient = String::new();
    let mut feedback_type = String::new();
    let mut original_message_id = String::new();

    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = strip_ci_prefix(trimmed, "Status:") {
            status = rest.trim().to_string();
        } else if let Some(rest) = strip_ci_prefix(trimmed, "Action:") {
            action = rest.trim().to_ascii_lowercase();
        } else if let Some(rest) = strip_ci_prefix(trimmed, "Original-Recipient:") {
            recipient = normalize_recipient(rest.trim());
        } else if recipient.is_empty() {
            if let Some(rest) = strip_ci_prefix(trimmed, "Final-Recipient:") {
                recipient = normalize_recipient(rest.trim());
            }
        }
        if let Some(rest) = strip_ci_prefix(trimmed, "Feedback-Type:") {
            feedback_type = rest.trim().to_ascii_lowercase();
        }
        if let Some(rest) = strip_ci_prefix(trimmed, "Original-Rcpt-To:") {
            if recipient.is_empty() {
                recipient = rest.trim().to_ascii_lowercase();
            }
        }
        if let Some(rest) = strip_ci_prefix(trimmed, "Message-ID:") {
            if original_message_id.is_empty() {
                original_message_id = rest
                    .trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string();
            }
        }
    }

    // ARF complaint signal — short-circuit before the action/status check
    // because ARF doesn't carry RFC 3464's Action/Status lines.
    if !feedback_type.is_empty() {
        return Some(BounceInfo {
            failed_recipient: recipient,
            code: String::new(),
            kind: BounceKind::Hard,
            original_message_id,
        });
    }

    // DSN signal: Action: failed + Status: <class>.<subject>.<detail>.
    if action != "failed" || status.is_empty() {
        return None;
    }
    let kind = classify_status(&status);
    Some(BounceInfo {
        failed_recipient: recipient,
        code: status,
        kind,
        original_message_id,
    })
}

/// True when the From address looks like an MTA bounce sender.
fn is_bounce_sender(from: &str) -> bool {
    let lower = from.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let local_part = lower.split('@').next().unwrap_or("");
    matches!(local_part, "mailer-daemon" | "postmaster" | "" /* null sender */)
}

/// Subject heuristics: most MTAs prefix bounce subjects with
/// "Undelivered Mail" / "Mail delivery failed" / "Delivery Status
/// Notification".
fn subject_signals_bounce(subject: &str) -> bool {
    let s = subject.trim().to_ascii_lowercase();
    s.starts_with("undelivered")
        || s.starts_with("mail delivery failed")
        || s.starts_with("delivery status notification")
        || s.starts_with("returned mail")
        || s.contains("failure notice")
}

/// Classify a DSN status code: 5.x.x is hard, 4.x.x is soft, otherwise
/// hard (errs on the side of suppression so a malformed DSN doesn't
/// silently bypass the bounce gate).
pub fn classify_status(status: &str) -> BounceKind {
    if status.starts_with("4.") {
        BounceKind::Soft
    } else {
        BounceKind::Hard
    }
}

/// Strip a case-insensitive prefix.  Returns the remainder if matched.
fn strip_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let head = &s[..prefix.len()];
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// RFC 3464 Original-Recipient lines have the shape `rfc822;<addr>` or
/// `;<addr>` — strip the type prefix and lowercase.
fn normalize_recipient(value: &str) -> String {
    let trimmed = value.trim();
    // Strip `<type>;` prefix.
    let after_semi = trimmed.split_once(';').map(|(_t, r)| r.trim()).unwrap_or(trimmed);
    // Strip optional <...> brackets.
    let stripped = after_semi.trim_start_matches('<').trim_end_matches('>');
    stripped.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed_with(from: &str, subject: &str, body: &str) -> ParsedEmail {
        ParsedEmail {
            message_id: "bounce-1@mta.example.com".to_string(),
            in_reply_to: None,
            references: Vec::new(),
            from: from.to_string(),
            to: vec!["bot@acme.com".to_string()],
            cc: Vec::new(),
            subject: subject.to_string(),
            text_body: body.to_string(),
            html_body: None,
            date: String::new(),
        }
    }

    #[test]
    fn parse_dsn_hard_bounce() {
        let body = "This is the mail system at host mta.example.com.\n\n\
                    Your message could not be delivered.\n\n\
                    --boundary\n\
                    Content-Type: message/delivery-status\n\n\
                    Reporting-MTA: dns; mta.example.com\n\
                    \n\
                    Final-Recipient: rfc822; alice@example.com\n\
                    Action: failed\n\
                    Status: 5.1.1\n\
                    Diagnostic-Code: smtp; 550 5.1.1 User unknown\n\
                    \n";
        let parsed = parsed_with(
            "MAILER-DAEMON@mta.example.com",
            "Undelivered Mail Returned to Sender",
            body,
        );
        let info = parse_bounce(&parsed).expect("DSN detected");
        assert_eq!(info.failed_recipient, "alice@example.com");
        assert_eq!(info.code, "5.1.1");
        assert_eq!(info.kind, BounceKind::Hard);
    }

    #[test]
    fn parse_dsn_soft_bounce() {
        let body = "Final-Recipient: rfc822; bob@example.com\n\
                    Action: failed\n\
                    Status: 4.2.2\n";
        let parsed = parsed_with("postmaster@mta.example.com", "Mail delivery failed", body);
        let info = parse_bounce(&parsed).expect("DSN detected");
        assert_eq!(info.failed_recipient, "bob@example.com");
        assert_eq!(info.code, "4.2.2");
        assert_eq!(info.kind, BounceKind::Soft);
    }

    #[test]
    fn parse_arf_complaint() {
        let body = "Feedback-Type: abuse\n\
                    User-Agent: ExampleCFL/1.0\n\
                    Original-Rcpt-To: charlie@example.com\n";
        let parsed = parsed_with("complaints@isp.example.com", "Spam complaint", body);
        let info = parse_bounce(&parsed).expect("ARF detected");
        assert_eq!(info.failed_recipient, "charlie@example.com");
        assert_eq!(info.kind, BounceKind::Hard);
    }

    #[test]
    fn regular_inbound_returns_none() {
        let parsed = parsed_with(
            "alice@example.com",
            "Hello agent",
            "please help me",
        );
        assert!(parse_bounce(&parsed).is_none());
    }
}

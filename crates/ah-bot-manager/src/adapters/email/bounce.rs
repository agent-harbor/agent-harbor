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
//! ## Formats
//!
//! - RFC 3464, delivery status notifications:
//!   <https://www.rfc-editor.org/rfc/rfc3464> (`Action` is § 2.3.3, `Status` § 2.3.4,
//!   `Final-Recipient` § 2.3.2).
//! - RFC 3463, enhanced status codes: <https://www.rfc-editor.org/rfc/rfc3463>
//!   (class 2 success, class 4 persistent transient failure, class 5 permanent
//!   failure).
//! - RFC 5965, abuse feedback reports (ARF):
//!   <https://www.rfc-editor.org/rfc/rfc5965>.
//! - RFC 6522, the `multipart/report` container of both:
//!   <https://www.rfc-editor.org/rfc/rfc6522>.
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
use super::text::strip_prefix_ignore_ascii_case;

/// Classification of a bounce / complaint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BounceKind {
    /// 5.x.x DSN status code (RFC 3463 § 3.2, class 5 "permanent failure") —
    /// the address will not accept the message and a retry cannot help.
    /// Also covers complaint feedback loops (Feedback-Type: abuse / fraud
    /// / virus).
    Hard,
    /// 4.x.x DSN status code (RFC 3463 § 3.2, class 4 "persistent transient
    /// failure": server busy, mailbox full) — a retry may succeed, so a soft
    /// bounce never suppresses an address.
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
    // The report parts of a real `multipart/report` (RFC 6522) are read
    // together with the human-readable body: a standard DSN carries `Action`,
    // `Status` and `Final-Recipient` only in its `message/delivery-status`
    // part.
    let text = if parsed.report_text.is_empty() {
        std::borrow::Cow::Borrowed(parsed.text_body.as_str())
    } else {
        std::borrow::Cow::Owned(format!("{}\n{}", parsed.text_body, parsed.report_text))
    };
    let is_bounce_signal = is_bounce_sender(&parsed.from)
        || subject_signals_bounce(&parsed.subject)
        || body_signals_bounce(&text);
    if !is_bounce_signal {
        return None;
    }
    // Scan for the DSN fields.  Some MTAs also include them verbatim in the
    // human-readable part (for the operator to inspect by eye).
    parse_dsn_text(&text)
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
        // Each line is untrusted UTF-8 (a forged `postmaster@` sender is
        // enough to get here): the field-name comparison must not cut it
        // inside a multi-byte character (audit-mgr #641).
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Status:") {
            status = rest.trim().to_string();
        } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Action:") {
            action = rest.trim().to_ascii_lowercase();
        } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Original-Recipient:") {
            recipient = normalize_recipient(rest.trim());
        } else if recipient.is_empty() {
            if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Final-Recipient:") {
                recipient = normalize_recipient(rest.trim());
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Feedback-Type:") {
            feedback_type = rest.trim().to_ascii_lowercase();
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Original-Rcpt-To:") {
            if recipient.is_empty() {
                recipient = rest.trim().to_ascii_lowercase();
            }
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "Message-ID:") {
            if original_message_id.is_empty() {
                original_message_id =
                    rest.trim().trim_start_matches('<').trim_end_matches('>').to_string();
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
    matches!(
        local_part,
        "mailer-daemon" | "postmaster" | "" /* null sender */
    )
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
            report_text: String::new(),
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

    /// A standard DSN: the machine-readable fields are in the
    /// `message/delivery-status` part, not in the human-readable body.
    /// <https://www.rfc-editor.org/rfc/rfc3464#section-2>
    fn raw_dsn(status: &str, action: &str) -> Vec<u8> {
        format!(
            "From: MAILER-DAEMON@mta.example.test\r\n\
             To: bot@acme.test\r\n\
             Subject: Undelivered Mail Returned to Sender\r\n\
             Message-ID: <dsn-1@mta.example.test>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/report; report-type=delivery-status; boundary=\"b\"\r\n\
             \r\n\
             --b\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             Your message could not be delivered.\r\n\
             \r\n\
             --b\r\n\
             Content-Type: message/delivery-status\r\n\
             \r\n\
             Reporting-MTA: dns; mta.example.test\r\n\
             \r\n\
             Final-Recipient: rfc822; Dealer@Example.Test\r\n\
             Action: {action}\r\n\
             Status: {status}\r\n\
             \r\n\
             --b\r\n\
             Content-Type: text/rfc822-headers\r\n\
             \r\n\
             Message-ID: <original-1@acme.test>\r\n\
             Subject: Quote\r\n\
             \r\n\
             --b--\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn parse_real_multipart_report_dsn() {
        let parsed = ParsedEmail::parse(&raw_dsn("5.1.1", "failed")).expect("parse");
        assert!(
            !parsed.text_body.contains("Status:"),
            "the fields are not in the body"
        );
        assert!(parsed.report_text.contains("Status: 5.1.1"));
        let info = parse_bounce(&parsed).expect("DSN detected");
        assert_eq!(info.failed_recipient, "dealer@example.test");
        assert_eq!(info.code, "5.1.1");
        assert_eq!(info.kind, BounceKind::Hard);
        assert_eq!(info.original_message_id, "original-1@acme.test");
    }

    #[test]
    fn a_multipart_report_with_a_4xx_status_is_soft_and_a_delay_is_no_failure() {
        let soft = ParsedEmail::parse(&raw_dsn("4.2.2", "failed")).expect("parse");
        assert_eq!(parse_bounce(&soft).expect("DSN").kind, BounceKind::Soft);
        // RFC 3464 `Action: delayed` reports that delivery is still being
        // attempted: not a failure at all.
        let delayed = ParsedEmail::parse(&raw_dsn("4.4.1", "delayed")).expect("parse");
        assert!(parse_bounce(&delayed).is_none());
    }

    #[test]
    fn report_text_is_bounded() {
        let mut raw = raw_dsn("5.1.1", "failed");
        // Pad the delivery-status part far beyond the limit.
        let filler = "X-Filler: ".to_string() + &"a".repeat(40_000) + "\r\n";
        let at = String::from_utf8_lossy(&raw).find("Final-Recipient").unwrap();
        raw.splice(at..at, filler.into_bytes());
        let parsed = ParsedEmail::parse(&raw).expect("parse");
        assert!(parsed.report_text.len() <= 16 * 1024);
    }

    #[test]
    fn regular_inbound_returns_none() {
        let parsed = parsed_with("alice@example.com", "Hello agent", "please help me");
        assert!(parse_bounce(&parsed).is_none());
    }

    // ---- audit-mgr #641: untrusted UTF-8 never panics the parser ----

    use crate::adapters::email::text::test_support::{
        AUDIT_641_TEXTS, mail_text, multibyte_char_across_byte, no_panic_config,
    };
    use proptest::prelude::*;

    /// The DSN and ARF field names `parse_dsn_text` compares each line with
    /// (7 to 19 bytes long).
    const DSN_FIELDS: [&str; 7] = [
        "Status:",
        "Action:",
        "Original-Recipient:",
        "Final-Recipient:",
        "Feedback-Type:",
        "Original-Rcpt-To:",
        "Message-ID:",
    ];

    /// Lines whose cut for one of the field names falls inside a character:
    /// the audit's named inputs and every character width at every offset
    /// across each field name's length.
    fn lines_cut_inside_a_character() -> Vec<String> {
        let mut lines: Vec<String> = AUDIT_641_TEXTS.iter().map(|s| s.to_string()).collect();
        for field in DSN_FIELDS {
            lines.extend(multibyte_char_across_byte(field.len()));
        }
        lines
    }

    #[test]
    fn non_latin_lines_from_a_bounce_sender_do_not_panic() {
        for line in lines_cut_inside_a_character() {
            assert_eq!(parse_dsn_text(&line), None, "{line:?}");
            // A forged `postmaster@` sender is enough to reach the line scan,
            // over the body and the report parts alike.
            let mut parsed = parsed_with("postmaster@mta.example.com", &line, &line);
            parsed.report_text = line.clone();
            assert_eq!(parse_bounce(&parsed), None, "{line:?}");
        }
    }

    #[test]
    fn a_dsn_with_non_latin_lines_still_parses() {
        let mut body = String::new();
        for line in lines_cut_inside_a_character() {
            body.push_str(&line);
            body.push('\n');
        }
        body.push_str(
            "Action: failed\nStatus: 5.1.1\nFinal-Recipient: rfc822; Dealer@Example.test\n",
        );
        let parsed = parsed_with("MAILER-DAEMON@mta.example.com", "Undelivered Mail", &body);
        let info = parse_bounce(&parsed).expect("DSN detected");
        assert_eq!(info.failed_recipient, "dealer@example.test");
        assert_eq!(info.code, "5.1.1");
        assert_eq!(info.kind, BounceKind::Hard);
    }

    /// The field names plus the values that make a line scan reach every
    /// branch.
    const DSN_WORDS: &[&str] = &[
        "Status:",
        "Action:",
        "Original-Recipient:",
        "Final-Recipient:",
        "Feedback-Type:",
        "Original-Rcpt-To:",
        "Message-ID:",
        " failed",
        " 5.1.1",
        " rfc822; a@b.example",
        "abuse",
    ];

    proptest! {
        #![proptest_config(no_panic_config())]

        /// No Subject, body or report part panics the bounce parser. The
        /// bounce sender makes it scan every line of the body and the
        /// report parts.
        #[test]
        fn parse_bounce_never_panics(
            subject in mail_text(DSN_WORDS),
            body in mail_text(DSN_WORDS),
            report in mail_text(DSN_WORDS),
        ) {
            let mut parsed = parsed_with("postmaster@mta.example.com", &subject, &body);
            parsed.report_text = report;
            let _ = parse_bounce(&parsed);
        }

        #[test]
        fn parse_dsn_text_never_panics_on_arbitrary_text(body in any::<String>()) {
            let _ = parse_dsn_text(&body);
        }
    }
}

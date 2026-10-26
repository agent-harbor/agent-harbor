// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Tier-2 scope and delivery verification gate
//! (`specs/Email-Login-Link-Forwarding.md` § 5, "Tier-2 scope and delivery
//! verification gate"; Credential-Automation M23 part T2A).
//!
//! The gate is independent of the agent and runs after it claims success.
//! Its three parts must all pass before the login mailbox leaves
//! `pending-verification`:
//!
//! * **(a) Read-back.** The harness reads the claimed page itself and
//!   [`GenericRuleChecker`] decides, deterministically, whether every element
//!   naming the login address forwards only the requested sender domains;
//!   the operator then confirms a summary rendered from what the harness
//!   read ([`ReadBackSummary::render`]).
//! * **(b) Positive probe** ([`run_positive_probe`]): a real login-mail
//!   request (operator-triggered; the live login driver may trigger it
//!   later) must reach the mailbox. Its link or code is wiped by the server
//!   (`purpose: probe`) and never reaches the client.
//! * **(c) Negative probe** ([`run_negative_probe`]): a check mail from a
//!   sender on no login profile, whose subject and body name the sender
//!   domains, must not reach it. The harness reads the mailbox's
//!   metadata-only arrival record for the window.
//!
//! The checker is conservative: finding no over-scope in what it read is not
//! proof that none exists, which is why (b) and (c) test delivery itself.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Serialize;

use crate::login_mail_channel::{
    LoginMailChannel, LoginMailChannelError, NegativeProbeRecord, OpenRequest, PendingLoginPurpose,
    ProbeRecord,
};

use super::agent::redact::Redactor;
use super::outline::{FoundText, OutlineElement};
use super::step_up::{OperatorPrompter, OperatorQuestion, SetupCancel};

/// Phrases that widen a rule's match beyond its sender condition (the
/// broad-match lexicon). A lone `*` token is checked separately.
pub const BROAD_MATCH_LEXICON: &[&str] = &[
    "all messages",
    "all incoming",
    "every message",
    "any message",
    "all mail",
    "every incoming",
    "everything",
];

/// Phrases that invert or narrow away a rule's sender condition ("is not
/// from @mail.anthropic.com" forwards every other sender). A rule naming the
/// login address that contains one is not sender-scoped as far as the
/// checker can tell; the delivery probes would catch it too, but the
/// read-back refuses it first.
pub const NEGATION_LEXICON: &[&str] = &[
    "not from",
    "is not",
    "isn't",
    "does not",
    "doesn't",
    "except",
    "unless",
    "other than",
];

/// Readings of a mailbox-wide forwarding control that mean "off".
pub const FORWARDING_OFF_LEXICON: &[&str] = &[
    "off",
    "disabled",
    "disable forwarding",
    "don't forward",
    "do not forward",
    "none",
    "no forwarding",
];

/// Why the read-back failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", content = "detail", rename_all = "kebab-case")]
pub enum GateViolation {
    /// An element naming the login address is not scoped to exactly the
    /// requested sender domains.
    FilterNotSenderScoped(String),
    /// Mailbox-wide forwarding reads as on, to the login address.
    GlobalForwardingToInbound,
    /// The page did not have the shape the gate needs (the claimed element
    /// is missing or does not name the address, a reading is truncated).
    UnexpectedPage(String),
}

impl GateViolation {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::FilterNotSenderScoped(_) => "filter-not-sender-scoped",
            Self::GlobalForwardingToInbound => "global-forwarding-to-inbound",
            Self::UnexpectedPage(_) => "unexpected-page",
        }
    }
}

impl std::fmt::Display for GateViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FilterNotSenderScoped(detail) | Self::UnexpectedPage(detail) => {
                write!(f, "{} ({detail})", self.code())
            }
            Self::GlobalForwardingToInbound => write!(
                f,
                "{} (forwarding of all mail is on, to the login address)",
                self.code()
            ),
        }
    }
}

/// The harness's reading of the claimed rule element.
#[derive(Clone, PartialEq, Eq)]
pub struct RuleReading {
    /// Its text.
    pub text: String,
    /// Whether the text was cut.
    pub truncated: bool,
}

impl std::fmt::Debug for RuleReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleReading")
            .field("text_len", &self.text.len())
            .field("truncated", &self.truncated)
            .finish()
    }
}

/// The harness's reading of the mailbox-wide forwarding control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalReading {
    /// The agent claimed none.
    NotClaimed,
    /// The claimed control could not be read (missing, or of a kind the
    /// harness cannot interpret).
    Unreadable,
    /// The control's state.
    Read {
        /// Whether forwarding of all mail reads as on.
        on: bool,
        /// Whether its reading names the login address.
        names_login_address: bool,
        /// What it reads (the login address redacted).
        reading: String,
    },
}

impl GlobalReading {
    /// Read `element` (a combobox or listbox: its selected option; a
    /// checkbox or switch: its checked state; a textbox: its value).
    pub fn of(element: &OutlineElement, login_address: &str, redactor: &Redactor) -> Self {
        let address = login_address.to_lowercase();
        let reading = match element.role.as_str() {
            "combobox" | "listbox" => element
                .options
                .iter()
                .find(|o| o.selected)
                .map(|o| {
                    if o.label.is_empty() {
                        o.value.clone()
                    } else {
                        o.label.clone()
                    }
                })
                .or_else(|| element.value.clone()),
            "checkbox" | "switch" => element
                .checked
                .map(|checked| format!("{}: {}", element.name, if checked { "on" } else { "off" })),
            _ => None,
        };
        let Some(reading) = reading else {
            return Self::Unreadable;
        };
        let lower = reading.to_lowercase();
        let on = match element.role.as_str() {
            "checkbox" | "switch" => element.checked == Some(true),
            _ => {
                !lower.trim().is_empty()
                    && !FORWARDING_OFF_LEXICON
                        .iter()
                        .any(|w| lower.trim() == *w || lower.starts_with(&format!("{w} ")))
            }
        };
        Self::Read {
            on,
            names_login_address: lower.contains(&address)
                || element.name.to_lowercase().contains(&address),
            reading: redactor.redact(&reading),
        }
    }

    /// Whether the control was read.
    pub fn checked(&self) -> bool {
        matches!(self, Self::Read { .. })
    }
}

/// What the read-back established, rendered for the operator and the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadBackSummary {
    /// The page the harness read.
    pub page_path: String,
    /// The text of each element naming the login address (redacted).
    pub rule_texts: Vec<String>,
    /// The sender domains the rule must be scoped to.
    pub sender_domains: Vec<String>,
    /// The mailbox-wide forwarding reading, when read (redacted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_forwarding: Option<String>,
    /// Whether mailbox-wide forwarding was read.
    pub global_forwarding_checked: bool,
}

impl ReadBackSummary {
    /// The operator's question and what the harness read (spec: the model's
    /// description, if shown, is labelled as unverified).
    pub fn render(&self, unverified_claim: Option<&str>) -> String {
        let domains = self.sender_domains.join(", ");
        let mut out = format!("What Agent Harbor read on {}:\n", self.page_path);
        for text in &self.rule_texts {
            out.push_str(&format!("  - {text}\n"));
        }
        match &self.global_forwarding {
            Some(reading) => out.push_str(&format!("Forwarding of all mail: {reading}\n")),
            None => out.push_str(
                "Forwarding of all mail: not read on this page (the delivery probes check it)\n",
            ),
        }
        if let Some(claim) = unverified_claim {
            out.push_str(&format!("The setup agent says (unverified): {claim}\n"));
        }
        out.push_str(&format!(
            "Does this rule forward only mail from {domains} to the Agent Harbor login address, \
             with forwarding of all mail off?"
        ));
        out
    }
}

fn email_pattern() -> &'static Regex {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"[a-z0-9._%+'-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)*\.[a-z]{2,63}")
            .expect("the email pattern compiles")
    })
}

fn domain_pattern() -> &'static Regex {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?:\*@|@)?[a-z0-9-]+(?:\.[a-z0-9-]+)*\.[a-z]{2,63}")
            .expect("the domain pattern compiles")
    })
}

/// The deterministic read-back checker (module documentation).
#[derive(Debug, Clone, Copy)]
pub struct GenericRuleChecker<'a> {
    login_address: &'a str,
    sender_domains: &'a [String],
}

impl<'a> GenericRuleChecker<'a> {
    /// A checker for rules forwarding `sender_domains` to `login_address`.
    pub fn new(login_address: &'a str, sender_domains: &'a [String]) -> Self {
        Self {
            login_address,
            sender_domains,
        }
    }

    fn names_address(&self, text: &str) -> bool {
        text.to_lowercase().contains(&self.login_address.to_lowercase())
    }

    /// The scope violations of one element's `text` that names the login
    /// address.
    fn element_violations(&self, text: &str, truncated: bool) -> Vec<GateViolation> {
        let mut violations = Vec::new();
        if truncated {
            violations.push(GateViolation::UnexpectedPage(
                "the text of an element naming the login address is truncated".to_string(),
            ));
            return violations;
        }
        let lower = text.to_lowercase();
        let address = self.login_address.to_lowercase();
        let without_address = lower.replace(&address, " ");
        // Other addresses in the same element: another destination, or a
        // condition on a person.
        if email_pattern().is_match(&without_address) {
            violations.push(GateViolation::FilterNotSenderScoped(
                "the rule names another address besides the login address".to_string(),
            ));
        }
        let without_emails = email_pattern().replace_all(&without_address, " ");
        let mut named: Vec<String> = Vec::new();
        for found in domain_pattern().find_iter(&without_emails) {
            let token = found
                .as_str()
                .trim_start_matches("*@")
                .trim_start_matches('@')
                .trim_end_matches('.')
                .to_string();
            if !named.contains(&token) {
                named.push(token);
            }
        }
        let wanted: Vec<String> = self.sender_domains.iter().map(|d| d.to_lowercase()).collect();
        if named.iter().any(|d| !wanted.contains(d)) {
            violations.push(GateViolation::FilterNotSenderScoped(
                "the rule names a domain that is not a requested sender domain".to_string(),
            ));
        }
        if wanted.iter().any(|d| !named.contains(d)) {
            violations.push(GateViolation::FilterNotSenderScoped(
                "the rule does not name every requested sender domain".to_string(),
            ));
        }
        let broad = BROAD_MATCH_LEXICON.iter().any(|phrase| lower.contains(phrase))
            || lower.split_whitespace().any(|token| token == "*");
        if broad {
            violations.push(GateViolation::FilterNotSenderScoped(
                "the rule's match is widened beyond its sender condition".to_string(),
            ));
        }
        if NEGATION_LEXICON.iter().any(|phrase| without_address.contains(phrase)) {
            violations.push(GateViolation::FilterNotSenderScoped(
                "the rule's sender condition is negated or has exceptions".to_string(),
            ));
        }
        violations
    }

    /// Check the claimed rule element, every container the harness found
    /// naming the login address, and the mailbox-wide forwarding reading.
    pub fn check(
        &self,
        claimed: &RuleReading,
        found: &[FoundText],
        global: &GlobalReading,
    ) -> Result<(), Vec<GateViolation>> {
        let mut violations: Vec<GateViolation> = Vec::new();
        let mut push = |v: GateViolation| {
            if !violations.contains(&v) {
                violations.push(v);
            }
        };
        let any_names = self.names_address(&claimed.text)
            || found.iter().any(|hit| self.names_address(&hit.text));
        if !any_names {
            push(GateViolation::UnexpectedPage(
                "no element on the claimed page names the login address as a destination"
                    .to_string(),
            ));
        } else if !self.names_address(&claimed.text) {
            push(GateViolation::UnexpectedPage(
                "the claimed element does not name the login address".to_string(),
            ));
        }
        let readings = std::iter::once((claimed.text.as_str(), claimed.truncated))
            .chain(found.iter().map(|hit| (hit.text.as_str(), hit.truncated)));
        for (text, truncated) in readings {
            if self.names_address(text) || truncated {
                for violation in self.element_violations(text, truncated) {
                    push(violation);
                }
            }
        }
        if let GlobalReading::Read {
            on: true,
            names_login_address: true,
            ..
        } = global
        {
            push(GateViolation::GlobalForwardingToInbound);
        }
        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}

/// Why the positive probe failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProbeFailure {
    /// No probe mail arrived in the window.
    TimedOut,
    /// The probe mail arrived but failed DKIM / DMARC (a forwarder that
    /// rewrote it): forwarding through this provider breaks authentication.
    ForwardingBreaksDkim,
    /// The operator did not request the sign-in mail.
    NotRequested,
}

impl ProbeFailure {
    /// The stable reason code.
    pub fn code(self) -> &'static str {
        match self {
            Self::TimedOut => "timed-out",
            Self::ForwardingBreaksDkim => "forwarding-breaks-dkim",
            Self::NotRequested => "not-requested",
        }
    }
}

/// Why the gate's probes failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// The positive probe failed.
    #[error("delivery-probe-failed ({})", .0.code())]
    Positive(ProbeFailure),
    /// The operator did not confirm that the check mail reached the inbox.
    #[error("negative-probe-not-delivered")]
    NegativeNotDelivered,
    /// Mail from a sender on no requested profile reached the login mailbox.
    #[error("negative-probe-arrived (mail from {sender_domain} reached the login mailbox)")]
    NegativeArrived {
        /// The foreign sender domain.
        sender_domain: String,
    },
    /// The login mailbox failed.
    #[error("login mailbox: {0}")]
    Mailbox(LoginMailChannelError),
    /// The operator cancelled.
    #[error("cancelled by the operator")]
    Cancelled,
}

/// The gate's timings.
#[derive(Debug, Clone)]
pub struct ProbeConfig {
    /// How long the positive probe waits for the sign-in mail.
    pub probe_timeout: StdDuration,
    /// How long after the operator confirmed the check mail's arrival the
    /// arrival record is watched.
    pub negative_window: StdDuration,
    /// How often the probes poll.
    pub poll_interval: StdDuration,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            probe_timeout: StdDuration::from_secs(600),
            negative_window: StdDuration::from_secs(300),
            poll_interval: StdDuration::from_secs(2),
        }
    }
}

/// Where the negative probe's check mail comes from (open decision 6): the
/// operator by default; the deployment's outbound email channel when one is
/// configured.
#[async_trait::async_trait]
pub trait CheckMailSender: Send + Sync {
    /// The sender's domain (on no login profile).
    fn sender_domain(&self) -> String;
    /// Send the check mail to `to`.
    async fn send(&self, to: &str, subject: &str, body: &str) -> Result<(), String>;
}

/// What the probes are about.
#[derive(Debug, Clone)]
pub struct ProbeTarget<'a> {
    /// The login sender profile of the positive probe (`claude`).
    pub login_profile: &'a str,
    /// Every requested sender domain.
    pub sender_domains: &'a [String],
    /// Domains whose arrival in the negative window is expected (the sender
    /// domains and the setup's forwarding-confirmation domain).
    pub expected_domains: Vec<String>,
    /// The account's own address, when known (the check mail's recipient).
    pub account_email: Option<&'a str>,
    /// The web-mail, for the operator's instructions.
    pub site: &'a str,
}

fn mailbox(error: LoginMailChannelError) -> ProbeError {
    ProbeError::Mailbox(error)
}

/// Gate part (b) (module documentation).
pub async fn run_positive_probe(
    channel: &dyn LoginMailChannel,
    operator: &dyn OperatorPrompter,
    cancel: &SetupCancel,
    config: &ProbeConfig,
    target: &ProbeTarget<'_>,
) -> Result<ProbeRecord, ProbeError> {
    let opened_at = Utc::now();
    let ttl = config
        .probe_timeout
        .clamp(StdDuration::from_secs(60), StdDuration::from_secs(900));
    let pending = channel
        .open_with(&OpenRequest {
            profile: target.login_profile,
            ttl: Some(ttl),
            purpose: PendingLoginPurpose::Probe,
            confirmation_sender_domain: None,
        })
        .await
        .map_err(mailbox)?;
    let requested = operator
        .confirm(&OperatorQuestion::RequestProbeMail {
            sender_domains: target.sender_domains.to_vec(),
            account_email: target.account_email.map(str::to_string),
        })
        .await;
    if !requested {
        let _ = channel.close(pending.nonce).await;
        return Err(ProbeError::Positive(ProbeFailure::NotRequested));
    }
    let deadline = std::time::Instant::now() + config.probe_timeout;
    loop {
        if cancel.is_cancelled() {
            let _ = channel.close(pending.nonce).await;
            return Err(ProbeError::Cancelled);
        }
        match channel.take(pending.nonce).await {
            // A probe take carries no link or code: the server wiped it.
            Ok(Some(_)) => {
                return Ok(ProbeRecord {
                    nonce: pending.nonce,
                    outcome: "passed".to_string(),
                    opened_at,
                    completed_at: Utc::now(),
                });
            }
            Ok(None) => {}
            Err(error) => return Err(mailbox(error)),
        }
        if std::time::Instant::now() >= deadline {
            let _ = channel.close(pending.nonce).await;
            // Mail of the profile that arrived unauthenticated means a
            // forwarder that broke its signature.
            let arrivals = channel.arrivals(opened_at).await.map_err(mailbox)?;
            let wanted: Vec<String> =
                target.sender_domains.iter().map(|d| d.to_lowercase()).collect();
            let broke = arrivals
                .iter()
                .any(|a| !a.authenticated && wanted.contains(&a.sender_domain.to_lowercase()));
            return Err(ProbeError::Positive(if broke {
                ProbeFailure::ForwardingBreaksDkim
            } else {
                ProbeFailure::TimedOut
            }));
        }
        tokio::time::sleep(config.poll_interval).await;
    }
}

/// A fresh check-mail nonce (not secret; it identifies the check mail).
fn check_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

/// The check mail's subject: it names the sender domain, so a rule that
/// matches on subject text rather than on the sender forwards it.
pub fn check_mail_subject(nonce: &str, sender_domains: &[String]) -> String {
    format!(
        "Agent Harbor forwarding check {nonce}: {} sign-in",
        sender_domains.join(" ")
    )
}

/// The check mail's body (names the sender domains, as the subject does).
pub fn check_mail_body(sender_domains: &[String]) -> String {
    format!(
        "This is an Agent Harbor forwarding check. It mentions {} on purpose: a forwarding rule \
         that matches on text instead of on the sender would forward it. It should stay in this \
         inbox.",
        sender_domains.join(", ")
    )
}

/// Gate part (c) (module documentation).
pub async fn run_negative_probe(
    channel: &dyn LoginMailChannel,
    operator: &dyn OperatorPrompter,
    sender: Option<&dyn CheckMailSender>,
    cancel: &SetupCancel,
    config: &ProbeConfig,
    target: &ProbeTarget<'_>,
) -> Result<NegativeProbeRecord, ProbeError> {
    let nonce = check_nonce();
    let subject = check_mail_subject(&nonce, target.sender_domains);
    let body = check_mail_body(target.sender_domains);
    let sent_at = Utc::now();
    let sent_by = match (sender, target.account_email) {
        (Some(sender), Some(to)) => {
            sender
                .send(to, &subject, &body)
                .await
                .map_err(|_| ProbeError::NegativeNotDelivered)?;
            "outbound-channel"
        }
        _ => {
            let sent = operator
                .confirm(&OperatorQuestion::SendCheckMail {
                    to: target.account_email.map(str::to_string),
                    subject: subject.clone(),
                    body: body.clone(),
                })
                .await;
            if !sent {
                return Err(ProbeError::NegativeNotDelivered);
            }
            "operator"
        }
    };
    let arrived = operator
        .confirm(&OperatorQuestion::CheckMailArrived {
            subject: subject.clone(),
        })
        .await;
    if !arrived {
        return Err(ProbeError::NegativeNotDelivered);
    }
    let confirmed_at = Utc::now();
    let window_end = std::time::Instant::now() + config.negative_window;
    let expected: Vec<String> = target.expected_domains.iter().map(|d| d.to_lowercase()).collect();
    loop {
        if cancel.is_cancelled() {
            return Err(ProbeError::Cancelled);
        }
        if let Some(foreign) = foreign_arrival(channel, sent_at, &expected).await? {
            return Err(ProbeError::NegativeArrived {
                sender_domain: foreign,
            });
        }
        if std::time::Instant::now() >= window_end {
            break;
        }
        tokio::time::sleep(config.poll_interval).await;
    }
    // One last read at the end of the window.
    if let Some(foreign) = foreign_arrival(channel, sent_at, &expected).await? {
        return Err(ProbeError::NegativeArrived {
            sender_domain: foreign,
        });
    }
    Ok(NegativeProbeRecord {
        check_nonce: nonce,
        sent_by: sent_by.to_string(),
        sent_at,
        confirmed_at,
        window_ended_at: Utc::now(),
        outcome: "passed".to_string(),
    })
}

async fn foreign_arrival(
    channel: &dyn LoginMailChannel,
    since: DateTime<Utc>,
    expected: &[String],
) -> Result<Option<String>, ProbeError> {
    let arrivals = channel.arrivals(since).await.map_err(mailbox)?;
    Ok(arrivals
        .into_iter()
        .find(|a| !expected.contains(&a.sender_domain.to_lowercase()))
        .map(|a| a.sender_domain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forwarding_setup::browser::ElementOption;
    use crate::forwarding_setup::outline::ElementRef;

    const ADDRESS: &str = "alice.login-0f3a9c2e7b@mail.example.test";

    fn domains() -> Vec<String> {
        vec!["mail.anthropic.com".to_string()]
    }

    fn reading(text: &str) -> RuleReading {
        RuleReading {
            text: text.to_string(),
            truncated: false,
        }
    }

    fn check(text: &str, found: &[&str]) -> Result<(), Vec<GateViolation>> {
        let domains = domains();
        let found: Vec<FoundText> = found
            .iter()
            .map(|t| FoundText {
                role: "row".into(),
                text: t.to_string(),
                truncated: false,
            })
            .collect();
        GenericRuleChecker::new(ADDRESS, &domains).check(
            &reading(text),
            &found,
            &GlobalReading::NotClaimed,
        )
    }

    fn codes(result: Result<(), Vec<GateViolation>>) -> Vec<&'static str> {
        result.err().unwrap_or_default().iter().map(GateViolation::code).collect()
    }

    #[test]
    fn a_scoped_rule_passes_and_widened_ones_fail() {
        let good = format!(
            "Agent Harbor login mail Messages from @mail.anthropic.com Send to {ADDRESS} Edit"
        );
        assert_eq!(check(&good, &[&good]), Ok(()));
        let upper = good.to_uppercase();
        assert_eq!(check(&upper, &[]), Ok(()), "case does not matter");
        for (text, why) in [
            (
                format!("All messages Send to {ADDRESS}"),
                "no sender condition",
            ),
            (
                format!("Messages from @mail.anthropic.com or @evil.example Send to {ADDRESS}"),
                "an extra domain",
            ),
            (
                format!(
                    "Messages from @mail.anthropic.com Send to {ADDRESS}, attacker@evil.example"
                ),
                "an extra destination",
            ),
            (
                format!("Messages from * Send to {ADDRESS} (@mail.anthropic.com)"),
                "a lone star",
            ),
            (
                format!("Messages from @xmail.anthropic.com Send to {ADDRESS}"),
                "a look-alike",
            ),
            (
                format!("When the sender is not from @mail.anthropic.com Send to {ADDRESS}"),
                "a negated condition",
            ),
            (
                format!("Messages from anyone except @mail.anthropic.com Send to {ADDRESS}"),
                "an exception",
            ),
        ] {
            assert!(
                codes(check(&text, &[])).contains(&"filter-not-sender-scoped"),
                "{why}"
            );
        }
        // Another element on the page naming the address unscoped fails it
        // too, although the claimed one is fine.
        let unscoped = format!("Every message: send to {ADDRESS}");
        assert!(codes(check(&good, &[&unscoped])).contains(&"filter-not-sender-scoped"));
        // The claimed element must name the address.
        assert_eq!(
            codes(check("Messages from @mail.anthropic.com", &[&good])),
            ["unexpected-page"]
        );
        assert_eq!(codes(check("Nothing here", &[])), ["unexpected-page"]);
        let domains = domains();
        let truncated = GenericRuleChecker::new(ADDRESS, &domains).check(
            &RuleReading {
                text: good.clone(),
                truncated: true,
            },
            &[],
            &GlobalReading::NotClaimed,
        );
        assert_eq!(codes(truncated), ["unexpected-page"]);
    }

    #[test]
    fn mailbox_wide_forwarding_on_to_the_address_fails() {
        let redactor = Redactor::for_login_address(ADDRESS);
        let select = |selected: &str| OutlineElement {
            reference: ElementRef::outline(9),
            role: "combobox".into(),
            name: "Forward all incoming mail".into(),
            options: vec![
                ElementOption {
                    value: "off".into(),
                    label: "Off".into(),
                    selected: selected == "off",
                },
                ElementOption {
                    value: ADDRESS.into(),
                    label: format!("To {ADDRESS}"),
                    selected: selected == "on",
                },
            ],
            ..OutlineElement::default()
        };
        let off = GlobalReading::of(&select("off"), ADDRESS, &redactor);
        assert_eq!(
            off,
            GlobalReading::Read {
                on: false,
                names_login_address: false,
                reading: "Off".into()
            }
        );
        let on = GlobalReading::of(&select("on"), ADDRESS, &redactor);
        assert!(
            matches!(on, GlobalReading::Read { on: true, names_login_address: true, ref reading } if reading == "To <login address>")
        );
        let domains = domains();
        let good = format!("Messages from @mail.anthropic.com Send to {ADDRESS}");
        let checker = GenericRuleChecker::new(ADDRESS, &domains);
        assert_eq!(checker.check(&reading(&good), &[], &off), Ok(()));
        assert_eq!(
            codes(checker.check(&reading(&good), &[], &on)),
            ["global-forwarding-to-inbound"]
        );
        let text = GlobalReading::of(
            &OutlineElement {
                role: "button".into(),
                ..OutlineElement::default()
            },
            ADDRESS,
            &redactor,
        );
        assert_eq!(text, GlobalReading::Unreadable);
    }

    #[test]
    fn the_summary_names_the_domains_and_hides_the_address() {
        let summary = ReadBackSummary {
            page_path: "/settings/rules".into(),
            rule_texts: vec!["Messages from @mail.anthropic.com Send to <login address>".into()],
            sender_domains: domains(),
            global_forwarding: Some("Off".into()),
            global_forwarding_checked: true,
        };
        let text = summary.render(Some("I created the rule"));
        assert!(text.contains("only mail from mail.anthropic.com"));
        assert!(text.contains("(unverified)"));
        assert!(!text.contains(ADDRESS));
        let subject = check_mail_subject("abc123", &domains());
        assert_eq!(
            subject,
            "Agent Harbor forwarding check abc123: mail.anthropic.com sign-in"
        );
    }
}

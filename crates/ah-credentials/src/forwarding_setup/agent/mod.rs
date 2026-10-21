// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Tier-2 interactive setup agent (`specs/Email-Login-Link-Forwarding.md`
//! § 5, "Tier-2 Interactive Setup Agent Contract"; Credential-Automation M23
//! part T2A).
//!
//! Tier 2 configures a sender-scoped forwarding rule in a web-mail whose
//! settings pages no shipped playbook knows. A model chooses the clicks
//! ([`policy::SetupAgentPolicy`]); everything that decides whether the
//! result is safe is deterministic code the model cannot influence:
//!
//! * [`tools`] — the closed tool set and its validation;
//! * [`harness::SetupAgentHarness`] — the only executor of tool calls: the
//!   budget, the origin allowlist, harness-supplied fill slots, the
//!   sensitive-field and destructive-action refusals, operator approval of
//!   committing actions (worded from what the harness read), step-ups,
//!   redaction ([`redact`]) and the action records ([`record`]); then the
//!   mandatory gate ([`super::gate`]) and the activation;
//! * [`AgentSetupPlan`] — what is validated and confirmed before the login
//!   mailbox exists (surface, origins, the confirmation sender domain, the
//!   data-egress consent).

pub mod harness;
pub mod policy;
pub mod record;
pub mod redact;
pub mod tools;

use serde::Serialize;
use url::Url;

use crate::login_mail_channel::{ChannelState, LoginMailChannelError};
use crate::login_sender_profiles::{LoginSenderProfiles, validate_custom_confirmation_domain};

use super::PlaybookError;
use super::gate::{GateViolation, ProbeError, ProbeFailure, ReadBackSummary};
use super::runner::Fallback;
use super::step_up::{OperatorPrompter, OperatorQuestion};
use super::target::is_loopback_url;
use record::{AgentActionRecord, BudgetUsage, PolicyViolation};
use tools::GiveUpReason;

pub use harness::{AgentBudget, AgentConfig, AgentTask, ApprovalMode, SetupAgentHarness};
pub use policy::{AgentTurn, PolicyReply, SetupAgentPolicy, SetupPolicyError, TranscriptEntry};
#[cfg(any(test, feature = "test-support"))]
pub use policy::{ScriptedSetupPolicy, ScriptedTurn, latest_outline_ref};
pub use tools::{RawToolCall, Slot, ToolCall};

/// The rule name the `rule_name` slot types.
pub const RULE_NAME: &str = "Agent Harbor login mail";

/// Why a Tier-2 setup failed (§ 5, "Failure codes (Tier 2)"). No variant
/// carries the login address, a link or a code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentSetupError {
    /// A native desktop mail client was asked for (web-mail only in M23).
    #[error(
        "Tier 2 drives web-mail only: rules in a desktop mail client run only while the client \
         runs, so they cannot forward unattended; configure the rule in the provider's web-mail"
    )]
    DesktopClientUnsupported,
    /// The origins were not confirmed at a terminal.
    #[error("the setup origins were not confirmed: {0}")]
    OriginNotConfirmed(String),
    /// The confirmation sender domain overlaps a login sender domain.
    #[error("the confirmation sender domain is refused: {0}")]
    ConfirmationDomainRefused(String),
    /// No model endpoint is configured (part T2B wires one).
    #[error("no LLM endpoint is configured for the setup agent")]
    NoLlmEndpoint,
    /// The operator did not consent to sending page content to the model.
    #[error("the operator did not allow the web-mail's page content to be sent to the model")]
    EgressNotConsented,
    /// The request is invalid.
    #[error("invalid setup request: {0}")]
    Invalid(String),
    /// A budget ran out.
    #[error("the setup agent exhausted its {0} budget")]
    BudgetExhausted(&'static str),
    /// The agent gave up.
    #[error("the setup agent gave up ({})", .0.code())]
    GaveUp(GiveUpReason),
    /// The policy failed (a provider error, a turn timeout, a script that
    /// ended).
    #[error("the setup agent's policy failed: {0}")]
    Policy(String),
    /// The read-back failed.
    #[error("the scope gate failed: {0}")]
    Gate(GateViolation),
    /// The operator rejected the harness-read rule summary.
    #[error("the operator rejected the rule the harness read")]
    OperatorRejectedRule,
    /// The positive probe failed.
    #[error("the delivery probe failed ({})", .0.code())]
    DeliveryProbeFailed(ProbeFailure),
    /// The check mail did not reach the account's inbox.
    #[error("the negative check mail was not confirmed in the account's inbox")]
    NegativeProbeNotDelivered,
    /// Mail from a foreign sender reached the login mailbox.
    #[error("mail from {0} reached the login mailbox: the forwarding is not sender-scoped")]
    NegativeProbeArrived(String),
    /// The server refused the activation.
    #[error("the server refused to activate the login mailbox: {0}")]
    ActivationRefused(LoginMailChannelError),
    /// A Tier-1 failure (step-up, window, browser, mailbox, cancel).
    #[error(transparent)]
    Playbook(PlaybookError),
}

impl AgentSetupError {
    /// The stable code used in reports and the CLI's JSON.
    pub fn code(&self) -> &'static str {
        match self {
            Self::DesktopClientUnsupported => "desktop-client-unsupported",
            Self::OriginNotConfirmed(_) => "origin-not-confirmed",
            Self::ConfirmationDomainRefused(_) => "confirmation-domain-refused",
            Self::NoLlmEndpoint => "no-llm-endpoint",
            Self::EgressNotConsented => "model-egress-not-consented",
            Self::Invalid(_) => "invalid-request",
            Self::BudgetExhausted(_) => "agent-budget-exhausted",
            Self::GaveUp(_) => "agent-gave-up",
            Self::Policy(_) => "agent-policy-failed",
            Self::Gate(violation) => violation.code(),
            Self::OperatorRejectedRule => "operator-rejected-rule",
            Self::DeliveryProbeFailed(_) => "delivery-probe-failed",
            Self::NegativeProbeNotDelivered => "negative-probe-not-delivered",
            Self::NegativeProbeArrived(_) => "negative-probe-arrived",
            Self::ActivationRefused(_) => "activation-refused",
            Self::Playbook(error) => error.code(),
        }
    }

    /// Whether the failure is the gate's (the report then offers the
    /// operator's options and the fallbacks).
    pub fn is_gate_failure(&self) -> bool {
        matches!(
            self,
            Self::Gate(_)
                | Self::OperatorRejectedRule
                | Self::DeliveryProbeFailed(_)
                | Self::NegativeProbeNotDelivered
                | Self::NegativeProbeArrived(_)
        )
    }
}

impl From<PlaybookError> for AgentSetupError {
    fn from(error: PlaybookError) -> Self {
        Self::Playbook(error)
    }
}

impl From<ProbeError> for AgentSetupError {
    fn from(error: ProbeError) -> Self {
        match error {
            ProbeError::Positive(failure) => Self::DeliveryProbeFailed(failure),
            ProbeError::NegativeNotDelivered => Self::NegativeProbeNotDelivered,
            ProbeError::NegativeArrived { sender_domain } => {
                Self::NegativeProbeArrived(sender_domain)
            }
            ProbeError::Mailbox(error) => Self::Playbook(PlaybookError::Mailbox(error)),
            ProbeError::Cancelled => Self::Playbook(PlaybookError::Cancelled),
        }
    }
}

/// An action the agent committed, with its undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommittedAction {
    /// The call number.
    pub seq: u32,
    /// The page path.
    pub page_path: String,
    /// The element's role and (redacted) name.
    pub element: String,
    /// How to undo it by hand (nothing is deleted at the provider).
    pub undo: String,
}

impl CommittedAction {
    /// The kind of applied change (`agent-committed-action`).
    pub const KIND: &'static str = "agent-committed-action";
}

/// The agent's part of a report (the JSON `agent` object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentReport {
    /// Every tool call.
    pub actions: Vec<AgentActionRecord>,
    /// The refused calls.
    pub policy_violations: Vec<PolicyViolation>,
    /// Whether an observation contained instruction-like text aimed at an
    /// assistant (a signal for the operator, not a defence).
    pub injection_suspected: bool,
    /// The budget used.
    pub budget: BudgetUsage,
    /// The committed actions, with their undo.
    pub committed: Vec<CommittedAction>,
}

/// One probe's result in the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResult {
    /// `passed`, or the failure code.
    pub outcome: String,
    /// The failure reason, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The gate's part of a report (the JSON `gate` object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GateReport {
    /// What the harness read, when the read-back ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_back: Option<ReadBackSummary>,
    /// The read-back's violations.
    pub violations: Vec<GateViolation>,
    /// Whether the operator confirmed the summary.
    pub operator_confirmed: bool,
    /// The positive probe, when it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub positive_probe: Option<ProbeResult>,
    /// The negative probe, when it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub negative_probe: Option<ProbeResult>,
    /// Whether mailbox-wide forwarding was read.
    pub global_forwarding_checked: bool,
    /// The mailbox's channel state after the run.
    pub channel_state: ChannelState,
}

impl GateReport {
    /// The report of a gate that did not run.
    pub fn not_run() -> Self {
        Self {
            read_back: None,
            violations: Vec::new(),
            operator_confirmed: false,
            positive_probe: None,
            negative_probe: None,
            global_forwarding_checked: false,
            channel_state: ChannelState::PendingVerification,
        }
    }
}

/// A run that passed the gate and activated the mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSetupReport {
    /// The agent's part.
    pub agent: AgentReport,
    /// The gate's part.
    pub gate: GateReport,
}

/// A failed run, with what it left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSetupFailure {
    /// Why it failed.
    pub error: AgentSetupError,
    /// The agent's part.
    pub agent: AgentReport,
    /// The gate's part (`GateReport::not_run` when it did not run).
    pub gate: GateReport,
    /// The fallbacks offered (gate failures and give-ups).
    pub fallbacks: Vec<Fallback>,
    /// Whether a still-open forwarding-confirmation login was closed.
    pub confirmation_login_closed: bool,
}

impl AgentSetupFailure {
    /// A human summary: the error, the committed actions and their undo,
    /// the operator's options and the fallbacks.
    pub fn summary(&self) -> String {
        let mut out = format!(
            "Tier-2 setup failed: {} ({})",
            self.error,
            self.error.code()
        );
        for violation in &self.gate.violations {
            out.push_str(&format!("\n  - {violation}"));
        }
        if self.agent.committed.is_empty() {
            out.push_str("\nThe setup agent committed nothing at the provider.");
        } else {
            out.push_str("\nActions the setup agent committed (left in place):");
            for action in &self.agent.committed {
                out.push_str(&format!(
                    "\n  - #{} {}: {}",
                    action.seq, action.element, action.undo
                ));
            }
        }
        if self.error.is_gate_failure() {
            out.push_str(
                "\nThe login mailbox stays pending-verification: no login mail is consumed. Fix \
                 or remove the rule at the provider, then revoke the mailbox (`ah credentials \
                 email-forwarding revoke <ACCOUNT>`) and run setup again.",
            );
        }
        if !self.fallbacks.is_empty() {
            out.push_str("\nWhat you can do instead (none of these was done):");
            for fallback in &self.fallbacks {
                out.push_str(&format!("\n  - {}: {}", fallback.code(), fallback.how()));
            }
        }
        out
    }
}

impl std::fmt::Display for AgentSetupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.summary())
    }
}

impl std::error::Error for AgentSetupFailure {}

/// Where the agent would act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSurface {
    /// The provider's web-mail in the visible setup window.
    Browser,
    /// A native desktop mail client (refused; § 5, "Scope").
    Desktop,
}

/// What a Tier-2 setup is asked to do, before anything is created (§ 5,
/// "Tier-2 CLI": validate, confirm the origins, then open the window and
/// create the mailbox).
#[derive(Debug, Clone)]
pub struct AgentSetupPlan {
    /// The surface.
    pub surface: AgentSurface,
    /// `--webmail-url` (https; loopback http only for a hermetic target).
    pub webmail_url: String,
    /// `--extra-origin` (a separate settings host).
    pub extra_origins: Vec<String>,
    /// `--confirmation-sender-domain` (default: the registrable domain of
    /// the web-mail's host).
    pub confirmation_sender_domain: Option<String>,
    /// The deployment's inbound mail domain, which a confirmation domain may
    /// not overlap.
    pub mail_domain: Option<String>,
    /// Whether the target is a hermetic (loopback) mock.
    pub hermetic: bool,
}

/// A validated plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPlan {
    /// The web-mail URL the window opens.
    pub start_url: String,
    /// The confirmed origins (the web-mail's first).
    pub origins: Vec<String>,
    /// The setup-scoped forwarding-confirmation sender domain.
    pub confirmation_sender_domain: String,
}

/// The origin of `raw`: `https`, or `http` on loopback when `hermetic`.
fn checked_origin(raw: &str, hermetic: bool, what: &str) -> Result<Url, AgentSetupError> {
    let url = Url::parse(raw)
        .map_err(|_| AgentSetupError::Invalid(format!("{what} {raw:?} is not a URL")))?;
    let ok = match url.scheme() {
        "https" => !hermetic || is_loopback_url(&url),
        "http" => hermetic && is_loopback_url(&url),
        _ => false,
    };
    if !ok || url.host_str().is_none() {
        return Err(AgentSetupError::Invalid(format!(
            "{what} must be an https URL{}",
            if hermetic {
                " (or a loopback http URL for a hermetic target)"
            } else {
                ""
            }
        )));
    }
    Ok(url)
}

/// The last two labels of `host` (an approximation of its registrable
/// domain without the Public Suffix List; the operator confirms it, and
/// `--confirmation-sender-domain` overrides it).
fn registrable_domain(host: &str) -> Option<String> {
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    if labels.len() < 2 || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    Some(labels[labels.len() - 2..].join(".").to_ascii_lowercase())
}

impl AgentSetupPlan {
    /// Validate the plan (§ 5, "Inputs the harness supplies, never the
    /// page"): the surface, the origins, and the confirmation sender domain
    /// against every login sender profile of `profiles` and the mail domain.
    pub fn validate(
        &self,
        profiles: &LoginSenderProfiles,
    ) -> Result<ValidatedPlan, AgentSetupError> {
        if self.surface == AgentSurface::Desktop {
            return Err(AgentSetupError::DesktopClientUnsupported);
        }
        let start = checked_origin(&self.webmail_url, self.hermetic, "--webmail-url")?;
        let mut origins = vec![start.origin().ascii_serialization()];
        for extra in &self.extra_origins {
            let url = checked_origin(extra, self.hermetic, "--extra-origin")?;
            let origin = url.origin().ascii_serialization();
            if !origins.contains(&origin) {
                origins.push(origin);
            }
        }
        if origins.len() > 8 {
            return Err(AgentSetupError::Invalid(
                "at most seven extra origins".to_string(),
            ));
        }
        let domain = match &self.confirmation_sender_domain {
            Some(domain) => domain.clone(),
            None => start.host_str().and_then(registrable_domain).ok_or_else(|| {
                AgentSetupError::Invalid(
                    "--confirmation-sender-domain is required when the web-mail's host has no \
                     domain"
                        .to_string(),
                )
            })?,
        };
        let confirmation_sender_domain =
            validate_custom_confirmation_domain(&domain, profiles, self.mail_domain.as_deref())
                .map_err(|e| AgentSetupError::ConfirmationDomainRefused(e.to_string()))?;
        Ok(ValidatedPlan {
            start_url: start.to_string(),
            origins,
            confirmation_sender_domain,
        })
    }

    /// Confirm the plan with the operator before anything is created: the
    /// origins and the confirmation sender domain, and (unless `egress_flag`
    /// gave it) the one-time consent to send page content to the model.
    /// Without a terminal a production setup is refused (the approvals and
    /// the gate need the operator).
    pub async fn confirm(
        &self,
        plan: &ValidatedPlan,
        operator: &dyn OperatorPrompter,
        interactive: bool,
        egress_flag: bool,
        model: Option<&str>,
    ) -> Result<(), AgentSetupError> {
        if !interactive && !self.hermetic {
            return Err(AgentSetupError::OriginNotConfirmed(
                "agent-interactive setup needs a terminal: the origins, the approvals and the \
                 gate are confirmed by the operator"
                    .to_string(),
            ));
        }
        let confirmed = operator
            .confirm(&OperatorQuestion::Origins {
                origins: plan.origins.clone(),
                confirmation_sender_domain: plan.confirmation_sender_domain.clone(),
            })
            .await;
        if !confirmed {
            return Err(AgentSetupError::OriginNotConfirmed(
                "the operator did not confirm them".to_string(),
            ));
        }
        if !egress_flag {
            let consented = operator
                .confirm(&OperatorQuestion::DataEgress {
                    model: model.map(str::to_string),
                    origins: plan.origins.clone(),
                })
                .await;
            if !consented {
                return Err(AgentSetupError::EgressNotConsented);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(url: &str, domain: Option<&str>, hermetic: bool) -> AgentSetupPlan {
        AgentSetupPlan {
            surface: AgentSurface::Browser,
            webmail_url: url.to_string(),
            extra_origins: Vec::new(),
            confirmation_sender_domain: domain.map(str::to_string),
            mail_domain: Some("ah.example.test".to_string()),
            hermetic,
        }
    }

    #[test]
    fn plans_validate_origins_and_the_confirmation_domain() {
        let profiles = LoginSenderProfiles::built_in();
        let ok = plan("https://webmail.corp.example.net/settings", None, false)
            .validate(&profiles)
            .unwrap();
        assert_eq!(ok.origins, ["https://webmail.corp.example.net"]);
        assert_eq!(ok.confirmation_sender_domain, "example.net");
        for refused in [
            "mail.anthropic.com",
            "anthropic.com",
            "x.mail.anthropic.com",
            "ah.example.test",
        ] {
            assert_eq!(
                plan("https://webmail.corp.example.net/", Some(refused), false)
                    .validate(&profiles)
                    .unwrap_err()
                    .code(),
                "confirmation-domain-refused",
                "{refused}"
            );
        }
        assert_eq!(
            plan("http://webmail.corp.example.net/", None, false)
                .validate(&profiles)
                .unwrap_err()
                .code(),
            "invalid-request"
        );
        assert_eq!(
            plan("http://127.0.0.1:9/", None, true).validate(&profiles).unwrap_err().code(),
            "invalid-request",
            "a loopback host has no domain to default to"
        );
        assert!(
            plan("http://127.0.0.1:9/", Some("custommail.example.test"), true)
                .validate(&profiles)
                .is_ok()
        );
        let desktop = AgentSetupPlan {
            surface: AgentSurface::Desktop,
            ..plan("https://webmail.corp.example.net/", None, false)
        };
        assert_eq!(
            desktop.validate(&profiles).unwrap_err().code(),
            "desktop-client-unsupported"
        );
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials email-forwarding setup --mode agent-interactive`: the
//! Tier-2 interactive setup agent (`specs/Email-Login-Link-Forwarding.md`
//! § 5, "Tier-2 CLI"; Credential-Automation M23 part T2A).
//!
//! The order is Tier 1's, and every refusal happens before the login mailbox
//! exists:
//!
//! 1. validate the options ([`plan_agent_interactive`]): the surface (web-mail
//!    only), the origins, the confirmation sender domain against every login
//!    sender profile, the sender profiles, the budget and timeouts, and the
//!    model endpoint ([`resolve_policy`]: the LLM policy of part T2B on the
//!    deployment's LLM API proxy; without one a run stops here with
//!    `no-llm-endpoint`);
//! 2. confirm the origins at the terminal, and the one-time consent to send
//!    page content (the login address and codes redacted) to the model —
//!    `--allow-page-content-to-model` gives it on the command line
//!    (operator decision 1, 2026-10-21);
//! 3. open the visible window and prove it visible;
//! 4. create the login mailbox in `pending-verification`, run the agent and
//!    the gate ([`drive_agent_setup`], the library entry point the hermetic
//!    tests call with a scripted policy).
//!
//! Steps 2-4 are [`run_agent_session`], which `setup` calls after step 1 and
//! the end-to-end test calls with a scripted terminal.
//!
//! The terminal operator ([`TerminalOperator`]) prints the prompts on stderr
//! and reads the answers from stdin ([`StdioTerminal`]); it never prints the
//! login address.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

use ah_credentials::claude_email_login::DriverProbeTrigger;
use ah_credentials::forwarding_setup::agent::harness::{
    AgentBudget, AgentConfig, AgentTask, ApprovalMode, SetupAgentHarness,
};
use ah_credentials::forwarding_setup::agent::{
    AgentSetupError, AgentSetupPlan, AgentSurface, SetupAgentPolicy, ValidatedPlan,
};
use ah_credentials::forwarding_setup::gate::ProbeConfig;
use ah_credentials::forwarding_setup::{
    ApprovalRequest, OperatorPrompter, OperatorQuestion, PlaybookTarget, SetupBrowser, StepUpPrompt,
};
use ah_credentials::login_sender_profiles::LoginSenderProfiles;
use clap::ValueEnum;
use serde_json::{Value, json};

use super::email_forwarding::{LoginMailboxClient, RestLoginMailChannel};
use super::email_forwarding_playbook::{STEP_UP_TIMEOUT_RANGE, resolve_sender_profiles};
use super::setup_agent_llm::{LlmSetupPolicy, resolve_setup_llm_endpoint};

/// `--approve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ApproveArg {
    /// Committing actions only (operator decision 2: the default).
    #[default]
    Commits,
    /// Every mutating action.
    EveryAction,
}

/// `--probe-trigger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ProbeTriggerArg {
    /// The operator requests the sign-in mail (operator decision 3).
    #[default]
    Operator,
    /// The live Claude email-login driver requests it in a visible window
    /// (`claude` profile only; needs `--account-email`).
    Driver,
}

/// `--surface`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum SurfaceArg {
    /// The provider's web-mail in the visible setup window.
    #[default]
    Browser,
    /// A native desktop mail client (refused: web-mail only in M23).
    Desktop,
}

/// The `--mode agent-interactive` options.
#[derive(Debug, Clone, Default)]
pub struct AgentInteractiveOptions {
    /// `--webmail-url`.
    pub webmail_url: Option<String>,
    /// `--extra-origin`.
    pub extra_origins: Vec<String>,
    /// `--confirmation-sender-domain`.
    pub confirmation_sender_domain: Option<String>,
    /// `--account-email`.
    pub account_email: Option<String>,
    /// `--sender-profile`.
    pub sender_profiles: Vec<String>,
    /// `--llm-model`.
    pub llm_model: Option<String>,
    /// `--agent-max-steps`.
    pub agent_max_steps: Option<u32>,
    /// `--approve`.
    pub approve: ApproveArg,
    /// `--probe-trigger`.
    pub probe_trigger: ProbeTriggerArg,
    /// `--probe-timeout-seconds`.
    pub probe_timeout_seconds: Option<u64>,
    /// `--negative-window-seconds`.
    pub negative_window_seconds: Option<u64>,
    /// `--step-up-timeout-seconds`.
    pub step_up_timeout_seconds: Option<u64>,
    /// `--surface`.
    pub surface: SurfaceArg,
    /// `--allow-page-content-to-model`.
    pub allow_page_content_to_model: bool,
}

/// A validated `--mode agent-interactive` request.
#[derive(Debug, Clone)]
pub struct AgentPlanned {
    /// The plan (for the origin confirmation).
    pub plan: AgentSetupPlan,
    /// What it validated to.
    pub validated: ValidatedPlan,
    /// The login sender profiles and their domains.
    pub sender_profiles: Vec<String>,
    /// Their sender domains.
    pub sender_domains: Vec<String>,
    /// The run's limits and timings.
    pub config: AgentConfig,
    /// `--account-email`.
    pub account_email: Option<String>,
    /// `--llm-model`.
    pub llm_model: Option<String>,
    /// `--allow-page-content-to-model`.
    pub egress_flag: bool,
    /// `--probe-trigger`.
    pub probe_trigger: ProbeTriggerArg,
}

/// The bounds of `--probe-timeout-seconds` (the server caps a pending
/// login's window at 900 seconds).
const PROBE_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 60..=900;
/// The bounds of `--negative-window-seconds`.
const NEGATIVE_WINDOW_RANGE: std::ops::RangeInclusive<u64> = 30..=1800;

/// Validate the options (step 1 of the module documentation). `hermetic`
/// allows loopback http origins (tests).
pub fn plan_agent_interactive(
    options: &AgentInteractiveOptions,
    hermetic: bool,
) -> Result<AgentPlanned, AgentSetupError> {
    let surface = match options.surface {
        SurfaceArg::Browser => AgentSurface::Browser,
        SurfaceArg::Desktop => AgentSurface::Desktop,
    };
    if surface == AgentSurface::Desktop {
        return Err(AgentSetupError::DesktopClientUnsupported);
    }
    let webmail_url = options.webmail_url.clone().ok_or_else(|| {
        AgentSetupError::Invalid("--mode agent-interactive needs --webmail-url".to_string())
    })?;
    let (sender_profiles, sender_domains) = resolve_sender_profiles(&options.sender_profiles)
        .map_err(|e| AgentSetupError::Invalid(e.to_string()))?;
    if options.probe_trigger == ProbeTriggerArg::Driver {
        // The live Claude email-login driver requests Claude's sign-in mail
        // only, at the address Claude mails (`specs/Email-Login-Link-
        // Forwarding.md` § "Claude Email-Login Driver (CM5)", "The Tier-2
        // probe trigger").
        if sender_profiles.iter().any(|p| p != "claude") {
            return Err(AgentSetupError::Invalid(
                "--probe-trigger driver requests Claude's sign-in mail only; use it with \
                 --sender-profile claude, or --probe-trigger operator"
                    .to_string(),
            ));
        }
        if options.account_email.is_none() {
            return Err(AgentSetupError::Invalid(
                "--probe-trigger driver needs --account-email (the address Claude mails)"
                    .to_string(),
            ));
        }
    }
    let plan = AgentSetupPlan {
        surface,
        webmail_url,
        extra_origins: options.extra_origins.clone(),
        confirmation_sender_domain: options.confirmation_sender_domain.clone(),
        mail_domain: None,
        hermetic,
    };
    let validated = plan.validate(&LoginSenderProfiles::built_in())?;
    let mut budget = AgentBudget::default();
    if let Some(steps) = options.agent_max_steps {
        budget = budget.with_max_calls(steps)?;
    }
    let step_up = options.step_up_timeout_seconds.unwrap_or(600);
    if !STEP_UP_TIMEOUT_RANGE.contains(&step_up) {
        return Err(AgentSetupError::Invalid(
            "--step-up-timeout-seconds must be between 30 and 3600".to_string(),
        ));
    }
    let probe = options.probe_timeout_seconds.unwrap_or(600);
    if !PROBE_TIMEOUT_RANGE.contains(&probe) {
        return Err(AgentSetupError::Invalid(
            "--probe-timeout-seconds must be between 60 and 900".to_string(),
        ));
    }
    let negative = options.negative_window_seconds.unwrap_or(300);
    if !NEGATIVE_WINDOW_RANGE.contains(&negative) {
        return Err(AgentSetupError::Invalid(
            "--negative-window-seconds must be between 30 and 1800".to_string(),
        ));
    }
    let config = AgentConfig {
        budget,
        approval: match options.approve {
            ApproveArg::Commits => ApprovalMode::Commits,
            ApproveArg::EveryAction => ApprovalMode::EveryAction,
        },
        step_up_timeout: Duration::from_secs(step_up),
        probes: ProbeConfig {
            probe_timeout: Duration::from_secs(probe),
            negative_window: Duration::from_secs(negative),
            ..ProbeConfig::default()
        },
        ..AgentConfig::default()
    };
    Ok(AgentPlanned {
        plan,
        validated,
        sender_profiles,
        sender_domains,
        config,
        account_email: options.account_email.clone(),
        llm_model: options.llm_model.clone(),
        egress_flag: options.allow_page_content_to_model,
        probe_trigger: options.probe_trigger,
    })
}

/// The setup agent's model (step 1, part T2B): [`LlmSetupPolicy`] on the
/// deployment's LLM API proxy, the endpoint `ah ask` pins local agents to
/// ([`resolve_setup_llm_endpoint`]; `lookup` is the process environment in
/// production), with `--llm-model` overriding the deployment's default
/// model. Without an endpoint setup stops with `no-llm-endpoint` before
/// anything is created. On success `planned.llm_model` names the model the
/// run uses, so the data-egress notice and consent name it.
pub fn resolve_policy(
    planned: &mut AgentPlanned,
    lookup: &dyn Fn(&str) -> Option<String>,
    presets: &[ah_config_types::llm_provider::LlmProviderPreset],
) -> Result<LlmSetupPolicy, AgentSetupError> {
    let endpoint = resolve_setup_llm_endpoint(lookup, presets, planned.llm_model.as_deref())?;
    planned.llm_model = Some(endpoint.model.clone());
    // One HTTP request may take as long as the harness allows a turn; the
    // harness's timeout ends the run either way.
    LlmSetupPolicy::new(endpoint, planned.config.budget.turn_timeout)
        .map_err(|e| AgentSetupError::Invalid(e.to_string()))
}

/// The notice printed before the window opens (operator decision 1): page
/// content leaves the machine, redacted.
pub fn egress_notice(planned: &AgentPlanned) -> String {
    format!(
        "The setup agent reads the settings pages of {} and sends their content, with the login \
         address and confirmation codes removed, to {} through the deployment's LLM proxy: it \
         leaves this machine. The agent can only type values Agent Harbor supplies, every \
         committing action needs your approval, and the result is verified before any login \
         mail is consumed.",
        planned.validated.origins.join(", "),
        planned
            .llm_model
            .as_deref()
            .map_or("the deployment's default model".to_string(), |m| format!(
                "the model {m}"
            ))
    )
}

/// What a Tier-2 run produced: the JSON document's `agent` and `gate`
/// objects and, on failure, the error `setup` exits with.
#[derive(Debug)]
pub struct AgentOutcome {
    /// `{"action": "agent-interactive" | "agent-interactive-failed", "agent", "gate", …}`.
    pub value: Value,
    /// The failure summary (what was left in place), when the run failed.
    pub error: Option<anyhow::Error>,
}

/// Step 4 (module documentation), the library entry point: create the login
/// mailbox of `account` in `pending-verification` on `client`'s server and
/// run the agent in `browser` with `policy`, then the gate. Returns the
/// created address response's fields in `value["address"]`-free form: the
/// address is never part of the outcome.
#[allow(clippy::too_many_arguments)]
pub async fn drive_agent_setup(
    planned: &AgentPlanned,
    client: &LoginMailboxClient,
    account: &str,
    slug: Option<&str>,
    target: PlaybookTarget,
    browser: &dyn SetupBrowser,
    operator: &dyn OperatorPrompter,
    policy: &dyn SetupAgentPolicy,
    egress_consented: bool,
) -> anyhow::Result<AgentOutcome> {
    let created = client
        .create_in_state(account, slug, Some("pending-verification"))
        .await
        .map_err(|error| {
            anyhow::Error::new(error)
                .context(format!("set up the login mailbox on {}", client.base_url()))
        })?;
    let channel = RestLoginMailChannel::new(client.clone(), account);
    let task = AgentTask {
        login_address: created.address.clone(),
        sender_profiles: planned.sender_profiles.clone(),
        sender_domains: planned.sender_domains.clone(),
        confirmation_sender_domain: planned.validated.confirmation_sender_domain.clone(),
        origins: planned.validated.origins.clone(),
        start_url: planned.validated.start_url.clone(),
        target,
        account_email: planned.account_email.clone(),
        egress_consented,
    };
    let harness = SetupAgentHarness::new(&channel, browser, operator, policy)
        .with_config(planned.config.clone());
    Ok(match harness.run(&task).await {
        Ok(report) => AgentOutcome {
            value: json!({
                "action": "agent-interactive",
                "account": account,
                "agent": report.agent,
                "gate": report.gate,
            }),
            error: None,
        },
        Err(failure) => AgentOutcome {
            value: json!({
                "action": "agent-interactive-failed",
                "account": account,
                "error": failure.error.code(),
                "agent": failure.agent,
                "gate": failure.gate,
                "fallbacks": failure.fallbacks.iter().map(|f| f.code()).collect::<Vec<_>>(),
            }),
            error: Some(anyhow::anyhow!("{}", failure.summary())),
        },
    })
}

/// Steps 2-4 of the module documentation, after the policy resolved: print
/// the data-egress notice, confirm the origins and the egress at
/// `operator`'s terminal, open the visible window (`open_window`, awaited
/// only after the confirmation), then [`drive_agent_setup`]. A refusal
/// before the window opens is the outer error and nothing exists; once the
/// window is open the run's result is returned with it, for the caller to
/// close it (`setup` keeps a failed run's window open for the operator).
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_session<B, F>(
    planned: &AgentPlanned,
    policy: &dyn SetupAgentPolicy,
    operator: &TerminalOperator,
    open_window: F,
    client: &LoginMailboxClient,
    account: &str,
    slug: Option<&str>,
    target: PlaybookTarget,
) -> anyhow::Result<(anyhow::Result<AgentOutcome>, B)>
where
    B: SetupBrowser,
    F: std::future::Future<Output = anyhow::Result<B>>,
{
    operator.terminal.show(&egress_notice(planned));
    planned
        .plan
        .confirm(
            &planned.validated,
            operator,
            operator.is_interactive(),
            planned.egress_flag,
            planned.llm_model.as_deref(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e} ({})", e.code()))?;
    let browser = open_window.await?;
    // `--probe-trigger driver`: the gate's "request a sign-in mail" question
    // is answered by the live Claude email-login driver in its own visible
    // window (`super::email_login::ElectronSignInMailRequester`); every other
    // prompt still goes to the operator.
    let requester = match (planned.probe_trigger, planned.account_email.as_deref()) {
        (ProbeTriggerArg::Driver, Some(email)) => Some(
            super::email_login::ElectronSignInMailRequester::production(email, operator.clone()),
        ),
        _ => None,
    };
    let trigger = requester.as_ref().map(|r| DriverProbeTrigger::new(operator, r));
    let prompter: &dyn OperatorPrompter = match &trigger {
        Some(trigger) => trigger,
        None => operator,
    };
    let outcome = drive_agent_setup(
        planned, client, account, slug, target, &browser, prompter, policy, true,
    )
    .await;
    Ok((outcome, browser))
}

/// What `setup --mode agent-interactive` prints on stdout for `outcome`:
/// with `json`, exactly one JSON document (the `agent` and `gate` objects);
/// otherwise the one-line result of a run that passed the gate (a failure is
/// reported on stderr by the exit error).
pub fn write_agent_result(
    out: &mut dyn Write,
    outcome: &AgentOutcome,
    account: &str,
    json: bool,
) -> std::io::Result<()> {
    if json {
        let document =
            serde_json::to_string_pretty(&outcome.value).map_err(std::io::Error::other)?;
        writeln!(out, "{document}")
    } else if outcome.error.is_none() {
        writeln!(
            out,
            "The forwarding rule passed the scope and delivery gate; the login mailbox of \
             account '{account}' is active."
        )
    } else {
        Ok(())
    }
}

/// The terminal the operator answers at: the process's stderr and stdin in
/// production ([`StdioTerminal`]); a scripted terminal in the end-to-end
/// tests, which answers the same prompts the operator would read.
pub trait OperatorTerminal: Send + Sync {
    /// Whether an operator is there to answer (approvals and the gate need
    /// one).
    fn interactive(&self) -> bool;
    /// Show the operator one message.
    fn show(&self, line: &str);
    /// Ask `question` and wait for the answer line (`yes_no`: a `[y/N]`
    /// question). `None` when nobody can answer. Blocking: called on the
    /// blocking pool.
    fn ask(&self, question: &str, yes_no: bool) -> Option<String>;
}

/// stderr and stdin (module documentation). Without a terminal nothing is
/// asked and every question is answered "no".
#[derive(Debug, Default, Clone, Copy)]
pub struct StdioTerminal;

impl StdioTerminal {
    /// Whether stdin and stderr are a terminal.
    pub fn is_terminal() -> bool {
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }
}

impl OperatorTerminal for StdioTerminal {
    fn interactive(&self) -> bool {
        Self::is_terminal()
    }

    fn show(&self, line: &str) {
        eprintln!("{line}");
    }

    fn ask(&self, question: &str, yes_no: bool) -> Option<String> {
        if !Self::is_terminal() {
            return None;
        }
        let mut stderr = std::io::stderr();
        let suffix = if yes_no { " [y/N] " } else { "\n> " };
        let _ = write!(stderr, "{question}{suffix}");
        let _ = stderr.flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok()?;
        Some(line.trim().to_string())
    }
}

/// The operator at the terminal (module documentation): prompts and answers
/// through an [`OperatorTerminal`]. It never shows the login address (every
/// prompt is built from redacted text).
#[derive(Clone)]
pub struct TerminalOperator {
    terminal: std::sync::Arc<dyn OperatorTerminal>,
}

impl Default for TerminalOperator {
    fn default() -> Self {
        Self::new(std::sync::Arc::new(StdioTerminal))
    }
}

impl std::fmt::Debug for TerminalOperator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalOperator").finish_non_exhaustive()
    }
}

impl TerminalOperator {
    /// The operator at `terminal`.
    pub fn new(terminal: std::sync::Arc<dyn OperatorTerminal>) -> Self {
        Self { terminal }
    }

    /// Whether an operator is there to answer.
    pub fn is_interactive(&self) -> bool {
        self.terminal.interactive()
    }

    async fn ask(&self, question: String, yes_no: bool) -> Option<String> {
        if !self.terminal.interactive() {
            return None;
        }
        let terminal = std::sync::Arc::clone(&self.terminal);
        tokio::task::spawn_blocking(move || terminal.ask(&question, yes_no))
            .await
            .ok()
            .flatten()
    }

    fn yes(answer: Option<String>) -> bool {
        answer.is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"))
    }
}

#[async_trait::async_trait]
impl OperatorPrompter for TerminalOperator {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        self.terminal.show(&format!("ACTION NEEDED: {}", prompt.instructions));
    }

    async fn step_up_cleared(&self, _prompt: &StepUpPrompt) {
        self.terminal.show("Verified; the setup agent continues.");
    }

    async fn notice(&self, message: &str) {
        self.terminal.show(&format!("NOTE: {message}"));
    }

    async fn approve(&self, request: &ApprovalRequest) -> bool {
        Self::yes(self.ask(request.render(), true).await)
    }

    async fn confirm(&self, question: &OperatorQuestion) -> bool {
        Self::yes(self.ask(question.text(), true).await)
    }

    async fn guidance(&self, message: &str) -> Option<String> {
        self.ask(message.to_string(), false).await.filter(|a| !a.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> AgentInteractiveOptions {
        AgentInteractiveOptions {
            webmail_url: Some("https://webmail.corp.example.net/settings".into()),
            ..AgentInteractiveOptions::default()
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn options_are_validated_before_anything_exists() {
        let planned = plan_agent_interactive(&options(), false).expect("plan");
        assert_eq!(
            planned.validated.origins,
            ["https://webmail.corp.example.net"]
        );
        assert_eq!(planned.sender_domains, ["mail.anthropic.com"]);
        assert_eq!(planned.config.approval, ApprovalMode::Commits);
        for (broken, code) in [
            (
                AgentInteractiveOptions {
                    surface: SurfaceArg::Desktop,
                    ..options()
                },
                "desktop-client-unsupported",
            ),
            (
                AgentInteractiveOptions {
                    webmail_url: None,
                    ..options()
                },
                "invalid-request",
            ),
            (
                AgentInteractiveOptions {
                    confirmation_sender_domain: Some("anthropic.com".into()),
                    ..options()
                },
                "confirmation-domain-refused",
            ),
            (
                AgentInteractiveOptions {
                    probe_trigger: ProbeTriggerArg::Driver,
                    ..options()
                },
                "invalid-request",
            ),
            (
                AgentInteractiveOptions {
                    agent_max_steps: Some(5),
                    ..options()
                },
                "invalid-request",
            ),
            (
                AgentInteractiveOptions {
                    sender_profiles: vec!["google-forwarding-confirmation".into()],
                    ..options()
                },
                "invalid-request",
            ),
        ] {
            assert_eq!(
                plan_agent_interactive(&broken, false).unwrap_err().code(),
                code
            );
        }
        // `--probe-trigger driver` (the live Claude email-login driver):
        // accepted with the address Claude mails, for the `claude` profile
        // only; without the address it is the refusal above.
        let driver = plan_agent_interactive(
            &AgentInteractiveOptions {
                probe_trigger: ProbeTriggerArg::Driver,
                account_email: Some("alice@mail.example.test".into()),
                ..options()
            },
            false,
        )
        .expect("the driver may trigger the probe");
        assert_eq!(driver.probe_trigger, ProbeTriggerArg::Driver);
        assert_eq!(
            plan_agent_interactive(
                &AgentInteractiveOptions {
                    probe_trigger: ProbeTriggerArg::Driver,
                    account_email: Some("alice@mail.example.test".into()),
                    sender_profiles: vec!["openai".into()],
                    ..options()
                },
                false,
            )
            .unwrap_err()
            .code(),
            "invalid-request"
        );
        // No model endpoint: refused before anything exists. With one, the
        // run names the model it uses (the deployment's default, or
        // --llm-model).
        let mut no_endpoint = planned.clone();
        assert_eq!(
            resolve_policy(&mut no_endpoint, &|_| None, &[]).err().map(|e| e.code()),
            Some("no-llm-endpoint")
        );
        let mut proxied = planned.clone();
        let env = |name: &str| match name {
            "AH_DEFAULT_LLM_PROVIDER_URL" => Some("http://127.0.0.1:9/v1".to_string()),
            "AH_DEFAULT_LLM_PROVIDER_MODEL" => Some("deployment-model".to_string()),
            _ => None,
        };
        resolve_policy(&mut proxied, &env, &[]).expect("a policy");
        assert_eq!(proxied.llm_model.as_deref(), Some("deployment-model"));
        assert!(egress_notice(&proxied).contains("the model deployment-model"));
        assert!(egress_notice(&planned).contains("leaves this machine"));
    }
}

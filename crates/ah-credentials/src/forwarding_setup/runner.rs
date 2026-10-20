// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The step model and the playbook runner (`specs/Email-Login-Link-Forwarding.md`
//! § 4, "Step model" and "Pause for human step-up and resume").
//!
//! A [`Playbook`] declares typed steps ([`StepSpec`]) and implements the
//! provider-specific ones (`Browser`, `Api`) plus [`Playbook::observe`], which
//! reads the provider's [`ForwardingState`]. The runner owns the generic
//! steps (`AwaitConfirmation`, `StepUp`, `Verify`) and the rules every step
//! follows:
//!
//! 1. it reads the state before each step and skips a step whose effect is
//!    already present (`already-satisfied`);
//! 2. it opens the `ForwardingSetupSession` before a step that makes the
//!    provider send its confirmation mail;
//! 3. when a step hits a step-up challenge it prompts the operator, waits for
//!    the challenge to clear (or times out, or is cancelled), reads the state
//!    again and re-runs that step from its start — at most
//!    [`RunnerConfig::max_step_ups_per_step`] times;
//! 4. a failed run closes the pending confirmation login and reports exactly
//!    the changes it applied ([`SetupFailure`]);
//! 5. before the first step of a production run it asks the browser to prove
//!    its window is visible ([`SetupBrowser::verify_visible`]); before each
//!    step-up prompt it brings the window to the front and asks for that
//!    proof again (part B: a window that cannot be shown then ends the run
//!    with [`PlaybookError::WindowNotVisible`], because the operator cannot
//!    complete a step-up in a window they cannot see); and a window the
//!    operator closed ends the run like a cancellation
//!    ([`PlaybookError::WindowClosed`], the applied changes reported);
//! 6. it applies the scope gate of the provider's
//!    [`ForwardingModel`](super::scope::ForwardingModel), and a run that
//!    stops because sender-scoped forwarding is impossible (or the delivery
//!    probe failed) lists the [`Fallback`]s, running none of them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::login_mail_channel::LoginMailChannel;

use super::PlaybookError;
use super::browser::{BrowserError, ElementInfo, PageSnapshot, SetupBrowser};
use super::html::Locator;
use super::provider::MailProvider;
use super::scope::{ForwardingState, ScopeReport, ScopeViolation, verify_scope};
use super::session::{ConfirmationFollower, ForwardingSetupSession};
use super::step_up::{OperatorPrompter, SetupCancel, StepUpKind, StepUpPrompt, detect_step_up};
use super::target::WindowMode;
use super::target::{PlaybookTarget, enforce_window_policy};

/// The kind of a playbook step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// Drives the provider's settings UI in the visible window.
    Browser,
    /// Calls the provider's settings API.
    Api,
    /// Waits for the forwarding confirmation and confirms the destination.
    AwaitConfirmation,
    /// A step-up checkpoint: pauses for the operator if the provider is
    /// challenging. The runner also records one whenever it pauses.
    StepUp,
    /// The scope and delivery verification step; always last.
    Verify,
}

impl StepKind {
    /// The stable identifier used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Api => "api",
            Self::AwaitConfirmation => "await-confirmation",
            Self::StepUp => "step-up",
            Self::Verify => "verify",
        }
    }
}

/// One declared step of a playbook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSpec {
    /// The stable step identifier.
    pub id: &'static str,
    /// Its kind.
    pub kind: StepKind,
    /// What it does, for the operator.
    pub description: &'static str,
    /// Whether running it makes the provider mail a forwarding confirmation
    /// (the runner opens the `ForwardingSetupSession` first).
    pub triggers_confirmation: bool,
}

impl StepSpec {
    /// A step that does not trigger a confirmation mail.
    pub const fn new(id: &'static str, kind: StepKind, description: &'static str) -> Self {
        Self {
            id,
            kind,
            description,
            triggers_confirmation: false,
        }
    }

    /// A step that makes the provider mail a forwarding confirmation.
    pub const fn triggering(id: &'static str, kind: StepKind, description: &'static str) -> Self {
        Self {
            id,
            kind,
            description,
            triggers_confirmation: true,
        }
    }
}

/// A change a run made at the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppliedChange {
    /// The inbound address was registered as a forwarding address.
    ForwardingAddressRegistered,
    /// The inbound address was confirmed.
    ForwardingAddressConfirmed,
    /// Global forwarding to the inbound address was turned off.
    GlobalForwardingDisabled,
    /// The sender-scoped filter was created.
    SenderFilterCreated,
    /// Part B: the sender-scoped redirect rule was created (Outlook; part C:
    /// a Fastmail "Send a copy to" rule).
    RedirectRuleCreated,
}

impl AppliedChange {
    /// The stable identifier used in reports.
    pub fn code(self) -> &'static str {
        match self {
            Self::ForwardingAddressRegistered => "forwarding-address-registered",
            Self::ForwardingAddressConfirmed => "forwarding-address-confirmed",
            Self::GlobalForwardingDisabled => "global-forwarding-disabled",
            Self::SenderFilterCreated => "sender-filter-created",
            Self::RedirectRuleCreated => "redirect-rule-created",
        }
    }

    /// How to undo it by hand.
    pub fn undo_hint(self, provider: MailProvider) -> String {
        match self {
            Self::ForwardingAddressRegistered | Self::ForwardingAddressConfirmed => format!(
                "remove the Agent Harbor login address from the forwarding addresses in {provider} \
                 (nothing is forwarded to it until a filter uses it)"
            ),
            Self::GlobalForwardingDisabled => format!(
                "nothing to undo: global forwarding in {provider} pointed at the Agent Harbor \
                 address and is now off"
            ),
            // Part C: Proton's filter is a forwarding rule, whose Delete also
            // removes the registered destination.
            Self::SenderFilterCreated if provider == MailProvider::ProtonMail => format!(
                "delete the forwarding rule to the Agent Harbor login address in {provider} \
                 (Settings → All settings → Forward and auto-reply → Forward emails; the rule's \
                 actions → Delete)"
            ),
            Self::SenderFilterCreated => format!(
                "delete the filter that forwards to the Agent Harbor login address in {provider}"
            ),
            // Part C: Fastmail's "Send a copy to" rules are redirects too.
            Self::RedirectRuleCreated if provider == MailProvider::Fastmail => format!(
                "delete each rule \"Agent Harbor login mail\" in {provider} (Settings → Filters & \
                 Rules)"
            ),
            Self::RedirectRuleCreated => format!(
                "delete the rule \"Agent Harbor login mail\" in {provider} (Settings → Mail → \
                 Rules)"
            ),
        }
    }
}

/// A way to receive login mail when sender-scoped forwarding is impossible
/// (`specs/Email-Login-Link-Forwarding.md` § 4, "Fallbacks when
/// sender-scoped forwarding is impossible"). A run only lists them; each has
/// a cost the operator chooses. Mailbox-wide forwarding is never one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Forward the single login mail by hand and relay it.
    ManualRelay,
    /// Move the LLM account's login address to a provider that can scope.
    ChangeLoginAddress,
    /// Opt-in IMAP read of the whole mailbox (not least privilege).
    ImapRead,
}

impl Fallback {
    /// Every fallback, in the spec's order.
    pub const ALL: [Fallback; 3] = [Self::ManualRelay, Self::ChangeLoginAddress, Self::ImapRead];

    /// The stable identifier used in reports.
    pub fn code(self) -> &'static str {
        match self {
            Self::ManualRelay => "manual-relay",
            Self::ChangeLoginAddress => "change-login-address",
            Self::ImapRead => "imap-read",
        }
    }

    /// What the operator does for it: the command or the setting.
    pub fn how(self) -> &'static str {
        match self {
            Self::ManualRelay => {
                "manual relay (least privilege, not unattended): at login time forward the one \
                 login mail to the login address by hand, then run `ah credentials \
                 email-forwarding receive <ACCOUNT> --profile claude --reveal`, or enter the \
                 code at the login prompt"
            }
            Self::ChangeLoginAddress => {
                "change the login address of the LLM account to an address on a provider that can \
                 forward by sender (for example Gmail or Fastmail, or a domain with Cloudflare \
                 Email Routing rules)"
            }
            Self::ImapRead => {
                "opt-in IMAP read with an app password (explicit and not least privilege: it \
                 grants Agent Harbor read access to the whole mailbox)"
            }
        }
    }

    /// The fallbacks a failure offers: all of them when sender-scoped
    /// forwarding is unavailable or the delivery probe failed, none
    /// otherwise.
    pub fn for_error(error: &PlaybookError) -> Vec<Fallback> {
        let offered = match error {
            PlaybookError::SenderScopedForwardingUnavailable { .. } => true,
            PlaybookError::ScopeViolations(violations) => {
                violations.iter().any(|v| matches!(v, ScopeViolation::DeliveryProbeFailed(_)))
            }
            _ => false,
        };
        if offered {
            Self::ALL.to_vec()
        } else {
            Vec::new()
        }
    }
}

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// It ran and made its change (or, for `Verify`, passed).
    Done,
    /// Its effect was already present; nothing was changed.
    AlreadySatisfied,
    /// A step-up challenge of this kind paused it and then cleared.
    StepUpCleared(StepUpKind),
}

/// One transcript entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecord {
    /// The step id (`observe` for a state read).
    pub step: &'static str,
    /// The step kind (`StepUp` for a pause).
    pub kind: StepKind,
    /// The outcome.
    pub outcome: StepOutcome,
}

/// A successful run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupReport {
    /// The provider.
    pub provider: MailProvider,
    /// What happened, in order.
    pub transcript: Vec<StepRecord>,
    /// The changes made, in order.
    pub applied: Vec<AppliedChange>,
    /// What the gate established.
    pub scope: ScopeReport,
    /// What the operator should know about the result (part B: Microsoft
    /// 365 tenant policy, a rule left unchanged, …). Never secret.
    pub notes: Vec<String>,
}

/// A failed or cancelled run, with exactly what it left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupFailure {
    /// The provider.
    pub provider: MailProvider,
    /// Why it failed.
    pub error: PlaybookError,
    /// What happened before it failed.
    pub transcript: Vec<StepRecord>,
    /// The changes it made before failing (left in place; see
    /// [`AppliedChange::undo_hint`]).
    pub applied: Vec<AppliedChange>,
    /// Whether the run's pending confirmation login was still open and was
    /// closed now. `false` when there was none or it was already consumed.
    pub confirmation_login_closed: bool,
    /// The fallbacks the failure offers ([`Fallback::for_error`]).
    pub fallbacks: Vec<Fallback>,
    /// What the operator should know (as [`SetupReport::notes`]).
    pub notes: Vec<String>,
}

impl SetupFailure {
    /// A human summary: the error, then each applied change and its undo.
    pub fn summary(&self) -> String {
        let mut out = format!("{} setup failed: {}", self.provider, self.error);
        if self.applied.is_empty() {
            out.push_str("\nNothing was changed at the provider.");
        } else {
            out.push_str("\nChanges left in place:");
            for change in &self.applied {
                out.push_str(&format!(
                    "\n  - {}: {}",
                    change.code(),
                    change.undo_hint(self.provider)
                ));
            }
        }
        for note in &self.notes {
            out.push_str(&format!("\nNote: {note}"));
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

impl std::fmt::Display for SetupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.summary())
    }
}

impl std::error::Error for SetupFailure {}

/// An end-to-end probe the `Verify` step runs after the scope check: it
/// makes the provider's sender mail the account and confirms the forwarded
/// message reaches the login mailbox.
#[async_trait::async_trait]
pub trait DeliveryProbe: Send + Sync {
    /// `Err` with a secret-free reason when the probe mail did not arrive.
    async fn probe(&self) -> Result<(), String>;
}

/// Timings and limits of a run.
#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// How often waits poll (step-up clearance, confirmation mail).
    pub poll_interval: Duration,
    /// How long to wait for the operator at a step-up prompt.
    pub step_up_timeout: Duration,
    /// How long to wait for the confirmation mail and its acceptance.
    pub confirmation_timeout: Duration,
    /// How many step-ups one step may hit before the run fails.
    pub max_step_ups_per_step: u32,
    /// The pending confirmation login's window (the server caps it).
    pub confirmation_ttl: Option<Duration>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(1),
            step_up_timeout: Duration::from_secs(600),
            confirmation_timeout: Duration::from_secs(600),
            max_step_ups_per_step: 3,
            confirmation_ttl: Some(Duration::from_secs(900)),
        }
    }
}

/// What a run configures.
#[derive(Clone)]
pub struct SetupRequest {
    /// The account's login-mailbox address (the forwarding destination).
    pub inbound: String,
    /// The sender domains the rule forwards (from the sender profiles).
    pub sender_domains: Vec<String>,
    /// Where the provider lives.
    pub target: PlaybookTarget,
}

impl std::fmt::Debug for SetupRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupRequest")
            .field("inbound", &"<redacted>")
            .field("sender_domains", &self.sender_domains)
            .field("target", &self.target)
            .finish()
    }
}

/// What a playbook's steps see: the request, the browser (with step-up
/// detection on every navigation) and the operator.
pub struct RunContext<'r> {
    /// The provider.
    pub provider: MailProvider,
    /// The request.
    pub request: &'r SetupRequest,
    /// The operator.
    pub prompter: &'r dyn OperatorPrompter,
    browser: Option<&'r dyn SetupBrowser>,
    config: &'r RunnerConfig,
    cancel: &'r SetupCancel,
    confirmation_requested: AtomicBool,
}

impl RunContext<'_> {
    /// The inbound address.
    pub fn inbound(&self) -> &str {
        &self.request.inbound
    }

    /// The sender domains.
    pub fn sender_domains(&self) -> &[String] {
        &self.request.sender_domains
    }

    /// The target.
    pub fn target(&self) -> &PlaybookTarget {
        &self.request.target
    }

    /// The run's timings (a step that waits on the operator uses
    /// [`RunnerConfig::poll_interval`] and [`RunnerConfig::step_up_timeout`]).
    pub fn config(&self) -> &RunnerConfig {
        self.config
    }

    /// Whether the operator cancelled the run.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Whether this run already made the provider send a confirmation.
    pub fn confirmation_requested(&self) -> bool {
        self.confirmation_requested.load(Ordering::SeqCst)
    }

    /// The browser, for a settings-UI step.
    pub fn browser(&self) -> Result<&dyn SetupBrowser, PlaybookError> {
        self.browser.ok_or(PlaybookError::BrowserRequired)
    }

    /// `Err(StepUpDetected)` when `page` is one of the provider's challenges.
    pub fn check_step_up(&self, page: &PageSnapshot) -> Result<(), PlaybookError> {
        match detect_step_up(self.provider, page, self.target()) {
            Some(kind) => Err(PlaybookError::StepUpDetected(kind)),
            None => Ok(()),
        }
    }

    /// Navigate, then check for a step-up.
    pub async fn goto(&self, url: &str) -> Result<PageSnapshot, PlaybookError> {
        let page = self.browser()?.goto(url).await?;
        self.check_step_up(&page)?;
        Ok(page)
    }

    /// Click, then check for a step-up.
    pub async fn click(&self, locator: &Locator) -> Result<PageSnapshot, PlaybookError> {
        let page = self.browser()?.click(locator).await?;
        self.check_step_up(&page)?;
        Ok(page)
    }

    /// Press Enter in a text input, then check for a step-up.
    pub async fn press_enter(&self, locator: &Locator) -> Result<PageSnapshot, PlaybookError> {
        let page = self.browser()?.press_enter(locator).await?;
        self.check_step_up(&page)?;
        Ok(page)
    }

    /// Type into an input.
    pub async fn fill(&self, locator: &Locator, value: &str) -> Result<(), PlaybookError> {
        Ok(self.browser()?.fill(locator, value).await?)
    }

    /// Check a radio button or checkbox.
    pub async fn check(&self, locator: &Locator) -> Result<(), PlaybookError> {
        Ok(self.browser()?.check(locator).await?)
    }

    /// Whether `locator` appears on the active page within `timeout`. When
    /// it does not, the page is checked for a step-up challenge first
    /// (`Err(StepUpDetected)`), so a playbook waiting for a settings element
    /// pauses for the operator instead of failing on a challenge page.
    pub async fn wait_for(
        &self,
        locator: &Locator,
        timeout: Duration,
    ) -> Result<bool, PlaybookError> {
        let browser = self.browser()?;
        if browser.wait_for(locator, timeout).await? {
            return Ok(true);
        }
        self.check_step_up(&browser.snapshot().await?)?;
        Ok(false)
    }

    /// What the elements `locator` matches on the active page report.
    pub async fn query(&self, locator: &Locator) -> Result<Vec<ElementInfo>, PlaybookError> {
        Ok(self.browser()?.query(locator).await?)
    }

    /// Select an option.
    pub async fn select(&self, locator: &Locator, value: &str) -> Result<(), PlaybookError> {
        Ok(self.browser()?.select(locator, value).await?)
    }
}

/// A provider playbook (module documentation).
#[async_trait::async_trait]
pub trait Playbook: Send + Sync {
    /// The provider.
    fn provider(&self) -> MailProvider;

    /// Whether the playbook drives a settings UI (and so needs a browser).
    fn uses_browser(&self) -> bool;

    /// The steps, in order; the last is `Verify`.
    fn steps(&self) -> Vec<StepSpec>;

    /// Read the provider's forwarding state.
    async fn observe(&self, cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError>;

    /// Whether a `Browser` or `Api` step's effect is already present.
    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool;

    /// Run a `Browser` or `Api` step and return the changes it made.
    async fn run_step(
        &self,
        step: &StepSpec,
        state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError>;

    /// What the operator should know about the state the run leaves (part
    /// B: provider policies, rules left unchanged). Never secret; the default
    /// has nothing to say.
    fn notes(&self, _state: &ForwardingState, _cx: &RunContext<'_>) -> Vec<String> {
        Vec::new()
    }

    /// A hint added to a failed delivery probe's reason (part B: the
    /// Microsoft 365 tenant policy that blocks external forwarding).
    fn delivery_failure_hint(&self) -> Option<String> {
        None
    }

    /// Enter a confirmation code, for a provider that confirms by code in its
    /// settings UI. The default refuses.
    async fn enter_confirmation_code(
        &self,
        _code: &str,
        _cx: &RunContext<'_>,
    ) -> Result<(), PlaybookError> {
        Err(PlaybookError::Confirmation(
            "the confirmation mail carried a code and no link; this provider confirms by link"
                .to_string(),
        ))
    }
}

/// Runs a playbook (module documentation).
pub struct PlaybookRunner<'r> {
    channel: &'r dyn LoginMailChannel,
    browser: Option<&'r dyn SetupBrowser>,
    prompter: &'r dyn OperatorPrompter,
    probe: Option<&'r dyn DeliveryProbe>,
    cancel: SetupCancel,
    config: RunnerConfig,
    follower: ConfirmationFollower,
}

struct RunState<'r> {
    transcript: Vec<StepRecord>,
    applied: Vec<AppliedChange>,
    session: Option<ForwardingSetupSession<'r>>,
    /// The playbook's notes on the state it read last.
    notes: Vec<String>,
}

impl<'r> PlaybookRunner<'r> {
    /// A runner taking confirmations from `channel` (the account's login
    /// mailbox) and talking to the operator through `prompter`.
    pub fn new(
        channel: &'r dyn LoginMailChannel,
        prompter: &'r dyn OperatorPrompter,
    ) -> Result<Self, PlaybookError> {
        Ok(Self {
            channel,
            browser: None,
            prompter,
            probe: None,
            cancel: SetupCancel::new(),
            config: RunnerConfig::default(),
            follower: ConfirmationFollower::new()?,
        })
    }

    /// Drive settings UIs in `browser`.
    pub fn with_browser(mut self, browser: &'r dyn SetupBrowser) -> Self {
        self.browser = Some(browser);
        self
    }

    /// Run `probe` in the `Verify` step.
    pub fn with_probe(mut self, probe: &'r dyn DeliveryProbe) -> Self {
        self.probe = Some(probe);
        self
    }

    /// Use `cancel` as the run's cancellation flag.
    pub fn with_cancel(mut self, cancel: SetupCancel) -> Self {
        self.cancel = cancel;
        self
    }

    /// Use `config`.
    pub fn with_config(mut self, config: RunnerConfig) -> Self {
        self.config = config;
        self
    }

    /// Run `playbook` for `request`.
    pub async fn run(
        &self,
        playbook: &dyn Playbook,
        request: &SetupRequest,
    ) -> Result<SetupReport, Box<SetupFailure>> {
        let provider = playbook.provider();
        let mut run = RunState {
            transcript: Vec::new(),
            applied: Vec::new(),
            session: None,
            notes: Vec::new(),
        };
        let result = self.run_inner(playbook, request, &mut run).await;
        // A run never leaves its confirmation login open.
        let closed = match run.session.as_mut() {
            Some(session) => session.close().await,
            None => false,
        };
        match result {
            Ok(scope) => Ok(SetupReport {
                provider,
                transcript: run.transcript,
                applied: run.applied,
                scope,
                notes: run.notes,
            }),
            Err(error) => Err(Box::new(SetupFailure {
                provider,
                fallbacks: Fallback::for_error(&error),
                error,
                transcript: run.transcript,
                applied: run.applied,
                confirmation_login_closed: closed,
                notes: run.notes,
            })),
        }
    }

    async fn run_inner(
        &self,
        playbook: &dyn Playbook,
        request: &SetupRequest,
        run: &mut RunState<'r>,
    ) -> Result<ScopeReport, PlaybookError> {
        let provider = playbook.provider();
        if request.inbound.trim().is_empty() || !request.inbound.contains('@') {
            return Err(PlaybookError::Invalid(
                "the inbound address is missing".into(),
            ));
        }
        if request.sender_domains.is_empty() {
            return Err(PlaybookError::Invalid("no sender domain to forward".into()));
        }
        let steps = playbook.steps();
        if steps.last().map(|s| s.kind) != Some(StepKind::Verify) {
            return Err(PlaybookError::Invalid(
                "a playbook must end with Verify".into(),
            ));
        }
        // The visible-window rule is checked before anything touches the
        // provider, for any browser the runner was given. A production run
        // also needs the browser to prove its window is visible: a visible
        // mode that is only claimed is not enough.
        if let Some(browser) = self.browser {
            let mode = browser.window_mode();
            let evidence = if !request.target.is_hermetic() && mode.is_visible() {
                Some(browser.verify_visible().await?)
            } else {
                None
            };
            enforce_window_policy(mode, evidence.as_ref(), &request.target)?;
        } else if playbook.uses_browser() {
            return Err(PlaybookError::BrowserRequired);
        }
        let cx = RunContext {
            provider,
            request,
            prompter: self.prompter,
            browser: self.browser,
            config: &self.config,
            cancel: &self.cancel,
            confirmation_requested: AtomicBool::new(false),
        };
        let mut state = self.observe(playbook, &cx, run).await?;

        for step in &steps {
            if self.cancel.is_cancelled() {
                return Err(PlaybookError::Cancelled);
            }
            match step.kind {
                StepKind::StepUp => {
                    let page = cx.browser()?.snapshot().await?;
                    match detect_step_up(provider, &page, cx.target()) {
                        Some(kind) => {
                            self.pause(kind, step.id, &cx).await?;
                            run.transcript.push(record(step, StepOutcome::StepUpCleared(kind)));
                            state = self.observe(playbook, &cx, run).await?;
                        }
                        None => run.transcript.push(record(step, StepOutcome::AlreadySatisfied)),
                    }
                }
                StepKind::AwaitConfirmation => {
                    if state.is_confirmed(cx.inbound()) {
                        run.transcript.push(record(step, StepOutcome::AlreadySatisfied));
                        if let Some(session) = run.session.as_mut() {
                            session.close().await;
                        }
                        continue;
                    }
                    state = self.await_confirmation(playbook, &cx, run).await?;
                    run.applied.push(AppliedChange::ForwardingAddressConfirmed);
                    run.transcript.push(record(step, StepOutcome::Done));
                }
                StepKind::Verify => {
                    state = self.observe(playbook, &cx, run).await?;
                    let mut report = verify_scope(
                        &state,
                        cx.inbound(),
                        cx.sender_domains(),
                        provider.forwarding_model(),
                    )
                    .map_err(PlaybookError::ScopeViolations)?;
                    if let Some(probe) = self.probe {
                        probe.probe().await.map_err(|why| {
                            let why = match playbook.delivery_failure_hint() {
                                Some(hint) => format!("{why}. {hint}"),
                                None => why,
                            };
                            PlaybookError::ScopeViolations(vec![
                                ScopeViolation::DeliveryProbeFailed(why),
                            ])
                        })?;
                        report.delivery_probed = true;
                    }
                    run.transcript.push(record(step, StepOutcome::Done));
                    return Ok(report);
                }
                StepKind::Browser | StepKind::Api => {
                    if playbook.satisfied(step, &state, &cx) {
                        run.transcript.push(record(step, StepOutcome::AlreadySatisfied));
                        continue;
                    }
                    if step.triggers_confirmation && run.session.is_none() {
                        // Open before the provider mails: mail that arrives
                        // before its login is open is dropped as unsolicited.
                        run.session = Some(
                            ForwardingSetupSession::open(
                                self.channel,
                                provider,
                                self.config.confirmation_ttl,
                            )
                            .await?,
                        );
                    }
                    let mut interruptions = 0;
                    loop {
                        match playbook.run_step(step, &state, &cx).await {
                            Ok(changes) => {
                                run.applied.extend(changes);
                                if step.triggers_confirmation {
                                    cx.confirmation_requested.store(true, Ordering::SeqCst);
                                }
                                run.transcript.push(record(step, StepOutcome::Done));
                                break;
                            }
                            Err(PlaybookError::StepUpDetected(kind)) => {
                                interruptions += 1;
                                if interruptions > self.config.max_step_ups_per_step {
                                    return Err(PlaybookError::StepUpLoop(step.id));
                                }
                                self.pause(kind, step.id, &cx).await?;
                                run.transcript.push(StepRecord {
                                    step: step.id,
                                    kind: StepKind::StepUp,
                                    outcome: StepOutcome::StepUpCleared(kind),
                                });
                                // Resume: re-read the state and re-run the
                                // interrupted step unless it took effect.
                                state = self.observe(playbook, &cx, run).await?;
                                if playbook.satisfied(step, &state, &cx) {
                                    run.transcript
                                        .push(record(step, StepOutcome::AlreadySatisfied));
                                    break;
                                }
                            }
                            Err(error) => return Err(error),
                        }
                    }
                    state = self.observe(playbook, &cx, run).await?;
                }
            }
        }
        Err(PlaybookError::Invalid(
            "the playbook ended without Verify".into(),
        ))
    }

    /// Read the state, pausing on step-up challenges.
    async fn observe(
        &self,
        playbook: &dyn Playbook,
        cx: &RunContext<'_>,
        run: &mut RunState<'r>,
    ) -> Result<ForwardingState, PlaybookError> {
        let mut interruptions = 0;
        loop {
            match playbook.observe(cx).await {
                Ok(state) => {
                    run.notes = playbook.notes(&state, cx);
                    return Ok(state);
                }
                Err(PlaybookError::StepUpDetected(kind)) => {
                    interruptions += 1;
                    if interruptions > self.config.max_step_ups_per_step {
                        return Err(PlaybookError::StepUpLoop("observe"));
                    }
                    self.pause(kind, "observe", cx).await?;
                    run.transcript.push(StepRecord {
                        step: "observe",
                        kind: StepKind::StepUp,
                        outcome: StepOutcome::StepUpCleared(kind),
                    });
                }
                other => return other,
            }
        }
    }

    /// The step-up pause: prompt, wait for the challenge to clear.
    async fn pause(
        &self,
        kind: StepUpKind,
        step: &'static str,
        cx: &RunContext<'_>,
    ) -> Result<(), PlaybookError> {
        let browser = cx.browser()?;
        let prompt = StepUpPrompt::new(cx.provider, kind, step);
        // The window may be behind other windows: show it before asking.
        // Only a closed window stops the run here; failing to raise it is
        // not a reason to give up on the operator.
        if let Err(BrowserError::WindowClosed) = browser.bring_to_front().await {
            return Err(PlaybookError::WindowClosed);
        }
        // The operator must see the window to complete the step-up: prove it
        // again (the backend repairs once), as before the first step.
        let mode = browser.window_mode();
        if mode != WindowMode::Hidden {
            let evidence = match browser.verify_visible().await {
                Ok(evidence) => evidence,
                Err(BrowserError::WindowClosed) => return Err(PlaybookError::WindowClosed),
                Err(error) => {
                    return Err(PlaybookError::WindowNotVisible(format!(
                        "the window's visibility could not be read: {error}"
                    )));
                }
            };
            enforce_window_policy(mode, Some(&evidence), cx.target())?;
        }
        self.prompter.step_up_required(&prompt).await;
        let deadline = Instant::now() + self.config.step_up_timeout;
        loop {
            if self.cancel.is_cancelled() {
                return Err(PlaybookError::Cancelled);
            }
            let page = browser.snapshot().await?;
            if detect_step_up(cx.provider, &page, cx.target()).is_none() {
                self.prompter.step_up_cleared(&prompt).await;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(PlaybookError::StepUpTimedOut(step));
            }
            tokio::time::sleep(self.config.poll_interval).await;
        }
    }

    /// Wait for the confirmation, confirm the destination, and wait until the
    /// provider shows the address as confirmed.
    async fn await_confirmation(
        &self,
        playbook: &dyn Playbook,
        cx: &RunContext<'_>,
        run: &mut RunState<'r>,
    ) -> Result<ForwardingState, PlaybookError> {
        let session = run.session.as_mut().ok_or(PlaybookError::ConfirmationNotRequested)?;
        let confirmation = session
            .wait(
                self.config.confirmation_timeout,
                self.config.poll_interval,
                &self.cancel,
            )
            .await?;
        match confirmation.trusted_link(cx.provider, cx.target())? {
            Some(link) => self.follower.follow(link, cx.provider, cx.target()).await?,
            None => match confirmation.code.as_deref() {
                Some(code) => playbook.enter_confirmation_code(code, cx).await?,
                None => {
                    return Err(PlaybookError::Confirmation(
                        "the confirmation mail carried neither a link nor a code".to_string(),
                    ));
                }
            },
        }
        let deadline = Instant::now() + self.config.confirmation_timeout;
        loop {
            let state = self.observe(playbook, cx, run).await?;
            if state.is_confirmed(cx.inbound()) {
                return Ok(state);
            }
            if self.cancel.is_cancelled() {
                return Err(PlaybookError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(PlaybookError::ConfirmationNotAccepted);
            }
            tokio::time::sleep(self.config.poll_interval).await;
        }
    }
}

fn record(step: &StepSpec, outcome: StepOutcome) -> StepRecord {
    StepRecord {
        step: step.id,
        kind: step.kind,
        outcome,
    }
}

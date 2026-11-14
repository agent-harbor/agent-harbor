// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Step-up, read budgets, masking and audit for data endpoints (Sensitive Data
//! Sources, SDS6; `specs/Sensitive-Data-Sources.md` § "Step-up", § "Read
//! budgets", § "Masking", § "Audit", and § "Step-up, budgets, masking and
//! audit as implemented (SDS6)").
//!
//! [`crate::data_auth`] decides **who** a data-endpoint request is
//! ([`DataPrincipal`]). This module decides **how much** that principal may
//! read and **in what form**, and records that it did:
//!
//! 1. A handler calls [`DataAccess::begin_read`] before it loads content. A
//!    human principal whose source is `human-access = "step-up"` needs a live
//!    step-up grant; a principal that has already exhausted its read budget is
//!    refused. Both refusals are audited.
//! 2. The handler builds its response and masks it when
//!    [`ContentRead::masks`] says so.
//! 3. [`ContentRead::commit`] charges the response to the principal's budget
//!    (refusing, and serving nothing, when it would not fit) and appends the
//!    audit record. A read that cannot be audited is not served.
//!
//! A refused human read answers `403 step-up-required` naming the usable
//! step-up methods, which the UIs turn into a prompt; an agent session never
//! steps up, so its refusal is `429 read-budget-exhausted`.

pub mod audit;
pub mod budget;
pub mod clipboard;
pub mod governance;
pub mod handlers;
pub mod masking;
pub mod step_up;

use std::sync::Arc;
use std::time::Instant;

use ah_config_types::data_sources::{
    DataAccessPolicy, HumanAccess, ReadBudget, SourceAccessPolicy, StepUpMethod,
};
use ah_local_db::{Database, PolicyDecisionOutcome};
use ah_user_presence::UserPresence;

use crate::data_auth::{DataPrincipal, UiCredentialId};
use crate::error::ServerError;
use audit::{AuditGrant, AuditPrincipal, ReadDetail};
use budget::{BudgetKey, BudgetRefusal, Charge, ReadBudgets, STEP_UP_BUDGET_FACTOR, elevated};
use step_up::{AttemptLimiter, PasskeyChallenges, StepUpFactorStore, StepUpGrant, StepUpGrants};

/// What a handler is about to read: the sources its endpoint serves, the kind
/// of content, the resource the audit record names
/// (`chat-history/sessions/<id>`), and whether it is a search.
#[derive(Debug, Clone, Copy)]
pub struct ReadRequest<'r> {
    pub sources: &'r [&'r str],
    pub kind: ReadKind,
    pub resource: &'r str,
    pub search: bool,
}

/// What kind of content a read serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadKind {
    /// One session transcript.
    Transcript,
    /// A list or search result with titles and snippets.
    List,
    /// A metadata-only (titles-less) list row: ids, timestamps and counts,
    /// with no content (no titles, snippets, previews or URLs). This is the
    /// view a UI shows when the content budget is spent, alongside the step-up
    /// prompt (`specs/Sensitive-Data-Sources.md` § "Display is disclosure":
    /// "Over budget, the UI shows titles and metadata only"). Because it
    /// carries no content it charges no content budget, exactly like the
    /// facets and status endpoints, so a scripted loop cannot read content
    /// through it — it reads none.
    Metadata,
}

impl ReadKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Transcript => "transcript",
            Self::List => "list",
            Self::Metadata => "metadata",
        }
    }

    /// The budget dimensions a read of this kind charges.
    fn touches(self) -> Charge {
        match self {
            Self::Transcript => Charge {
                sessions: 1,
                snippets: 0,
                bytes: 1,
            },
            Self::List => Charge {
                sessions: 0,
                snippets: 1,
                bytes: 1,
            },
            // A metadata-only read carries no content, so it touches no content
            // dimension and is never refused for a spent content budget.
            Self::Metadata => Charge::default(),
        }
    }
}

/// An event the user should hear about through the notification channel
/// (`specs/Sensitive-Data-Sources.md` § "Audit": a burst near the budget).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataAccessAlert {
    /// A principal's reads in the window crossed most of its budget.
    ReadBurst {
        principal: String,
        used: Charge,
        budget: ReadBudget,
    },
    /// A principal was refused for exhausting its budget.
    ReadBudgetExhausted {
        principal: String,
        dimension: &'static str,
    },
    /// Too many step-up attempts failed; step-up is refused for a while.
    StepUpLockedOut,
    /// The first step-up factor was enrolled without a prior step-up.
    FirstFactorEnrolled { method: &'static str },
    /// An agent session asks a human to approve an operation on an
    /// authenticated endpoint outside its allowlist (SDS10).
    EndpointApprovalRequested {
        session_id: String,
        source: String,
        request_id: u64,
    },
}

/// Where [`DataAccessAlert`]s go.
#[async_trait::async_trait]
pub trait DataAccessAlerts: Send + Sync + std::fmt::Debug {
    async fn alert(&self, alert: DataAccessAlert);
}

/// Alerts that only reach the daemon log, for embedders without a
/// notification store.
#[derive(Debug, Default)]
pub struct LogAlerts;

#[async_trait::async_trait]
impl DataAccessAlerts for LogAlerts {
    async fn alert(&self, alert: DataAccessAlert) {
        tracing::warn!(target: "ah_audit", event = "data_access_alert", alert = ?alert, "data-source access alert");
    }
}

/// Alerts published through the Notification-Routing router to the
/// deployment owner (the WebUI inbox by default).
pub struct NotificationAlerts {
    router: Arc<dyn ah_notification_routing::NotificationRouter>,
    org_id: String,
}

impl std::fmt::Debug for NotificationAlerts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotificationAlerts")
            .field("org_id", &self.org_id)
            .finish_non_exhaustive()
    }
}

impl NotificationAlerts {
    pub fn new(
        router: Arc<dyn ah_notification_routing::NotificationRouter>,
        org_id: String,
    ) -> Self {
        Self { router, org_id }
    }
}

/// The title and body a user reads for `alert`. Never content, never a secret.
pub fn describe_alert(alert: &DataAccessAlert) -> (String, String) {
    match alert {
        DataAccessAlert::ReadBurst {
            principal,
            used,
            budget,
        } => (
            "History is being read quickly".to_string(),
            format!(
                "{principal} has read {} transcripts, {} snippets and {} bytes of history in the \
                 last hour, close to its budget ({} / {} / {}). If you are not doing this, \
                 another program may be reading your history. Review it with `ah audit \
                 data-sources`.",
                used.sessions,
                used.snippets,
                used.bytes,
                budget.sessions_per_hour,
                budget.snippets_per_hour,
                budget.bytes_per_hour
            ),
        ),
        DataAccessAlert::ReadBudgetExhausted {
            principal,
            dimension,
        } => (
            "History read budget exhausted".to_string(),
            format!(
                "{principal} reached its {dimension} history read budget; further reads need a \
                 step-up. Review the reads with `ah audit data-sources`."
            ),
        ),
        DataAccessAlert::StepUpLockedOut => (
            "Step-up locked after failed attempts".to_string(),
            "Several step-up confirmations for your history failed in a row, so step-up is \
             paused for a few minutes. If this was not you, another program may be guessing \
             your history passphrase."
                .to_string(),
        ),
        DataAccessAlert::EndpointApprovalRequested {
            session_id,
            source,
            request_id,
        } => (
            "An agent asks to run an operation on an endpoint".to_string(),
            format!(
                "Session {session_id} asks to run an operation on {source} that its allowlist \
                 does not cover (request {request_id}). A signed-in Agent Harbor UI can approve or \
                 deny it (`/api/v1/sessions/{session_id}/endpoint-approvals`); it is refused if \
                 nobody answers in time."
            ),
        ),
        DataAccessAlert::FirstFactorEnrolled { method } => (
            "History step-up factor set".to_string(),
            format!(
                "A {method} was set up for confirming access to your history. If you did not do \
                 this, remove it and review `ah audit data-sources`."
            ),
        ),
    }
}

#[async_trait::async_trait]
impl DataAccessAlerts for NotificationAlerts {
    async fn alert(&self, alert: DataAccessAlert) {
        use ah_notification_routing::{
            ContentFormat, NewNotification, NotificationKind, NotificationPayload,
            NotificationRecipient, NotificationSource, Trust, Urgency,
        };
        let (title, body) = describe_alert(&alert);
        let notification = NewNotification {
            recipient: NotificationRecipient::Role {
                org_id: self.org_id.clone(),
                role: "owner".to_string(),
            },
            kind: NotificationKind::PolicyViolationAlert,
            urgency: Urgency::High,
            source: NotificationSource::Infrastructure {
                component: "data-access".to_string(),
            },
            trust: Trust::Substrate,
            payload: NotificationPayload {
                title,
                body: Some(body),
                body_format: ContentFormat::Text,
                attachments: Vec::new(),
                extras: serde_json::Value::Null,
            },
            expect_response: false,
            response_schema: None,
            expires_at: None,
            correlation_id: None,
            idempotency_key: None,
        };
        if let Err(error) = self.router.publish(notification).await {
            tracing::warn!(error = %error, "could not publish a data-access alert");
        }
    }
}

/// How the daemon confirms OS user presence: the host's service in
/// production, a test double where a human cannot answer a prompt.
pub type SharedUserPresence = Arc<dyn UserPresence>;

/// The daemon's data-access state: policy, budgets, grants, factors.
#[derive(Debug)]
pub struct DataAccess {
    policy: DataAccessPolicy,
    budgets: ReadBudgets,
    grants: StepUpGrants,
    factors: StepUpFactorStore,
    challenges: PasskeyChallenges,
    attempts: AttemptLimiter,
    presence: SharedUserPresence,
    alerts: Arc<dyn DataAccessAlerts>,
    /// SDS10: the Approval Bus registries of the sessions' endpoint brokers.
    endpoint_approvals: crate::endpoint_brokers::EndpointApprovalBridge,
    /// SDS9: the runner of the history adapters.
    history_sync: Arc<crate::history_sync::HistorySync>,
    /// SDS17: how the daemon opens the per-trust-mode screen-activity archive
    /// indexes the history delivery surface searches.
    screen_activity: Arc<dyn crate::screen_archive::ScreenActivityArchives>,
    /// SDS27: the clear-after-timeout scheduler for revealed values copied to
    /// the clipboard. The daemon owns no clipboard, so its default sink reports
    /// that no programmatic clear is possible; a GUI/TUI integration supplies a
    /// real one.
    clipboard: clipboard::ClipboardClears<Arc<dyn clipboard::ClipboardSink>>,
}

impl Default for DataAccess {
    /// The default policy, factors in memory, the host's user presence and
    /// log-only alerts.
    fn default() -> Self {
        Self::new(
            DataAccessPolicy::default(),
            StepUpFactorStore::in_memory(),
            ah_user_presence::SystemUserPresence::shared(),
            Arc::new(LogAlerts),
        )
    }
}

impl DataAccess {
    /// The default state (factors in memory, the host's user presence,
    /// log-only alerts) under `policy`: for embedders and tests that only
    /// configure which sources are offered.
    pub fn with_policy(policy: DataAccessPolicy) -> Self {
        Self::new(
            policy,
            StepUpFactorStore::in_memory(),
            ah_user_presence::SystemUserPresence::shared(),
            Arc::new(LogAlerts),
        )
    }

    pub fn new(
        policy: DataAccessPolicy,
        factors: StepUpFactorStore,
        presence: SharedUserPresence,
        alerts: Arc<dyn DataAccessAlerts>,
    ) -> Self {
        Self {
            policy,
            budgets: ReadBudgets::new(),
            grants: StepUpGrants::new(),
            factors,
            challenges: PasskeyChallenges::new(),
            attempts: AttemptLimiter::new(),
            presence,
            alerts,
            endpoint_approvals: crate::endpoint_brokers::EndpointApprovalBridge::new(),
            history_sync: Arc::default(),
            screen_activity: crate::screen_archive::default_archives(),
            clipboard: clipboard::ClipboardClears::new(
                Arc::new(clipboard::UnavailableClipboard) as Arc<dyn clipboard::ClipboardSink>,
                clipboard::DEFAULT_CLEAR_AFTER,
            ),
        }
    }

    /// The same state clearing copied-to-clipboard values through `sink` after
    /// `timeout` (SDS27). A GUI/TUI that owns a clipboard installs a real sink;
    /// without one the daemon only audits copies and reports the timeout.
    pub fn with_clipboard(
        mut self,
        sink: Arc<dyn clipboard::ClipboardSink>,
        timeout: std::time::Duration,
    ) -> Self {
        self.clipboard = clipboard::ClipboardClears::new(sink, timeout);
        self
    }

    /// The same state serving screen-activity reads from `archives` (SDS17).
    pub fn with_screen_activity_archives(
        mut self,
        archives: Arc<dyn crate::screen_archive::ScreenActivityArchives>,
    ) -> Self {
        self.screen_activity = archives;
        self
    }

    /// Install the screen-activity archive provider in place (SDS17), for the
    /// daemon's wiring and for tests that mutate the state before serving.
    pub fn set_screen_activity_archives(
        &mut self,
        archives: Arc<dyn crate::screen_archive::ScreenActivityArchives>,
    ) {
        self.screen_activity = archives;
    }

    /// How the daemon opens the screen-activity archive indexes (SDS17).
    pub fn screen_activity_archives(
        &self,
    ) -> &Arc<dyn crate::screen_archive::ScreenActivityArchives> {
        &self.screen_activity
    }

    /// The same state answering endpoint approvals through `bridge` (the one
    /// the daemon's endpoint brokers park their requests on).
    pub fn with_endpoint_approvals(
        mut self,
        bridge: crate::endpoint_brokers::EndpointApprovalBridge,
    ) -> Self {
        self.endpoint_approvals = bridge;
        self
    }

    /// The same state running the history adapters with `sync` (SDS9).
    pub fn with_history_sync(mut self, sync: crate::history_sync::HistorySync) -> Self {
        self.history_sync = Arc::new(sync);
        self
    }

    /// The runner of the history adapters (SDS9).
    pub fn history_sync(&self) -> &crate::history_sync::HistorySync {
        &self.history_sync
    }

    /// The endpoint brokers' Approval Bus registries (SDS10).
    pub fn endpoint_approvals(&self) -> &crate::endpoint_brokers::EndpointApprovalBridge {
        &self.endpoint_approvals
    }

    /// Where data-access alerts go.
    pub fn alerts(&self) -> Arc<dyn DataAccessAlerts> {
        Arc::clone(&self.alerts)
    }

    /// The same state with `alerts` as its alert sink.
    pub fn with_alerts(mut self, alerts: Arc<dyn DataAccessAlerts>) -> Self {
        self.alerts = alerts;
        self
    }

    pub fn policy(&self) -> &DataAccessPolicy {
        &self.policy
    }

    pub fn factors(&self) -> &StepUpFactorStore {
        &self.factors
    }

    /// The live grant of a UI credential.
    pub fn live_grant(&self, credential: &UiCredentialId) -> Option<StepUpGrant> {
        self.grants.live(credential, Instant::now())
    }

    /// The step-up methods a user can complete now for a source with
    /// `access`: configured, and usable on this host (OS presence available,
    /// a passkey registered, a passphrase set). `locked` admits only the
    /// history passphrase.
    pub fn usable_methods(&self, access: HumanAccess) -> Vec<StepUpMethod> {
        self.policy
            .step_up()
            .methods
            .iter()
            .copied()
            .filter(|method| {
                access != HumanAccess::Locked || *method == StepUpMethod::HistoryPassphrase
            })
            .filter(|method| self.method_usable(*method))
            .collect()
    }

    fn method_usable(&self, method: StepUpMethod) -> bool {
        match method {
            StepUpMethod::OsUserPresence => self.presence.availability().is_available(),
            StepUpMethod::Passkey => !self.factors.passkeys().is_empty(),
            StepUpMethod::HistoryPassphrase => self.factors.has_passphrase(),
        }
    }

    pub(crate) fn fire(&self, alert: DataAccessAlert) {
        let alerts = Arc::clone(&self.alerts);
        // Alerts never delay or fail the request that raised them.
        tokio::spawn(async move { alerts.alert(alert).await });
    }

    fn step_up_required(&self, access: HumanAccess, reason: String) -> ServerError {
        let methods = self.usable_methods(access);
        let reason = if methods.is_empty() {
            format!(
                "{reason}. No step-up method is set up: set a history passphrase with `ah \
                 chat-history passphrase set`"
            )
        } else {
            reason
        };
        ServerError::StepUpRequired {
            reason,
            methods: methods.iter().map(|m| m.as_str().to_string()).collect(),
        }
    }

    /// Begin the content read `request` describes, by `principal`.
    ///
    /// # Errors
    ///
    /// No principal (the authentication layer did not run): `401`. A human
    /// read that needs a step-up: `403 step-up-required`. An exhausted budget:
    /// `403 step-up-required` for a human without a grant, `429
    /// read-budget-exhausted` otherwise. Each refusal is audited first.
    pub async fn begin_read<'a>(
        &'a self,
        db: &'a Database,
        org_id: &str,
        principal: Option<&DataPrincipal>,
        request: ReadRequest<'_>,
    ) -> Result<ContentRead<'a>, ServerError> {
        let ReadRequest {
            sources,
            kind,
            resource,
            search,
        } = request;
        let Some(principal) = principal else {
            // Fail closed: a data handler reached without the data-auth layer
            // is a wiring error, never an anonymous read.
            return Err(ServerError::DataAuthRequired(
                "the request has no authenticated data principal".to_string(),
            ));
        };
        let now = Instant::now();
        let policy = self.policy.combined(sources);
        let (key, audit_principal, credential) = identify(principal);
        let grant = credential.and_then(|credential| self.grants.live(&credential, now));
        let elevated_by = grant.as_ref().filter(|grant| grant.satisfies(policy.human_access));
        let limit = if elevated_by.is_some() {
            elevated(policy.read_budget, STEP_UP_BUDGET_FACTOR)
        } else {
            policy.read_budget
        };
        let read = ContentRead {
            access: self,
            db,
            org_id: org_id.to_string(),
            key,
            principal: audit_principal,
            human: credential.is_some(),
            sources: sources.iter().map(|s| s.to_string()).collect(),
            kind,
            resource: resource.to_string(),
            search,
            policy,
            limit,
            grant: elevated_by.cloned(),
            agent_session: match principal {
                DataPrincipal::AgentSession { session_id, .. } => Some(session_id.clone()),
                DataPrincipal::HumanUi { .. }
                | DataPrincipal::RestCredential
                | DataPrincipal::TenantRestCredential { .. } => None,
            },
        };

        if read.human && policy.human_access != HumanAccess::Open && read.grant.is_none() {
            read.audit_refusal("step-up-required", Charge::default()).await?;
            return Err(self.step_up_required(
                policy.human_access,
                format!(
                    "reading this history needs a step-up (human-access = \"{}\")",
                    policy.human_access.as_str()
                ),
            ));
        }
        if let Some(refusal) = self.budgets.exhausted(&read.key, limit, kind.touches(), now) {
            return Err(read.refuse_over_budget(refusal).await);
        }
        if let DataPrincipal::AgentSession { session_id, .. } = principal {
            read.check_agent_governance(session_id).await?;
        }
        Ok(read)
    }

    /// The window's reads for `principal`, for the step-up status view.
    pub fn usage(&self, principal: &DataPrincipal) -> Charge {
        let (key, _, _) = identify(principal);
        self.budgets.usage(&key, Instant::now())
    }
}

/// The audit principal of a principal.
pub fn audit_principal(principal: &DataPrincipal) -> AuditPrincipal {
    identify(principal).1
}

/// The budget key, audit principal and UI credential of a principal.
fn identify(principal: &DataPrincipal) -> (BudgetKey, AuditPrincipal, Option<UiCredentialId>) {
    match principal {
        DataPrincipal::HumanUi { credential } => (
            BudgetKey::Human,
            AuditPrincipal {
                kind: "human-ui",
                session_id: None,
                credential: Some(credential.short()),
                user: None,
            },
            Some(*credential),
        ),
        DataPrincipal::AgentSession { session_id, .. } => (
            BudgetKey::AgentSession(session_id.clone()),
            AuditPrincipal {
                kind: "agent-session",
                session_id: Some(session_id.clone()),
                credential: None,
                user: None,
            },
            None,
        ),
        DataPrincipal::RestCredential => (
            BudgetKey::RestClient,
            AuditPrincipal {
                kind: "rest-credential",
                session_id: None,
                credential: None,
                user: None,
            },
            None,
        ),
        // A multi-tenant server's REST caller: budgeted per (organization,
        // user) and recorded under a per-user actor pseudonym in its
        // organization's chain (the org is the chain itself).
        DataPrincipal::TenantRestCredential { org_id, user_id } => (
            BudgetKey::TenantUser {
                org_id: org_id.clone(),
                user_id: user_id.clone(),
            },
            AuditPrincipal {
                kind: "rest-credential",
                session_id: None,
                credential: None,
                user: user_id.clone(),
            },
            None,
        ),
    }
}

/// A content read in progress (see the module documentation).
#[derive(Debug)]
pub struct ContentRead<'a> {
    access: &'a DataAccess,
    db: &'a Database,
    org_id: String,
    key: BudgetKey,
    principal: AuditPrincipal,
    human: bool,
    sources: Vec<String>,
    kind: ReadKind,
    resource: String,
    search: bool,
    policy: SourceAccessPolicy,
    limit: ReadBudget,
    grant: Option<StepUpGrant>,
    /// SDS7: the agent session reading, whose governing set the read joins.
    agent_session: Option<String>,
}

impl ContentRead<'_> {
    /// Whether the response must be masked.
    ///
    /// Agent sessions always get masked content. A human gets masked content
    /// unless the source's `masking = false`, or the human's UI credential
    /// holds a live step-up grant.
    ///
    /// This is the one place the masking decision is made, and it is
    /// **grant-wide** (operator decision 2026-10-29, adopted by SDS27): a live
    /// step-up grant lifts masking for the whole response — every item in the
    /// conversation — for the grant's lifetime, re-masking automatically once
    /// the grant expires or is revoked (`self.grant` is only `Some` while the
    /// grant is live; see [`DataAccess::begin_read`]). The lift rides the
    /// step-up grant: it is never separately budgeted, because a read's charge
    /// does not depend on whether masking was lifted
    /// (`specs/Sensitive-Data-Sources.md` § "Display is disclosure").
    pub fn masks(&self) -> bool {
        if !self.human {
            return true;
        }
        self.policy.masking && self.grant.is_none()
    }

    fn detail(
        &self,
        charge: Charge,
        items: Vec<String>,
        item_count: usize,
        masked: usize,
    ) -> ReadDetail {
        let mut items = items;
        items.truncate(audit::MAX_RECORDED_ITEMS);
        ReadDetail {
            principal: self.principal.clone(),
            sources: self.sources.clone(),
            partition: None,
            read: self.kind.as_str(),
            items,
            item_count,
            sessions: charge.sessions,
            snippets: charge.snippets,
            bytes: charge.bytes,
            masked,
            masking_lifted: !self.masks(),
            grant: self.grant.as_ref().map(|grant| AuditGrant {
                method: grant.method.as_str(),
                expires_at: grant.expires_at_unix(),
            }),
            search: self.search,
        }
    }

    async fn audit(
        &self,
        outcome: PolicyDecisionOutcome,
        reason: &str,
        detail: &ReadDetail,
    ) -> Result<(), ServerError> {
        audit::append(
            self.db,
            &self.org_id,
            &self.principal,
            audit::AuditEntry {
                verb: audit::VERB_READ,
                resource: Some(&self.resource),
                outcome,
                reason_code: reason,
            },
            detail,
        )
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "could not audit a data-source read");
            ServerError::ServiceUnavailable(
                "the read could not be recorded in the audit log, so it was not served".to_string(),
            )
        })
    }

    /// SDS7: the governance each source of this read imposes on an agent
    /// session: the source's own `allowed-providers` / `allowed-accounts`
    /// combined with every partition's (the daemon cannot yet tell which
    /// partition an item belongs to, so a read of a source is a read of all
    /// of them; `DataAccessPolicy::read_policy`).
    fn source_governance(&self) -> Vec<(String, ah_config_types::data_sources::SourceAgentPolicy)> {
        self.sources
            .iter()
            .map(|source| (source.clone(), self.access.policy.read_policy(source)))
            .collect()
    }

    /// The session-row store of this read's organization.
    fn session_store(&self) -> Result<ah_local_db::SessionStore, ServerError> {
        let tenant = ah_local_db::TenantId::new(self.org_id.clone())
            .map(ah_local_db::TenantContext::new)
            .map_err(|error| ServerError::Internal(format!("the read's organization: {error}")))?;
        Ok(ah_local_db::SessionStore::for_database(self.db, &tenant))
    }

    /// SDS7, before any content is loaded: an agent session may read a source
    /// only when the configuration offers it to agents (`agent-access =
    /// "granted"`; the token's grant was checked by the data-auth layer), and
    /// only when the session's LLM account satisfies the source's governance
    /// and what it already read (`specs/Sensitive-Data-Sources.md` § "Session
    /// availability", conditions 2 and 3). Each refusal is audited first.
    ///
    /// This is a check, not a write: [`Self::commit`] records the source in
    /// the governing set, under the session row's lock, before the response
    /// is served.
    async fn check_agent_governance(&self, session_id: &str) -> Result<(), ServerError> {
        let store = self.session_store()?;
        match governance::probe(&store, session_id, &self.source_governance()).await {
            Ok(()) => Ok(()),
            Err(refusal) => Err(self.governance_refused(refusal).await),
        }
    }

    /// SDS7: add every source of this read to the agent session's governing
    /// set, under the session row's lock, before anything is served. A
    /// refusal (the session's account changed since the check) is audited
    /// and serves nothing; a failure to record serves nothing either, since
    /// content whose governance is not recorded could later reach an account
    /// the source excludes.
    async fn record_agent_governance(&self, session_id: &str) -> Result<(), ServerError> {
        let store = self.session_store()?;
        match governance::record(&store, session_id, &self.source_governance()).await {
            Ok(()) => Ok(()),
            Err(refusal) => Err(self.governance_refused(refusal).await),
        }
    }

    /// The error a governance refusal answers, audited first (a failure to
    /// read or write the row is not a policy decision and is not audited).
    async fn governance_refused(&self, refusal: governance::GovernanceRefusal) -> ServerError {
        use governance::GovernanceRefusal;
        if !matches!(refusal, GovernanceRefusal::Unavailable(_)) {
            if let Err(error) = self.audit_refusal(refusal.code(), Charge::default()).await {
                return error;
            }
        }
        match refusal {
            GovernanceRefusal::NotOffered { .. } => {
                ServerError::DataSourceNotGranted(refusal.message())
            }
            GovernanceRefusal::Disjoint(message) => ServerError::DisjointDataSourcePolicy(message),
            GovernanceRefusal::Unavailable(message) => ServerError::ServiceUnavailable(message),
        }
    }

    async fn audit_refusal(&self, reason: &str, charge: Charge) -> Result<(), ServerError> {
        let detail = self.detail(charge, Vec::new(), 0, 0);
        self.audit(PolicyDecisionOutcome::Deny, reason, &detail).await
    }

    /// Raise a read alert about this read's principal.
    ///
    /// The alert sink addresses the deployment owner (tenant zero's owners,
    /// [`NotificationAlerts`]). A multi-tenant server's caller
    /// ([`BudgetKey::TenantUser`]) belongs to another organization, and its
    /// alert names that organization and user, so it never goes to that sink:
    /// it is written to the server log instead
    /// (`specs/Sensitive-Data-Sources.md` § "Read budgets on a multi-tenant
    /// server", "Alerts").
    fn raise(&self, alert: DataAccessAlert) {
        if matches!(self.key, BudgetKey::TenantUser { .. }) {
            tracing::warn!(
                target: "ah_audit",
                event = "data_access_alert",
                org_id = %self.org_id,
                alert = ?alert,
                "data-source access alert for a tenant's caller"
            );
            return;
        }
        self.access.fire(alert);
    }

    async fn refuse_over_budget(&self, refusal: BudgetRefusal) -> ServerError {
        if let Err(error) = self.audit_refusal("read-budget-exhausted", Charge::default()).await {
            return error;
        }
        if self.access.budgets.take_refusal_alert(&self.key, Instant::now()) {
            self.raise(DataAccessAlert::ReadBudgetExhausted {
                principal: self.key.label(),
                dimension: refusal.dimension.as_str(),
            });
        }
        let reason = format!(
            "the {} read budget is exhausted ({} of {} used in the last hour)",
            refusal.dimension.as_str(),
            refusal.used,
            refusal.limit
        );
        if self.human && self.grant.is_none() {
            return self.access.step_up_required(self.policy.human_access, reason);
        }
        ServerError::ReadBudgetExhausted {
            reason,
            retry_after_secs: refusal.retry_after.map(|d| d.as_secs().max(1)),
        }
    }

    /// Charge the built response and record it. `items` are the ids served
    /// (at most [`audit::MAX_RECORDED_ITEMS`] are recorded), `masked` the
    /// number of secrets the response masks.
    ///
    /// # Errors
    ///
    /// When the response does not fit the budget (see
    /// [`DataAccess::begin_read`]), or the audit record cannot be written; the
    /// response must not be served then.
    pub async fn commit(
        self,
        charge: Charge,
        items: Vec<String>,
        masked: usize,
    ) -> Result<(), ServerError> {
        // SDS7: the content joins the agent session's governing set before it
        // is charged or served. If the charge then refuses, the session keeps
        // a governing entry for content it never received: conservative, and
        // it only narrows the session.
        if let Some(session_id) = &self.agent_session {
            self.record_agent_governance(session_id).await?;
        }
        let now = Instant::now();
        let admitted = self.access.budgets.try_charge(
            &self.key,
            self.limit,
            self.policy.read_budget,
            charge,
            now,
        );
        let admitted = match admitted {
            Ok(admitted) => admitted,
            Err(refusal) => return Err(self.refuse_over_budget(refusal).await),
        };
        let item_count = items.len();
        let detail = self.detail(charge, items, item_count, masked);
        let reason = if self.grant.is_some() {
            "step-up-grant"
        } else {
            "within-budget"
        };
        self.audit(PolicyDecisionOutcome::Allow, reason, &detail).await?;
        // A burst after a step-up is the user reading on purpose; only an
        // un-elevated burst is worth an alert.
        if admitted.crossed_burst_threshold && self.grant.is_none() {
            self.raise(DataAccessAlert::ReadBurst {
                principal: self.key.label(),
                used: admitted.used,
                budget: self.policy.read_budget,
            });
        }
        Ok(())
    }
}

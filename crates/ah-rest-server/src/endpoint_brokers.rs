// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon side of authenticated endpoints (Sensitive Data Sources SDS10;
//! `specs/Sensitive-Data-Sources.md` § "Authenticated endpoints" and
//! § "Authenticated endpoints as implemented (SDS10)").
//!
//! When the executor launches a session whose capability token lists an
//! `endpoint:<name>` source ([`crate::data_auth::SessionCapabilities`]), it
//! asks [`EndpointBrokers::start_for_session`] for a broker per endpoint. The
//! daemon:
//!
//! 1. resolves the endpoint's credential reference (`vault:<name>`) through
//!    [`EndpointCredentials`], in the daemon, outside every sandbox; a launch
//!    whose credential cannot be resolved fails rather than starting without
//!    it;
//! 2. starts an [`ah_endpoint_broker::EndpointBroker`] on a loopback port, with
//!    a [`DaemonSessionGate`] that admits only this session's live token,
//!    records the endpoint in the session's governing set on first use,
//!    writes every decision to the hash-chained policy decision log
//!    (`data-source.endpoint`), and parks dynamic operations on the
//!    session's Approval Bus registry ([`EndpointApprovalBridge`]);
//! 3. hands the session only the secret-free URL, as
//!    `AH_ENDPOINT_<NAME>_URL`.
//!
//! A relaunch replaces the session's brokers; a reaper stops the brokers of
//! sessions that ended.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::data_sources::{CredentialReference, DataAccessPolicy};
use ah_egress_broker::{
    ApprovalDecider, ApprovalRequest as BusRequest, Decision, PendingRegistry, RequestIdSource,
};
use ah_endpoint_broker::{
    ApprovalOutcome, ApprovalRequest, AuditEvent, BrokerHandle, BrokerOptions, EndpointBroker,
    GateRefusal, Secret, SessionGate,
};
use ah_local_db::{Database, PolicyDecisionOutcome};
use ah_rest_api_contract::endpoint::{EndpointApproval, EndpointDecision};

use crate::data_access::audit::{self, AuditPrincipal, EndpointDetail};
use crate::data_access::governance;
use crate::data_access::{DataAccessAlert, DataAccessAlerts};

/// How long a dynamic operation waits for a human before it is refused, as
/// the Approval Bus's other brokers do (`ui_broker.prompt-timeout-secs`).
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the reaper looks for brokers of ended sessions.
const REAP_INTERVAL: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// Where the daemon resolves an endpoint's credential reference.
pub trait EndpointCredentials: Send + Sync + std::fmt::Debug {
    /// The secret `reference` names.
    ///
    /// # Errors
    ///
    /// When it cannot be resolved; the message never holds a secret.
    fn resolve(&self, reference: &CredentialReference) -> Result<Secret, String>;
}

/// A shared resolver.
pub type SharedEndpointCredentials = Arc<dyn EndpointCredentials>;

/// The production resolver: the vault service credential named by
/// `vault:<name>` (sealed with `ah credentials add --service … --credential
/// <name>`), opened with the vault's passphrase when the daemon was given one
/// (`AH_VAULT_PASSPHRASE` or `AH_VAULT_PASSPHRASE_FILE`) and with the OS
/// keystore otherwise.
pub struct VaultEndpointCredentials {
    credentials_dir: PathBuf,
    passphrase: Option<zeroize::Zeroizing<String>>,
}

impl std::fmt::Debug for VaultEndpointCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultEndpointCredentials")
            .field("credentials_dir", &self.credentials_dir)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl VaultEndpointCredentials {
    /// A resolver over the vault in `credentials_dir`.
    pub fn new(credentials_dir: PathBuf, passphrase: Option<String>) -> Self {
        Self {
            credentials_dir,
            passphrase: passphrase.filter(|p| !p.is_empty()).map(zeroize::Zeroizing::new),
        }
    }

    /// The resolver of a daemon whose credential registry lives in
    /// `credentials_dir`, with the passphrase from `AH_VAULT_PASSPHRASE`, or the file
    /// `AH_VAULT_PASSPHRASE_FILE` names, if the daemon's environment holds one
    /// (`ah_vault::passphrase_from_environment`).
    pub fn from_environment(credentials_dir: PathBuf) -> Self {
        Self::new(credentials_dir, ah_vault::passphrase_from_environment())
    }
}

impl EndpointCredentials for VaultEndpointCredentials {
    fn resolve(&self, reference: &CredentialReference) -> Result<Secret, String> {
        let mut vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Err(
                "there is no vault on this device; seal the endpoint's credential with `ah \
                 credentials add --service <service> --credential <name>`"
                    .to_string(),
            );
        }
        match &self.passphrase {
            Some(passphrase) => vault.unlock(passphrase),
            None => vault.unlock_with_method(ah_vault::UnlockMethod::OsKeychain, None),
        }
        .map_err(|error| format!("the vault could not be unlocked: {error}"))?;
        let mut matches = vault
            .service_secrets_named(&reference.name)
            .map_err(|error| format!("the vault could not be read: {error}"))?;
        vault.lock();
        match matches.len() {
            0 => Err(format!(
                "the vault holds no service credential named {:?}",
                reference.name
            )),
            1 => {
                let secret = matches.remove(0);
                Ok(Secret::new(secret.as_bytes().to_vec()))
            }
            n => Err(format!(
                "{n} vault service credentials are named {:?}; the endpoint needs exactly one",
                reference.name
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Approval Bus
// ---------------------------------------------------------------------------

/// A dynamic endpoint operation parked on the Approval Bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointApprovalRequest {
    pub id: u64,
    pub session_id: String,
    pub request: ApprovalRequest,
}

impl BusRequest for EndpointApprovalRequest {
    fn id(&self) -> u64 {
        self.id
    }
}

/// Maps a session to its endpoint-approval registry, for the REST routes
/// that list and answer requests. Clone-cheap.
#[derive(Clone, Default)]
pub struct EndpointApprovalBridge {
    inner: Arc<std::sync::RwLock<HashMap<String, PendingRegistry<EndpointApprovalRequest>>>>,
}

impl std::fmt::Debug for EndpointApprovalBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EndpointApprovalBridge")
    }
}

impl EndpointApprovalBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// The registry of `session_id`, created with `timeout` if it has none.
    fn registry(
        &self,
        session_id: &str,
        timeout: Duration,
    ) -> PendingRegistry<EndpointApprovalRequest> {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(session_id.to_string())
            .or_insert_with(|| PendingRegistry::with_timeout(timeout))
            .clone()
    }

    fn unregister(&self, session_id: &str) {
        self.inner.write().unwrap_or_else(|e| e.into_inner()).remove(session_id);
    }

    /// The session's pending requests; `None` when it has no endpoint broker.
    pub fn list_pending(&self, session_id: &str) -> Option<Vec<EndpointApproval>> {
        let registry =
            self.inner.read().unwrap_or_else(|e| e.into_inner()).get(session_id).cloned()?;
        Some(
            registry
                .list_pending()
                .into_iter()
                .map(|pending| EndpointApproval {
                    id: pending.id,
                    session_id: pending.session_id,
                    source: pending.request.source,
                    protocol: pending.request.protocol.to_string(),
                    operation: pending.request.operation,
                    read_only: pending.request.read_only,
                })
                .collect(),
        )
    }

    /// Answer a pending request: `Ok(true)` when it was waiting, `Ok(false)`
    /// for an unknown or answered id, `Err(())` when the session has no
    /// endpoint broker.
    #[allow(clippy::result_unit_err)]
    pub fn resolve(
        &self,
        session_id: &str,
        id: u64,
        decision: EndpointDecision,
    ) -> Result<bool, ()> {
        let registry = self
            .inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(session_id)
            .cloned()
            .ok_or(())?;
        let decision = match decision {
            EndpointDecision::Allow => Decision::Allow,
            EndpointDecision::AllowForSession => Decision::AllowPersist {
                scope: ah_egress_broker::PolicyScope::Session,
            },
            EndpointDecision::Deny => Decision::Deny,
        };
        Ok(registry.resolve(id, ah_egress_broker::ApprovalOutcome::decision(decision)))
    }
}

// ---------------------------------------------------------------------------
// The session gate
// ---------------------------------------------------------------------------

/// What every gate of one daemon shares.
struct GateContext {
    sdk_tokens: Arc<crate::sdk_auth::SdkTokenIssuer>,
    sessions: Arc<dyn crate::models::SessionStore>,
    db: Arc<Database>,
    policy: Arc<DataAccessPolicy>,
    approvals: EndpointApprovalBridge,
    approval_timeout: Duration,
    request_ids: RequestIdSource,
    alerts: Mutex<Option<Arc<dyn DataAccessAlerts>>>,
}

/// The [`SessionGate`] of one session's broker for one endpoint.
pub struct DaemonSessionGate {
    context: Arc<GateContext>,
    session_id: String,
    org_id: String,
    source: String,
}

impl DaemonSessionGate {
    fn rows(&self) -> Result<ah_local_db::SessionStore, GateRefusal> {
        let tenant = ah_local_db::TenantId::new(self.org_id.clone())
            .map(ah_local_db::TenantContext::new)
            .map_err(|_| {
                GateRefusal::new(
                    "governance-unavailable",
                    "the session's organization is invalid",
                )
            })?;
        Ok(ah_local_db::SessionStore::for_database(
            &self.context.db,
            &tenant,
        ))
    }

    fn governance(&self) -> Vec<(String, ah_config_types::data_sources::SourceAgentPolicy)> {
        vec![(
            self.source.clone(),
            self.context.policy.read_policy(&self.source),
        )]
    }

    fn refusal(refusal: governance::GovernanceRefusal) -> GateRefusal {
        GateRefusal::new(refusal.code(), refusal.message())
    }
}

#[async_trait::async_trait]
impl SessionGate for DaemonSessionGate {
    async fn authenticate(&self, token: &str) -> Result<(), GateRefusal> {
        let claims = self.context.sdk_tokens.validate_session_capability(token).map_err(|_| {
            GateRefusal::new(
                "data-auth-required",
                "the session capability token is not valid",
            )
        })?;
        if claims.sid != self.session_id {
            return Err(GateRefusal::new(
                "data-auth-required",
                "the token belongs to another session",
            ));
        }
        if !claims.sources.iter().any(|source| source == &self.source) {
            return Err(GateRefusal::new(
                "data-source-not-granted",
                format!("the session is not granted {}", self.source),
            ));
        }
        match self.context.sessions.get_session(&claims.sid).await {
            Ok(Some(session)) if !session.session.status.is_terminal() => {}
            Ok(_) => {
                return Err(GateRefusal::new(
                    "data-auth-required",
                    "the session has ended",
                ));
            }
            Err(_) => {
                return Err(GateRefusal::new(
                    "governance-unavailable",
                    "the session could not be looked up",
                ));
            }
        }
        // The governance check is repeated, and recorded, before the first
        // operation (`first_use`); checking it here refuses a session that
        // could never use the endpoint before it reaches the upstream.
        governance::probe(&self.rows()?, &self.session_id, &self.governance())
            .await
            .map_err(Self::refusal)
    }

    async fn first_use(&self) -> Result<(), GateRefusal> {
        let rows = self.rows()?;
        let governance = self.governance();
        governance::probe(&rows, &self.session_id, &governance)
            .await
            .map_err(Self::refusal)?;
        governance::record(&rows, &self.session_id, &governance)
            .await
            .map_err(Self::refusal)
    }

    async fn audit(&self, event: &AuditEvent) -> Result<(), GateRefusal> {
        let principal = AuditPrincipal {
            kind: "agent-session",
            session_id: Some(self.session_id.clone()),
            credential: None,
            user: None,
        };
        audit::append(
            &self.context.db,
            &self.org_id,
            &principal,
            audit::AuditEntry {
                verb: audit::VERB_ENDPOINT,
                resource: Some(&self.source),
                outcome: if event.admitted {
                    PolicyDecisionOutcome::Allow
                } else {
                    PolicyDecisionOutcome::Deny
                },
                reason_code: event.reason,
            },
            &EndpointDetail {
                principal: principal.clone(),
                event,
            },
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "could not audit an endpoint operation");
            GateRefusal::new("audit-unavailable", "the audit log could not be written")
        })
    }

    async fn approve(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        let registry =
            self.context.approvals.registry(&self.session_id, self.context.approval_timeout);
        let pending = EndpointApprovalRequest {
            id: self.context.request_ids.next(),
            session_id: self.session_id.clone(),
            request: request.clone(),
        };
        let alerts = self.context.alerts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(alerts) = alerts {
            let alert = DataAccessAlert::EndpointApprovalRequested {
                session_id: self.session_id.clone(),
                source: self.source.clone(),
                request_id: pending.id,
            };
            tokio::spawn(async move { alerts.alert(alert).await });
        }
        // The registry parks a thread until a human answers or the timeout
        // passes; it must not hold up the runtime.
        let decided = tokio::task::spawn_blocking(move || registry.decide(&pending)).await;
        match decided {
            Ok(Ok(outcome)) => match outcome.decision {
                Decision::Allow => ApprovalOutcome::Approved { for_session: false },
                Decision::AllowPersist { .. } => ApprovalOutcome::Approved { for_session: true },
                Decision::Deny | Decision::DenyPersist { .. } => ApprovalOutcome::Denied,
            },
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::TimedOut => {
                ApprovalOutcome::TimedOut
            }
            Ok(Err(_)) | Err(_) => ApprovalOutcome::Unavailable,
        }
    }
}

// ---------------------------------------------------------------------------
// The registry of running brokers
// ---------------------------------------------------------------------------

/// The endpoint brokers of every session the daemon launched.
pub struct EndpointBrokers {
    context: Arc<GateContext>,
    credentials: Option<SharedEndpointCredentials>,
    options: BrokerOptions,
    running: Arc<Mutex<HashMap<String, Vec<BrokerHandle>>>>,
    reaper: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for EndpointBrokers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointBrokers")
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

impl Drop for EndpointBrokers {
    fn drop(&mut self) {
        if let Some(reaper) = self.reaper.lock().unwrap_or_else(|e| e.into_inner()).take() {
            reaper.abort();
        }
    }
}

impl EndpointBrokers {
    /// The brokers of a daemon with these parts. Without `credentials` no
    /// endpoint can be brokered, and a launch granted one fails.
    pub fn new(
        sdk_tokens: Arc<crate::sdk_auth::SdkTokenIssuer>,
        sessions: Arc<dyn crate::models::SessionStore>,
        db: Arc<Database>,
        policy: DataAccessPolicy,
        credentials: Option<SharedEndpointCredentials>,
        approvals: EndpointApprovalBridge,
    ) -> Self {
        Self {
            context: Arc::new(GateContext {
                sdk_tokens,
                sessions,
                db,
                policy: Arc::new(policy),
                approvals,
                approval_timeout: DEFAULT_APPROVAL_TIMEOUT,
                request_ids: RequestIdSource::default(),
                alerts: Mutex::new(None),
            }),
            credentials,
            options: BrokerOptions::default(),
            running: Arc::default(),
            reaper: Mutex::new(None),
        }
    }

    /// The same brokers with another approval timeout (tests; embedders).
    pub fn with_approval_timeout(mut self, timeout: Duration) -> Self {
        if let Some(context) = Arc::get_mut(&mut self.context) {
            context.approval_timeout = timeout;
        }
        self
    }

    /// Where approval requests are announced (the data-access alerts).
    pub fn set_alerts(&self, alerts: Arc<dyn DataAccessAlerts>) {
        *self.context.alerts.lock().unwrap_or_else(|e| e.into_inner()) = Some(alerts);
    }

    /// The approval bridge the REST routes answer through.
    pub fn approvals(&self) -> &EndpointApprovalBridge {
        &self.context.approvals
    }

    /// Start a broker for every endpoint among `sources` (a session token's
    /// sources) for `session_id`, replacing the session's previous brokers,
    /// and return the environment entries that name their URLs.
    ///
    /// # Errors
    ///
    /// An endpoint whose credential cannot be resolved or whose broker cannot
    /// start: the launch fails rather than run without an endpoint it was
    /// granted.
    pub fn start_for_session(
        &self,
        session_id: &str,
        org_id: Option<&str>,
        sources: &[String],
    ) -> Result<Vec<(String, String)>, String> {
        self.stop_session(session_id);
        let endpoints: Vec<_> = sources
            .iter()
            .filter_map(|source| self.context.policy.endpoint(source))
            .cloned()
            .collect();
        if endpoints.is_empty() {
            return Ok(Vec::new());
        }
        let credentials = self.credentials.as_ref().ok_or_else(|| {
            "the session is granted an endpoint, and this daemon has no credential store to \
             broker it with"
                .to_string()
        })?;
        let org_id = org_id
            .map(str::to_string)
            .unwrap_or_else(|| ah_local_db::TenantContext::default().org_id().as_str().to_string());
        let mut handles = Vec::new();
        let mut env = Vec::new();
        for endpoint in endpoints {
            let secret = credentials.resolve(&endpoint.credential).map_err(|error| {
                format!(
                    "{}: its credential could not be resolved: {error}",
                    endpoint.source
                )
            })?;
            let gate = Arc::new(DaemonSessionGate {
                context: self.context.clone(),
                session_id: session_id.to_string(),
                org_id: org_id.clone(),
                source: endpoint.source.clone(),
            });
            let variable = endpoint.url_env();
            let source = endpoint.source.clone();
            let handle = EndpointBroker::start(endpoint, secret, gate, self.options.clone())
                .map_err(|error| format!("{source}: the broker could not start: {error}"))?;
            env.push((variable, handle.url().to_string()));
            handles.push(handle);
        }
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_string(), handles);
        self.ensure_reaper();
        Ok(env)
    }

    /// Stop the brokers of `session_id`.
    pub fn stop_session(&self, session_id: &str) {
        let removed = self.running.lock().unwrap_or_else(|e| e.into_inner()).remove(session_id);
        if removed.is_some() {
            self.context.approvals.unregister(session_id);
        }
        drop(removed);
    }

    /// The sessions with running brokers.
    pub fn sessions(&self) -> Vec<String> {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect()
    }

    fn ensure_reaper(&self) {
        let mut reaper = self.reaper.lock().unwrap_or_else(|e| e.into_inner());
        if reaper.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let running = Arc::downgrade(&self.running);
        let context = Arc::downgrade(&self.context);
        *reaper = Some(runtime.spawn(async move {
            loop {
                tokio::time::sleep(REAP_INTERVAL).await;
                let (Some(running), Some(context)) = (running.upgrade(), context.upgrade()) else {
                    return;
                };
                let sessions: Vec<String> =
                    running.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
                for session_id in sessions {
                    let ended = match context.sessions.get_session(&session_id).await {
                        Ok(Some(session)) => session.session.status.is_terminal(),
                        Ok(None) => true,
                        Err(_) => false,
                    };
                    if ended {
                        running.lock().unwrap_or_else(|e| e.into_inner()).remove(&session_id);
                        context.approvals.unregister(&session_id);
                        tracing::info!(session = %session_id, "endpoint brokers of an ended session stopped");
                    }
                }
            }
        }));
    }
}

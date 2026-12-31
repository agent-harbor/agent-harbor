// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may arm the sudo broker of a launch
//! (`specs/Execution-Profiles.md` § "The origin of sudo settings").
//!
//! The origins themselves are judged in [`ah_execution_profiles::sudo_origin`].
//! This module adds what only the server knows: who asks, which revision a
//! contract pins and which contract a child was narrowed from.

use ah_config_types::branch::visible;
use ah_config_types::sudo::SudoConfig;
use ah_execution_profiles::contract::ResolvedExecutionContract;
use ah_execution_profiles::db::StoredRevisions;
use ah_execution_profiles::preview::RevisionSource;
use ah_execution_profiles::revision::{RevisionDocument, verify_stored};
use ah_execution_profiles::sudo_origin::{
    Judgement, effective, fields_to_judge, judge, needs_publishing_again, states_settings, unproven,
};
use ah_local_db::{
    Database, ExecutionContracts, ExecutionProfileRevisions, TeamContext, TeamPermission,
};
use ah_rest_api_contract::{
    CreateTaskRequest, DiagnosticCode, ExecutionContract, FieldDiagnostic, FieldOrigin,
};
use axum::http::{HeaderMap, header};

use crate::admission::{
    AdmissionScope, AdmittedContract, LaunchSpec, contract_for_launch, contract_for_task,
};
use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::manager_consent::ManagerCaller;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Who asks for a launch, by the credential of the request and never by one of
/// its fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LaunchAuthority {
    /// Nobody who can be asked: a schedule, a message, the server itself.
    #[default]
    Unattended,
    /// A request to a server without REST authentication.
    Unidentified,
    /// A person.
    Person {
        /// Whether they may publish an execution profile in this scope.
        may_publish: bool,
    },
    /// A session, by the token it was given or by the process that asks.
    Session {
        /// The session, when the credential names it.
        session_id: Option<String>,
        /// Its task, when the credential names it.
        task_id: Option<String>,
    },
}

impl LaunchAuthority {
    /// The authority of session `session_id`.
    pub fn session(session_id: impl Into<String>) -> Self {
        Self::Session {
            session_id: Some(session_id.into()),
            task_id: None,
        }
    }

    /// The authority of a REST request.
    pub async fn of_request(
        state: &AppState,
        team: &TeamContext,
        principal: &AuthenticatedTenantPrincipal,
        manager: Option<&ManagerCaller>,
        headers: &HeaderMap,
    ) -> ServerResult<Self> {
        if let Some(session_id) = manager.and_then(|caller| caller.0.as_deref()) {
            return Ok(Self::session(session_id));
        }
        let authorization =
            headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok());
        // A token that does not validate still says that a session asks.
        if let Some(word) = authorization.and_then(|value| value.split_whitespace().next()) {
            if word.eq_ignore_ascii_case("AhSdkToken") {
                let claims = authorization
                    .and_then(|value| crate::auth::scheme_credential(value, "AhSdkToken"))
                    .and_then(|token| state.sdk_tokens.validate(token).ok());
                return Ok(Self::Session {
                    session_id: claims.as_ref().and_then(|claims| claims.session_id.clone()),
                    task_id: claims.map(|claims| claims.task_id),
                });
            }
            let scheme = crate::data_auth::SESSION_TOKEN_SCHEME;
            if word.eq_ignore_ascii_case(scheme) {
                let claims = authorization
                    .and_then(|value| crate::auth::scheme_credential(value, scheme))
                    .and_then(|token| state.sdk_tokens.validate_session_capability(token).ok());
                return Ok(Self::Session {
                    session_id: claims.map(|claims| claims.sid),
                    task_id: None,
                });
            }
        }
        if state.config.deployment_mode != DeploymentMode::MultiTenant
            && !crate::auth::AuthConfig::from_server_config(&state.config).requires_auth()
        {
            return Ok(Self::Unidentified);
        }
        let mut tx = state.db.begin_tenant_tx(team.org_id().as_str()).await?;
        let caller =
            crate::handlers::workspaces::CatalogCaller::resolve(tx.as_mut(), team, principal).await;
        tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
        let may_publish = match caller {
            Ok(caller) => caller
                .require(
                    TeamPermission::ManageTeamResources,
                    "allowing sudo in a launch",
                )
                .is_ok(),
            Err(ServerError::Forbidden(_)) => false,
            Err(error) => return Err(error),
        };
        Ok(Self::Person { may_publish })
    }

    /// Refuse to let a session publish `document` when it arms the broker.
    pub fn check_publication(&self, document: &RevisionDocument) -> ServerResult<()> {
        if matches!(self, Self::Session { .. }) && !fields_to_judge(&document.fields).is_empty() {
            return Err(ServerError::Forbidden(
                "a session may not publish an execution profile that allows sudo commands; a \
                 person publishes it"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Refuse to send `request` to a connected server, which sees this server's
    /// credential and not who asks here. A session names no profile there: this
    /// server cannot see what the profile allows.
    pub fn check_forwarding(&self, request: &CreateTaskRequest) -> ServerResult<()> {
        let profile = request.execution_profile.as_ref();
        let set =
            |sudo: Option<&SudoConfig>| sudo.is_some_and(|sudo| *sudo != SudoConfig::default());
        let states = set(request.sudo.as_ref())
            || set(request.sandbox.as_ref().and_then(|sandbox| sandbox.sudo.as_ref()))
            || profile
                .and_then(|profile| profile.overrides.as_ref())
                .is_some_and(states_settings);
        if matches!(self, Self::Session { .. }) && (states || profile.is_some()) {
            return Err(ServerError::Forbidden(
                "a session may send no sudo settings and no execution profile to a connected \
                 server"
                    .to_string(),
            ));
        }
        if states {
            self.check_statement()
        } else {
            Ok(())
        }
    }

    /// Refuse sudo settings that the launch states, unless a person who may
    /// publish a profile with them asks.
    fn check_statement(&self) -> ServerResult<()> {
        let reason = match self {
            Self::Person { may_publish: true } => return Ok(()),
            Self::Person { may_publish: false } => {
                "allowing sudo in a launch needs the right to publish an execution profile in \
                 this team"
            }
            Self::Unidentified => {
                "nothing shows who asks for sudo: the request came over the control socket, or \
                 this server has no REST authentication; set up authentication, name a published execution profile that allows it, or \
                 start the agent with `ah agent start`"
            }
            Self::Unattended => {
                "a launch that no person asks for may not state sudo settings; publish an \
                 execution profile that allows them and name it in the schedule or request"
            }
            // Judged against the session's contract before this.
            Self::Session { .. } => "a session may not allow sudo in a launch",
        };
        Err(ServerError::Forbidden(reason.to_string()))
    }
}

/// The published revision `contract` pins, or `None` when it pins none or it
/// cannot be read as one.
async fn pinned_revision(
    db: &Database,
    org_id: &str,
    team: Option<&str>,
    revision: Option<&str>,
) -> Option<RevisionDocument> {
    let source = StoredRevisions::new(db, org_id, team);
    match source.revision(revision?).await {
        Ok(found) => found.map(|(_, document)| document),
        Err(error) => {
            tracing::warn!(%error, "cannot read the revision whose sudo settings are judged");
            None
        }
    }
}

/// The refusals of the fields of `admitted` whose origin is unproven, looked up
/// through the contracts it was narrowed from.
pub async fn unproven_fields(
    db: &Database,
    org_id: &str,
    admitted: &AdmittedContract,
) -> Vec<FieldDiagnostic> {
    let mut fields = fields_to_judge(&admitted.contract.fields);
    let mut refusals = Vec::new();
    let mut at = admitted.clone();
    while !fields.is_empty() {
        let origins = at.record().origins;
        let team = (!at.stored.team_key.is_empty()).then_some(at.stored.team_key.as_str());
        let document =
            pinned_revision(db, org_id, team, at.contract.profile_revision.as_deref()).await;
        let mut inherited = Vec::new();
        for field in fields {
            match judge(field, &origins, document.as_ref()) {
                Judgement::Proven => {}
                Judgement::Parent => inherited.push(field),
                // A statement that admission accepted is recorded as such.
                Judgement::Stated | Judgement::Unproven => {
                    refusals.push(refusal_of(&at.contract, field, &origins))
                }
            }
        }
        if inherited.is_empty() {
            break;
        }
        match parent_of(db, org_id, &at).await {
            Some(parent) => at = parent,
            None => {
                refusals.extend(
                    inherited.iter().map(|field| refusal_of(&at.contract, field, &origins)),
                );
                break;
            }
        }
        fields = inherited;
    }
    refusals
}

fn refusal_of(
    contract: &ExecutionContract,
    field: &str,
    origins: &std::collections::BTreeMap<String, Vec<FieldOrigin>>,
) -> FieldDiagnostic {
    unproven(
        field,
        contract.profile.as_deref(),
        contract.profile_revision.as_deref(),
        origins.get(field).cloned().unwrap_or_default(),
    )
}

/// The stored contract `child` was narrowed from.
async fn parent_of(
    db: &Database,
    org_id: &str,
    child: &AdmittedContract,
) -> Option<AdmittedContract> {
    contract_by_id(db, org_id, child.stored.parent_contract_id.as_deref()?).await
}

async fn contract_by_id(db: &Database, org_id: &str, id: &str) -> Option<AdmittedContract> {
    let read = async {
        let mut tx = db.begin_tenant_tx(org_id).await?;
        let stored = ExecutionContracts::get(tx.as_mut(), org_id, id).await?;
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(stored)
    };
    match read.await {
        Ok(stored) => stored.and_then(|stored| AdmittedContract::from_stored(stored).ok()),
        Err(error) => {
            tracing::warn!(%error, "cannot read the contract a session was narrowed from");
            None
        }
    }
}

/// The judgement of the sudo settings of a launch being admitted.
#[derive(Debug, Default)]
pub struct LaunchJudgement {
    /// Why it is refused.
    pub refusals: Vec<FieldDiagnostic>,
    /// The fields accepted from whoever asks, to be recorded as such.
    pub accepted: Vec<&'static str>,
}

/// Decide the sudo settings of a launch being admitted: `Err` when whoever asks
/// may not state them.
pub async fn judge_launch(
    db: &Database,
    scope: &AdmissionScope,
    spec: &LaunchSpec,
    contract: &ResolvedExecutionContract,
) -> ServerResult<LaunchJudgement> {
    let body = contract.body();
    let fields = fields_to_judge(&body);
    let mut judged = LaunchJudgement::default();
    if fields.is_empty() {
        return Ok(judged);
    }
    let origins = contract.origins();
    let named_parent = spec.recorded_parent_session.as_deref();
    let asking = match (&spec.authority, named_parent) {
        (
            LaunchAuthority::Session {
                session_id,
                task_id,
            },
            _,
        ) => Some((session_id.as_deref(), task_id.as_deref())),
        // A launch that names the session it belongs to is held to that
        // session's contract as well. The name is a field of the request, so it
        // permits nothing.
        (_, Some(parent)) => Some((Some(parent), None)),
        _ => None,
    };
    let document = pinned_revision(
        db,
        &scope.org_id,
        scope.team_id.as_deref(),
        contract.profile_revision.as_deref(),
    )
    .await;
    let refusal = |field: &'static str| {
        unproven(
            field,
            contract.profile.as_deref(),
            contract.profile_revision.as_deref(),
            origins.get(field).cloned().unwrap_or_default(),
        )
    };
    if let Some((session_id, task_id)) = asking.filter(|_| spec.child.is_none()) {
        let parent = asking_contract(db, scope, session_id, task_id).await?;
        let is_session = matches!(spec.authority, LaunchAuthority::Session { .. });
        let team = scope.team_id.as_deref().unwrap_or_default();
        let allowed = match &parent {
            Some(parent) => {
                (is_session || parent.stored.team_key == team)
                    && effective(&parent.contract.fields) == effective(&body)
                    && unproven_fields(db, &scope.org_id, parent).await.is_empty()
            }
            None => false,
        };
        if allowed && is_session {
            for field in fields {
                // A revision needs its own record, also for a session.
                if judge(field, &origins, document.as_ref()) == Judgement::Unproven {
                    judged.refusals.push(refusal(field));
                } else {
                    judged.accepted.push(field);
                }
            }
            return Ok(judged);
        }
        if !allowed {
            judged.refusals = fields
                .into_iter()
                .map(|field| {
                    FieldDiagnostic::error(
                        field,
                        DiagnosticCode::WidensParent,
                        "a session starts others only with the sudo settings of its own contract",
                        origins.get(field).cloned().unwrap_or_default(),
                    )
                })
                .collect();
            return Ok(judged);
        }
    }
    let refusals = &mut judged.refusals;
    for field in fields {
        match judge(field, &origins, document.as_ref()) {
            Judgement::Proven => {}
            Judgement::Stated => {
                spec.authority.check_statement()?;
                judged.accepted.push(field);
            }
            Judgement::Parent => {
                let parent = match spec.subject.parent_contract_id.as_deref() {
                    Some(id) => contract_by_id(db, &scope.org_id, id).await,
                    None => None,
                };
                match parent {
                    Some(parent) => refusals.extend(
                        unproven_fields(db, &scope.org_id, &parent)
                            .await
                            .into_iter()
                            .filter(|refusal| refusal.field == field),
                    ),
                    None => refusals.push(unproven(
                        field,
                        contract.profile.as_deref(),
                        None,
                        origins.get(field).cloned().unwrap_or_default(),
                    )),
                }
            }
            Judgement::Unproven => refusals.push(refusal(field)),
        }
    }
    Ok(judged)
}

/// The contract of the session that asks for a launch.
async fn asking_contract(
    db: &Database,
    scope: &AdmissionScope,
    session_id: Option<&str>,
    task_id: Option<&str>,
) -> ServerResult<Option<AdmittedContract>> {
    let Some(session_id) = session_id else {
        return match task_id {
            Some(task_id) => contract_for_task(db, &scope.org_id, task_id).await,
            None => Ok(None),
        };
    };
    let own = contract_for_launch(db, &scope.org_id, session_id, task_id)
        .await
        .map_err(ServerError::Internal)?;
    if own.is_some() || task_id.is_some() {
        return Ok(own);
    }
    let org = ah_local_db::TenantId::new(&scope.org_id)
        .map_err(|error| ServerError::Internal(format!("the launch's organization: {error}")))?;
    let tenant = ah_local_db::TenantContext::new(org);
    let record = ah_local_db::SessionStore::for_database(db, &tenant).get(session_id).await?;
    match record.and_then(|record| record.task_id) {
        Some(task_id) => contract_for_task(db, &scope.org_id, &task_id).await,
        None => Ok(None),
    }
}

/// Re-check the sudo settings of a session about to be launched: they are its
/// contract's, and their origin is proven. An empty list admits the launch.
pub async fn judge_dispatch(
    db: &Database,
    org_id: &str,
    settings: Option<&SudoConfig>,
    contract: Option<&AdmittedContract>,
) -> Vec<FieldDiagnostic> {
    let Some(settings) = settings.filter(|settings| settings.is_armed()) else {
        return Vec::new();
    };
    match contract {
        Some(contract) if effective(&contract.contract.fields) == *settings => {
            unproven_fields(db, org_id, contract).await
        }
        _ => vec![FieldDiagnostic::error(
            "sandbox.sudo",
            DiagnosticCode::UntrustedLayer,
            "the session allows sudo commands, and nothing records where that setting came \
             from; start it again",
            Vec::new(),
        )],
    }
}

/// Name, in the server's log, each profile whose newest revision, or a revision
/// a binding pins, is refused until the profile is published again.
pub async fn name_unproven_revisions(db: &Database) -> Vec<String> {
    let rows = match ExecutionProfileRevisions::newest_and_bound(db.pool()).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cannot look for execution profiles to publish again");
            return Vec::new();
        }
    };
    let mut named = Vec::new();
    for row in rows {
        let refused = verify_stored(&row.revision, &row.document)
            .is_ok_and(|document| needs_publishing_again(&document));
        if refused {
            let profile = visible(&row.profile_name);
            tracing::warn!(
                profile,
                revision = %row.revision,
                "this execution profile allows sudo commands and does not record where that \
                 setting came from, so its launches are refused; publish it again and move its \
                 bindings to the new revision"
            );
            named.push(row.revision);
        }
    }
    named
}

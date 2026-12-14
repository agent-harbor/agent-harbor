// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential rotation of a session whose agent's login expired
//! (`specs/Session-Activity-States.md` § An expired login, NI-AREQ3).
//!
//! A turn that ends on an expired login parks the session with an inbox item
//! of kind `login_expired`. The item is not answered with text: this worker
//! hands it to credential rotation, once per item, which
//!
//! 1. switches the session to a permitted alternate account, through the
//!    switch the operator's `POST /api/v1/sessions/{id}/account-switch`
//!    performs ([`crate::handlers::account_switch::switch_on_behalf`], the
//!    balanced strategy, recorded as `auth_failure`), when a remote proxy of
//!    the organization serves the session; and then
//! 2. resumes the session by itself with a continuation prompt, delivered as
//!    any prompt is, and records `SessionResumed` (deliverer `system`), which
//!    releases the wait whatever the recorder publishes (operator decision,
//!    2026-12-10: the resume is automatic).
//!
//! When it cannot switch (no remote proxy serves the session, as for the
//! agent's own login behind this host's local proxy; or the proxy refuses),
//! rotation renews the login itself by raising a login request bound to the
//! session (operator decision, 2026-12-10): the request is the interactive
//! part, done by a person in its login surface, and its completion resumes
//! the session with the continuation prompt, as a switch does
//! ([`resume_after_login`], called by the login request's transition). The
//! item names the request and the extra action `send_login`
//! ([`ah_rest_api_contract::InboxLoginRotation`]). The outcome is kept by the
//! inbox tracker ([`crate::inbox::InboxTracker::set_rotation`]).
//!
//! The worker runs on every server that keeps an inbox, wakes on each inbox
//! change (and every [`RESCAN`] as a fallback), and rotates the items of
//! sessions this server holds itself. Rotation runs whoever manages the
//! session: a Manager may run it as well (operator decision, 2026-12-10), and
//! the Manager's scheduler leaves `login_expired` items to it.

use std::collections::HashSet;
use std::time::Duration;

use ah_domain_types::AccountLineageReason;
use ah_rest_api_contract::{
    AccountSwitchRefusalReason, InboxLoginRotation, SessionDeliverer, SessionEvent,
    SessionPromptRequest,
};

use crate::account_switch_asks::SwitchFailure;
use crate::handlers::account_switch::{OnBehalfRefusal, switch_on_behalf};
use crate::state::AppState;

/// How often the worker reads the inbox when nothing woke it.
pub const RESCAN: Duration = Duration::from_secs(60);

/// The action that sends `/login` to the agent.
pub const SEND_LOGIN: &str = "send_login";

/// Start the rotation worker for the server's lifetime.
pub fn start_login_rotation(state: &AppState) -> tokio::task::JoinHandle<()> {
    let state = state.clone();
    tokio::spawn(async move {
        let mut rotated = HashSet::<String>::new();
        loop {
            // Enable the wake-up before reading, so a change made while the
            // read runs wakes the next pass.
            let changed = state.inbox.changed();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Err(error) = rotate_waiting_items(&state, &mut rotated).await {
                tracing::warn!("credential rotation could not read the inbox: {error:#}");
            }
            tokio::select! {
                () = &mut changed => {}
                () = tokio::time::sleep(RESCAN) => {}
            }
        }
    })
}

/// Rotate each `login_expired` item of this server's own sessions that has
/// not been rotated yet; `rotated` holds the item ids already handled.
async fn rotate_waiting_items(
    state: &AppState,
    rotated: &mut HashSet<String>,
) -> anyhow::Result<()> {
    let (items, _) = crate::inbox::default_inbox_items(state).await?;
    let (org, _) = crate::inbox::default_inbox_scope(state);
    for item in items {
        if item.kind != ah_inbox::InboxItemKind::LoginExpired || item.server.is_some() {
            continue;
        }
        if !rotated.insert(item.id.clone()) {
            continue;
        }
        // A login-expired item is always a session's.
        let Some(session_id) = item.session_id.as_deref() else {
            continue;
        };
        let rotation = rotate(state, &org, session_id, &item.id).await;
        if let Some(rotation) = rotation {
            state.inbox.set_rotation(&item.id, rotation);
        }
    }
    Ok(())
}

/// Rotate the expired login of `session_id`, whose wait is item `item_id`.
/// `None` when the session was switched and resumed (its wait leaves the
/// inbox); otherwise what the item tells the operator.
pub(crate) async fn rotate(
    state: &AppState,
    org: &str,
    session_id: &str,
    item_id: &str,
) -> Option<InboxLoginRotation> {
    let refusal = match switch_on_behalf(
        state,
        org,
        session_id,
        None,
        AccountLineageReason::AuthFailure,
    )
    .await
    {
        Ok(switched) => {
            let prompt = continuation_prompt(&format!("the account {}", switched.account));
            return match resume(state, session_id, item_id, &prompt).await {
                Ok(()) => None,
                Err(error) => {
                    tracing::warn!(
                        session_id,
                        "the session was switched but not resumed: {error:#}"
                    );
                    Some(rotation("needs_operator", Some("resume_failed"), None))
                }
            };
        }
        Err(refusal) => refusal,
    };
    tracing::info!(
        session_id,
        "no account switch for the expired login ({refusal}); raising a login request"
    );
    let reason = refusal_code(&refusal);
    match raise_login_request(state, org, session_id, item_id).await {
        Ok(request_id) => Some(rotation("login_requested", Some(reason), Some(request_id))),
        Err(error) => {
            tracing::warn!(
                session_id,
                "the login request could not be raised: {error:#}"
            );
            Some(rotation("needs_operator", Some(reason), None))
        }
    }
}

fn rotation(
    outcome: &str,
    reason: Option<&str>,
    login_request_id: Option<String>,
) -> InboxLoginRotation {
    InboxLoginRotation {
        outcome: outcome.to_string(),
        reason: reason.map(str::to_string),
        login_request_id,
        actions: vec![SEND_LOGIN.to_string()],
    }
}

/// The chat service of a login request for an agent: the provider whose
/// login the agent uses (`specs/Interactive-Login-Requests.md`, `provider`).
fn login_provider(software: &ah_domain_types::AgentSoftware) -> String {
    use ah_domain_types::AgentSoftware;
    match software {
        AgentSoftware::Claude => "claude".to_string(),
        AgentSoftware::Codex => "chatgpt".to_string(),
        AgentSoftware::Gemini => "gemini".to_string(),
        other => other.to_string().to_ascii_lowercase(),
    }
}

/// Raise a login request bound to `session_id` that renews its agent's
/// login, and remember it as item `item_id`'s rotation; the request's id.
async fn raise_login_request(
    state: &AppState,
    org: &str,
    session_id: &str,
    item_id: &str,
) -> anyhow::Result<String> {
    let session = state
        .session_store
        .get_session(session_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the session is gone"))?;
    let tenant = ah_local_db::TenantContext::new(ah_local_db::TenantId::new(org)?);
    let record = ah_local_db::LoginRequestStore::new(state.db.as_ref(), &tenant)
        .create(&ah_local_db::CreateLoginRequestParams {
            provider: login_provider(&session.session.agent.agent.software),
            task_id: None,
            session_id: Some(session_id.to_string()),
            owner: Some(org.to_string()),
            surface: None,
            profile_path: String::new(),
            expires_at: None,
        })
        .await?;
    let request_id = record.id.0.to_string();
    state.inbox.expect_rotation_login(&request_id, session_id, item_id);
    Ok(request_id)
}

/// The login request rotation raised for `session_id`'s item `item_id` was
/// completed, which renewed the login: resume the session with the
/// continuation prompt, as after a switch. Called by the request's
/// transition, in place of the generic completion message.
pub(crate) async fn resume_after_login(
    state: &AppState,
    session_id: &str,
    item_id: &str,
    provider: &str,
) {
    let prompt = continuation_prompt(&format!("a renewed {provider} login"));
    if let Err(error) = resume(state, session_id, item_id, &prompt).await {
        tracing::warn!(
            session_id,
            "the renewed login did not resume the session: {error:#}"
        );
        state.inbox.set_rotation(
            item_id,
            rotation("needs_operator", Some("resume_failed"), None),
        );
    }
}

/// The reason code of a refused switch, as the switch route names it.
fn refusal_code(refusal: &OnBehalfRefusal) -> &'static str {
    match refusal {
        OnBehalfRefusal::NoHolder => "holder_unreachable",
        OnBehalfRefusal::InvalidAccount(_) | OnBehalfRefusal::SessionUnreadable(_) => {
            "session_unreadable"
        }
        OnBehalfRefusal::Failed(failure) => match failure {
            SwitchFailure::Refused(AccountSwitchRefusalReason::NoAlternate) => "no_alternate",
            SwitchFailure::Refused(AccountSwitchRefusalReason::Pinned) => "pinned",
            SwitchFailure::Refused(AccountSwitchRefusalReason::TargetNotPermitted) => {
                "target_not_permitted"
            }
            SwitchFailure::Unreachable | SwitchFailure::SessionUnknown => "holder_unreachable",
            SwitchFailure::Timeout => "holder_timeout",
            SwitchFailure::TooManyRequests => "too_many_requests",
            SwitchFailure::UnknownStrategy(_) => "unknown_strategy",
            SwitchFailure::HolderError => "holder_error",
        },
    }
}

/// The continuation prompt a rotated session is resumed with; `renewed`
/// names what renewed its login (`the account acct-b`, `a renewed claude
/// login`).
pub fn continuation_prompt(renewed: &str) -> String {
    format!(
        "Your login expired, and Agent Harbor renewed it with {renewed}. Continue where you \
         left off."
    )
}

/// Resume the switched session: deliver the continuation prompt as any
/// prompt is delivered (relayed to a direct session's origin), at most once
/// per item (`operation_id`), then record `SessionResumed`, which releases
/// the wait.
async fn resume(
    state: &AppState,
    session_id: &str,
    item_id: &str,
    prompt: &str,
) -> anyhow::Result<()> {
    use axum::extract::{Json, Path, State};
    use axum::{Extension, response::IntoResponse as _};
    let payload = SessionPromptRequest {
        prompt: prompt.to_string(),
        from: None,
        // An item id is `<session>@<since ms>`; an operation id takes no `@`.
        operation_id: Some(format!("login-rotation:{}", item_id.replace('@', "."))),
    };
    let response = crate::handlers::sessions::prompt_session(
        Extension(ah_local_db::TenantContext::default()),
        Extension(crate::middleware::tenant::RequestPrincipal(None)),
        None,
        State(state.clone()),
        Path(session_id.to_string()),
        Json(payload),
    )
    .await
    .map_err(|error| anyhow::anyhow!("the continuation prompt was refused: {error}"))?
    .into_response();
    if !response.status().is_success() {
        anyhow::bail!("the continuation prompt was answered {}", response.status());
    }
    let at = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0);
    state
        .session_store
        .add_session_event(
            session_id,
            SessionEvent::session_resumed(SessionDeliverer::System, at),
        )
        .await?;
    Ok(())
}

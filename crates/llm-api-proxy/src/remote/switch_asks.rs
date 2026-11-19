// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the remote proxy performs the operator's account switch
//! (`specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated
//! switch; `specs/REST-Service/API.md` § Switch Session Account; milestone M7
//! of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The proxy holds no inbound channel from the hub. The hub queues each switch
//! for the proxy that holds the session's capture session, and
//! [`SwitchAskPoller`] long-polls `GET /api/v1/llm-proxy/switch-requests` with
//! the proxy's service token (scope `llm-usage:write`, the token the usage
//! feed and the context-breakdown poll already use), performs each switch
//! with [`perform`] and posts the answer to `POST
//! /api/v1/llm-proxy/switch-requests/{id}`. It never blocks or delays a
//! request the proxy serves: it runs on its own task, a switch is performed on
//! a task of its own, and a hub that is down, refuses the token or predates
//! the route is waited out with a backoff.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::AccountStrategy;
use ah_rest_api_contract::{
    LLM_PROXY_CONTEXT_WAIT_MAX_SECS, LlmProxySwitchAnswer, LlmProxySwitchError,
    LlmProxySwitchRequest, LlmProxySwitched,
};
use futures::future::BoxFuture;

use super::injection::{OperatorSwitchRefusal, RemoteAccounts};

/// How long one poll asks the hub to hold it.
pub const POLL_WAIT_SECS: u64 = 25;
const _: () = assert!(POLL_WAIT_SECS <= LLM_PROXY_CONTEXT_WAIT_MAX_SECS);

/// What a poll of the hub returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// Switches (possibly none: the wait elapsed).
    Requests(Vec<LlmProxySwitchRequest>),
    /// The hub refused the proxy's token (`401`/`403`: the service token lacks
    /// the `llm-usage:write` scope).
    Refused(u16),
    /// The hub has no such route (`404`/`405`: a hub that predates it).
    Unsupported(u16),
}

/// Where a [`SwitchAskPoller`] polls and posts: the hub, with the proxy's
/// service token (`super::ServerClient`), or a test's stand-in.
pub trait SwitchAskSource: Send + Sync + fmt::Debug {
    /// Long-poll for switches, waiting up to `wait_secs`.
    fn poll(&self, wait_secs: u64) -> BoxFuture<'_, anyhow::Result<PollOutcome>>;

    /// Post the answer to switch `id`; the HTTP status the hub answered.
    fn answer<'a>(
        &'a self,
        id: &'a str,
        answer: &'a LlmProxySwitchAnswer,
    ) -> BoxFuture<'a, anyhow::Result<u16>>;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn error(code: &str) -> LlmProxySwitchAnswer {
    LlmProxySwitchAnswer {
        result: None,
        error: Some(LlmProxySwitchError {
            code: code.to_string(),
            strategies: Vec::new(),
        }),
    }
}

/// Perform one switch and say what happened: the wire answer.
///
/// The capture session must be one this proxy holds open and must be the AH
/// session's (`session_unknown` otherwise: the hub's session id and capture
/// session id come from the usage items this proxy posted, but the ask is
/// checked against the session anyway). A strategy this host does not serve
/// is `unknown_strategy` with the names it serves. The refusals of the switch
/// itself are the `409` reasons ([`OperatorSwitchRefusal`]).
pub(crate) async fn perform(
    accounts: &RemoteAccounts,
    ask: &LlmProxySwitchRequest,
) -> LlmProxySwitchAnswer {
    let Some(session) = accounts.sessions.open_session(&ask.capture_session_id) else {
        return error("session_unknown");
    };
    if session.ah_session_id() != ask.ah_session_id {
        return error("session_unknown");
    }
    let strategy = match ask.strategy.as_deref().map(AccountStrategy::parse).transpose() {
        Ok(strategy) => strategy.unwrap_or(AccountStrategy::Balanced),
        Err(_) => {
            return LlmProxySwitchAnswer {
                result: None,
                error: Some(LlmProxySwitchError {
                    code: "unknown_strategy".to_string(),
                    strategies: AccountStrategy::served_names()
                        .into_iter()
                        .map(str::to_string)
                        .collect(),
                }),
            };
        }
    };
    // A named target and a strategy together never reach the proxy (the hub
    // refuses them); if one did, it would be the named target that is moved
    // to, so a malformed ask can never pick an account the operator did not
    // name.
    match accounts
        .operator_switch(&session, ask.target_account.as_deref(), strategy)
        .await
    {
        Ok(switched) => LlmProxySwitchAnswer {
            result: Some(LlmProxySwitched {
                previous_account: switched.previous,
                account: switched.account,
                provider: None,
            }),
            error: None,
        },
        Err(OperatorSwitchRefusal::Pinned) => error("pinned"),
        Err(OperatorSwitchRefusal::NoAlternate) => error("no_alternate"),
        Err(OperatorSwitchRefusal::TargetNotPermitted) => error("target_not_permitted"),
        Err(OperatorSwitchRefusal::Failed) => error("holder_error"),
    }
}

/// The poll loop. See the module documentation.
pub struct SwitchAskPoller;

impl SwitchAskPoller {
    /// Start polling `source` on the current runtime, performing each switch
    /// on `accounts`.
    pub(crate) fn start(
        accounts: Arc<RemoteAccounts>,
        source: Arc<dyn SwitchAskSource>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let refusal_logged = AtomicBool::new(false);
            let unsupported_logged = AtomicBool::new(false);
            let mut backoff = Duration::from_secs(1);
            loop {
                let started = tokio::time::Instant::now();
                match source.poll(POLL_WAIT_SECS).await {
                    Ok(PollOutcome::Requests(asks)) => {
                        backoff = Duration::from_secs(1);
                        let empty = asks.is_empty();
                        for ask in asks {
                            let (accounts, source) = (Arc::clone(&accounts), Arc::clone(&source));
                            tokio::spawn(async move {
                                // A switch past its deadline is not performed:
                                // the hub already told its caller.
                                if now_ms() > ask.deadline_ms {
                                    return;
                                }
                                let answer = perform(&accounts, &ask).await;
                                match source.answer(&ask.id, &answer).await {
                                    Ok(status) if (200..300).contains(&status) => {
                                        tracing::info!(
                                            target: "ah::account_switch",
                                            outcome = answer
                                                .error
                                                .as_ref()
                                                .map_or("switched", |error| error.code.as_str()),
                                            "answered an operator account switch"
                                        )
                                    }
                                    Ok(status) => tracing::warn!(
                                        status,
                                        "the hub did not take an account switch answer"
                                    ),
                                    Err(error) => {
                                        tracing::warn!(%error, "posting an account switch answer failed")
                                    }
                                }
                            });
                        }
                        // A hub that returned an empty poll at once (it ignored
                        // the wait) must not be polled in a hot loop.
                        if empty && started.elapsed() < Duration::from_millis(500) {
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    }
                    Ok(PollOutcome::Refused(status)) => {
                        if !refusal_logged.swap(true, Ordering::Relaxed) {
                            tracing::warn!(
                                status,
                                "the Agent Harbor server refuses this proxy's account switch polls; \
                                 mint its service token with --scope llm-usage:write so operators \
                                 can switch their sessions' accounts"
                            );
                        }
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                    Ok(PollOutcome::Unsupported(status)) => {
                        if !unsupported_logged.swap(true, Ordering::Relaxed) {
                            tracing::info!(
                                status,
                                "the Agent Harbor server has no account switch route (an older \
                                 server); not polling"
                            );
                        }
                        tokio::time::sleep(Duration::from_secs(300)).await;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "polling the Agent Harbor server for account switches failed");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
            }
        })
    }
}

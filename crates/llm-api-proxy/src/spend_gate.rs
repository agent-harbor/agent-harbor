// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend circuit-breaker at the proxy's request boundary
//! (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"; milestone M3).
//!
//! A session with an installed [`ah_spend_gate::SpendGate`] is gated on both
//! proxy paths: the explicit base-URL route ([`crate::proxy`]) and the TLS
//! MITM route ([`crate::mitm`]).
//!
//! * [`admit`] runs before a request is sent upstream. A refused turn is
//!   answered with a structured error (`429` for a tripped budget, `403` for a
//!   model the policy will not admit unpriced), and no upstream request is
//!   made.
//! * [`settle`] runs when an admitted turn's response has completed. It records
//!   the provider-reported usage in the ledger and returns the
//!   [`SpendSignal`]s the turn raised: a warning the first time a window
//!   reaches `soft_warn_percent`, and a breaker trip when it reaches
//!   `hard_limit_percent`. The transport forwards each signal to the session's
//!   recorder and supervisor over the notification socket.
//!
//! An admitted stream is never cut. Admission happens before the upstream
//! request, and settlement reads the response after the upstream stream has
//! ended.

use std::collections::HashMap;

use ah_llm_cost::{SpendRefusal, TurnRequest, UsageDialect};
use ah_spend_gate::{
    BudgetEvent, SettledTurn, Settlement, SpendGate, refusal_body, usage_of_response,
};
use serde_json::Value;

use crate::converters::ApiFormat;
use crate::notification_socket::{ExpectedEventRequest, SpendSignalData, send_spend_signal_event};
use crate::proxy::ProxyResponse;
use ah_spend_gate::scope_name;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::broadcast;

/// The upstream provider a client wire format names, for the ledger's
/// `provider` column.
pub fn provider_of(format: ApiFormat) -> &'static str {
    match format {
        ApiFormat::Anthropic => "anthropic",
        ApiFormat::OpenAI | ApiFormat::OpenAIResponses => "openai",
    }
}

/// The usage dialect of a client wire format.
pub fn dialect_of(format: ApiFormat) -> UsageDialect {
    match format {
        ApiFormat::Anthropic => UsageDialect::AnthropicMessages,
        ApiFormat::OpenAI => UsageDialect::OpenAiChatCompletions,
        ApiFormat::OpenAIResponses => UsageDialect::OpenAiResponses,
    }
}

/// A spend signal of one settled or refused turn, for the session's recorder
/// and supervisor (`SessionEvent::SpendWarning` for a soft threshold,
/// `SessionEvent::BudgetCircuitBreakerTripped` for a tripped breaker).
#[derive(Debug, Clone, PartialEq)]
pub enum SpendSignal {
    /// A limit reached its soft threshold for the first time in its window.
    Warning {
        /// The session whose turn crossed it.
        session_id: String,
        /// The limit and the thresholds it was checked against.
        event: BudgetEvent,
    },
    /// A limit reached its hard threshold: the breaker is armed.
    BreakerTripped {
        /// The session whose turn armed it.
        session_id: String,
        /// The limit and the thresholds it was checked against.
        event: BudgetEvent,
    },
}

/// A turn the gate did not admit: the status and JSON body the client gets in
/// place of the upstream answer.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRefusal {
    /// `429` for a tripped budget, `403` for an unpriced model.
    pub status: u16,
    /// The structured error (`specs/Spend-Circuit-Breakers.md` §"Boundary 1").
    pub body: Value,
    /// The signals the refusal raises: the tripped breaker of a refused
    /// budget, so that the session's recorder parks it in `PausedByBudget`
    /// (§"Boundary 1", item 1). Empty for an unpriced-model or
    /// subscription-window refusal. Forward them with [`send_signals`].
    pub signals: Vec<SpendSignal>,
}

/// One completed turn as the wire delivered it, for [`settle`].
#[derive(Debug)]
pub struct WireTurn<'a> {
    /// The request's id within its session.
    pub request_id: &'a str,
    /// The usage dialect of the response body.
    pub dialect: UsageDialect,
    /// The provider the ledger names for the turn.
    pub provider: &'a str,
    /// The model the request named.
    pub model: &'a str,
    /// The account that served the turn, when known.
    pub credential_account: Option<&'a str>,
    /// The provider's response body: a JSON document or an SSE stream.
    pub body: &'a [u8],
}

/// Before the upstream call: the refusal of a turn the gate does not admit,
/// `None` to admit it.
///
/// Fails closed. When the ledger cannot be read, the error propagates and the
/// turn is not sent.
pub async fn admit(gate: &SpendGate, model: &str) -> crate::Result<Option<TurnRefusal>> {
    // A request's prompt size is known only once the provider counts it, so
    // admission prices by model alone (`prompt_tokens` 0).
    let turn = TurnRequest {
        model,
        prompt_tokens: 0,
        on: None,
        subscription: None,
    };
    let now_ms = crate::rate_limit_wait::unix_now_ms() as i64;
    let admission = gate.admit(&turn, now_ms).await.map_err(|error| crate::Error::SpendLedger {
        message: format!("the ledger cannot be read, so the turn is not sent: {error}"),
    })?;
    Ok(admission.refusal().map(|refusal| refusal_of(refusal, gate)))
}

/// The refusal of `refusal`, its status and body.
fn refusal_of(refusal: &SpendRefusal, gate: &SpendGate) -> TurnRefusal {
    let status = match refusal {
        SpendRefusal::UnpricedModelUnderUsdBudget { .. } => 403,
        SpendRefusal::BudgetExhausted(_) | SpendRefusal::SubscriptionWindowExhausted { .. } => 429,
    };
    let scopes = gate.scopes();
    let signals = gate
        .refused_breaker(refusal)
        .map(|event| SpendSignal::BreakerTripped {
            session_id: scopes.session_id.clone(),
            event,
        })
        .into_iter()
        .collect();
    TurnRefusal {
        status,
        body: refusal_body(refusal, &scopes.session_id, scopes.campaign_id.as_deref()),
        signals,
    }
}

/// The base-URL proxy's answer to a refused turn. The refusal's signals ride
/// on the response (`ProxyResponse::spend_signals`), which the transport
/// forwards to the recorder as it does a settled turn's.
pub fn refusal_response(refusal: TurnRefusal) -> ProxyResponse {
    let headers = HashMap::from([("content-type".to_string(), "application/json".to_string())]);
    let mut response = ProxyResponse::with_defaults(refusal.status, refusal.body, headers, None);
    response.spend_signals = refusal.signals;
    response
}

/// After the upstream response has completed: record the turn's provider
/// usage and return the signals it raised.
///
/// An error response (status 400 and above) carries no settled usage. A
/// response that reports no usage is not recorded either: nothing was
/// measured. A ledger failure is logged, not returned. The turn has been
/// served and cannot be refused now.
pub async fn settle(gate: &SpendGate, turn: &WireTurn<'_>, status: u16) -> Vec<SpendSignal> {
    if status >= 400 {
        return Vec::new();
    }
    let Some(usage) = usage_of_response(turn.dialect, turn.body) else {
        return Vec::new();
    };
    let request = TurnRequest {
        model: turn.model,
        prompt_tokens: usage.prompt(),
        on: None,
        subscription: None,
    };
    let settled = SettledTurn {
        request_id: turn.request_id,
        provider: turn.provider,
        credential_account: turn.credential_account,
        usage,
        recorded_at_ms: crate::rate_limit_wait::unix_now_ms() as i64,
    };
    match gate.settle(&request, &settled).await {
        Ok(settlement) => signals_of(&settlement, &gate.scopes().session_id),
        Err(error) => {
            tracing::error!(
                request_id = turn.request_id,
                "spend settlement failed; the turn was served but not recorded: {error}"
            );
            Vec::new()
        }
    }
}

/// The signals of a settlement: warnings first, then breaker trips.
fn signals_of(settlement: &Settlement, session_id: &str) -> Vec<SpendSignal> {
    settlement
        .warnings
        .iter()
        .cloned()
        .map(|event| SpendSignal::Warning {
            session_id: session_id.to_string(),
            event,
        })
        .chain(
            settlement.breakers.iter().cloned().map(|event| SpendSignal::BreakerTripped {
                session_id: session_id.to_string(),
                event,
            }),
        )
        .collect()
}

/// Write a refusal to the client of an HTTP/1.1 connection: the status line,
/// the JSON error, and `connection: close`, since the turn ends here.
pub async fn write_http11_refusal<W>(writer: &mut W, refusal: &TurnRefusal) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let body = serde_json::to_vec(&refusal.body).unwrap_or_default();
    let reason = if refusal.status == 429 {
        "Too Many Requests"
    } else {
        "Forbidden"
    };
    writer
        .write_all(
            format!(
                "HTTP/1.1 {} {reason}\r\ncontent-type: application/json\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n",
                refusal.status,
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    writer.write_all(&body).await?;
    writer.shutdown().await
}

/// Forward the signals of one settled or refused turn to the session's recorder over the
/// notification socket, immediately, so the agent harness is told at once that
/// its budget tripped (and does not retry blindly into a 429).
pub fn send_signals(tx: &broadcast::Sender<ExpectedEventRequest>, signals: &[SpendSignal]) {
    let recorded_at_ms = crate::rate_limit_wait::unix_now_ms();
    for signal in signals {
        let (kind, session_id, event) = match signal {
            SpendSignal::Warning { session_id, event } => (0, session_id, event),
            SpendSignal::BreakerTripped { session_id, event } => (1, session_id, event),
        };
        let utilization = &event.utilization;
        let unit = match utilization.unit {
            ah_domain_types::spend::SpendUnit::Usd => "usd",
            ah_domain_types::spend::SpendUnit::Tokens => "tokens",
            ah_domain_types::spend::SpendUnit::SubscriptionWindowPercent => {
                "subscription_window_percent"
            }
        };
        let data = SpendSignalData {
            session_id: session_id.clone().into_bytes(),
            kind,
            scope: scope_name(utilization.scope_kind, &utilization.scope_id).into_bytes(),
            window: utilization.window.as_str().as_bytes().to_vec(),
            unit: unit.as_bytes().to_vec(),
            limit: utilization.limit,
            spent: utilization.spent,
            soft_warn_percent: event.soft_warn_percent,
            hard_limit_percent: event.hard_limit_percent,
            recorded_at_ms,
        };
        if let Err(error) = send_spend_signal_event(tx, data) {
            tracing::warn!("spend signal not delivered to the recorder: {error}");
        }
    }
}

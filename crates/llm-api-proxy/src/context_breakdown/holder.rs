// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The holder of a proxy's request bodies and the computation of the context
//! breakdown on demand (`specs/LLM-Request-Capture.md` LRC-AREQ4).
//!
//! [`ContextHolder`] is what the component that serves requests owns: the
//! [`BodyStore`] of the latest bodies per capture session, the
//! [`Tokenizers`], and the bookkeeping of answers. The serving paths call
//! [`ContextHolder::hold_in_flight`] when a request arrives and
//! [`ContextHolder::hold_completed`] when a `main` request's usage completes;
//! an ask ([`ContextAsk`], from the hub's poll or the recorder's channel) is
//! answered by [`ContextHolder::answer`].
//!
//! - **Which request.** The last `main` request that completed with
//!   provider-reported usage. An ask naming another `requestId` is answered
//!   with the one held ([`ContextFailure::Superseded`]), so the viewer asks
//!   again without it.
//! - **Cache.** The computed (time-independent) breakdown is kept with the
//!   body, per `(session, requestId)`, and dropped with it. The cache state and
//!   the cost if cold are recomputed at each answer.
//! - **Refresh.** `refresh` recomputes instead, at most once a minute per
//!   session ([`REFRESH_MIN_INTERVAL`]); a `refresh` inside that minute is
//!   answered from the cache (the hub and the local daemon answer `429` to it
//!   before it gets here, so a viewer is told; the holder's own limit is the
//!   backstop that keeps a flood of refreshes from recomputing).
//! - **One computation per session.** A second ask for a session waits for the
//!   first and is then answered from its result.
//! - **Budget.** Counting stops after 30 seconds
//!   (`ah_llm_cost::context_breakdown::COMPUTATION_BUDGET`).
//!
//! Nothing body-derived is written to the file system, a log or a metric:
//! failures are logged by kind, never with text from a body.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_llm_cost::PriceTable;
use ah_llm_cost::context_breakdown::{
    BreakdownError, BreakdownInput, Budget, ContextBreakdown, Counting, compute,
};
use ah_llm_cost::context_files::Agent;
use ah_llm_cost::occupancy::{ContextWindow, WindowBasis};
use ah_llm_cost::usage::UsageDialect;

use super::store::{BodyStore, CompletedRequest, HeldRequest, StoreLimits, Unavailable};
use super::tokenizers::Tokenizers;

/// `refresh` recomputes at most once per this long per session.
pub const REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(60);

/// What the serving path gives the holder when a `main` request's usage
/// completes.
pub struct HoldCompleted<'a> {
    /// The capture session (the store's key).
    pub session: &'a str,
    /// The request's usage record (the proxy's own, as it emitted it).
    pub record: &'a ah_rest_api_contract::SessionLlmUsageEvent,
    /// The request body, decoded.
    pub body: &'a [u8],
    /// The request path.
    pub path: &'a str,
    /// The agent's `User-Agent`.
    pub user_agent: &'a str,
}

/// An ask for a breakdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextAsk {
    /// The capture session whose bodies the holder keeps.
    pub session: String,
    /// The Agent Harbor session named in the answer.
    pub ah_session_id: String,
    /// The request the caller wants; `None`: the held one.
    pub request_id: Option<String>,
    /// Recompute instead of answering from the cache.
    pub refresh: bool,
}

/// Why the holder cannot answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextFailure {
    /// `requestId` is not the request the holder keeps.
    Superseded {
        /// The one it keeps.
        latest_request_id: String,
    },
    /// The holder has no body.
    BodyUnavailable(Unavailable),
    /// The held body is not a JSON request of a known dialect.
    Unparseable,
    /// The holder failed.
    HolderError(String),
}

#[derive(Default)]
struct SessionGate {
    /// Serialises the computations of one session.
    compute: tokio::sync::Mutex<()>,
    last_refresh: Mutex<Option<Instant>>,
}

/// The holder. See the module documentation.
pub struct ContextHolder {
    store: BodyStore,
    tokenizers: Tokenizers,
    gates: Mutex<HashMap<String, Arc<SessionGate>>>,
    table: Option<&'static PriceTable>,
    /// A second source of the budget for tests; production uses the spec's 30 s.
    budget: Duration,
}

impl std::fmt::Debug for ContextHolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextHolder")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl Default for ContextHolder {
    fn default() -> Self {
        Self::new()
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl ContextHolder {
    /// A holder with the production bounds and the built-in price table.
    pub fn new() -> Self {
        Self::with_limits(StoreLimits::default())
    }

    /// A holder whose store has `limits`.
    pub fn with_limits(limits: StoreLimits) -> Self {
        Self {
            store: BodyStore::with_limits(limits),
            tokenizers: Tokenizers::new(),
            gates: Mutex::default(),
            table: PriceTable::builtin_shared(),
            budget: ah_llm_cost::context_breakdown::COMPUTATION_BUDGET,
        }
    }

    /// The store (for the serving paths' bookkeeping and for tests).
    pub fn store(&self) -> &BodyStore {
        &self.store
    }

    /// Replace the computation budget (tests).
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// A request just arrived in `session`: keep its body aside until its usage
    /// completes (the one in flight). Anything that is not a JSON object is
    /// ignored, and so is a body the store would not hold.
    pub fn hold_in_flight(&self, session: &str, body: &[u8]) {
        if body.first() == Some(&b'{') {
            self.store.begin(session, body);
        }
    }

    /// A `main` request of `session` completed with usage: it is now the one a
    /// breakdown describes. Returns whether its body is held. Other roles, and
    /// records with no usage or no prompt tokens, are not held.
    pub fn hold_completed(&self, held: &HoldCompleted<'_>) -> bool {
        let record = held.record;
        if record.role != ah_rest_api_contract::LLM_USAGE_ROLE_MAIN.as_bytes()
            || record.request_id.is_empty()
        {
            return false;
        }
        let usage = ah_llm_usage::usage_record(record).breakdown();
        if record.usage.is_none() || usage.prompt() == 0 {
            return false;
        }
        self.store.complete(
            held.session,
            CompletedRequest {
                request_id: &record.request_id_str(),
                body: held.body,
                path: held.path,
                user_agent: held.user_agent,
                model: &String::from_utf8_lossy(&record.model),
                usage,
                completed_at_ms: record.completed_at_ms,
                context_window_tokens: record.context_window_tokens,
            },
        )
    }

    /// The capture session ended: drop its bodies.
    pub fn end_session(&self, session: &str) {
        self.store.end_session(session);
        self.gates.lock().unwrap_or_else(|p| p.into_inner()).remove(session);
    }

    fn gate(&self, session: &str) -> Arc<SessionGate> {
        Arc::clone(
            self.gates
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entry(session.to_string())
                .or_default(),
        )
    }

    /// Answer `ask`.
    pub async fn answer(&self, ask: &ContextAsk) -> Result<ContextBreakdown, ContextFailure> {
        let held = self.store.latest(&ask.session).map_err(ContextFailure::BodyUnavailable)?;
        if let Some(wanted) = &ask.request_id {
            if wanted != &held.request_id {
                return Err(ContextFailure::Superseded {
                    latest_request_id: held.request_id.clone(),
                });
            }
        }
        // One computation per session at a time: a second ask waits and is then
        // answered from the first's result.
        let gate = self.gate(&ask.session);
        let _computing = gate.compute.lock().await;
        // The request may have been replaced while this ask waited.
        let held = match self.store.latest(&ask.session) {
            Ok(latest) => latest,
            Err(reason) => return Err(ContextFailure::BodyUnavailable(reason)),
        };
        if ask.request_id.as_ref().is_some_and(|wanted| wanted != &held.request_id) {
            return Err(ContextFailure::Superseded {
                latest_request_id: held.request_id.clone(),
            });
        }
        // A refresh recomputes at most once a minute per session; one inside
        // the minute is answered from the cache.
        let refresh = ask.refresh && {
            let mut last = gate.last_refresh.lock().unwrap_or_else(|p| p.into_inner());
            let allowed = last.is_none_or(|at| at.elapsed() >= REFRESH_MIN_INTERVAL);
            if allowed {
                *last = Some(Instant::now());
            }
            allowed
        };
        let cached = if refresh {
            None
        } else {
            held.counted.lock().unwrap_or_else(|p| p.into_inner()).clone()
        };
        let counted = match cached {
            Some(counted) => counted,
            None => {
                let counted = Arc::new(self.compute(ask, &held).await?);
                *held.counted.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(Arc::clone(&counted));
                counted
            }
        };
        // Time-dependent fields at the moment of this answer.
        Ok(counted.answer(now_ms(), self.table))
    }

    async fn compute(
        &self,
        ask: &ContextAsk,
        held: &Arc<HeldRequest>,
    ) -> Result<ah_llm_cost::context_breakdown::CountedBreakdown, ContextFailure> {
        let chosen = self.tokenizers.choose(&held.model);
        let (window, basis) = match held.context_window_tokens.filter(|tokens| *tokens > 0) {
            Some(tokens) => (tokens, WindowBasis::Record),
            None => match self.table {
                Some(table) => {
                    let ContextWindow { tokens, basis } = table.context_window(&held.model);
                    (tokens, basis)
                }
                None => (
                    ah_llm_cost::occupancy::DEFAULT_CONTEXT_WINDOW_TOKENS,
                    WindowBasis::Default,
                ),
            },
        };
        let held = Arc::clone(held);
        let ah_session_id = ask.ah_session_id.clone();
        let budget = Budget::new(self.budget);
        let joined = tokio::task::spawn_blocking(move || {
            let input = BreakdownInput {
                session_id: &ah_session_id,
                request_id: &held.request_id,
                model: &held.model,
                body: &held.body,
                dialect: UsageDialect::from_path(&held.path),
                agent: Agent::from_user_agent(&held.user_agent),
                usage: held.usage,
                window_tokens: window,
                window_basis: basis,
                completed_at_ms: held.completed_at_ms,
                now_ms: now_ms(),
            };
            compute(
                &input,
                Counting {
                    counter: chosen.counter.as_ref(),
                    method: chosen.method,
                    reason: chosen.reason,
                },
                &budget,
            )
        })
        .await;
        match joined {
            Ok(Ok(counted)) => Ok(counted),
            Ok(Err(BreakdownError::Unparseable(_))) => Err(ContextFailure::Unparseable),
            Ok(Err(BreakdownError::NoPromptTokens)) => Err(ContextFailure::HolderError(
                "the request reported no prompt tokens".into(),
            )),
            Err(error) => {
                // The computation panicked or was cancelled: a holder failure,
                // with no text of the body in it.
                tracing::warn!(%error, "the context breakdown computation failed");
                Err(ContextFailure::HolderError("the computation failed".into()))
            }
        }
    }
}

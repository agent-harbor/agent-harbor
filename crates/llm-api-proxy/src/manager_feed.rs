// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager proxy-fed baseline's **feed stage**: the session's capture
//! proxy answers a Manager baseline's journal-feed turns itself, and keeps
//! the baseline's forks within Anthropic's cache lookback
//! (`specs/Active-Proxy.md` § "Journal-feed turns (Manager proxy-fed
//! baseline)", `specs/Manager-Agent.md` `FM-AREQ36`).
//!
//! The stage is off unless the launcher handed the proxy a
//! [`ManagerFeedSpec`]. Then:
//!
//! - **role `baseline`**: an Anthropic Messages inference request of the
//!   baseline's own conversation (its `X-Claude-Code-Session-Id` names the
//!   spec's conversation, and it carries no `X-Claude-Code-Agent-Id`) is
//!   answered with [`FEED_REPLY_TEXT`] and never reaches the provider, except
//!   as a warm call (below). Every other request is forwarded. Nothing in the
//!   request's content takes part in that decision
//!   ([`FeedStage::is_feed_turn`]).
//! - **role `fork`**: every request is forwarded. The fork's first turn of
//!   its own conversation tells the stage how much of the baseline's history
//!   the provider has now cached ([`FeedStage::observe_forwarded`]).
//! - **role `host`** (a long-lived host running several sessions in one
//!   agent process): each session is a baseline or a fork as the host
//!   registered it ([`ah_domain_types::manager_feed::register_host_session`]),
//!   read per request; a session it has not registered is forwarded and
//!   observed by nothing.
//!
//! **Warm calls.** Feed turns write no cache entry, and Anthropic looks only
//! about [`ANTHROPIC_CACHE_LOOKBACK_BLOCKS`](ah_domain_types::manager_feed::ANTHROPIC_CACHE_LOOKBACK_BLOCKS) blocks back from a breakpoint for
//! an earlier one. The baseline's and its forks' proxies share one small
//! record per baseline ([`CacheRecord`], in the spec's `state_dir`) holding
//! the block count of the baseline's history the provider last cached. When
//! a feed turn would leave more than
//! [`ManagerFeedSpec::uncached_budget_blocks`] blocks uncached, the caller
//! sends it upstream with `max_tokens: 1` first ([`warm_body`]), through the
//! session's own forwarding path, and reports the outcome with
//! [`FeedStage::record_answer`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_domain_types::manager_feed::{
    FEED_MESSAGE_ID_PREFIX, FEED_REPLY_TEXT, HostSession, ManagerFeedRole, ManagerFeedSpec,
    SYNTHESIZED_MANAGER_FEED, canonical_conversation, read_host_session,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::monitor_bootstrap::{SynthesizedTurnLedger, SyntheticResponse};

/// Claude Code's conversation header: the session the request belongs to.
const SESSION_HEADER: &str = "x-claude-code-session-id";
/// Claude Code's sub-agent header: present on a sub-agent's requests.
const AGENT_HEADER: &str = "x-claude-code-agent-id";

/// A feed turn the stage answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedTurn {
    /// The baseline conversation the turn belongs to: the spec's for role
    /// `baseline`, the registered session's for role `host`.
    pub conversation: String,
    /// The blocks of the conversation the request carries (its messages,
    /// without trailing `system` messages).
    pub blocks: u32,
    /// The blocks the provider had cached when it arrived.
    pub cached_blocks: u32,
    /// Whether to send it upstream with `max_tokens: 1` before answering.
    pub warm: bool,
    /// Why a turn over the budget is not warmed, when it is not
    /// ([`WARM_SKIPPED_THINKING_BUDGET`]).
    pub warm_skipped: Option<&'static str>,
}

/// [`FeedTurn::warm_skipped`] for a request with a thinking budget
/// (`thinking: {type: "enabled", budget_tokens: N}`): Anthropic requires
/// `budget_tokens` below `max_tokens`, so a `max_tokens: 1` warm call would
/// be refused with `400`, and changing `thinking` would change the cache key
/// (<https://platform.claude.com/docs/en/build-with-claude/extended-thinking>).
pub const WARM_SKIPPED_THINKING_BUDGET: &str = "thinking budget";

/// The fewest blocks a fork's first turn inherits from the baseline before
/// its question for it to count as the fork's first turn: a side request
/// (a quota probe, a title request) carries one message or none.
pub const MIN_INHERITED_BLOCKS: u32 = 2;

/// The name of a fork's own state file ([`FeedStage::with_fork_state_file`]).
pub const FORK_STATE_FILE: &str = "manager-feed-fork.json";

/// The most forks a host stage tracks at once. Past it the stage forgets the
/// forks whose first turn it already read (a forgotten fork that sends again
/// is taken as new, and its request, capped at its baseline's fed blocks
/// then, may over-claim what the provider cached: a warm call comes later
/// than needed, which costs tokens, not correctness); when every tracked fork
/// is still unobserved, a new fork is not tracked, and forwarded.
pub const MAX_HOST_FORKS: usize = 4096;

/// What a host stage knows of one registered fork, from the first request it
/// saw of it.
#[derive(Debug, Clone)]
struct HostFork {
    /// The baseline the host registered it as forking.
    baseline: String,
    /// The baseline's fed blocks when the stage first saw the fork: what the
    /// fork's history can hold of the baseline (the host serializes feeds and
    /// forks, which makes this exact).
    launch_fed_blocks: u32,
    /// Whether its first turn was read.
    observed: bool,
}

/// The outcome of a warm call, as the caller observed it.
#[derive(Debug, Clone)]
pub enum WarmOutcome {
    /// No warm call was made.
    NotWarmed,
    /// The provider answered with `status` (and, for a JSON answer, `usage`).
    Answered {
        /// The HTTP status.
        status: u16,
        /// The answer's `usage`, `Null` when it had none.
        usage: Value,
        /// The answer's `error.type`, `Null` when it had none.
        error_type: Value,
        /// How long the call took.
        latency_ms: u64,
        /// Whether the answer came from another account than the session's
        /// own (a fleet proxy's detour): that account's cache is not the
        /// one the next fork reads, so nothing is recorded as cached.
        detoured: bool,
        /// The provider's id of the warm call's request
        /// (`ah_llm_cost::live_usage::provider_request_id`), as the published
        /// LLM API call event and usage record carry it; empty when unknown.
        request_id: String,
        /// The AHR traffic capture's id of the warm exchange, when the
        /// session captures its traffic.
        exchange_id: Option<String>,
    },
    /// The call failed before an answer (transport, refusal).
    Failed(String),
}

/// One session's feed stage.
#[derive(Debug)]
pub struct FeedStage {
    spec: ManagerFeedSpec,
    ledger: Option<Arc<SynthesizedTurnLedger>>,
    /// Whether this fork's first turn was already observed.
    fork_observed: std::sync::atomic::AtomicBool,
    /// For a fork, the baseline's fed blocks when the fork was launched (the
    /// stage was built): what the fork's history can hold of the baseline.
    /// A later feed of the baseline is not in the fork.
    launch_fed_blocks: u32,
    /// Where a fork keeps [`Self::launch_fed_blocks`] and whether its first
    /// turn was observed, so a stage rebuilt for the same launch (a fleet
    /// proxy reloading its capture session) keeps both.
    fork_state_path: Option<PathBuf>,
    /// Whether the thinking-budget warm skip was already recorded (once per
    /// stage: for a host, once for all its baselines).
    warm_skip_noted: std::sync::atomic::AtomicBool,
    /// For a host, the registered forks seen so far, by conversation id.
    host_forks: Mutex<HashMap<String, HostFork>>,
    /// A seeded baseline's state as this stage last set it, kept beside its
    /// state file ([`crate::manager_seed::read_state`]) so a file that
    /// cannot be written still holds for this process.
    seed_state: Mutex<crate::manager_seed::SeedState>,
}

/// What a seeded baseline's feed turn gets ([`FeedStage::seed_answer`]).
#[derive(Debug)]
pub enum SeedAnswer {
    /// A scripted turn: a step, the hand-off or the failure turn.
    Respond(SyntheticResponse),
    /// The fixed feed reply, as for an unseeded baseline: a side request
    /// while seeding, or any turn after the hand-off.
    FixedReply,
    /// Refuse the request with this status and reason.
    Refuse(u16, &'static str),
}

/// A fork's own state ([`FeedStage::with_fork_state_file`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ForkState {
    launch_fed_blocks: u32,
    observed: bool,
}

/// The per-baseline record shared by the proxies of one baseline and its
/// forks: what the provider has cached of the baseline's history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheRecord {
    /// The baseline conversation this record belongs to.
    pub conversation: String,
    /// Blocks of the baseline's history the provider last cached, by a fork's
    /// first request or a warm call.
    pub cached_blocks: u32,
    /// Blocks of the baseline's history after its latest answered feed turn
    /// (the turn and the fixed reply).
    pub fed_blocks: u32,
}

impl FeedStage {
    /// The stage for `spec` (validated here), recording answered turns in
    /// `ledger`. A baseline without a ledger is refused: a feed turn that
    /// cannot be audited is not answered.
    pub fn new(spec: ManagerFeedSpec, ledger: Option<Arc<SynthesizedTurnLedger>>) -> Result<Self> {
        let spec = spec.validated()?;
        if spec.role != ManagerFeedRole::Fork && ledger.is_none() {
            anyhow::bail!("a baseline or host feed stage needs a synthesized-turn ledger");
        }
        let mut stage = Self {
            spec,
            ledger,
            fork_observed: std::sync::atomic::AtomicBool::new(false),
            launch_fed_blocks: 0,
            fork_state_path: None,
            warm_skip_noted: std::sync::atomic::AtomicBool::new(false),
            host_forks: Mutex::new(HashMap::new()),
            seed_state: Mutex::new(crate::manager_seed::SeedState::default()),
        };
        if stage.spec.role == ManagerFeedRole::Fork {
            stage.launch_fed_blocks = stage.read_record().fed_blocks;
        }
        Ok(stage)
    }

    /// Keep a fork's launch snapshot and its "first turn observed" flag in
    /// `path`: a stage built again with the same file (the fleet proxy
    /// reloading the fork's capture session after a restart) takes both from
    /// it instead of snapshotting the baseline anew. Without it a reloaded
    /// fork would read a later request, which carries the fork's own work,
    /// as its first turn, capped at the baseline's later fed count. A
    /// baseline keeps no fork state; the call is then a no-op.
    pub fn with_fork_state_file(mut self, path: PathBuf) -> Result<Self> {
        if self.spec.role != ManagerFeedRole::Fork {
            return Ok(self);
        }
        // Only a missing file starts the fork afresh. A file that exists but
        // cannot be read or parsed belonged to this launch, and its first
        // turn may already have been read: taking a fresh snapshot then
        // could read a later request, which carries the fork's own work, as
        // the first turn and over-claim what the provider cached. It is
        // taken as observed and left as it is.
        let stored = match std::fs::read(&path) {
            Ok(bytes) => Some(
                serde_json::from_slice::<ForkState>(&bytes)
                    .map_err(|error| anyhow::anyhow!("the fork state does not parse: {error}")),
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some(Err(anyhow::anyhow!(
                "the fork state cannot be read: {error}"
            ))),
        };
        match stored {
            Some(Ok(state)) => {
                self.launch_fed_blocks = state.launch_fed_blocks;
                self.fork_observed.store(state.observed, std::sync::atomic::Ordering::SeqCst);
            }
            Some(Err(error)) => {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "manager_feed",
                    path = %path.display(),
                    "taking the fork's first turn as already seen: {error:#}"
                );
                self.fork_observed.store(true, std::sync::atomic::Ordering::SeqCst);
                // Never rewritten: the stage observes nothing from now on.
                return Ok(self);
            }
            None => write_json_atomically(
                &path,
                &ForkState {
                    launch_fed_blocks: self.launch_fed_blocks,
                    observed: false,
                },
            )
            .with_context(|| format!("write the fork state {}", path.display()))?,
        }
        self.fork_state_path = Some(path);
        Ok(self)
    }

    /// For a fork, the baseline's fed blocks when it was launched.
    pub fn launch_fed_blocks(&self) -> u32 {
        self.launch_fed_blocks
    }

    /// The spec in force.
    pub fn spec(&self) -> &ManagerFeedSpec {
        &self.spec
    }

    /// Whether a forwarded request's body is still of interest
    /// ([`Self::observe_forwarded`]): only a fork reads one, and only until
    /// it has seen its first turn. The caller skips parsing otherwise, so a
    /// baseline's forwarded requests (its sub-agents, other endpoints) cost
    /// nothing.
    pub fn reads_forwarded_bodies(&self) -> bool {
        self.spec.role == ManagerFeedRole::Fork
            && !self.fork_observed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether a forwarded request's body is of interest to
    /// [`Self::observe_forwarded`], given its headers: a fork's, until its
    /// first turn was read ([`Self::reads_forwarded_bodies`]); for a host, a
    /// top-level request of a registered fork whose first turn was not read
    /// yet. The first such request of a host's fork snapshots its baseline.
    pub fn reads_forwarded_body(&self, headers: &[(String, String)]) -> bool {
        match self.spec.role {
            ManagerFeedRole::Baseline => false,
            ManagerFeedRole::Fork => self.reads_forwarded_bodies(),
            ManagerFeedRole::Host => {
                self.host_fork(headers).is_some_and(|(_, fork)| !fork.observed)
            }
        }
    }

    /// Whether a request is a feed turn, to be answered
    /// ([`Self::feed_conversation`]); an unreadable registration counts as
    /// one, since such a request must not be forwarded.
    pub fn is_feed_turn(&self, method: &str, target: &str, headers: &[(String, String)]) -> bool {
        !matches!(self.feed_conversation(method, target, headers), Ok(None))
    }

    /// The baseline conversation a request is a feed turn of, to be
    /// answered, or `None` to forward it. Only a baseline's own top-level
    /// Messages turns are answered: for role `baseline` the spec's
    /// conversation, for role `host` a session the host registered as a
    /// baseline (read now, so a request sent before the registration is
    /// forwarded). The decision reads only the method, the endpoint, the
    /// conversation headers and the registration: never the request's
    /// content.
    ///
    /// An error when the session's registration exists but cannot be read
    /// or parsed: the caller refuses the request, because the session may be
    /// a baseline whose feed turn must never reach the model.
    pub fn feed_conversation(
        &self,
        method: &str,
        target: &str,
        headers: &[(String, String)],
    ) -> std::io::Result<Option<String>> {
        if !is_messages_inference(method, target) {
            return Ok(None);
        }
        Ok(match self.spec.role {
            ManagerFeedRole::Fork => None,
            ManagerFeedRole::Baseline => top_level_session(headers)
                .filter(|session| *session == self.spec.baseline_conversation),
            ManagerFeedRole::Host => {
                let Some(session) = top_level_session(headers) else {
                    return Ok(None);
                };
                matches!(
                    read_host_session(&self.spec.state_dir, &session)?,
                    Some(HostSession::Baseline { .. })
                )
                .then_some(session)
            }
        })
    }

    /// The feed turn `payload` is of the spec's own baseline (role
    /// `baseline`): [`Self::turn_of`] its conversation.
    pub fn turn(&self, payload: &Value) -> FeedTurn {
        self.turn_of(&self.spec.baseline_conversation, payload)
    }

    /// The feed turn `payload` is of `conversation` (once
    /// [`Self::feed_conversation`] named it): its blocks, what the provider
    /// has cached of them, and whether to warm it first.
    pub fn turn_of(&self, conversation: &str, payload: &Value) -> FeedTurn {
        let blocks = conversation_blocks(payload);
        let cached_blocks = self.read_record_of(conversation).cached_blocks.min(blocks);
        let due =
            !self.spec.never_warm && blocks - cached_blocks > self.spec.uncached_budget_blocks();
        let warm_skipped =
            (due && has_thinking_budget(payload)).then_some(WARM_SKIPPED_THINKING_BUDGET);
        FeedTurn {
            conversation: conversation.to_string(),
            blocks,
            cached_blocks,
            warm: due && warm_skipped.is_none(),
            warm_skipped,
        }
    }

    /// For a host, the registered fork a top-level request belongs to, with
    /// what the stage knows of it: tracked from the first request seen of it
    /// (its baseline's fed blocks snapshotted then), or `None` for a request
    /// of no registered fork.
    fn host_fork(&self, headers: &[(String, String)]) -> Option<(String, HostFork)> {
        let session = top_level_session(headers)?;
        let lock = || self.host_forks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(fork) = lock().get(&session) {
            return Some((session, fork.clone()));
        }
        // The files are read without the lock, so one session's reads never
        // hold up another's requests. A registration that cannot be read is
        // not a fork's: the request was already refused as a possible feed
        // turn ([`Self::feed_conversation`]).
        let Ok(Some(HostSession::Fork { baseline, .. })) =
            read_host_session(&self.spec.state_dir, &session)
        else {
            return None;
        };
        let snapshot = HostFork {
            launch_fed_blocks: self.read_record_of(&baseline).fed_blocks,
            baseline,
            observed: false,
        };
        let mut forks = lock();
        // Another request of the fork may have been first meanwhile; its
        // snapshot stands.
        if let Some(fork) = forks.get(&session) {
            return Some((session, fork.clone()));
        }
        if forks.len() >= MAX_HOST_FORKS {
            forks.retain(|_, fork| !fork.observed);
            if forks.len() >= MAX_HOST_FORKS {
                return None;
            }
        }
        forks.insert(session.clone(), snapshot.clone());
        Some((session, snapshot))
    }

    /// Why a fork's Messages request is refused (`400`), or `None`: a fork
    /// of a baseline whose seed failed (its kept state says so) never reaches
    /// the model, so a session that believes something false is not forked
    /// (FM20 follow-up 3A, approved 2026-12-06).
    pub fn fork_refusal(&self) -> Option<&'static str> {
        (self.spec.role == ManagerFeedRole::Fork
            && crate::manager_seed::read_state(
                &self.spec.state_dir,
                &self.spec.baseline_conversation,
            )
            .failed)
            .then_some("the Manager seed failed; its baseline is never forked")
    }

    /// A seeded baseline's answer to its feed turn `payload` of
    /// `conversation` ([`crate::manager_seed`]), or `None` when the spec
    /// carries no seed script (the fixed reply, as before). A scripted turn
    /// is answered only once its ledger record is written; a failure is
    /// answered only once the failed state is kept, so that no later turn
    /// of the session can reach the model.
    pub fn seed_answer(&self, conversation: &str, payload: &Value) -> Option<SeedAnswer> {
        use crate::manager_seed::{SeedDecision, SeedState};
        let kept = crate::manager_seed::read_state(&self.spec.state_dir, conversation);
        let state = {
            let memory = self.seed_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            SeedState {
                handed_off: kept.handed_off || memory.handed_off,
                failed: kept.failed || memory.failed,
            }
        };
        let Some(script) = self.spec.seed.as_ref() else {
            // A launch of S whose spec carries no script (a feed turn or a
            // resume the launcher started without it) still never feeds a
            // baseline whose seed failed: the kept state says so.
            return state.failed.then_some(SeedAnswer::Refuse(
                400,
                "the Manager seed failed; this session was not handed off",
            ));
        };
        let decision = crate::manager_seed::decide(script, state, payload);
        let content_and_stop = match &decision {
            SeedDecision::FixedReply => return Some(SeedAnswer::FixedReply),
            SeedDecision::Refuse => {
                // `400`: Claude Code does not retry it (the Anthropic SDK
                // retries `409`, `429` and `5xx`), and the same turn would be
                // refused again.
                return Some(SeedAnswer::Refuse(
                    400,
                    "the Manager seed failed; this session was not handed off",
                ));
            }
            SeedDecision::Step(step) => {
                (crate::manager_seed::step_content(script, *step), "tool_use")
            }
            SeedDecision::Handoff => (
                vec![json!({"type": "text", "text": script.handoff.text})],
                "end_turn",
            ),
            SeedDecision::Fail(failure) => (
                vec![json!({"type": "text", "text": crate::manager_seed::failure_text(failure)})],
                "end_turn",
            ),
        };
        let record = crate::manager_seed::ledger_record(script, conversation, &decision);
        let Some(ledger) = self.ledger.as_ref() else {
            return Some(SeedAnswer::Refuse(
                500,
                "Manager seed turn cannot be recorded",
            ));
        };
        if let Err(error) = ledger.append(&record) {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "manager_seed",
                "refusing a seed turn the ledger cannot record: {error:#}"
            );
            return Some(SeedAnswer::Refuse(
                500,
                "Manager seed turn cannot be recorded",
            ));
        }
        let next = match &decision {
            SeedDecision::Handoff => Some(SeedState {
                handed_off: true,
                failed: false,
            }),
            SeedDecision::Fail(_) => Some(SeedState {
                handed_off: false,
                failed: true,
            }),
            _ => None,
        };
        if matches!(decision, SeedDecision::Handoff) {
            // The seeded baseline is what a fork launched now inherits: its
            // first turn may record that much as cached, and the next feed's
            // warm decision counts from it.
            let fed = conversation_blocks(payload).saturating_add(1);
            self.update_record_of(conversation, |current| {
                current.fed_blocks = current.fed_blocks.max(fed);
            });
        }
        if let Some(next) = next {
            *self.seed_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            if let Err(error) =
                crate::manager_seed::write_state(&self.spec.state_dir, conversation, next)
            {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "manager_seed",
                    "cannot keep the seed state: {error:#}"
                );
                if next.failed {
                    // A restarted proxy could not tell the failure; refuse
                    // rather than answer a turn that ends the tool loop.
                    return Some(SeedAnswer::Refuse(500, "Manager seed state cannot be kept"));
                }
            }
        }
        let (content, stop_reason) = content_and_stop;
        Some(SeedAnswer::Respond(crate::manager_seed::synthesize_turn(
            payload,
            content,
            stop_reason,
        )))
    }

    /// The fixed reply to `payload`, in its wire form (a stream when it
    /// streams).
    pub fn reply(&self, payload: &Value) -> SyntheticResponse {
        synthesize_feed_reply(payload)
    }

    /// Record an answered feed turn and what its warm call did, and advance
    /// the shared record: the fed blocks always, the cached blocks when the
    /// warm call succeeded. Fails only when the ledger cannot record the
    /// turn, in which case it must not be answered.
    pub fn record_answer(&self, turn: &FeedTurn, warm: &WarmOutcome) -> Result<()> {
        let warmed = matches!(
            warm,
            WarmOutcome::Answered { status, detoured: false, .. } if (200..300).contains(status)
        );
        let mut record = json!({
            "kind": "manager_feed_turn",
            "origin": "agent_harbor_synthesized",
            "reply": FEED_REPLY_TEXT,
            "conversation": turn.conversation,
            "blocks": turn.blocks,
            "cached_blocks": turn.cached_blocks,
            "warm": turn.warm,
            "at_ms": now_ms(),
        });
        match warm {
            WarmOutcome::NotWarmed => {}
            WarmOutcome::Answered {
                status,
                usage,
                error_type,
                latency_ms,
                detoured,
                request_id,
                exchange_id,
            } => {
                record["warm_call"] = json!({
                    "status": status, "usage": usage, "error_type": error_type,
                    "latency_ms": latency_ms, "detoured": detoured,
                    "request_id": request_id, "exchange_id": exchange_id,
                });
            }
            WarmOutcome::Failed(error) => {
                record["warm_call"] = json!({"error": error});
            }
        }
        // The skip is recorded once per stage, at the first turn it applies
        // to: every later turn of the session would repeat it.
        let note_skip = turn
            .warm_skipped
            .filter(|_| !self.warm_skip_noted.load(std::sync::atomic::Ordering::SeqCst));
        if let Some(reason) = note_skip {
            record["warm_skipped"] = json!(reason);
        }
        let ledger = self.ledger.as_ref().context("no synthesized-turn ledger")?;
        ledger.append(&record)?;
        if let Some(reason) = note_skip {
            if !self.warm_skip_noted.swap(true, std::sync::atomic::Ordering::SeqCst) {
                tracing::info!(
                    component = "llm-api-proxy",
                    operation = "manager_feed",
                    reason,
                    "not warming this baseline's feed turns: a max_tokens 1 call is refused with a thinking budget"
                );
            }
        }
        // The baseline after this turn holds the turn and the fixed reply.
        let fed = turn.blocks.saturating_add(1);
        self.update_record_of(&turn.conversation, |current| {
            current.fed_blocks = current.fed_blocks.max(fed);
            if warmed {
                current.cached_blocks = current.cached_blocks.max(turn.blocks);
            }
        });
        Ok(())
    }

    /// A fork's forwarded request: its first Messages turn of its own
    /// conversation carries the baseline's history up to the fork, then the
    /// fork's question, and the provider caches that history (§ Results
    /// (2026-11-14, part 4)). Record the blocks before the question, capped
    /// at what the baseline had been fed, as cached. Later turns of the fork
    /// carry the fork's own work, which the baseline does not hold, so only
    /// the first is read.
    ///
    /// For a host, the same for each fork the host registered, from its own
    /// requests (its `X-Claude-Code-Session-Id`), capped at its baseline's
    /// fed blocks when the stage first saw the fork; another session's
    /// requests are not read.
    pub fn observe_forwarded(
        &self,
        method: &str,
        target: &str,
        headers: &[(String, String)],
        payload: &Value,
    ) {
        if self.spec.role == ManagerFeedRole::Baseline
            || !is_messages_inference(method, target)
            || !top_level_conversation(headers)
        {
            return;
        }
        let Some(inherited) = blocks_before_last_user_message(payload) else {
            return;
        };
        // A side request (a quota probe, a title request) is not the fork's
        // first turn, and leaves the fork waiting for it.
        if inherited < MIN_INHERITED_BLOCKS {
            return;
        }
        if self.spec.role == ManagerFeedRole::Host {
            self.observe_host_fork(headers, inherited);
            return;
        }
        if self.fork_observed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Some(path) = &self.fork_state_path {
            let state = ForkState {
                launch_fed_blocks: self.launch_fed_blocks,
                observed: true,
            };
            if let Err(error) = write_json_atomically(path, &state) {
                tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "manager_feed",
                    path = %path.display(),
                    "cannot write the fork state: {error:#}"
                );
            }
        }
        // Capped at what the baseline held when the fork was launched: the
        // fork's history holds no later feed, and its blocks past that are
        // the fork's own.
        let candidate = inherited.min(self.launch_fed_blocks);
        self.update_record_of(&self.spec.baseline_conversation, |current| {
            current.cached_blocks = current.cached_blocks.max(candidate);
        });
    }

    /// A host's registered fork's first turn, which inherits `inherited`
    /// blocks ([`Self::observe_forwarded`]).
    fn observe_host_fork(&self, headers: &[(String, String)], inherited: u32) {
        let Some((session, _)) = self.host_fork(headers) else {
            return;
        };
        let first = {
            let mut forks =
                self.host_forks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match forks.get_mut(&session) {
                Some(fork) if !fork.observed => {
                    fork.observed = true;
                    Some((fork.baseline.clone(), fork.launch_fed_blocks))
                }
                _ => None,
            }
        };
        let Some((baseline, launch_fed_blocks)) = first else {
            return;
        };
        let candidate = inherited.min(launch_fed_blocks);
        self.update_record_of(&baseline, |current| {
            current.cached_blocks = current.cached_blocks.max(candidate);
        });
    }

    /// The spec's baseline's shared record ([`Self::read_record_of`]).
    pub fn read_record(&self) -> CacheRecord {
        self.read_record_of(&self.spec.baseline_conversation)
    }

    /// The shared record of the baseline `conversation`, or an empty one
    /// when it is missing or unreadable (a missing record means nothing is
    /// known cached: the stage then warms sooner, never later).
    pub fn read_record_of(&self, conversation: &str) -> CacheRecord {
        std::fs::read(record_path(&self.spec.state_dir, conversation))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CacheRecord>(&bytes).ok())
            .filter(|record| record.conversation == conversation)
            .unwrap_or_else(|| CacheRecord {
                conversation: conversation.to_string(),
                ..CacheRecord::default()
            })
    }

    /// Read, change and write the shared record atomically (a temporary file
    /// renamed over it). The counts only grow, and every change is a `max`,
    /// so two proxies racing lose at most one advance, which costs at most
    /// one warm call earlier than needed. A write failure is logged: the
    /// stage then warms sooner, never later.
    fn update_record_of(&self, conversation: &str, change: impl FnOnce(&mut CacheRecord)) {
        let mut record = self.read_record_of(conversation);
        change(&mut record);
        let path = record_path(&self.spec.state_dir, conversation);
        if let Err(error) = write_json_atomically(&path, &record) {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "manager_feed",
                path = %path.display(),
                "cannot write the feed cache record: {error:#}"
            );
        }
    }
}

/// `<state_dir>/<sha256(conversation)>.json`: one file per baseline, its name
/// derived so that no header value ever names a path.
fn record_path(state_dir: &Path, conversation: &str) -> PathBuf {
    let digest = sha2::Sha256::digest(conversation.as_bytes());
    state_dir.join(format!("{}.json", hex::encode(digest)))
}

/// Write `record` as JSON to `path` (`0600`) through a temporary file renamed
/// over it, so a reader sees the old or the new record, never part of one.
pub(crate) fn write_json_atomically(path: &Path, record: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("the record has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let temporary = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|name| name.to_str()).unwrap_or("record"),
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let write = || -> Result<()> {
        use std::io::Write as _;
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(record)?)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// `POST …/v1/messages`, the inference endpoint; token counting
/// (`/v1/messages/count_tokens`) and everything else is not.
pub fn is_messages_inference(method: &str, target: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
        && target
            .split('?')
            .next()
            .unwrap_or(target)
            .trim_end_matches('/')
            .ends_with("/v1/messages")
}

/// A request of the session's own top-level conversation (no sub-agent header).
fn top_level_conversation(headers: &[(String, String)]) -> bool {
    !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case(AGENT_HEADER))
}

/// The conversation a top-level request names in its session header,
/// canonical; `None` for a sub-agent's request (in any header case) or one
/// without a UUID session header.
fn top_level_session(headers: &[(String, String)]) -> Option<String> {
    if !top_level_conversation(headers) {
        return None;
    }
    headers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case(SESSION_HEADER))
        .and_then(|(_, value)| canonical_conversation(value))
}

/// The messages of `payload` without its trailing `system`-role messages
/// (Claude Code ends a session's first request with one, its `# Environment`
/// block).
pub(crate) fn conversation_messages(payload: &Value) -> &[Value] {
    let Some(messages) = payload.get("messages").and_then(Value::as_array) else {
        return &[];
    };
    let end = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) != Some("system"))
        .map_or(0, |last| last + 1);
    &messages[..end]
}

/// A message's content blocks: one for string content, the array's length
/// otherwise. Anthropic's lookback counts content blocks
/// (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>).
fn message_blocks(message: &Value) -> u32 {
    match message.get("content") {
        Some(Value::Array(blocks)) => u32::try_from(blocks.len()).unwrap_or(u32::MAX),
        Some(_) => 1,
        None => 0,
    }
}

/// The blocks of the conversation `payload` carries.
pub fn conversation_blocks(payload: &Value) -> u32 {
    conversation_messages(payload)
        .iter()
        .map(message_blocks)
        .fold(0u32, u32::saturating_add)
}

/// The blocks before the last message, when that is a user message (a fork's
/// question); `None` otherwise (a tool result loop is a user message too, but
/// only the first top-level turn of a fork is read).
fn blocks_before_last_user_message(payload: &Value) -> Option<u32> {
    let messages = conversation_messages(payload);
    let (last, before) = messages.split_last()?;
    (last.get("role").and_then(Value::as_str) == Some("user"))
        .then(|| before.iter().map(message_blocks).fold(0u32, u32::saturating_add))
}

/// Whether the request sets a thinking budget (`thinking.budget_tokens`,
/// the `enabled` form); adaptive thinking has none.
fn has_thinking_budget(payload: &Value) -> bool {
    payload.pointer("/thinking/budget_tokens").is_some()
}

/// The body of a warm call: the feed request as the provider would get it,
/// asking for one output token and no stream. Thinking, tools and every
/// cache-affecting field are left as they are, so the entry written is the
/// one the next fork reads (`specs/3rd-Party-Agents/Prompt-Caching.md`).
pub fn warm_body(payload: &Value) -> Value {
    let mut body = payload.clone();
    body["max_tokens"] = json!(1);
    body["stream"] = json!(false);
    body
}

/// The fixed, action-free reply on the Anthropic Messages wire: an SSE stream
/// when the request streams, a JSON message otherwise. The grammar follows
/// <https://docs.anthropic.com/en/docs/build-with-claude/streaming>.
pub fn synthesize_feed_reply(payload: &Value) -> SyntheticResponse {
    let model = payload.get("model").and_then(Value::as_str).unwrap_or("unknown");
    let id = format!("{FEED_MESSAGE_ID_PREFIX}{}", uuid::Uuid::new_v4().simple());
    let usage = json!({
        "input_tokens": 0,
        "output_tokens": 0,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0
    });
    let message = json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": FEED_REPLY_TEXT}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": usage
    });
    let streaming = payload.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let body = if streaming {
        let events = [
            (
                "message_start",
                json!({"type": "message_start", "message": {
                    "id": id, "type": "message", "role": "assistant", "model": model,
                    "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": FEED_REPLY_TEXT}}),
            ),
            (
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                       "usage": {"output_tokens": 0}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ];
        events
            .iter()
            .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
            .collect::<String>()
            .into_bytes()
    } else {
        serde_json::to_vec(&message).unwrap_or_default()
    };
    SyntheticResponse {
        streaming,
        message,
        body,
        marker: SYNTHESIZED_MANAGER_FEED,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    //! Unit tests of the stage's decisions. No mock: the record and the
    //! ledger are real files in a temporary directory.

    use super::*;
    use ah_domain_types::manager_feed::DEFAULT_FORK_MARGIN_BLOCKS;

    const BASELINE: &str = "6f9a1c2e-1111-4222-8333-944455556666";
    const OTHER: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";

    fn spec(role: ManagerFeedRole, dir: &Path) -> ManagerFeedSpec {
        ManagerFeedSpec {
            role,
            baseline_conversation: BASELINE.into(),
            fork_conversation: None,
            state_dir: dir.to_path_buf(),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
            seed: None,
        }
    }

    fn stage(role: ManagerFeedRole, dir: &Path) -> FeedStage {
        let ledger = SynthesizedTurnLedger::open(&dir.join("synthesized-turns.jsonl"))
            .expect("open the ledger");
        FeedStage::new(spec(role, &dir.join("feed")), Some(Arc::new(ledger))).expect("stage")
    }

    /// A baseline whose seed failed is refused on every later turn, even by
    /// a launch whose spec carries no script (`specs/Active-Proxy.md`
    /// § Journal-feed turns, "The seed script"); an unseeded baseline with no
    /// kept state is untouched.
    #[test]
    fn a_failed_seed_is_refused_without_its_script() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let payload = json!({"messages": [{"role": "user", "content": "entry"}]});
        assert!(
            baseline.seed_answer(BASELINE, &payload).is_none(),
            "no script and no kept state: the ordinary feed reply"
        );
        crate::manager_seed::write_state(
            &dir.path().join("feed"),
            BASELINE,
            crate::manager_seed::SeedState {
                handed_off: false,
                failed: true,
            },
        )
        .expect("keep the failure");
        assert!(matches!(
            baseline.seed_answer(BASELINE, &payload),
            Some(SeedAnswer::Refuse(400, _))
        ));
    }

    /// A fork of a baseline whose seed failed is refused, from the kept
    /// state the baseline's stage wrote, whatever launched it (FM20 follow-up
    /// 3A); a fork of a baseline with no kept failure, and the baseline's own
    /// stage, are not refused this way.
    #[test]
    fn a_fork_of_a_failed_seed_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fork = stage(ManagerFeedRole::Fork, dir.path());
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        assert_eq!(fork.fork_refusal(), None, "no kept state: forwarded");
        crate::manager_seed::write_state(
            &dir.path().join("feed"),
            BASELINE,
            crate::manager_seed::SeedState {
                handed_off: true,
                failed: false,
            },
        )
        .expect("keep the hand-off");
        assert_eq!(fork.fork_refusal(), None, "handed off: forwarded");
        crate::manager_seed::write_state(
            &dir.path().join("feed"),
            BASELINE,
            crate::manager_seed::SeedState {
                handed_off: false,
                failed: true,
            },
        )
        .expect("keep the failure");
        assert!(
            fork.fork_refusal().is_some(),
            "a failed seed's fork is refused"
        );
        assert_eq!(baseline.fork_refusal(), None, "the baseline answers itself");
    }

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(name, value)| ((*name).into(), (*value).into())).collect()
    }

    /// A conversation of `entries` fed entries: each a user turn of one text
    /// block followed by the fixed reply (one block), then one more user turn.
    fn conversation(entries: usize) -> Value {
        let mut messages = Vec::new();
        for index in 0..entries {
            messages.push(json!({"role": "user", "content": [{"type": "text", "text": format!("entry {index}")}]}));
            messages.push(json!({"role": "assistant", "content": [{"type": "text", "text": FEED_REPLY_TEXT}]}));
        }
        messages.push(json!({"role": "user", "content": [{"type": "text", "text": "next"}]}));
        json!({"model": "claude-opus-4-7", "max_tokens": 64000, "stream": true, "messages": messages})
    }

    #[test]
    fn a_feed_turn_is_recognised_by_launch_endpoint_and_headers_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let own = headers(&[("X-Claude-Code-Session-Id", BASELINE)]);
        assert!(baseline.is_feed_turn("POST", "/v1/messages?beta=true", &own));
        assert!(baseline.is_feed_turn("post", "/v1/messages/", &own));
        // Header names are case-insensitive; the id's spelling is canonicalized.
        let upper = BASELINE.to_ascii_uppercase();
        assert!(baseline.is_feed_turn(
            "POST",
            "/v1/messages",
            &headers(&[("x-claude-code-session-id", upper.as_str())])
        ));
        // A sub-agent's request, in any case.
        assert!(!baseline.is_feed_turn(
            "POST",
            "/v1/messages",
            &headers(&[
                ("x-claude-code-session-id", BASELINE),
                ("X-Claude-Code-Agent-Id", "a1")
            ])
        ));
        // Another conversation, a garbage id, no header at all.
        for value in [OTHER, "not-a-uuid", ""] {
            assert!(!baseline.is_feed_turn(
                "POST",
                "/v1/messages",
                &headers(&[("x-claude-code-session-id", value)])
            ));
        }
        assert!(!baseline.is_feed_turn("POST", "/v1/messages", &[]));
        // Token counting and other methods.
        assert!(!baseline.is_feed_turn("POST", "/v1/messages/count_tokens", &own));
        assert!(!baseline.is_feed_turn("GET", "/v1/messages", &own));
        assert!(!baseline.is_feed_turn("POST", "/v1/complete", &own));
        // A fork never answers anything, even naming the baseline.
        let fork = stage(ManagerFeedRole::Fork, dir.path());
        assert!(!fork.is_feed_turn("POST", "/v1/messages", &own));
    }

    #[test]
    fn blocks_count_content_blocks_without_trailing_system_messages() {
        let payload = json!({"messages": [
            {"role": "user", "content": "a string is one block"},
            {"role": "assistant", "content": [{"type": "text", "text": "x"}, {"type": "text", "text": "y"}]},
            {"role": "user", "content": [{"type": "text", "text": "z"}]},
            {"role": "system", "content": "# Environment"}
        ]});
        assert_eq!(conversation_blocks(&payload), 4);
        assert_eq!(blocks_before_last_user_message(&payload), Some(3));
        assert_eq!(conversation_blocks(&json!({})), 0);
        let ends_with_assistant = json!({"messages": [
            {"role": "user", "content": "q"}, {"role": "assistant", "content": "a"}
        ]});
        assert_eq!(blocks_before_last_user_message(&ends_with_assistant), None);
    }

    #[test]
    fn a_turn_is_warmed_once_its_uncached_blocks_exceed_the_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        // 7 entries + the new turn: 15 blocks, at the budget (20 - 5).
        let at_budget = baseline.turn(&conversation(7));
        assert_eq!((at_budget.blocks, at_budget.warm), (15, false));
        // 16 blocks: one over.
        let mut over = conversation(7);
        over["messages"][14]["content"]
            .as_array_mut()
            .expect("blocks")
            .push(json!({"type": "text", "text": "more"}));
        let over_budget = baseline.turn(&over);
        assert_eq!((over_budget.blocks, over_budget.warm), (16, true));
        // A successful warm caches the turn's blocks.
        let warmed = WarmOutcome::Answered {
            status: 200,
            usage: Value::Null,
            error_type: Value::Null,
            latency_ms: 1,
            detoured: false,
            request_id: String::new(),
            exchange_id: None,
        };
        baseline.record_answer(&over_budget, &warmed).expect("recorded");
        let record = baseline.read_record();
        assert_eq!((record.cached_blocks, record.fed_blocks), (16, 17));
        assert!(!baseline.turn(&over).warm);
        // A failed warm does not advance the cached count.
        let fresh = tempfile::tempdir().expect("tempdir");
        let other = stage(ManagerFeedRole::Baseline, fresh.path());
        let turn = other.turn(&over);
        let failed = WarmOutcome::Answered {
            status: 500,
            usage: Value::Null,
            error_type: json!("api_error"),
            latency_ms: 1,
            detoured: false,
            request_id: String::new(),
            exchange_id: None,
        };
        other.record_answer(&turn, &failed).expect("recorded");
        other
            .record_answer(&turn, &WarmOutcome::Failed("refused".into()))
            .expect("recorded");
        assert_eq!(other.read_record().cached_blocks, 0);
        assert!(other.turn(&over).warm);
    }

    /// A thinking budget forbids `max_tokens: 1`, so such a turn is never
    /// warmed (the thinking setting stays as it is: it is part of the cache
    /// key), and the ledger says so once; adaptive thinking still warms.
    #[test]
    fn a_thinking_budget_is_not_warmed_and_the_skip_is_recorded_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let mut budget = conversation(8);
        budget["thinking"] = json!({"type": "enabled", "budget_tokens": 4096});
        let mut adaptive = conversation(8);
        adaptive["thinking"] = json!({"type": "adaptive"});
        assert!(
            baseline.turn(&adaptive).warm,
            "adaptive thinking still warms"
        );
        let turn = baseline.turn(&budget);
        assert!(!turn.warm, "a thinking budget is not warmed");
        baseline.record_answer(&turn, &WarmOutcome::NotWarmed).expect("recorded");
        baseline.record_answer(&turn, &WarmOutcome::NotWarmed).expect("recorded");
        let text =
            std::fs::read_to_string(dir.path().join("synthesized-turns.jsonl")).expect("ledger");
        let records: Vec<Value> =
            text.lines().map(|line| serde_json::from_str(line).expect("record")).collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["warm_skipped"], "thinking budget");
        assert!(
            records[1].get("warm_skipped").is_none(),
            "recorded once: {}",
            records[1]
        );
        assert!(
            !baseline.turn(&budget).warm,
            "and never warmed later either"
        );
    }

    /// A fork's side request (a quota probe, a title request) carries
    /// almost nothing of the baseline: it is not the fork's first turn, and
    /// the fork's real first turn still counts.
    #[test]
    fn a_forks_side_request_is_not_its_first_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let fed = baseline.turn(&conversation(4));
        baseline.record_answer(&fed, &WarmOutcome::NotWarmed).expect("recorded");
        let fork = stage(ManagerFeedRole::Fork, dir.path());
        let own = headers(&[("x-claude-code-session-id", OTHER)]);
        let probe = json!({"messages": [{"role": "user", "content": "quota"}]});
        let title = json!({"messages": [
            {"role": "assistant", "content": "x"}, {"role": "user", "content": "title?"}
        ]});
        fork.observe_forwarded("POST", "/v1/messages", &own, &probe);
        fork.observe_forwarded("POST", "/v1/messages", &own, &title);
        assert!(
            fork.reads_forwarded_bodies(),
            "side requests leave the fork unobserved"
        );
        assert_eq!(fork.read_record().cached_blocks, 0);
        fork.observe_forwarded("POST", "/v1/messages", &own, &conversation(4));
        assert_eq!(fork.read_record().cached_blocks, 8);
        assert!(!fork.reads_forwarded_bodies());
    }

    /// A fork's first turn is capped at what the baseline had been fed when
    /// the fork was launched, not at what it has been fed since: the later
    /// entries are not in the fork, and blocks past the launch are the
    /// fork's own.
    #[test]
    fn a_fork_is_capped_at_the_baseline_it_was_launched_from() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let at_launch = baseline.turn(&conversation(4));
        baseline.record_answer(&at_launch, &WarmOutcome::NotWarmed).expect("recorded");
        let fork = stage(ManagerFeedRole::Fork, dir.path());
        // The baseline is fed on after the fork was launched.
        let mut later = baseline.turn(&conversation(30));
        later.warm = false;
        baseline.record_answer(&later, &WarmOutcome::NotWarmed).expect("recorded");
        assert_eq!(baseline.read_record().fed_blocks, 62);
        // The fork's first turn: the 10 launch blocks, then 40 of its own.
        let own = headers(&[("x-claude-code-session-id", OTHER)]);
        fork.observe_forwarded("POST", "/v1/messages", &own, &conversation(25));
        assert_eq!(
            fork.read_record().cached_blocks,
            10,
            "capped at the launch snapshot"
        );
    }

    /// A fork's state file that exists but cannot be read is taken as
    /// "already observed": reading it as missing would take a fresh snapshot
    /// and let a later request of the fork be read as its first turn. Only a
    /// missing file starts a fork unobserved.
    #[test]
    fn an_unreadable_fork_state_counts_as_observed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, b"{not json").expect("write");
        let fork = stage(ManagerFeedRole::Fork, dir.path())
            .with_fork_state_file(corrupt.clone())
            .expect("stage");
        assert!(
            !fork.reads_forwarded_bodies(),
            "a corrupt state is observed"
        );
        assert_eq!(
            std::fs::read(&corrupt).expect("kept"),
            b"{not json",
            "left as it is"
        );
        let fresh = stage(ManagerFeedRole::Fork, dir.path())
            .with_fork_state_file(dir.path().join("missing.json"))
            .expect("stage");
        assert!(
            fresh.reads_forwarded_bodies(),
            "a missing state starts unobserved"
        );
    }

    /// A host stage: its state directory is `dir/feed`, its ledger in `dir`.
    fn host_stage(dir: &Path) -> FeedStage {
        let ledger = SynthesizedTurnLedger::open(&dir.join("synthesized-turns.jsonl"))
            .expect("open the ledger");
        let spec = ManagerFeedSpec {
            role: ManagerFeedRole::Host,
            baseline_conversation: String::new(),
            fork_conversation: None,
            state_dir: dir.join("feed"),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
            seed: None,
        };
        FeedStage::new(spec, Some(Arc::new(ledger))).expect("host stage")
    }

    fn register(dir: &Path, session: HostSession) {
        ah_domain_types::manager_feed::register_host_session(&dir.join("feed"), &session)
            .expect("registered");
    }

    const SECOND: &str = "1d2c3b4a-5f6e-4a7b-8c9d-0e1f2a3b4c5d";

    /// A host answers the feed turns of each session it registered as a
    /// baseline, each into its own record and under its own conversation in
    /// the ledger; a fork, an unregistered session, a sub-agent and a
    /// request sent before the registration are forwarded.
    #[test]
    fn a_host_answers_only_its_registered_baselines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = host_stage(dir.path());
        let own = |id: &str| headers(&[("x-claude-code-session-id", id)]);
        assert_eq!(
            host.feed_conversation("POST", "/v1/messages", &own(BASELINE)).expect("read"),
            None,
            "before the registration"
        );
        register(
            dir.path(),
            HostSession::Baseline {
                conversation: BASELINE.into(),
            },
        );
        register(
            dir.path(),
            HostSession::Baseline {
                conversation: SECOND.into(),
            },
        );
        register(
            dir.path(),
            HostSession::Fork {
                conversation: OTHER.into(),
                baseline: BASELINE.into(),
            },
        );
        assert_eq!(
            host.feed_conversation("POST", "/v1/messages", &own(&BASELINE.to_ascii_uppercase()))
                .expect("read")
                .as_deref(),
            Some(BASELINE)
        );
        assert_eq!(
            host.feed_conversation("POST", "/v1/messages", &own(SECOND))
                .expect("read")
                .as_deref(),
            Some(SECOND)
        );
        assert!(
            !host.is_feed_turn("POST", "/v1/messages", &own(OTHER)),
            "a fork"
        );
        assert!(
            !host.is_feed_turn(
                "POST",
                "/v1/messages",
                &own("7f000000-0000-4000-8000-000000000001")
            ),
            "unregistered"
        );
        assert!(!host.is_feed_turn(
            "POST",
            "/v1/messages",
            &headers(&[
                ("x-claude-code-session-id", BASELINE),
                ("X-Claude-Code-Agent-Id", "a")
            ])
        ));
        assert!(!host.is_feed_turn("POST", "/v1/messages/count_tokens", &own(BASELINE)));
        assert!(!host.is_feed_turn("POST", "/v1/messages", &[]));

        let first = host.turn_of(BASELINE, &conversation(2));
        host.record_answer(&first, &WarmOutcome::NotWarmed).expect("recorded");
        let second = host.turn_of(SECOND, &conversation(0));
        host.record_answer(&second, &WarmOutcome::NotWarmed).expect("recorded");
        assert_eq!(host.read_record_of(BASELINE).fed_blocks, 6);
        assert_eq!(host.read_record_of(SECOND).fed_blocks, 2);
        let text =
            std::fs::read_to_string(dir.path().join("synthesized-turns.jsonl")).expect("ledger");
        let conversations: Vec<String> = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("record"))
            .map(|record| record["conversation"].as_str().expect("conversation").to_string())
            .collect();
        assert_eq!(conversations, [BASELINE, SECOND]);
    }

    /// A host's registered fork advances its own baseline's record from its
    /// first turn, capped at what that baseline had been fed when the stage
    /// first saw the fork; later requests, and an unregistered session's,
    /// are not read.
    #[test]
    fn a_host_fork_advances_its_baseline_from_its_first_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = host_stage(dir.path());
        register(
            dir.path(),
            HostSession::Baseline {
                conversation: BASELINE.into(),
            },
        );
        register(
            dir.path(),
            HostSession::Baseline {
                conversation: SECOND.into(),
            },
        );
        let fed = host.turn_of(BASELINE, &conversation(4));
        host.record_answer(&fed, &WarmOutcome::NotWarmed).expect("recorded");
        let unregistered = headers(&[("x-claude-code-session-id", OTHER)]);
        assert!(!host.reads_forwarded_body(&unregistered));
        host.observe_forwarded("POST", "/v1/messages", &unregistered, &conversation(4));
        assert_eq!(
            host.read_record_of(BASELINE).cached_blocks,
            0,
            "unregistered: not read"
        );

        register(
            dir.path(),
            HostSession::Fork {
                conversation: OTHER.into(),
                baseline: BASELINE.into(),
            },
        );
        let fork = headers(&[("x-claude-code-session-id", OTHER)]);
        // First sight: the baseline had 10 blocks fed.
        assert!(host.reads_forwarded_body(&fork));
        // The baseline is fed on after the fork was first seen.
        let mut later = host.turn_of(BASELINE, &conversation(30));
        later.warm = false;
        host.record_answer(&later, &WarmOutcome::NotWarmed).expect("recorded");
        // A side request is not the first turn.
        host.observe_forwarded(
            "POST",
            "/v1/messages",
            &fork,
            &json!({"messages": [{"role": "user", "content": "quota"}]}),
        );
        assert!(host.reads_forwarded_body(&fork));
        host.observe_forwarded("POST", "/v1/messages", &fork, &conversation(25));
        assert_eq!(
            host.read_record_of(BASELINE).cached_blocks,
            10,
            "capped at first sight"
        );
        assert_eq!(
            host.read_record_of(SECOND).cached_blocks,
            0,
            "another baseline untouched"
        );
        assert!(
            !host.reads_forwarded_body(&fork),
            "only the first turn is read"
        );
        let mut longer = host.turn_of(BASELINE, &conversation(31));
        longer.warm = false;
        host.record_answer(&longer, &WarmOutcome::NotWarmed).expect("recorded");
        host.observe_forwarded("POST", "/v1/messages", &fork, &conversation(31));
        assert_eq!(host.read_record_of(BASELINE).cached_blocks, 10);
    }

    /// A registration that exists but cannot be parsed is an error, so the
    /// request is refused, never forwarded: it may be a baseline's feed turn.
    #[test]
    fn an_unreadable_registration_is_not_forwarded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = host_stage(dir.path());
        let sessions = dir.path().join("feed").join("sessions");
        std::fs::create_dir_all(&sessions).expect("dir");
        std::fs::write(
            sessions.join(format!("{BASELINE}.json")),
            b"{\"role\":\"baseline\"",
        )
        .expect("write");
        let own = headers(&[("x-claude-code-session-id", BASELINE)]);
        assert!(host.feed_conversation("POST", "/v1/messages", &own).is_err());
        assert!(host.is_feed_turn("POST", "/v1/messages", &own));
        assert!(!host.reads_forwarded_body(&own));
        // Not a Messages request: forwarded as ever.
        assert!(!host.is_feed_turn("POST", "/v1/messages/count_tokens", &own));
    }

    /// Past [`MAX_HOST_FORKS`] the forks already read are forgotten, so a
    /// new fork is still tracked.
    #[test]
    fn a_host_forgets_observed_forks_when_full() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = host_stage(dir.path());
        {
            let mut forks = host.host_forks.lock().expect("lock");
            for index in 0..MAX_HOST_FORKS {
                forks.insert(
                    format!("fork-{index}"),
                    HostFork {
                        baseline: BASELINE.into(),
                        launch_fed_blocks: 0,
                        observed: true,
                    },
                );
            }
        }
        register(
            dir.path(),
            HostSession::Fork {
                conversation: OTHER.into(),
                baseline: BASELINE.into(),
            },
        );
        assert!(host.reads_forwarded_body(&headers(&[("x-claude-code-session-id", OTHER)])));
        assert_eq!(host.host_forks.lock().expect("lock").len(), 1);
    }

    #[test]
    fn a_host_needs_a_ledger() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = ManagerFeedSpec {
            role: ManagerFeedRole::Host,
            baseline_conversation: String::new(),
            fork_conversation: None,
            state_dir: dir.path().to_path_buf(),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
            seed: None,
        };
        assert!(FeedStage::new(spec, None).is_err());
    }

    #[test]
    fn never_warm_never_warms() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ledger = SynthesizedTurnLedger::open(&dir.path().join("ledger.jsonl")).expect("ledger");
        let mut quiet = spec(ManagerFeedRole::Baseline, &dir.path().join("feed"));
        quiet.never_warm = true;
        let stage = FeedStage::new(quiet, Some(Arc::new(ledger))).expect("stage");
        assert!(!stage.turn(&conversation(40)).warm);
    }

    #[test]
    fn a_baseline_needs_a_ledger_and_a_valid_spec() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(FeedStage::new(spec(ManagerFeedRole::Baseline, dir.path()), None).is_err());
        assert!(FeedStage::new(spec(ManagerFeedRole::Fork, dir.path()), None).is_ok());
        let mut relative = spec(ManagerFeedRole::Fork, dir.path());
        relative.state_dir = "feed".into();
        assert!(FeedStage::new(relative, None).is_err());
    }

    #[test]
    fn the_record_only_grows_and_a_fork_reads_only_its_first_turn_capped_at_the_fed_blocks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        // The baseline was fed through a 9-block turn: fed = 10.
        let turn = baseline.turn(&conversation(4));
        assert_eq!(turn.blocks, 9);
        baseline.record_answer(&turn, &WarmOutcome::NotWarmed).expect("recorded");
        assert_eq!(baseline.read_record().fed_blocks, 10);
        // A smaller turn never lowers it (max-merge).
        let small = baseline.turn(&conversation(1));
        baseline.record_answer(&small, &WarmOutcome::NotWarmed).expect("recorded");
        assert_eq!(baseline.read_record().fed_blocks, 10);

        let fork = stage(ManagerFeedRole::Fork, dir.path());
        let own = headers(&[("x-claude-code-session-id", OTHER)]);
        // A sub-agent's request and token counting are not the fork's turn.
        let sub = headers(&[
            ("x-claude-code-session-id", OTHER),
            ("x-claude-code-agent-id", "a"),
        ]);
        fork.observe_forwarded("POST", "/v1/messages", &sub, &conversation(8));
        fork.observe_forwarded("POST", "/v1/messages/count_tokens", &own, &conversation(8));
        assert_eq!(fork.read_record().cached_blocks, 0);
        assert!(fork.reads_forwarded_bodies());
        // The fork carries more history than was fed (its own blocks): capped.
        fork.observe_forwarded("POST", "/v1/messages", &own, &conversation(8));
        assert_eq!(fork.read_record().cached_blocks, 10);
        assert!(!fork.reads_forwarded_bodies());
        // Only the first turn is read.
        let mut later = baseline.turn(&conversation(30));
        later.warm = false;
        baseline.record_answer(&later, &WarmOutcome::NotWarmed).expect("recorded");
        fork.observe_forwarded("POST", "/v1/messages", &own, &conversation(30));
        assert_eq!(fork.read_record().cached_blocks, 10);
        // A second fork's first turn, shorter than the cached count, never
        // lowers it.
        let second = stage(ManagerFeedRole::Fork, dir.path());
        second.observe_forwarded("POST", "/v1/messages", &own, &conversation(2));
        assert_eq!(second.read_record().cached_blocks, 10);
    }

    #[cfg(unix)]
    #[test]
    fn the_record_file_is_private_and_named_by_a_digest() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let turn = baseline.turn(&conversation(1));
        baseline.record_answer(&turn, &WarmOutcome::NotWarmed).expect("recorded");
        let files: Vec<_> = std::fs::read_dir(dir.path().join("feed"))
            .expect("the record directory")
            .map(|entry| entry.expect("entry").path())
            .collect();
        assert_eq!(
            files.len(),
            1,
            "one record and no temporary left: {files:?}"
        );
        let name = files[0].file_name().and_then(|name| name.to_str()).expect("name");
        assert!(!name.contains(BASELINE) && name.ends_with(".json"));
        let mode = std::fs::metadata(&files[0]).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn the_ledger_records_no_request_content() {
        let dir = tempfile::tempdir().expect("tempdir");
        let baseline = stage(ManagerFeedRole::Baseline, dir.path());
        let turn = baseline.turn(&conversation(1));
        baseline.record_answer(&turn, &WarmOutcome::NotWarmed).expect("recorded");
        let text =
            std::fs::read_to_string(dir.path().join("synthesized-turns.jsonl")).expect("ledger");
        let record: Value = serde_json::from_str(text.trim()).expect("one record");
        assert_eq!(record["kind"], "manager_feed_turn");
        assert_eq!(record["origin"], "agent_harbor_synthesized");
        assert_eq!(record["blocks"], 3);
        assert!(!text.contains("entry 0") && !text.contains("next"));
    }

    #[test]
    fn the_reply_assembles_to_the_fixed_text_with_zero_usage() {
        let streamed = synthesize_feed_reply(&conversation(1));
        assert!(streamed.streaming);
        assert_eq!(streamed.marker, SYNTHESIZED_MANAGER_FEED);
        let body = String::from_utf8(streamed.body.clone()).expect("utf-8");
        let mut text = String::new();
        let mut id = String::new();
        let mut names = Vec::new();
        for event in body.split("\n\n").filter(|event| !event.is_empty()) {
            let mut lines = event.lines();
            let name = lines.next().and_then(|line| line.strip_prefix("event: ")).expect("event");
            let data: Value = serde_json::from_str(
                lines.next().and_then(|line| line.strip_prefix("data: ")).expect("data"),
            )
            .expect("json data");
            names.push(name.to_string());
            if name == "message_start" {
                id = data["message"]["id"].as_str().expect("id").to_string();
                assert_eq!(data["message"]["usage"]["input_tokens"], 0);
            }
            if let Some(delta) = data.pointer("/delta/text").and_then(Value::as_str) {
                text.push_str(delta);
            }
        }
        assert_eq!(text, FEED_REPLY_TEXT);
        assert!(id.starts_with(FEED_MESSAGE_ID_PREFIX));
        assert_eq!(names.first().map(String::as_str), Some("message_start"));
        assert_eq!(names.last().map(String::as_str), Some("message_stop"));

        let mut plain_request = conversation(1);
        plain_request["stream"] = json!(false);
        let plain = synthesize_feed_reply(&plain_request);
        assert!(!plain.streaming);
        let message: Value = serde_json::from_slice(&plain.body).expect("json");
        assert_eq!(message, plain.message);
        assert_eq!(message["content"][0]["text"], FEED_REPLY_TEXT);
        assert_eq!(message["usage"]["output_tokens"], 0);
        assert!(message["id"].as_str().expect("id").starts_with(FEED_MESSAGE_ID_PREFIX));
        assert_eq!(plain.marker_header().1, SYNTHESIZED_MANAGER_FEED);
    }

    #[test]
    fn the_warm_body_asks_for_one_token_without_a_stream_and_keeps_everything_else() {
        let payload = conversation(2);
        let warm = warm_body(&payload);
        assert_eq!(warm["max_tokens"], 1);
        assert_eq!(warm["stream"], false);
        assert_eq!(warm["messages"], payload["messages"]);
        assert_eq!(warm["model"], payload["model"]);
    }
}

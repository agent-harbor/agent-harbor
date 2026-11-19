// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The switch coordinator of the remote proxy's runtime switching
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Components,
//! ACS-AREQ1).
//!
//! Runtime switching ([`super::injection`]) decides **when** a session moves
//! to another account (a time-bounded limit, or an account that decision Q95
//! holds unhealthy; a single `401` moves nothing and only detours the one
//! request). The coordinator decides **how** the new account reaches the
//! agent, by the agent's measured strategy
//! ([`ah_credentials::switch_strategy`]):
//!
//! - **M1** (OpenCode, Goose): order the session's shim to write the new
//!   account's native login (its placeholder: the device never holds a real
//!   credential), and once it answers `switched`, answer the pending request
//!   with the agent's retryable status, so the agent's retry carries the
//!   login it re-read.
//! - **M1′** (Claude Code, grok; decision Q1 of
//!   `specs/3rd-Party-Agents/Credential-Switching.md`, approved 2026-10-28):
//!   the same order, and **only once the shim answered `switched`** the
//!   pending request is answered with the measured `401`, on which the agent
//!   re-reads its login and retries with it. Without that acknowledgement (a
//!   refusal, a failed channel, the deadline) the request is substituted and
//!   no `401` is sent: a `401` while the file still holds the old login
//!   makes these agents refresh the old one. The `401` is the proxy's own
//!   answer, never an upstream status, so it is no evidence about any
//!   account's health (decision Q95 counts provider `401`s only).
//! - **M2** (where a strategy names it): order the write, serve the pending
//!   request by substitution; the next turn carries the new login.
//! - **M6** (Codex, Gemini CLI, agy, Cursor, Amp, an unmeasured version, any
//!   session without a shim): substitution, as before.
//!
//! The first request of the session after an M1, M1′ or M2 order that
//! carries the account identity is checked: the new account's identity means
//! the switch was **adopted**; another one means it was not, and that agent
//! version is substituted from then on until it is measured again
//! (`switch_not_adopted`). Either way that request is served with the new
//! account's credential. Claude Code's and grok's placeholders name no
//! account, so their identity is the fresh placeholder token the order wrote
//! ([`SwitchIdentity::Bearer`]). Both agents send other requests on the same
//! login beside the turn (Claude Code's telemetry, grok's title and
//! status-line requests), and grok 1.0.52 re-reads its login on a `401` to
//! its turn but not on one to its title request (observed with the real
//! grok, `held_login_remote_launch_e2e`): so an M1′ switch is judged only on
//! the agent's **retry of the request the `401` answered**, recognised by its
//! [`retry_fingerprint`] (the measurement probe's key), and every other
//! request leaves it pending. A `401` that met a side request the agent does
//! not retry leaves the switch undecided; the session is served by
//! substitution meanwhile, and the version is not demoted.
//!
//! Shim channels are attached per capture session by the transport that
//! carries them ([`SwitchCoordinator::attach`]; the device relay in remote
//! mode). A session without one is substituted.
//!
//! The coordinator also keeps the switching counters of the admin surface
//! (`specs/Remote-LLM-Proxy.md` § Switching counters): every switch runtime
//! switching makes ([`SwitchCoordinator::record_switch`], by [`SwitchReason`]),
//! every provider `429` passed on to the agent instead
//! ([`SwitchCoordinator::record_passed_on`], by [`PassOnCause`]) and every
//! answer and verdict of its own ([`ShimOutcome`]), keyed by the
//! session's agent and closed enums only, so their label sets are bounded and
//! carry no account, session or device.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_credentials::held_placeholder::PlaceholderDescriptor;
use ah_credentials::switch_shim::{
    DEFAULT_SWITCH_DEADLINE, NATIVE_FILE_METHOD, RetryableAnswer, SharedShimChannel, ShimMessage,
    SwitchIdentity, SwitchOrder, credential_error_answer, placeholder_switch_files,
    placeholder_switch_login, retry_fingerprint, retryable_answer,
};
use ah_credentials::switch_strategy::{PendingTurnPlan, StrategyTable};
use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};

/// What the coordinator decided for the request that met a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SwitchAnswer {
    /// M1: the shim wrote the new login; answer the request with this.
    Retryable(RetryableAnswer),
    /// M1′: the shim acknowledged writing the new login; answer the request
    /// with this credential error (`401`). Never produced without the
    /// shim's `switched` answer to this switch's order.
    CredentialError(RetryableAnswer),
    /// M1 or M1′ for another request pending on the old account when the
    /// session was switched (grok sends a title request beside its turn):
    /// the shim already acknowledged this account's login for an earlier
    /// request of the same switch, so this one is answered the same way
    /// without a new order (a second write would replace the token the
    /// agent may be re-reading).
    Reanswer {
        /// The answer.
        answer: RetryableAnswer,
        /// Whether it is M1′'s credential error.
        credential_error: bool,
    },
    /// Serve the request by substitution (replay it with the new account's
    /// credential), for this reason.
    Substitute(SubstituteReason),
}

/// Why a request that met a switch is served by substitution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SubstituteReason {
    /// The session has no shim channel.
    NoShim,
    /// The shim runs beside another agent than the session's.
    AgentMismatch,
    /// The agent's strategy is substitution (M6; an unmeasured agent or
    /// version).
    Strategy,
    /// This agent version did not adopt an earlier switch.
    NotAdoptedBefore,
    /// No native login of this agent and account can be written.
    NoNativeLogin,
    /// The account has no identity of its own, so adopting it cannot be
    /// observed.
    NoIdentity,
    /// The strategy names M1′ for an agent whose credential error shape is
    /// not known (none is, but Claude Code's and grok's): no `401` is sent.
    NoCredentialErrorShape,
    /// M2: the login was written for the next turn; this request is
    /// substituted.
    NextTurn,
    /// The shim refused or failed the order.
    ShimFailed,
    /// The shim did not answer within the deadline.
    ShimDeadline,
    /// The channel failed.
    ShimChannel,
}

impl SubstituteReason {
    /// A short, stable name for the session's events.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NoShim => "no_shim",
            Self::AgentMismatch => "shim_agent_mismatch",
            Self::Strategy => "strategy_substitution",
            Self::NotAdoptedBefore => "switch_not_adopted_before",
            Self::NoNativeLogin => "no_native_login",
            Self::NoIdentity => "no_distinct_identity",
            Self::NoCredentialErrorShape => "no_credential_error_shape",
            Self::NextTurn => "next_turn",
            Self::ShimFailed => "shim_failed",
            Self::ShimDeadline => "shim_deadline",
            Self::ShimChannel => "shim_channel_failed",
        }
    }
}

/// Why runtime switching moved a session to another account: the `reason`
/// of its `account_switched` event and of the switch counter
/// (`specs/Remote-LLM-Proxy.md` § Switching counters). A closed set, so a
/// metric labelled by it has a bounded number of series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SwitchReason {
    /// A request met a time-bounded limit and an alternate was permitted.
    RateLimit,
    /// The limit book already held the account limited: moved before
    /// anything was sent (decision Q94).
    KnownLimited,
    /// The account is unhealthy (decision Q95): moved before sending, or on
    /// its `401`.
    AccountUnhealthy,
    /// Another account fault.
    AuthFailure,
    /// The account was removed from the proxy host's registry: moved when
    /// the session next needs its credential (decision Q118).
    AccountRemoved,
    /// The account is not active (disabled, retired, or its credential is
    /// held by another device): moved the same way (decision Q118).
    AccountInactive,
    /// The operator moved the session (`POST /api/v1/sessions/{id}/account-
    /// switch`, `specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-
    /// initiated switch): before any fault, for the session's next request.
    Operator,
}

impl SwitchReason {
    /// The event's and the metric label's spelling.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
            Self::KnownLimited => "known_limited",
            Self::AccountUnhealthy => "account_unhealthy",
            Self::AuthFailure => "auth_failure",
            Self::AccountRemoved => "account_removed",
            Self::AccountInactive => "account_inactive",
            Self::Operator => "operator",
        }
    }
}

/// Why runtime switching passed a provider `429` on to the agent instead of
/// holding or switching (decision Q114): the `cause` of the passed-on
/// counter (`specs/Remote-LLM-Proxy.md` § Switching counters). A closed set,
/// so a metric labelled by it has a bounded number of series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PassOnCause {
    /// A limit of an unnamed session, with no hold the agent's hold limit
    /// can serve and no permitted account left untried and unlimited.
    NoPermittedAlternate,
    /// A limit of a named session, which never switches (decision Q37), with
    /// no hold the agent's hold limit can serve.
    Named,
    /// The request reached its safety bound of upstream attempts (decision
    /// Q94).
    ReplayBound,
    /// The `429` answered a request detoured after a `401` (decision Q95),
    /// which is detoured at most once.
    Detour,
    /// The `429` was not classified as a limit (an overload, or neither a
    /// rejected window nor a usage-limit body): passed on untouched.
    NotClassified,
}

impl PassOnCause {
    /// The metric label's and the status document's spelling.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NoPermittedAlternate => "no_permitted_alternate",
            Self::Named => "named",
            Self::ReplayBound => "replay_bound",
            Self::Detour => "detour",
            Self::NotClassified => "not_classified",
        }
    }
}

/// What the coordinator did with a switch, or saw after it: the `outcome`
/// (and, for a substitution, the `reason`) of the shim outcome counter
/// (`specs/Remote-LLM-Proxy.md` § Switching counters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ShimOutcome {
    /// The shim acknowledged an M1 or M1′ order; the pending request got the
    /// agent's retryable answer or the `401`.
    Ordered,
    /// Another pending request met the same acknowledged switch and was
    /// answered the same way, without a new order.
    Answered,
    /// The request was served by substitution, for this reason.
    Substituted(SubstituteReason),
    /// The first request judged after an order carried the new identity.
    Adopted,
    /// It carried another identity; the agent version was demoted.
    NotAdopted,
}

impl ShimOutcome {
    /// The `outcome` label.
    pub(crate) fn outcome(self) -> &'static str {
        match self {
            Self::Ordered => "ordered",
            Self::Answered => "answered",
            Self::Substituted(_) => "substituted",
            Self::Adopted => "adopted",
            Self::NotAdopted => "not_adopted",
        }
    }

    /// The substitution reason of a substitution, `None` otherwise.
    pub(crate) fn reason(self) -> Option<&'static str> {
        match self {
            Self::Substituted(reason) => Some(reason.as_str()),
            _ => None,
        }
    }

    /// The outcome of a coordinator answer.
    fn of_answer(answer: &SwitchAnswer) -> Self {
        match answer {
            SwitchAnswer::Retryable(_) | SwitchAnswer::CredentialError(_) => Self::Ordered,
            SwitchAnswer::Reanswer { .. } => Self::Answered,
            SwitchAnswer::Substitute(reason) => Self::Substituted(*reason),
        }
    }
}

/// The switching counters: monotonic, in memory, since the process started.
/// Keyed by the session's agent and closed enums only, never by an account,
/// a capture session or a device.
#[derive(Debug, Default)]
struct SwitchCounters {
    switches: std::collections::BTreeMap<(&'static str, SwitchReason), u64>,
    outcomes: std::collections::BTreeMap<(&'static str, ShimOutcome), u64>,
    passed_on: std::collections::BTreeMap<(&'static str, PassOnCause), u64>,
}

/// A snapshot of the switching counters, sorted by agent then key; only the
/// keys counted at least once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SwitchCounts {
    /// `(session agent, reason) -> switches`.
    pub(crate) switches: Vec<(&'static str, SwitchReason, u64)>,
    /// `(session agent, outcome) -> count`.
    pub(crate) outcomes: Vec<(&'static str, ShimOutcome, u64)>,
    /// `(session agent, cause) -> 429s passed on to the agent`.
    pub(crate) passed_on: Vec<(&'static str, PassOnCause, u64)>,
}

/// Whether the agent adopted an ordered switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Adoption {
    /// The request carried the new account's identity.
    Adopted {
        /// The new account.
        account: String,
    },
    /// The request still carried another identity; the agent version is
    /// substituted from now on.
    NotAdopted {
        /// The new account.
        account: String,
        /// The agent's version, as its shim reported it.
        version: String,
    },
}

/// A switch whose adoption is still to be seen.
#[derive(Debug, Clone)]
struct PendingAdoption {
    account: String,
    identity: SwitchIdentity,
    /// The [`retry_fingerprint`]s of the requests M1′ answered: only their
    /// retries are judged. Empty (M1, M2): the first request carrying the
    /// identity is.
    retry_of: Vec<String>,
    /// The [`SwitchIdentity::bearer_digest`]s of the logins the agent
    /// presented before the order (a [`SwitchIdentity::Bearer`] switch): a
    /// retry still carrying one of them did not re-read the login. One
    /// carrying neither these nor the token the order wrote re-read a login
    /// another writer put in the file since (sessions on the same Claude
    /// Code placeholder share its secure-storage directory, decision Q43 of
    /// `specs/Remote-LLM-Proxy-Placeholder-Logins.md`, and a launch rewrites
    /// it), so it re-read its login all the same: adopted. Every placeholder
    /// is served with the session's own account, so which one it carries
    /// does not matter to the account it is sent on.
    presented_before: Vec<String>,
}

/// The most bearer digests a session remembers ([`ShimAttachment::presented`]):
/// a session's agent presents a new login only when one is written (a
/// launch, a switch), so this is many switches' worth.
const MAX_PRESENTED: usize = 64;

/// One session's shim channel and its order state.
struct ShimAttachment {
    channel: SharedShimChannel,
    generation: AtomicU64,
    /// The switch whose adoption is still to be seen: set only once the
    /// shim acknowledged its order, cleared before every new order.
    pending: std::sync::Mutex<Option<PendingAdoption>>,
    /// The bearer digests the agent's requests carried so far, oldest first
    /// (at most [`MAX_PRESENTED`]).
    presented: std::sync::Mutex<std::collections::VecDeque<String>>,
    /// Held while an order is in flight.
    order_turn: tokio::sync::Mutex<()>,
}

/// The coordinator: the attached shims, the agent versions that did not
/// adopt a switch, and the switching counters.
pub(crate) struct SwitchCoordinator {
    table: &'static StrategyTable,
    deadline: Duration,
    shims: std::sync::Mutex<HashMap<String, Arc<ShimAttachment>>>,
    not_adopted: std::sync::Mutex<HashSet<(AgentSoftware, String)>>,
    counters: std::sync::Mutex<SwitchCounters>,
}

impl Default for SwitchCoordinator {
    fn default() -> Self {
        Self::new(StrategyTable::measured(), DEFAULT_SWITCH_DEADLINE)
    }
}

/// How the request that met a switch is answered once the shim wrote the
/// new login.
enum Written {
    /// M1.
    Retryable(u16),
    /// M1′, with its answer.
    CredentialError(RetryableAnswer),
    /// M2.
    NextTurn,
}

impl SwitchCoordinator {
    /// A coordinator over `table`, waiting `deadline` for a shim's answer.
    pub(crate) fn new(table: &'static StrategyTable, deadline: Duration) -> Self {
        Self {
            table,
            deadline,
            shims: std::sync::Mutex::default(),
            not_adopted: std::sync::Mutex::default(),
            counters: std::sync::Mutex::default(),
        }
    }

    /// Count one session of `agent` moved to another account for `reason`
    /// (its `account_switched` event).
    pub(crate) fn record_switch(&self, agent: AgentSoftware, reason: SwitchReason) {
        *lock(&self.counters).switches.entry((agent.cli_arg(), reason)).or_default() += 1;
    }

    /// Count one provider `429` passed on to a session of `agent` for
    /// `cause` (decision Q114).
    pub(crate) fn record_passed_on(&self, agent: AgentSoftware, cause: PassOnCause) {
        *lock(&self.counters).passed_on.entry((agent.cli_arg(), cause)).or_default() += 1;
    }

    /// Count one shim outcome of a session of `agent`.
    fn record_outcome(&self, agent: AgentSoftware, outcome: ShimOutcome) {
        *lock(&self.counters).outcomes.entry((agent.cli_arg(), outcome)).or_default() += 1;
    }

    /// A switched session of `agent` has no shim: it is substituted without
    /// asking the coordinator anything ([`Self::on_switch`] would answer the
    /// same), and counted as such.
    pub(crate) fn substitute_without_shim(&self, agent: AgentSoftware) {
        self.record_outcome(agent, ShimOutcome::Substituted(SubstituteReason::NoShim));
    }

    /// The switching counters now.
    pub(crate) fn counts(&self) -> SwitchCounts {
        let counters = lock(&self.counters);
        SwitchCounts {
            switches: counters
                .switches
                .iter()
                .map(|(&(agent, reason), &count)| (agent, reason, count))
                .collect(),
            outcomes: counters
                .outcomes
                .iter()
                .map(|(&(agent, outcome), &count)| (agent, outcome, count))
                .collect(),
            passed_on: counters
                .passed_on
                .iter()
                .map(|(&(agent, cause), &count)| (agent, cause, count))
                .collect(),
        }
    }

    /// Attach `channel` to the capture session its endpoint names, replacing
    /// an earlier one. Returns whether one was replaced.
    pub(crate) fn attach(&self, channel: SharedShimChannel) -> bool {
        let session = channel.endpoint().session.clone();
        let attachment = Arc::new(ShimAttachment {
            channel,
            generation: AtomicU64::new(0),
            pending: std::sync::Mutex::new(None),
            presented: std::sync::Mutex::default(),
            order_turn: tokio::sync::Mutex::new(()),
        });
        lock(&self.shims).insert(session, attachment).is_some()
    }

    /// Detach the shim of `session` (its channel closed). Returns whether
    /// one was attached.
    pub(crate) fn detach(&self, session: &str) -> bool {
        lock(&self.shims).remove(session).is_some()
    }

    /// Detach `channel` from `session` if it is still the session's shim
    /// (a newer channel that replaced it stays). Returns whether it was
    /// detached.
    pub(crate) fn detach_channel(&self, session: &str, channel: &SharedShimChannel) -> bool {
        let mut shims = lock(&self.shims);
        let current = shims
            .get(session)
            .is_some_and(|attached| Arc::ptr_eq(&attached.channel, channel));
        if current {
            shims.remove(session);
        }
        current
    }

    /// How many capture sessions have a shim attached now.
    pub(crate) fn attached_count(&self) -> usize {
        lock(&self.shims).len()
    }

    /// The `(agent, version)` pairs demoted to substitution because a switch
    /// was not adopted, sorted.
    pub(crate) fn not_adopted(&self) -> Vec<(AgentSoftware, String)> {
        let mut pairs: Vec<(AgentSoftware, String)> =
            lock(&self.not_adopted).iter().cloned().collect();
        pairs.sort_by(|a, b| (a.0.cli_arg(), &a.1).cmp(&(b.0.cli_arg(), &b.1)));
        pairs
    }

    /// Whether `session` has a shim attached.
    pub(crate) fn has_shim(&self, session: &str) -> bool {
        lock(&self.shims).contains_key(session)
    }

    /// Whether the proxy may substitute a credential in a request of
    /// `session`, an `agent` session, under `[credentials.interventions]
    /// substitution = "recorded"`: its shim reported a version whose row
    /// records an intervention. `Err` carries the version it reported, or
    /// `None` without a shim (or without a version).
    pub(crate) fn intervention_recorded(
        &self,
        session: &str,
        agent: AgentSoftware,
    ) -> Result<(), Option<String>> {
        let version = self
            .shim(session)
            .and_then(|attachment| attachment.channel.endpoint().version.clone());
        match self.table.intervention(agent, version.as_deref()) {
            Some(_) => Ok(()),
            None => Err(version),
        }
    }

    fn shim(&self, session: &str) -> Option<Arc<ShimAttachment>> {
        lock(&self.shims).get(session).cloned()
    }

    /// The session `session` of `agent` was switched to `to_account`, whose
    /// placeholder login is `to_placeholder`, by a fault to a pending
    /// request whose [`retry_fingerprint`] is `retry_of`: decide how that
    /// request is answered, ordering the shim as the agent's strategy says.
    /// Every answer is counted as a shim outcome.
    pub(crate) async fn on_switch(
        &self,
        session: &str,
        agent: AgentSoftware,
        to_account: &str,
        to_placeholder: Option<&PlaceholderDescriptor>,
        retry_of: Option<&str>,
        now: DateTime<Utc>,
    ) -> SwitchAnswer {
        let answer = self
            .decide_switch(session, agent, to_account, to_placeholder, retry_of, now)
            .await;
        self.record_outcome(agent, ShimOutcome::of_answer(&answer));
        answer
    }

    /// [`Self::on_switch`]'s decision, uncounted.
    async fn decide_switch(
        &self,
        session: &str,
        agent: AgentSoftware,
        to_account: &str,
        to_placeholder: Option<&PlaceholderDescriptor>,
        retry_of: Option<&str>,
        now: DateTime<Utc>,
    ) -> SwitchAnswer {
        let Some(shim) = self.shim(session) else {
            return SwitchAnswer::Substitute(SubstituteReason::NoShim);
        };
        let endpoint = shim.channel.endpoint().clone();
        if endpoint.agent != agent {
            return SwitchAnswer::Substitute(SubstituteReason::AgentMismatch);
        }
        let version = endpoint.version.clone().unwrap_or_default();
        if lock(&self.not_adopted).contains(&(agent, version.clone())) {
            return SwitchAnswer::Substitute(SubstituteReason::NotAdoptedBefore);
        }
        let strategy = self.table.lookup(agent, endpoint.version.as_deref());
        let written = match strategy.pending_turn {
            PendingTurnPlan::Substitute => {
                return SwitchAnswer::Substitute(SubstituteReason::Strategy);
            }
            PendingTurnPlan::NativeFileRetryable { status } => Written::Retryable(status),
            PendingTurnPlan::NativeFileCredentialError { status } => {
                match credential_error_answer(agent, status) {
                    Some(answer) => Written::CredentialError(answer),
                    None => {
                        return SwitchAnswer::Substitute(SubstituteReason::NoCredentialErrorShape);
                    }
                }
            }
            PendingTurnPlan::NativeFileNextTurn => Written::NextTurn,
        };
        // One order at a time per session: a request switched while another
        // request's order to the same account is in flight waits for it.
        let _turn = shim.order_turn.lock().await;
        // Another request pending on the old account was switched to this
        // account too, and the shim already acknowledged its login: answer
        // this one the same way (the 401 of M1′ still comes only after that
        // acknowledgement), and judge its retry as well, without a second
        // write that would replace the token the agent may be re-reading.
        {
            let mut pending = lock(&shim.pending);
            if let Some(pending) = pending.as_mut().filter(|pending| pending.account == to_account)
            {
                return match written {
                    Written::Retryable(status) => SwitchAnswer::Reanswer {
                        answer: retryable_answer(agent, status),
                        credential_error: false,
                    },
                    Written::CredentialError(answer) => {
                        if let Some(retry_of) = retry_of {
                            pending.retry_of.push(retry_of.to_string());
                        }
                        SwitchAnswer::Reanswer {
                            answer,
                            credential_error: true,
                        }
                    }
                    Written::NextTurn => SwitchAnswer::Substitute(SubstituteReason::NextTurn),
                };
            }
        }
        let Some(descriptor) = to_placeholder else {
            return SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin);
        };
        if placeholder_switch_files(agent, endpoint.root, descriptor, now).is_none() {
            return SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin);
        }
        let Some(login) = placeholder_switch_login(agent, endpoint.root, descriptor, now) else {
            return SwitchAnswer::Substitute(SubstituteReason::NoIdentity);
        };
        // The order replaces the login file, so an earlier acknowledgement
        // no longer says what it holds: whatever this order's outcome (a
        // shim that misses the deadline may still write), no later request
        // may be answered on the strength of that earlier acknowledgement
        // (a `Reanswer`, above), and no earlier switch is judged any more.
        *lock(&shim.pending) = None;
        let presented_before: Vec<String> = lock(&shim.presented).iter().cloned().collect();
        let generation = shim.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let order = SwitchOrder {
            session: endpoint.session.clone(),
            key: endpoint.key.clone(),
            generation,
            account: to_account.to_string(),
            method: NATIVE_FILE_METHOD.to_string(),
            files: login.files,
            deadline_ms: u64::try_from(self.deadline.as_millis()).unwrap_or(u64::MAX),
        };
        let answer = tokio::time::timeout(self.deadline, shim.channel.order(order)).await;
        // Only the shim's `switched` for this very order acknowledges the
        // write; every other outcome substitutes (and so never sends M1′'s
        // `401`).
        let reason = match answer {
            Ok(Ok(ShimMessage::Switched {
                session: answered,
                generation: done,
                ..
            })) if answered == endpoint.session && done == generation => None,
            Ok(Ok(ShimMessage::Failed { reason, .. })) => {
                tracing::warn!(
                    capture_session_id = %session,
                    agent = agent.cli_arg(),
                    generation,
                    %reason,
                    "the credential shim refused a switch order; substituting"
                );
                Some(SubstituteReason::ShimFailed)
            }
            Ok(Ok(_)) => Some(SubstituteReason::ShimFailed),
            Ok(Err(error)) => {
                tracing::warn!(
                    capture_session_id = %session,
                    agent = agent.cli_arg(),
                    %error,
                    "the credential shim channel failed; substituting"
                );
                Some(SubstituteReason::ShimChannel)
            }
            Err(_) => Some(SubstituteReason::ShimDeadline),
        };
        if let Some(reason) = reason {
            return SwitchAnswer::Substitute(reason);
        }
        *lock(&shim.pending) = Some(PendingAdoption {
            account: to_account.to_string(),
            identity: login.identity,
            retry_of: match written {
                Written::CredentialError(_) => retry_of.map(str::to_string).into_iter().collect(),
                Written::Retryable(_) | Written::NextTurn => Vec::new(),
            },
            presented_before,
        });
        match written {
            Written::Retryable(status) => SwitchAnswer::Retryable(retryable_answer(agent, status)),
            Written::CredentialError(answer) => SwitchAnswer::CredentialError(answer),
            Written::NextTurn => SwitchAnswer::Substitute(SubstituteReason::NextTurn),
        }
    }

    /// The agent of `session` sent a request with `headers` and `body`:
    /// when a switch awaits adoption and the request carries the account
    /// identity, say whether it is the new account's. A request without the
    /// identity leaves the switch pending, and so does, after M1′, any
    /// request but the retry of the one the `401` answered (see the module
    /// documentation).
    pub(crate) fn observe_request(
        &self,
        session: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Option<Adoption> {
        let shim = self.shim(session)?;
        let digest = SwitchIdentity::bearer_digest(headers);
        if let Some(digest) = &digest {
            let mut presented = lock(&shim.presented);
            if !presented.contains(digest) {
                if presented.len() >= MAX_PRESENTED {
                    presented.pop_front();
                }
                presented.push_back(digest.clone());
            }
        }
        let mut pending = lock(&shim.pending);
        let expected = pending.as_ref()?;
        if !expected.retry_of.is_empty() && !expected.retry_of.contains(&retry_fingerprint(body)) {
            return None;
        }
        let adopted = match expected.identity.carried_by(headers)? {
            true => true,
            // Neither the token the order wrote nor one the agent presented
            // before the order: it re-read a login another writer put in the
            // file since (see `PendingAdoption::presented_before`).
            false => match (&expected.identity, &digest) {
                (SwitchIdentity::Bearer(_), Some(digest))
                    if !expected.presented_before.is_empty()
                        && !expected.presented_before.contains(digest) =>
                {
                    tracing::info!(
                        capture_session_id = %session,
                        "the agent re-read its login after the switch and carries one another \
                         writer put there since; adopted"
                    );
                    true
                }
                _ => false,
            },
        };
        let account = expected.account.clone();
        *pending = None;
        drop(pending);
        let endpoint = shim.channel.endpoint();
        if adopted {
            self.record_outcome(endpoint.agent, ShimOutcome::Adopted);
            return Some(Adoption::Adopted { account });
        }
        let version = endpoint.version.clone().unwrap_or_default();
        tracing::warn!(
            capture_session_id = %session,
            agent = endpoint.agent.cli_arg(),
            %version,
            "the agent did not adopt the switched native login; substituting this version \
             until it is measured again"
        );
        lock(&self.not_adopted).insert((endpoint.agent, version.clone()));
        self.record_outcome(endpoint.agent, ShimOutcome::NotAdopted);
        Some(Adoption::NotAdopted { account, version })
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Every shim here but one is reached over a Unix socket pair.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ah_credentials::switch_shim::{
        ConfigRoot, LineShimChannel, NativeLoginWriter, ShimChannel, ShimChannelError,
        ShimEndpoint, ShimKey, serve_shim_channel,
    };
    use futures::future::BoxFuture;
    use serde_json::{Value, json};
    use std::path::Path;

    const SESSION: &str = "cs-coordinator-test";

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-27T09:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    fn chatgpt(account_id: &str) -> PlaceholderDescriptor {
        PlaceholderDescriptor::CodexChatgpt {
            account_id: Some(account_id.to_string()),
            plan_type: None,
        }
    }

    fn endpoint(agent: AgentSoftware, version: &str, key: &ShimKey) -> ShimEndpoint {
        endpoint_at(agent, version, key, ConfigRoot::Home)
    }

    fn endpoint_at(
        agent: AgentSoftware,
        version: &str,
        key: &ShimKey,
        root: ConfigRoot,
    ) -> ShimEndpoint {
        ShimEndpoint {
            session: SESSION.to_string(),
            key: key.clone(),
            agent,
            version: Some(version.to_string()),
            root,
        }
    }

    /// A real shim serving `home` over a socket pair, attached to a fresh
    /// coordinator.
    fn coordinator_with_shim(
        agent: AgentSoftware,
        version: &str,
        home: &Path,
    ) -> (
        SwitchCoordinator,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        coordinator_with_shim_at(agent, version, home, ConfigRoot::Home)
    }

    /// [`coordinator_with_shim`] for a shim whose root has `layout`.
    fn coordinator_with_shim_at(
        agent: AgentSoftware,
        version: &str,
        home: &Path,
        layout: ConfigRoot,
    ) -> (
        SwitchCoordinator,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ) {
        let key = ShimKey::generate();
        let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
        let root = home.to_path_buf();
        let shim_key = key.clone();
        let shim = tokio::spawn(async move {
            let mut writer = NativeLoginWriter::new(&root, SESSION, shim_key)?;
            let (reader, output) = shim_side.into_split();
            serve_shim_channel(reader, output, &mut writer).await
        });
        let (reader, writer) = proxy_side.into_split();
        let coordinator = SwitchCoordinator::default();
        assert!(!coordinator.attach(Arc::new(LineShimChannel::new(
            endpoint_at(agent, version, &key, layout),
            reader,
            writer,
        ))));
        (coordinator, shim)
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).expect("read")).expect("json")
    }

    /// ACS-M2, `substitution = "recorded"`: a session whose shim reported a
    /// version inside a row with a recorded intervention may be substituted;
    /// a version outside it, or a session without a shim, may not, and the
    /// answer names the version the shim reported.
    #[tokio::test]
    async fn only_a_reported_version_with_a_recorded_intervention_may_be_substituted() {
        let table: &'static StrategyTable = Box::leak(Box::new(
            StrategyTable::parse(&format!(
                "schema = \"{}\"\nmeasured = \"2026-11-03\"\n\
                 [[row]]\nagent = \"amp\"\nfirst = \"1.0.0\"\nlast = \"1.5.0\"\n\
                 pending_turn = \"M6\"\nnext_turn = \"M6\"\nretryable_status = 503\n\
                 spec = \"x\"\n\
                 intervention = {{ kind = \"blessing\", record = \"blessings/amp.md\" }}\n",
                ah_credentials::switch_strategy::STRATEGY_SCHEMA
            ))
            .expect("table"),
        ));
        for (version, recorded) in [("1.2.0", true), ("1.6.0", false)] {
            let coordinator = SwitchCoordinator::new(table, DEFAULT_SWITCH_DEADLINE);
            assert_eq!(
                coordinator.intervention_recorded(SESSION, AgentSoftware::Amp),
                Err(None),
                "no shim: no known version"
            );
            let key = ShimKey::generate();
            let (proxy_side, _shim_side) = tokio::net::UnixStream::pair().expect("pair");
            let (reader, writer) = proxy_side.into_split();
            coordinator.attach(Arc::new(LineShimChannel::new(
                endpoint(AgentSoftware::Amp, version, &key),
                reader,
                writer,
            )));
            let answer = coordinator.intervention_recorded(SESSION, AgentSoftware::Amp);
            if recorded {
                assert_eq!(answer, Ok(()), "{version} lies in the blessed range");
            } else {
                assert_eq!(
                    answer,
                    Err(Some(version.to_string())),
                    "{version} is outside it"
                );
            }
            assert_eq!(
                coordinator.intervention_recorded(SESSION, AgentSoftware::Codex),
                Err(Some(version.to_string())),
                "another agent's row is not this one's"
            );
        }
    }

    fn headers(account_id: &str) -> Vec<(String, String)> {
        vec![
            (
                "authorization".to_string(),
                "Bearer placeholder".to_string(),
            ),
            ("ChatGPT-Account-Id".to_string(), account_id.to_string()),
        ]
    }

    #[tokio::test]
    async fn opencode_switch_writes_the_login_answers_503_and_sees_it_adopted() {
        let home = tempfile::tempdir().expect("home");
        let auth = home.path().join(".local/share/opencode/auth.json");
        std::fs::create_dir_all(auth.parent().expect("dir")).expect("dir");
        std::fs::write(
            &auth,
            json!({"openai": {"type": "oauth", "accountId": "acct-a"},
                   "anthropic": {"type": "api", "key": "fake-key"}})
            .to_string(),
        )
        .expect("auth");
        let (coordinator, _shim) =
            coordinator_with_shim(AgentSoftware::Opencode, "1.19.0", home.path());

        let answer = coordinator
            .on_switch(
                SESSION,
                AgentSoftware::Opencode,
                "account-b",
                Some(&chatgpt("acct-b")),
                None,
                now(),
            )
            .await;
        let SwitchAnswer::Retryable(answer) = answer else {
            panic!("not M1: {answer:?}");
        };
        assert_eq!(answer.status, 503);
        let body: Value = serde_json::from_slice(&answer.body).expect("json");
        assert_eq!(body["error"]["code"], "server_unavailable");
        let stored = read_json(&auth);
        assert_eq!(stored["openai"]["accountId"], "acct-b");
        assert_eq!(stored["anthropic"]["key"], "fake-key");

        // A request without the identity header leaves the switch pending.
        assert_eq!(
            coordinator.observe_request(SESSION, &[("accept".into(), "*/*".into())], b"{}"),
            None
        );
        assert_eq!(
            coordinator.observe_request(SESSION, &headers("acct-b"), b"{}"),
            Some(Adoption::Adopted {
                account: "account-b".to_string()
            })
        );
        // Seen once.
        assert_eq!(
            coordinator.observe_request(SESSION, &headers("acct-b"), b"{}"),
            None
        );
        // The order and its verdict are counted once each, under the
        // session's agent.
        assert_eq!(
            coordinator.counts().outcomes,
            vec![
                ("opencode", ShimOutcome::Ordered, 1),
                ("opencode", ShimOutcome::Adopted, 1),
            ]
        );
    }

    #[tokio::test]
    async fn a_goose_retry_with_the_old_account_demotes_the_version_to_substitution() {
        let home = tempfile::tempdir().expect("home");
        let (coordinator, _shim) =
            coordinator_with_shim(AgentSoftware::Goose, "1.50.1", home.path());
        let answer = coordinator
            .on_switch(
                SESSION,
                AgentSoftware::Goose,
                "account-b",
                Some(&chatgpt("acct-b")),
                None,
                now(),
            )
            .await;
        assert!(matches!(
            answer,
            SwitchAnswer::Retryable(RetryableAnswer { status: 503, .. })
        ));
        let tokens = home.path().join(".config/goose/chatgpt_codex/tokens.json");
        assert_eq!(read_json(&tokens)["account_id"], "acct-b");

        assert_eq!(
            coordinator.observe_request(SESSION, &headers("acct-a"), b"{}"),
            Some(Adoption::NotAdopted {
                account: "account-b".to_string(),
                version: "1.50.1".to_string()
            })
        );
        // From then on that version is substituted, without an order.
        let before = std::fs::read(&tokens).expect("tokens");
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Goose,
                    "account-c",
                    Some(&chatgpt("acct-c")),
                    None,
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NotAdoptedBefore)
        );
        assert_eq!(std::fs::read(&tokens).expect("tokens"), before);
        assert_eq!(
            coordinator.counts().outcomes,
            vec![
                ("goose", ShimOutcome::Ordered, 1),
                (
                    "goose",
                    ShimOutcome::Substituted(SubstituteReason::NotAdoptedBefore),
                    1
                ),
                ("goose", ShimOutcome::NotAdopted, 1),
            ]
        );
    }

    #[test]
    fn switches_and_unshimmed_substitutions_are_counted_per_agent_and_reason() {
        let coordinator = SwitchCoordinator::default();
        assert_eq!(coordinator.counts(), SwitchCounts::default());
        coordinator.record_switch(AgentSoftware::Goose, SwitchReason::RateLimit);
        coordinator.record_switch(AgentSoftware::Goose, SwitchReason::RateLimit);
        coordinator.record_switch(AgentSoftware::Claude, SwitchReason::AccountUnhealthy);
        coordinator.record_switch(AgentSoftware::Goose, SwitchReason::KnownLimited);
        coordinator.substitute_without_shim(AgentSoftware::Goose);
        let counts = coordinator.counts();
        assert_eq!(
            counts.switches,
            vec![
                ("claude", SwitchReason::AccountUnhealthy, 1),
                ("goose", SwitchReason::RateLimit, 2),
                ("goose", SwitchReason::KnownLimited, 1),
            ]
        );
        assert_eq!(
            counts.outcomes,
            vec![(
                "goose",
                ShimOutcome::Substituted(SubstituteReason::NoShim),
                1
            )]
        );
        let (_, outcome, _) = counts.outcomes[0];
        assert_eq!(outcome.outcome(), "substituted");
        assert_eq!(outcome.reason(), Some("no_shim"));
        assert_eq!(ShimOutcome::Adopted.reason(), None);
        // The event spellings the switch counter shares.
        assert_eq!(
            [
                SwitchReason::RateLimit,
                SwitchReason::KnownLimited,
                SwitchReason::AccountUnhealthy,
                SwitchReason::AuthFailure,
                SwitchReason::AccountRemoved,
                SwitchReason::AccountInactive,
                SwitchReason::Operator,
            ]
            .map(SwitchReason::as_str),
            [
                "rate_limit",
                "known_limited",
                "account_unhealthy",
                "auth_failure",
                "account_removed",
                "account_inactive",
                "operator",
            ]
        );
    }

    /// Decision Q114: every `429` passed on to the agent is counted by the
    /// session's agent and a closed cause, sorted like the switches.
    #[test]
    fn limits_passed_on_are_counted_per_agent_and_cause() {
        let coordinator = SwitchCoordinator::default();
        coordinator.record_passed_on(AgentSoftware::Claude, PassOnCause::NoPermittedAlternate);
        coordinator.record_passed_on(AgentSoftware::Claude, PassOnCause::NoPermittedAlternate);
        coordinator.record_passed_on(AgentSoftware::Claude, PassOnCause::Named);
        coordinator.record_passed_on(AgentSoftware::Codex, PassOnCause::NotClassified);
        let counts = coordinator.counts();
        assert_eq!(
            counts.passed_on,
            vec![
                ("claude", PassOnCause::NoPermittedAlternate, 2),
                ("claude", PassOnCause::Named, 1),
                ("codex", PassOnCause::NotClassified, 1),
            ]
        );
        assert!(counts.switches.is_empty() && counts.outcomes.is_empty());
        assert_eq!(
            [
                PassOnCause::NoPermittedAlternate,
                PassOnCause::Named,
                PassOnCause::ReplayBound,
                PassOnCause::Detour,
                PassOnCause::NotClassified,
            ]
            .map(PassOnCause::as_str),
            [
                "no_permitted_alternate",
                "named",
                "replay_bound",
                "detour",
                "not_classified"
            ]
        );
    }

    fn claude_placeholder() -> PlaceholderDescriptor {
        PlaceholderDescriptor::ClaudeAiOauth {
            scopes: vec!["user:inference".to_string()],
            subscription_type: Some("max".to_string()),
            rate_limit_tier: None,
        }
    }

    fn grok_placeholder() -> PlaceholderDescriptor {
        PlaceholderDescriptor::GrokOidc {
            issuer: "https://auth.x.ai".to_string(),
            client_id: "fake-grok-client".to_string(),
        }
    }

    /// The M1′ agents, a measured version of each, the layout of their
    /// remote-mode login, the file it is in, and the token's place in it.
    fn m1_prime_agents() -> [(AgentSoftware, &'static str, ConfigRoot, &'static str); 2] {
        [
            (
                AgentSoftware::Claude,
                "2.1.300",
                ConfigRoot::ClaudeSecureStorage,
                ".credentials.json",
            ),
            (
                AgentSoftware::Grok,
                "1.0.52",
                ConfigRoot::GrokHome,
                "auth.json",
            ),
        ]
    }

    fn placeholder_of(agent: AgentSoftware) -> PlaceholderDescriptor {
        match agent {
            AgentSoftware::Claude => claude_placeholder(),
            _ => grok_placeholder(),
        }
    }

    /// The placeholder token the login file under `root` holds now.
    fn written_token(agent: AgentSoftware, path: &Path) -> String {
        let stored = read_json(path);
        let token = match agent {
            AgentSoftware::Claude => &stored["claudeAiOauth"]["accessToken"],
            _ => &stored["https://auth.x.ai::fake-grok-client"]["key"],
        };
        token.as_str().expect("token").to_string()
    }

    fn bearer(token: &str) -> Vec<(String, String)> {
        vec![("authorization".to_string(), format!("Bearer {token}"))]
    }

    /// Decision Q1 (M1′): a switched Claude Code or grok session with a shim
    /// gets its new login written by the shim, and its pending request is
    /// answered with the measured `401` body; the retry carrying the token
    /// the shim wrote is adopted.
    #[tokio::test]
    async fn claude_code_and_grok_are_switched_by_m1_prime_and_adopt_it() {
        for (agent, version, layout, file) in m1_prime_agents() {
            let root = tempfile::tempdir().expect("root");
            let (coordinator, _shim) =
                coordinator_with_shim_at(agent, version, root.path(), layout);
            let answer = coordinator
                .on_switch(
                    SESSION,
                    agent,
                    "account-b",
                    Some(&placeholder_of(agent)),
                    None,
                    now(),
                )
                .await;
            let SwitchAnswer::CredentialError(answer) = answer else {
                panic!("{agent:?}: not M1′: {answer:?}");
            };
            assert_eq!(answer.status, 401);
            assert_eq!(
                Some(answer.clone()),
                credential_error_answer(agent, 401),
                "the measured body"
            );
            let token = written_token(agent, &root.path().join(file));
            assert!(ah_credentials::held_placeholder::is_placeholder_token(
                &token
            ));
            assert_eq!(
                coordinator.observe_request(SESSION, &[("accept".into(), "*/*".into())], b"{}"),
                None,
                "a request without a bearer says nothing"
            );
            assert_eq!(
                coordinator.observe_request(SESSION, &bearer(&token), b"{}"),
                Some(Adoption::Adopted {
                    account: "account-b".to_string()
                }),
                "{agent:?}"
            );
        }
    }

    /// A shim whose `switched` answer waits for the test: the `401` of M1′
    /// must not be decided before it arrives.
    struct GatedShim {
        endpoint: ShimEndpoint,
        gate: tokio::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        ordered: std::sync::atomic::AtomicBool,
    }

    impl ShimChannel for GatedShim {
        fn endpoint(&self) -> &ShimEndpoint {
            &self.endpoint
        }
        fn order(
            &self,
            order: SwitchOrder,
        ) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>> {
            Box::pin(async move {
                self.ordered.store(true, std::sync::atomic::Ordering::SeqCst);
                if let Some(gate) = self.gate.lock().await.take() {
                    let _ = gate.await;
                }
                Ok(ShimMessage::Switched {
                    session: order.session,
                    generation: order.generation,
                    written: Vec::new(),
                })
            })
        }
    }

    /// The `401` is sent only after the shim's acknowledgement: until the
    /// shim answers `switched` the coordinator holds the request and has no
    /// answer at all; the acknowledgement turns it into the `401`.
    #[tokio::test]
    async fn the_401_waits_for_the_shims_acknowledgement() {
        for (agent, version, layout, _) in m1_prime_agents() {
            let (release, gate) = tokio::sync::oneshot::channel();
            let key = ShimKey::generate();
            let shim = Arc::new(GatedShim {
                endpoint: endpoint_at(agent, version, &key, layout),
                gate: tokio::sync::Mutex::new(Some(gate)),
                ordered: std::sync::atomic::AtomicBool::new(false),
            });
            let coordinator = Arc::new(SwitchCoordinator::new(
                StrategyTable::measured(),
                Duration::from_secs(10),
            ));
            coordinator.attach(shim.clone());
            let switching = tokio::spawn({
                let coordinator = Arc::clone(&coordinator);
                async move {
                    coordinator
                        .on_switch(
                            SESSION,
                            agent,
                            "account-b",
                            Some(&placeholder_of(agent)),
                            None,
                            now(),
                        )
                        .await
                }
            });
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(shim.ordered.load(std::sync::atomic::Ordering::SeqCst));
            assert!(
                !switching.is_finished(),
                "{agent:?}: no answer before the acknowledgement"
            );
            release.send(()).expect("release");
            let answer = switching.await.expect("switch");
            assert!(
                matches!(
                    answer,
                    SwitchAnswer::CredentialError(RetryableAnswer { status: 401, .. })
                ),
                "{agent:?}: {answer:?}"
            );
        }
    }

    /// Two requests pending on the old account meet the same switch (grok's
    /// turn and its title request): the second waits for the first's order,
    /// then gets the same 401 without a second order (the token the agent
    /// may be re-reading is not replaced), and the retry of either request
    /// is judged.
    #[tokio::test]
    async fn a_second_request_of_the_same_switch_is_answered_without_a_new_order() {
        for (agent, version, layout, file) in m1_prime_agents() {
            let root = tempfile::tempdir().expect("root");
            let (coordinator, _shim) =
                coordinator_with_shim_at(agent, version, root.path(), layout);
            let coordinator = Arc::new(coordinator);
            let placeholder = placeholder_of(agent);
            let turn_key = retry_fingerprint(&turn("cch=1"));
            let title_key = retry_fingerprint(&title());
            let (first, second) = tokio::join!(
                coordinator.on_switch(
                    SESSION,
                    agent,
                    "account-b",
                    Some(&placeholder),
                    Some(&turn_key),
                    now(),
                ),
                coordinator.on_switch(
                    SESSION,
                    agent,
                    "account-b",
                    Some(&placeholder),
                    Some(&title_key),
                    now(),
                ),
            );
            let answers = [first, second];
            let ordered = answers
                .iter()
                .filter(|answer| matches!(answer, SwitchAnswer::CredentialError(_)))
                .count();
            let reanswered = answers
                .iter()
                .filter(|answer| {
                    matches!(
                        answer,
                        SwitchAnswer::Reanswer {
                            credential_error: true,
                            answer: RetryableAnswer { status: 401, .. }
                        }
                    )
                })
                .count();
            assert_eq!((ordered, reanswered), (1, 1), "{agent:?}: {answers:?}");
            // The second answer is counted apart from the order.
            assert_eq!(
                coordinator.counts().outcomes,
                vec![
                    (agent.cli_arg(), ShimOutcome::Ordered, 1),
                    (agent.cli_arg(), ShimOutcome::Answered, 1),
                ],
                "{agent:?}"
            );
            let token = written_token(agent, &root.path().join(file));
            // One write: the second request reused the first's.
            assert_eq!(
                coordinator.shim(SESSION).expect("shim").generation.load(Ordering::SeqCst),
                1
            );
            // The title's retry is judged too.
            assert_eq!(
                coordinator.observe_request(SESSION, &bearer(&token), &title()),
                Some(Adoption::Adopted {
                    account: "account-b".to_string()
                })
            );
            // A switch to another account orders again.
            let other = coordinator
                .on_switch(
                    SESSION,
                    agent,
                    "account-c",
                    Some(&placeholder),
                    Some(&turn_key),
                    now(),
                )
                .await;
            assert!(
                matches!(other, SwitchAnswer::CredentialError(_)),
                "{other:?}"
            );
            assert_ne!(written_token(agent, &root.path().join(file)), token);
        }
    }

    /// Without the acknowledgement (no answer by the deadline, a failed
    /// channel, a refusal, an answer to another order) M1′ substitutes the
    /// request and never answers it with a `401`.
    #[tokio::test]
    async fn without_the_acknowledgement_m1_prime_substitutes_and_sends_no_401() {
        for (agent, version, layout, file) in m1_prime_agents() {
            for (fail, reason) in [
                (false, SubstituteReason::ShimDeadline),
                (true, SubstituteReason::ShimChannel),
            ] {
                let coordinator =
                    SwitchCoordinator::new(StrategyTable::measured(), Duration::from_millis(50));
                let key = ShimKey::generate();
                coordinator.attach(Arc::new(SilentShim {
                    endpoint: endpoint_at(agent, version, &key, layout),
                    fail,
                }));
                assert_eq!(
                    coordinator
                        .on_switch(
                            SESSION,
                            agent,
                            "b",
                            Some(&placeholder_of(agent)),
                            None,
                            now()
                        )
                        .await,
                    SwitchAnswer::Substitute(reason),
                    "{agent:?}"
                );
                assert_eq!(
                    coordinator.observe_request(SESSION, &bearer("x"), b"{}"),
                    None
                );
            }

            // A shim of another session refuses the order.
            let root = tempfile::tempdir().expect("root");
            let key = ShimKey::generate();
            let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
            let shim_root = root.path().to_path_buf();
            let shim_key = key.clone();
            let _shim = tokio::spawn(async move {
                let mut writer = NativeLoginWriter::new(&shim_root, "cs-another", shim_key)?;
                let (reader, output) = shim_side.into_split();
                serve_shim_channel(reader, output, &mut writer).await
            });
            let (reader, writer) = proxy_side.into_split();
            let coordinator = SwitchCoordinator::default();
            coordinator.attach(Arc::new(LineShimChannel::new(
                endpoint_at(agent, version, &key, layout),
                reader,
                writer,
            )));
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        agent,
                        "b",
                        Some(&placeholder_of(agent)),
                        None,
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::ShimFailed),
                "{agent:?}"
            );
            assert!(!root.path().join(file).exists(), "nothing written");

            // An acknowledgement of another order is none.
            let key = ShimKey::generate();
            let coordinator = SwitchCoordinator::default();
            coordinator.attach(Arc::new(MisansweringShim {
                endpoint: endpoint_at(agent, version, &key, layout),
            }));
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        agent,
                        "b",
                        Some(&placeholder_of(agent)),
                        None,
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::ShimFailed),
                "{agent:?}"
            );
        }
    }

    /// A shim that acknowledges an order other than the one sent.
    struct MisansweringShim {
        endpoint: ShimEndpoint,
    }

    impl ShimChannel for MisansweringShim {
        fn endpoint(&self) -> &ShimEndpoint {
            &self.endpoint
        }
        fn order(
            &self,
            order: SwitchOrder,
        ) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>> {
            Box::pin(async move {
                Ok(ShimMessage::Switched {
                    session: order.session,
                    generation: order.generation + 5,
                    written: Vec::new(),
                })
            })
        }
    }

    /// A turn request and a side request (a title request) of an agent, as
    /// JSON bodies; the turn's retry differs from it in its system prompt
    /// only (Claude Code signs each request there).
    fn turn(system: &str) -> Vec<u8> {
        json!({"model": "m", "system": system,
               "messages": [{"role": "user", "content": "hi"},
                            {"role": "user", "content": "do it"}]})
        .to_string()
        .into_bytes()
    }

    fn title() -> Vec<u8> {
        json!({"model": "m-small", "messages": [{"role": "user", "content": "title?"}]})
            .to_string()
            .into_bytes()
    }

    /// After M1′ only the agent's retry of the request the `401` answered
    /// decides: side requests (another fingerprint) leave the switch pending
    /// whatever token they carry; the retry with the token the shim wrote is
    /// adopted. A retry with another token is not adopted, and the version is
    /// substituted from then on (no order, no `401`). A `401` that met a side
    /// request the agent does not retry decides nothing and demotes nothing.
    #[tokio::test]
    async fn an_m1_prime_switch_is_judged_on_the_retry_of_the_answered_request() {
        for (agent, version, layout, file) in m1_prime_agents() {
            let root = tempfile::tempdir().expect("root");
            let (coordinator, _shim) =
                coordinator_with_shim_at(agent, version, root.path(), layout);
            let placeholder = placeholder_of(agent);
            let switch = |retry_of: String| {
                let coordinator = &coordinator;
                let placeholder = &placeholder;
                async move {
                    coordinator
                        .on_switch(
                            SESSION,
                            agent,
                            "account-b",
                            Some(placeholder),
                            Some(&retry_of),
                            now(),
                        )
                        .await
                }
            };
            let turn_key = retry_fingerprint(&turn("cch=1"));
            assert_eq!(turn_key, retry_fingerprint(&turn("cch=2")));
            assert_ne!(turn_key, retry_fingerprint(&title()));

            // Adopted on the turn's retry; side requests are ignored.
            assert!(matches!(
                switch(turn_key.clone()).await,
                SwitchAnswer::CredentialError(_)
            ));
            let token = written_token(agent, &root.path().join(file));
            assert_eq!(
                coordinator.observe_request(SESSION, &bearer("old-placeholder"), &title()),
                None
            );
            assert_eq!(
                coordinator.observe_request(SESSION, &bearer(&token), &title()),
                None
            );
            assert_eq!(
                coordinator.observe_request(SESSION, &bearer(&token), &turn("cch=2")),
                Some(Adoption::Adopted {
                    account: "account-b".to_string()
                })
            );

            // The 401 met a title request the agent does not retry: later
            // requests decide nothing, and the next switch is M1′ again.
            let title_key = retry_fingerprint(&title());
            assert!(matches!(
                switch(title_key.clone()).await,
                SwitchAnswer::CredentialError(_)
            ));
            for _ in 0..5 {
                assert_eq!(
                    coordinator.observe_request(SESSION, &bearer("old-placeholder"), &turn("x")),
                    None
                );
            }

            // Not adopted: the retry carries another token than the one the
            // shim wrote (here the first switch's). The undecided switch to
            // the same account is still pending, so this request is answered
            // as it was, without a new order.
            assert!(matches!(
                switch(turn_key.clone()).await,
                SwitchAnswer::Reanswer {
                    credential_error: true,
                    ..
                }
            ));
            assert_eq!(
                coordinator.observe_request(SESSION, &bearer(&token), &turn("cch=3")),
                Some(Adoption::NotAdopted {
                    account: "account-b".to_string(),
                    version: version.to_string(),
                }),
                "{agent:?}"
            );
            let before = std::fs::read(root.path().join(file)).expect("login");
            assert_eq!(
                switch(turn_key).await,
                SwitchAnswer::Substitute(SubstituteReason::NotAdoptedBefore)
            );
            assert_eq!(
                std::fs::read(root.path().join(file)).expect("login"),
                before
            );
        }
    }

    /// A shim that answers its orders as scripted, in order: `true`
    /// acknowledges the order (`switched`), `false` refuses it.
    struct ScriptedShim {
        endpoint: ShimEndpoint,
        answers: std::sync::Mutex<std::collections::VecDeque<bool>>,
    }

    impl ShimChannel for ScriptedShim {
        fn endpoint(&self) -> &ShimEndpoint {
            &self.endpoint
        }
        fn order(
            &self,
            order: SwitchOrder,
        ) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>> {
            let acknowledge = lock(&self.answers).pop_front().unwrap_or(false);
            Box::pin(async move {
                Ok(if acknowledge {
                    ShimMessage::Switched {
                        session: order.session,
                        generation: order.generation,
                        written: Vec::new(),
                    }
                } else {
                    ShimMessage::Failed {
                        session: order.session,
                        generation: order.generation,
                        reason: "io: refused".to_string(),
                    }
                })
            })
        }
    }

    /// An acknowledgement answers only the switch it was given for: once a
    /// later order replaced the login file (even one the shim refused or
    /// did not answer, which may have written part of it), a switch back to
    /// the first account orders again and its `401` waits for that new
    /// acknowledgement, never reusing the old one (`Reanswer`).
    #[tokio::test]
    async fn a_stale_acknowledgement_never_answers_a_later_switch() {
        for (agent, version, layout, _) in m1_prime_agents() {
            let key = ShimKey::generate();
            let coordinator = SwitchCoordinator::default();
            coordinator.attach(Arc::new(ScriptedShim {
                endpoint: endpoint_at(agent, version, &key, layout),
                answers: std::sync::Mutex::new([true, false, false].into()),
            }));
            let placeholder = placeholder_of(agent);
            // The 401 met a side request the agent does not retry: the
            // switch to B stays undecided.
            let title_key = retry_fingerprint(&title());
            let switch = |account: &'static str| {
                let coordinator = &coordinator;
                let placeholder = &placeholder;
                let title_key = &title_key;
                async move {
                    coordinator
                        .on_switch(
                            SESSION,
                            agent,
                            account,
                            Some(placeholder),
                            Some(title_key),
                            now(),
                        )
                        .await
                }
            };
            assert!(matches!(
                switch("account-b").await,
                SwitchAnswer::CredentialError(_)
            ));
            assert_eq!(
                switch("account-c").await,
                SwitchAnswer::Substitute(SubstituteReason::ShimFailed),
                "{agent:?}"
            );
            // Back to B: a new order, which the shim refuses, so no 401.
            assert_eq!(
                switch("account-b").await,
                SwitchAnswer::Substitute(SubstituteReason::ShimFailed),
                "{agent:?}: a stale acknowledgement answered the switch"
            );
            assert_eq!(
                coordinator.shim(SESSION).expect("shim").generation.load(Ordering::SeqCst),
                3
            );
        }
    }

    /// Sessions on the same Claude Code placeholder share its secure-storage
    /// directory (decision Q43 of
    /// `specs/Remote-LLM-Proxy-Placeholder-Logins.md`), so another
    /// session's switch or launch may replace the login this session's
    /// order wrote before its agent re-reads it. A retry carrying such a
    /// login re-read the file: it is adopted, and the version is not
    /// demoted. A retry still carrying the login the agent presented before
    /// the switch is not adopted.
    #[tokio::test]
    async fn a_login_another_writer_put_in_the_file_is_no_evidence_against_adoption() {
        for (agent, version, layout, _) in m1_prime_agents() {
            for (retry_token, adopted) in
                [("another-sessions-login", true), ("launch-login", false)]
            {
                let root = tempfile::tempdir().expect("root");
                let (coordinator, _shim) =
                    coordinator_with_shim_at(agent, version, root.path(), layout);
                let placeholder = placeholder_of(agent);
                let turn_key = retry_fingerprint(&turn("cch=1"));
                // The turn, before the switch, on the launch's login.
                assert_eq!(
                    coordinator.observe_request(SESSION, &bearer("launch-login"), &turn("cch=1")),
                    None
                );
                assert!(matches!(
                    coordinator
                        .on_switch(
                            SESSION,
                            agent,
                            "account-b",
                            Some(&placeholder),
                            Some(&turn_key),
                            now(),
                        )
                        .await,
                    SwitchAnswer::CredentialError(_)
                ));
                let expected = if adopted {
                    Adoption::Adopted {
                        account: "account-b".to_string(),
                    }
                } else {
                    Adoption::NotAdopted {
                        account: "account-b".to_string(),
                        version: version.to_string(),
                    }
                };
                assert_eq!(
                    coordinator.observe_request(SESSION, &bearer(retry_token), &turn("cch=2")),
                    Some(expected),
                    "{agent:?} {retry_token}"
                );
                let next = coordinator
                    .on_switch(
                        SESSION,
                        agent,
                        "account-c",
                        Some(&placeholder),
                        Some(&turn_key),
                        now(),
                    )
                    .await;
                if adopted {
                    assert!(
                        matches!(next, SwitchAnswer::CredentialError(_)),
                        "{agent:?}: {next:?}"
                    );
                } else {
                    assert_eq!(
                        next,
                        SwitchAnswer::Substitute(SubstituteReason::NotAdoptedBefore)
                    );
                }
            }
        }
    }

    /// Claude Code and grok versions outside the measured ranges, or a
    /// layout without their login, are substituted without an order: no
    /// `401` and nothing written.
    #[tokio::test]
    async fn unmeasured_claude_code_and_grok_versions_get_no_401() {
        for (agent, version, layout) in [
            (
                AgentSoftware::Claude,
                "2.1.317",
                ConfigRoot::ClaudeSecureStorage,
            ),
            (
                AgentSoftware::Claude,
                "2.1.139",
                ConfigRoot::ClaudeSecureStorage,
            ),
            (AgentSoftware::Grok, "1.0.70", ConfigRoot::GrokHome),
            (AgentSoftware::Grok, "0.2.81", ConfigRoot::GrokHome),
        ] {
            let root = tempfile::tempdir().expect("root");
            let (coordinator, _shim) =
                coordinator_with_shim_at(agent, version, root.path(), layout);
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        agent,
                        "b",
                        Some(&placeholder_of(agent)),
                        None,
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::Strategy),
                "{agent:?} {version}"
            );
            assert_eq!(std::fs::read_dir(root.path()).expect("root").count(), 0);
        }
        // A measured version whose shim is rooted where its login is not.
        for (agent, version, layout) in [
            (AgentSoftware::Claude, "2.1.300", ConfigRoot::GoosePathRoot),
            (
                AgentSoftware::Grok,
                "1.0.52",
                ConfigRoot::ClaudeSecureStorage,
            ),
        ] {
            let root = tempfile::tempdir().expect("root");
            let (coordinator, _shim) =
                coordinator_with_shim_at(agent, version, root.path(), layout);
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        agent,
                        "b",
                        Some(&placeholder_of(agent)),
                        None,
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin),
                "{agent:?}"
            );
            // Another agent's placeholder has no login of this agent.
            assert_eq!(
                coordinator
                    .on_switch(SESSION, agent, "b", Some(&chatgpt("acct-b")), None, now())
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin)
            );
            assert_eq!(std::fs::read_dir(root.path()).expect("root").count(), 0);
        }
    }

    #[tokio::test]
    async fn substitution_agents_and_unmeasured_versions_are_not_ordered() {
        for (agent, version) in [
            (AgentSoftware::Codex, "0.162.1"),
            (AgentSoftware::Gemini, "0.64.0"),
            (AgentSoftware::AntiGravity, "1.4.7"),
            (AgentSoftware::CursorCli, "2026.10.14-941492e"),
            (AgentSoftware::Opencode, "1.20.0"),
            (AgentSoftware::Goose, "1.45.0"),
        ] {
            let home = tempfile::tempdir().expect("home");
            let (coordinator, _shim) = coordinator_with_shim(agent, version, home.path());
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        agent,
                        "account-b",
                        Some(&chatgpt("acct-b")),
                        None,
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(SubstituteReason::Strategy),
                "{agent:?} {version}"
            );
            assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
        }
    }

    #[tokio::test]
    async fn without_a_shim_or_an_observable_identity_the_request_is_substituted() {
        let coordinator = SwitchCoordinator::default();
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Opencode,
                    "b",
                    Some(&chatgpt("acct-b")),
                    None,
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NoShim)
        );
        let home = tempfile::tempdir().expect("home");
        let (coordinator, _shim) =
            coordinator_with_shim(AgentSoftware::Opencode, "1.19.0", home.path());
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Goose,
                    "b",
                    Some(&chatgpt("acct-b")),
                    None,
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::AgentMismatch)
        );
        assert_eq!(
            coordinator
                .on_switch(SESSION, AgentSoftware::Opencode, "b", None, None, now())
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NoNativeLogin)
        );
        let anonymous = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None,
        };
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Opencode,
                    "b",
                    Some(&anonymous),
                    None,
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::NoIdentity)
        );
        assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
        assert!(coordinator.detach(SESSION));
        assert!(!coordinator.has_shim(SESSION));
    }

    /// A shim that never answers, or one whose channel fails.
    struct SilentShim {
        endpoint: ShimEndpoint,
        fail: bool,
    }

    impl ShimChannel for SilentShim {
        fn endpoint(&self) -> &ShimEndpoint {
            &self.endpoint
        }
        fn order(
            &self,
            _order: SwitchOrder,
        ) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>> {
            let fail = self.fail;
            Box::pin(async move {
                if fail {
                    return Err(ShimChannelError::Io(std::io::Error::other("closed")));
                }
                futures::future::pending().await
            })
        }
    }

    /// A link that ends detaches only its own channel: a newer channel of
    /// the session that replaced it stays attached.
    #[test]
    fn a_replaced_channel_detaches_nothing() {
        let coordinator = SwitchCoordinator::default();
        let key = ShimKey::generate();
        let older: SharedShimChannel = Arc::new(SilentShim {
            endpoint: endpoint(AgentSoftware::Goose, "1.50.1", &key),
            fail: false,
        });
        let newer: SharedShimChannel = Arc::new(SilentShim {
            endpoint: endpoint(AgentSoftware::Goose, "1.50.1", &key),
            fail: false,
        });
        assert!(!coordinator.attach(Arc::clone(&older)));
        assert!(coordinator.attach(Arc::clone(&newer)));
        assert!(!coordinator.detach_channel(SESSION, &older));
        assert!(coordinator.has_shim(SESSION));
        assert!(coordinator.detach_channel(SESSION, &newer));
        assert!(!coordinator.has_shim(SESSION));
        assert!(!coordinator.detach_channel(SESSION, &newer));
    }

    #[tokio::test]
    async fn a_shim_that_fails_or_misses_the_deadline_is_substituted() {
        for (fail, reason) in [
            (false, SubstituteReason::ShimDeadline),
            (true, SubstituteReason::ShimChannel),
        ] {
            let coordinator =
                SwitchCoordinator::new(StrategyTable::measured(), Duration::from_millis(50));
            let key = ShimKey::generate();
            coordinator.attach(Arc::new(SilentShim {
                endpoint: endpoint(AgentSoftware::Opencode, "1.19.0", &key),
                fail,
            }));
            assert_eq!(
                coordinator
                    .on_switch(
                        SESSION,
                        AgentSoftware::Opencode,
                        "b",
                        Some(&chatgpt("acct-b")),
                        None,
                        now()
                    )
                    .await,
                SwitchAnswer::Substitute(reason)
            );
            // Nothing awaits adoption after a failed order.
            assert_eq!(
                coordinator.observe_request(SESSION, &headers("acct-a"), b"{}"),
                None
            );
        }
    }

    #[tokio::test]
    async fn a_refusing_shim_is_substituted() {
        // The shim serves another session: it refuses the order.
        let home = tempfile::tempdir().expect("home");
        let key = ShimKey::generate();
        let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
        let root = home.path().to_path_buf();
        let shim_key = key.clone();
        let _shim = tokio::spawn(async move {
            let mut writer = NativeLoginWriter::new(&root, "cs-another", shim_key)?;
            let (reader, output) = shim_side.into_split();
            serve_shim_channel(reader, output, &mut writer).await
        });
        let (reader, writer) = proxy_side.into_split();
        let coordinator = SwitchCoordinator::default();
        coordinator.attach(Arc::new(LineShimChannel::new(
            endpoint(AgentSoftware::Opencode, "1.19.0", &key),
            reader,
            writer,
        )));
        assert_eq!(
            coordinator
                .on_switch(
                    SESSION,
                    AgentSoftware::Opencode,
                    "b",
                    Some(&chatgpt("acct-b")),
                    None,
                    now()
                )
                .await,
            SwitchAnswer::Substitute(SubstituteReason::ShimFailed)
        );
        assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
    }
}

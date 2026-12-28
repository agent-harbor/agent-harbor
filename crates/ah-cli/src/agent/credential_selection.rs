// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential selection strategies for multi-account management.
//!
//! This module implements M9 of the Credentials Management spec:
//! - Strategy 1: Session Round-Robin - cycles through active accounts
//! - Strategy 2: Highest-Limit Selection - picks account with most remaining quota
//!
//! These strategies operate at session creation time (in `ah-cli`) to select which
//! credential account to use. They complement the M5 account resolution priority chain.
//!
//! Strategy 3 (On-the-fly Proxy Switching) is implemented in `llm-api-proxy`.

use ah_credentials::config::{ConfiguredAccount, EffectiveRepoLlmPolicy};
use ah_credentials::{
    Account, AccountCandidate, AccountLimits, AccountRegistry, AdmissionInputs, AgentSoftware,
    CredentialsConfig, LaunchClass, LimitSnapshotSource, LiveSessionCounts, SelectionStrategy,
    SlotAdmission, advance_and_save, candidates_with_live_counts, filter_candidates_by_repo_policy,
    load_rotation_state, reset_ordering_decided_admitted,
    select_assignments_admitted_with_repo_policy,
};
use anyhow::{Context, Result};
use chrono::Utc;
use tracing::{debug, info, warn};

/// Result of credential selection.
#[derive(Debug, Clone)]
pub struct SelectedCredential {
    /// The selected account.
    pub account: Account,
    /// Reason for selection (for logging/debugging).
    pub reason: SelectionReason,
}

/// Reason why an account was selected.
#[derive(Debug, Clone)]
pub enum SelectionReason {
    /// Only one active account available.
    OnlyAccount,
    /// Selected via round-robin rotation.
    RoundRobin { index: usize, total: usize },
    /// Selected for having the highest remaining limit.
    HighestLimit { remaining: u64 },
    /// Fallback to round-robin because no limit data was available.
    FallbackRoundRobin { index: usize, total: usize },
    /// Fallback to most-recently-used when strategies don't apply.
    MostRecentlyUsed,
    /// Selected via the scored-policy strategy (`SelectionStrategy::Balanced`).
    /// Surfaces the score relative to the runner-up so the operator can
    /// see how confident the pick was; `runner_up_score` is `None` when
    /// the policy was unanimous (single eligible candidate).
    ///
    /// `reset_ordering_decided` is the decision reason of `MAS-AREQ7`: the
    /// weekly reset ordering (the overdue boost) changed the choice, as the
    /// proxy host's decision record says for the same fixture
    /// ([`ah_credentials::reset_ordering_decided`]).
    ///
    /// `admission` is how the account passed the five-hour admission stage
    /// (`MAS-INV1` stage 2): admitted by the gate, or the gate unavailable and
    /// the shipped cap applied.
    Policy {
        score: f64,
        runner_up_score: Option<f64>,
        reset_ordering_decided: bool,
        admission: Option<SlotAdmission>,
    },
    /// One slot of a launch of several sessions at once (the `ah review
    /// codebase` fan-out, [`select_credentials_for_slots`]) placed by the
    /// scored selection among the accounts with room, the slots placed before
    /// it counted live. `slot` is its index; `admission` is how the account
    /// passed the admission stage, as for [`SelectionReason::Policy`].
    Slot {
        slot: usize,
        admission: Option<SlotAdmission>,
    },
    /// No account passed the five-hour admission gate, and an interactive
    /// launch is never refused: the account with the lowest gate load was
    /// chosen (`five_hour_override`, `specs/Credentials-Management.md`
    /// § Five-hour admission). `admission` carries the overshoot, the shared
    /// sessions and the eta its warning reports.
    FiveHourOverride { admission: SlotAdmission },
    /// No account could take the launch within its concurrency bound (the
    /// configured cap while its gate decides, the smaller of it and 2 while
    /// the gate is unavailable), none was refused by the gate, and an
    /// interactive launch is never refused: it goes above the bound of the
    /// account [`ah_credentials::bound_exhausted_outcome`] chose
    /// (`cap_override`, the reasoned override of the fail-safe cap).
    /// `admission` carries the live sessions and the bound its warning
    /// reports.
    CapOverride { admission: SlotAdmission },
    /// The scored-policy strategy excluded every candidate (back-off,
    /// concurrency cap, etc.) and we fell back to most-recently-used to
    /// keep the launcher functional. Surfaced as its own reason so
    /// operators can distinguish "policy was happy with the choice" from
    /// "policy gave up and we picked the least-bad option".
    PolicyFallbackMostRecentlyUsed,
    /// Every candidate account is known to be at a limit (FC10): the one
    /// whose limit lifts first was chosen, so that a launch which must start
    /// anyway waits the least. `until` is when its limit lifts.
    AllAtLimit { until: chrono::DateTime<Utc> },
}

/// The gate's name in a selection reason: the window that gated the slot
/// (`MAS-INV31`, `MAS-AREQ9`).
fn admission_gate_name(window: ah_credentials::admission::GatingWindow) -> &'static str {
    match window {
        ah_credentials::admission::GatingWindow::FiveHour => "five-hour",
        ah_credentials::admission::GatingWindow::Weekly => "weekly",
    }
}

/// How a slot passed the admission stage, as a selection reason's
/// `, <gate> admission ...` clause (nothing for an override, whose reason
/// says it, or for no admission stage).
fn write_admission(
    f: &mut std::fmt::Formatter<'_>,
    admission: Option<&SlotAdmission>,
) -> std::fmt::Result {
    match admission {
        Some(SlotAdmission::Admitted { load, window }) => write!(
            f,
            ", {} admission passed at load {load:.2}",
            admission_gate_name(*window)
        ),
        Some(SlotAdmission::Unavailable { why, window }) => write!(
            f,
            ", {} admission unavailable ({}): the concurrency cap applied",
            admission_gate_name(*window),
            why.as_str()
        ),
        Some(SlotAdmission::Overridden { .. } | SlotAdmission::CapOverridden { .. }) | None => {
            Ok(())
        }
    }
}

impl std::fmt::Display for SelectionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SelectionReason::OnlyAccount => write!(f, "only active account"),
            SelectionReason::RoundRobin { index, total } => {
                write!(f, "round-robin ({}/{})", index + 1, total)
            }
            SelectionReason::HighestLimit { remaining } => {
                write!(f, "highest limit ({} remaining)", remaining)
            }
            SelectionReason::FallbackRoundRobin { index, total } => {
                write!(f, "fallback round-robin ({}/{})", index + 1, total)
            }
            SelectionReason::MostRecentlyUsed => write!(f, "most recently used"),
            SelectionReason::Policy {
                score,
                runner_up_score,
                reset_ordering_decided,
                admission,
            } => {
                match runner_up_score {
                    Some(runner) => {
                        write!(f, "scored-policy (score {score:.2}, runner-up {runner:.2}")?
                    }
                    None => write!(f, "scored-policy (score {score:.2}, sole candidate")?,
                }
                if *reset_ordering_decided {
                    write!(f, ", decided by the weekly reset ordering")?;
                }
                write_admission(f, admission.as_ref())?;
                write!(f, ")")
            }
            SelectionReason::Slot { slot, admission } => {
                write!(f, "scored-policy slot {}", slot + 1)?;
                if admission.is_some() {
                    write!(f, " (")?;
                    write_admission(f, admission.as_ref())?;
                    write!(f, ")")?;
                }
                Ok(())
            }
            SelectionReason::FiveHourOverride { admission } => write!(
                f,
                "{}: {}",
                admission.as_str(),
                admission.warning().unwrap_or_else(|| admission.as_str().to_string())
            ),
            SelectionReason::CapOverride { admission } => write!(
                f,
                "cap_override: {}",
                admission.warning().unwrap_or_else(|| admission.as_str().to_string())
            ),
            SelectionReason::PolicyFallbackMostRecentlyUsed => {
                write!(
                    f,
                    "scored-policy excluded every account; fell back to most-recently-used"
                )
            }
            SelectionReason::AllAtLimit { until } => write!(
                f,
                "every account is at a usage limit; this one's lifts first, at {}",
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        }
    }
}

/// A launch of a non-interactive class that no account admits
/// (`specs/Credentials-Management.md` § Five-hour admission, "When no account
/// passes"): the launcher's `Wait { eta, cause }`. The caller (the scheduler)
/// queues the launch and retries it at `eta`; it is never dropped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "no {agent} account can take another session now (its admission gate or its concurrency \
     cap); wait until {eta} ({cause})"
)]
pub struct AdmissionDeferredError {
    /// The agent's CLI name.
    pub agent: String,
    /// The earliest an account would admit the launch.
    pub eta: chrono::DateTime<Utc>,
    /// The account that eta belongs to.
    pub eta_account: String,
    /// Why (`five_hour_admission`, `weekly_admission` or `concurrency_cap`).
    pub cause: &'static str,
}

/// Select an account based on the configured strategy.
///
/// This function implements the M9 selection strategies:
/// - `Default`: Use the most recently used account (existing M5 behavior)
/// - `RoundRobin`: Cycle through active accounts in order
/// - `HighestLimit`: Pick the account with the largest remaining quota
///
/// # Arguments
/// * `config` - Credentials configuration containing the strategy setting
/// * `agent` - The agent type to select credentials for
/// * `active_accounts` - List of active accounts for this agent (pre-filtered)
/// * `limits` - The accounts' usage windows (the account limits store in
///   production; `specs/Account-Limits-Dashboard.md`, milestone AL9)
///
/// # Returns
/// The selected credential and the reason for selection.
pub async fn select_credential(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    limits: &dyn LimitSnapshotSource,
) -> Result<SelectedCredential> {
    select_credential_with_repo_policy(config, agent, active_accounts, None, limits).await
}

/// [`select_credential`] constrained by the session's repository LLM policy
/// (`RAR-AREQ4`).
///
/// With a policy, the active accounts are filtered by
/// $\text{AllowedProviders}(S) \cap \text{AllowedAccounts}(S)$ **before** any
/// strategy dispatch — before the single-account `OnlyAccount` shortcut and
/// before the scored policy's `PolicyFallbackMostRecentlyUsed` fallback — so
/// neither can pick an excluded account. When every active account is
/// excluded, selection fails closed with
/// [`ah_credentials::NoPermittedAccountError`] (never an excluded account, never
/// ambient credentials).
///
/// Among the permitted accounts, `preferred-accounts` rank first: the
/// single-account strategies (`Default`, `RoundRobin`, `HighestLimit`) run over
/// the best preferred tier present, and the scored strategy (`Auto`) ranks by
/// tier before score so a preferred account that is backed off or at its cap
/// yields to the next tier rather than being skipped silently.
pub async fn select_credential_with_repo_policy(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    limits: &dyn LimitSnapshotSource,
) -> Result<SelectedCredential> {
    select_credential_with_load(
        config,
        agent,
        active_accounts,
        repo_policy,
        &LiveSessionCounts::new(),
        limits,
    )
    .await
}

/// [`select_credential_with_repo_policy`] with the live per-account session
/// counts of the daemon session registry (`RAR4`): the scored strategy
/// (`SelectionStrategy::Balanced`) weighs each candidate by its real load — the
/// rolling-cap risk term and the per-account concurrency cap — instead of
/// assuming no other session runs on it. `limits` gives the accounts' usage
/// windows, which the scored and highest-limit strategies read.
pub async fn select_credential_with_load(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    live_session_counts: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
) -> Result<SelectedCredential> {
    select_credential_with_admission(
        config,
        agent,
        active_accounts,
        repo_policy,
        live_session_counts,
        limits,
        LaunchClass::Interactive,
    )
    .await
}

/// [`select_credential_with_load`] for a launch of `launch_class`. The scored
/// strategy runs the five-hour admission stage of the selection library
/// ([`ah_credentials::select_assignments_admitted_with_repo_policy`], the
/// entry point the remote proxy host calls too): when no account passes, an
/// interactive launch proceeds on the lowest-load account
/// ([`SelectionReason::FiveHourOverride`]) and any other launch fails with
/// [`AdmissionDeferredError`], the scheduler's `Wait`.
///
/// Every strategy is bounded by that stage and by the fail-safe cap: the
/// `default`, `round-robin` and `highest-limit` strategies, their
/// single-account shortcut and their every-account-at-its-limit choice bind
/// a new session only to an account below its concurrency bound
/// ([`ah_credentials::new_binding_bound`]) that the gate did not refuse; with
/// none, the launch ends as the scored strategy's does (the gate's override
/// or wait, else [`ah_credentials::bound_exhausted_outcome`]:
/// [`SelectionReason::CapOverride`] or a `concurrency_cap` wait).
pub async fn select_credential_with_admission(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    live_session_counts: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
    launch_class: LaunchClass,
) -> Result<SelectedCredential> {
    if active_accounts.is_empty() {
        anyhow::bail!("No active accounts available for {:?}", agent);
    }
    let (permitted, held) = permitted_and_held(agent, active_accounts, repo_policy, limits)?;
    // Every strategy runs the scored selection's admission stage, and no
    // strategy, shortcut or fallback binds a new session past it: never to an
    // account at its concurrency bound, never to one the gate refused (the
    // fail-safe cap holds at every binding path; the manager's direction of
    // 2026-11-17, `specs/Credentials-Management.md` § Five-hour admission,
    // "Every binding path"). The scored strategy decides every case itself,
    // the lone account and the every-account-at-its-limit choice included.
    if config.selection_strategy == SelectionStrategy::Balanced {
        return select_via_policy(
            config,
            agent,
            &permitted,
            &held,
            repo_policy,
            live_session_counts,
            limits,
            launch_class,
        )
        .await;
    }
    let run = ScoredRun::new(
        config,
        agent,
        &permitted,
        &held,
        repo_policy,
        live_session_counts,
        limits,
        launch_class,
        1,
    )
    .await?;

    // The other strategies order only the permitted accounts with room for a
    // new session. With none (every one at its bound, refused by the gate,
    // or held at a limit, FC10), the launch ends as the scored strategy's
    // does: the held account below its bound whose limit lifts first
    // (`AllAtLimit`), the gate's override or wait when it refused, and
    // otherwise the outcome of `OD-25` (`cap_override` or a `concurrency_cap`
    // wait).
    let with_room: Vec<Account> =
        permitted.iter().filter(|account| run.may_bind(account)).cloned().collect();
    if with_room.is_empty() {
        return decide_scored(&run, agent, &permitted, &held, repo_policy, limits);
    }
    if permitted.len() == 1 {
        let account = with_room[0].clone();
        debug!(
            account = %account.name,
            agent = %agent.cli_arg(),
            "Single permitted active account, using directly"
        );
        return Ok(SelectedCredential {
            account,
            reason: SelectionReason::OnlyAccount,
        });
    }

    // Multiple accounts: the strategy runs over the best preferred tier
    // among those with room, so a preferred account at its bound yields to
    // the next tier.
    let tier = best_preferred_tier(&with_room, repo_policy);
    match config.selection_strategy {
        SelectionStrategy::RoundRobin => select_round_robin(config, agent, &tier).await,
        SelectionStrategy::HighestLimit => select_highest_limit(config, agent, &tier, limits).await,
        SelectionStrategy::Default | SelectionStrategy::Balanced => {
            select_most_recently_used(&tier)
        }
    }
}

/// [`select_credential_with_admission`] for a launch of `slots` sessions at
/// once (the `ah review codebase` fan-out, one session per reviewer), under
/// the scored strategy whatever `config` names: the same admission-aware
/// selection library, asked for `slots` slots
/// ([`ah_credentials::select_assignments_admitted_with_repo_policy`]). It
/// places the slots one at a time, and each placed slot joins the live set
/// before the next is tested (`specs/Credentials-Management.md` § Five-hour
/// admission, "Several slots"), so each account's concurrency bound and its
/// gate count the slots placed before it, and the slots spread over the
/// accounts with room. No slot is bound to an account at its bound or to one
/// the gate refused (`MAS-INV2`, `MAS-INV32`), except by the override of an
/// interactive launch that nothing admits (logged at WARN).
///
/// When the library places no more slots (every account it could still take
/// is at its bound, or every account is held at a limit), each remaining slot
/// is chosen as one more launch of `launch_class`, every slot placed so far
/// counted live: [`select_credential_with_admission`], with its fallbacks
/// and the outcome of `OD-25` (an interactive launch goes above a bound only
/// by the logged `cap_override`; any other launch waits, and the wait fails
/// the whole call with [`AdmissionDeferredError`], as does the gate's wait).
///
/// Returns one choice per slot, in slot order; none for `slots == 0`.
#[allow(clippy::too_many_arguments)]
pub async fn select_credentials_for_slots(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    live_session_counts: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
    launch_class: LaunchClass,
    slots: usize,
) -> Result<Vec<SelectedCredential>> {
    if slots == 0 {
        return Ok(Vec::new());
    }
    if active_accounts.is_empty() {
        anyhow::bail!("No active accounts available for {:?}", agent);
    }
    let mut config = config.clone();
    config.selection_strategy = SelectionStrategy::Balanced;
    let (permitted, held) = permitted_and_held(agent, active_accounts, repo_policy, limits)?;
    let run = ScoredRun::new(
        &config,
        agent,
        &permitted,
        &held,
        repo_policy,
        live_session_counts,
        limits,
        launch_class,
        slots,
    )
    .await?;
    if let Some(wait) = &run.selection.deferred {
        return Err(admission_wait_error(agent, launch_class, run.now, wait));
    }

    // The slots the library placed, in slot order. With the admission stage
    // every placed slot has its admission outcome, index-aligned.
    let mut live = live_session_counts.clone();
    let mut chosen = Vec::with_capacity(slots);
    for (index, assignment) in run.selection.assignments.iter().enumerate() {
        let account = permitted
            .iter()
            .find(|account| account.name == assignment.account_name)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "policy returned unknown account {} not in candidate list",
                    assignment.account_name
                )
            })?;
        let admission = run.selection.admissions.get(index).copied();
        let reason = match admission {
            Some(overridden @ SlotAdmission::Overridden { .. }) => {
                warn!(
                    account = %account.name,
                    agent = %agent.cli_arg(),
                    slot = assignment.slot,
                    admission = overridden.as_str(),
                    warning = %overridden.warning().unwrap_or_default(),
                    "No account passes the admission gate; launching on the lowest-load account \
                     (overriding)"
                );
                SelectionReason::FiveHourOverride {
                    admission: overridden,
                }
            }
            admission => SelectionReason::Slot {
                slot: assignment.slot,
                admission,
            },
        };
        *live.entry(account.name.clone()).or_insert(0) += 1;
        chosen.push(SelectedCredential { account, reason });
    }

    // The library placed no more: each remaining slot is one more launch of
    // the class, with every slot placed before it live on its account.
    while chosen.len() < slots {
        let selected = select_credential_with_admission(
            &config,
            agent,
            active_accounts,
            repo_policy,
            &live,
            limits,
            launch_class,
        )
        .await?;
        *live.entry(selected.account.name.clone()).or_insert(0) += 1;
        chosen.push(selected);
    }
    info!(
        agent = %agent.cli_arg(),
        slots,
        placed_by_the_scored_selection = run.selection.assignments.len(),
        "Selected an account for each slot"
    );
    Ok(chosen)
}

/// The accounts of `active_accounts` a launch may choose among, split into
/// those not known to be at a limit and those that are (FC10): the
/// repository policy's filter first (`RAR-AREQ4`, failing closed with
/// [`ah_credentials::NoPermittedAccountError`]), then the held partition.
/// Every strategy and the multi-slot selection start from it.
fn permitted_and_held(
    agent: &AgentSoftware,
    active_accounts: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    limits: &dyn LimitSnapshotSource,
) -> Result<(Vec<Account>, Vec<Account>)> {
    let permitted: Vec<Account> = match repo_policy {
        Some(policy) => {
            let candidates: Vec<AccountCandidate> = active_accounts
                .iter()
                .map(|account| AccountCandidate {
                    account: account.clone(),
                    // Only the policy filter reads these candidates.
                    limits: AccountLimits::default(),
                    concurrent_sessions: 0,
                    overdue_target_seconds: None,
                })
                .collect();
            let filtered = filter_candidates_by_repo_policy(&candidates, policy, agent)?;
            let refused = active_accounts.len() - filtered.candidates.len();
            if refused > 0 {
                info!(
                    agent = %agent.cli_arg(),
                    refused,
                    governed_repositories = ?policy.governed_repositories,
                    "Repository LLM policy excluded active accounts before selection"
                );
            }
            filtered.candidates.into_iter().map(|candidate| candidate.account).collect()
        }
        None => active_accounts.to_vec(),
    };

    // FC10: an account known to be at a limit (a plan window reported at its
    // limit with the reset still ahead, `AccountLimits::limited_until`) is
    // never selected while a permitted account is not, whatever the strategy:
    // an account with no data is usable. It is removed here, before the
    // single-account shortcut and every strategy. When every permitted
    // account is at a limit, the one whose limit lifts first is selected.
    let now = Utc::now();
    let (permitted, held): (Vec<Account>, Vec<Account>) = permitted
        .into_iter()
        .partition(|account| limits.account_limits(account).limited_until(now).is_none());
    if !held.is_empty() {
        info!(
            agent = %agent.cli_arg(),
            at_limit = ?held.iter().map(|account| account.name.as_str()).collect::<Vec<_>>(),
            "Accounts known to be at a usage limit are not selected while another is free"
        );
    }
    Ok((permitted, held))
}

/// Whether an implicit choice of the launcher ahead of every strategy (a
/// task's account hint, the configured default account) may bind a new
/// session of `launch_class` to `account`: it is below its concurrency bound
/// ([`ah_credentials::new_binding_bound`]) and the admission stage does not
/// refuse it, exactly as the scored selection would decide on it. Such a
/// choice is a preference, not an operator's override (only `--account`
/// overrides; `specs/Credentials-Management.md` § Accounts known to be at a
/// limit, rule 2, and § Five-hour admission, "Every binding path"): when it
/// may not, the launch spills to the selection.
pub async fn implicit_choice_may_bind(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    account: &Account,
    live_session_counts: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
    launch_class: LaunchClass,
) -> Result<bool> {
    Ok(implicit_choice_refusal(
        config,
        agent,
        account,
        live_session_counts,
        limits,
        launch_class,
    )
    .await?
    .is_none())
}

/// Why an implicit choice may not bind a new session to an account
/// ([`implicit_choice_refusal`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImplicitChoiceRefusal {
    /// The admission stage refused the account (`MAS-INV2`).
    Refused,
    /// The account is at its concurrency bound
    /// ([`ah_credentials::new_binding_bound`]).
    AtBound,
}

/// [`implicit_choice_may_bind`] saying why not: `None` when the choice may
/// bind `account`, otherwise whether the admission stage refused it or it is
/// at its concurrency bound (a refusal is reported first). A continuation
/// re-binding a session that is no longer live logs the reason it leaves its
/// persisted account
/// ([`crate::agent::session_affinity::LaunchAccountAffinity::rebind_continuation`]).
pub async fn implicit_choice_refusal(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    account: &Account,
    live_session_counts: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
    launch_class: LaunchClass,
) -> Result<Option<ImplicitChoiceRefusal>> {
    let run = ScoredRun::new(
        config,
        agent,
        std::slice::from_ref(account),
        &[],
        None,
        live_session_counts,
        limits,
        launch_class,
        1,
    )
    .await?;
    Ok(run.refusal(account))
}

/// The accounts of the best `preferred-accounts` tier present in `accounts`
/// (all of them without a policy, or when no rule prefers any of them), in
/// their original order.
fn best_preferred_tier(
    accounts: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
) -> Vec<Account> {
    let Some(policy) = repo_policy else {
        return accounts.to_vec();
    };
    let tier =
        |account: &Account| policy.preference_tier(&ConfiguredAccount::from_account(account));
    let best = accounts.iter().map(tier).min().unwrap_or_default();
    accounts.iter().filter(|account| tier(account) == best).cloned().collect()
}

/// The `[credentials.selection]` table of the user's resolved configuration
/// (`crate::config::load_config`, the same layers every other launcher read
/// uses), which the scored selection needs: the cap on live sessions per
/// account and the overdue-boost settings. The proxy host reads the same table
/// through the same type ([`ah_credentials::config::selection_config_from_resolved`],
/// `MAS-INV7`).
///
/// Absent, or a configuration that cannot be loaded, is `None`: the shipped
/// defaults, as a launch behaved before the table was read, so a broken
/// configuration never stops a launch that selection does not need. A table
/// that does not parse warns (naming the table, never a value) and is `None`;
/// so does a configuration that cannot be loaded.
pub fn configured_selection() -> Option<ah_credentials::config::CredentialSelectionConfig> {
    configured_document()
        .and_then(|resolved| ah_credentials::config::selection_config_from_resolved(&resolved))
}

/// The operator's `[credentials.selection]` ([`configured_selection`]) and
/// `[credentials] default-accounts`
/// ([`ah_credentials::config::default_accounts_from_resolved`], the "default
/// mapping" step of account resolution), from one load of the resolved
/// configuration, set on `config`. A configuration that cannot be loaded
/// sets the shipped selection defaults and no default account, with the
/// warning of [`configured_selection`].
pub fn apply_configured_credentials(config: &mut CredentialsConfig) {
    let resolved = configured_document();
    config.selection = resolved
        .as_ref()
        .and_then(ah_credentials::config::selection_config_from_resolved);
    config.default_accounts = resolved
        .as_ref()
        .map(ah_credentials::config::default_accounts_from_resolved)
        .unwrap_or_default();
}

/// The user's resolved configuration document, `None` (with a warning) when
/// it cannot be loaded.
fn configured_document() -> Option<serde_json::Value> {
    match crate::config::load_config(None, None, None) {
        Ok(loaded) => Some(loaded.resolved_json),
        Err(error) => {
            // Loud on purpose: a silent fall back to the shipped cap of 2 is
            // the hazard this read exists to remove. The error text is kept
            // at debug, because a parse error may quote the file.
            debug!(error = %format!("{error:#}"), "cannot load the configuration");
            warn!(
                "cannot load the configuration; selecting under the default \
                 [credentials.selection] (cap and overdue boost)"
            );
            None
        }
    }
}

/// The credentials configuration of a launch as the launcher builds it: the
/// storage location, and the operator's `[credentials.selection]` and
/// `[credentials] default-accounts` ([`apply_configured_credentials`]). The
/// one entry the launcher and its tests use.
pub fn launcher_credentials_config() -> Result<CredentialsConfig> {
    super::start::AgentStartArgs::credentials_config_from_env()
}

/// The scored selection of one launch (`SelectionStrategy::Balanced`) and
/// what every other binding path of the launcher reads from it: the accounts
/// the admission stage refused and each account's concurrency bound. Wraps
/// [`ah_credentials::select_assignments_admitted_with_repo_policy`] with
/// `slots_needed=1`; with a repository policy its `preferred-accounts` tiers
/// outrank scores.
///
/// The five-hour admission stage (`MAS-INV1` stage 2) runs before the scores
/// and the overdue boost: an account the gate denies is never chosen, except
/// by the override of an interactive launch nothing admits. Its inputs are the
/// accounts' usage windows (`limits`) and live counts; the clock is the one
/// `now` of this run (`MAS-INV7`). A percent-only window is gated in
/// percentage points (capacity 100); an account whose gate is unavailable is
/// held to the shipped cap of 2, except one with no binding window, which
/// takes the configured cap (`[credentials.selection] max-concurrent-per-account`
/// the launcher reads, 2 when unset); no closed-state row is kept locally (an absent row
/// is open).
///
/// Each candidate's `concurrent_sessions` is its live session count from the
/// daemon session registry (`live_session_counts`, empty when no registry is
/// reachable — a lone launcher then knows its own session is the only one).
///
/// `active` are the permitted accounts not known to be at a limit and `held`
/// those that are (FC10): only `active` are candidates of the scored
/// selection, and `held` are measured against their bound for the fallbacks.
struct ScoredRun {
    weights: ah_credentials::PolicyWeights,
    rotation: ah_credentials::RotationState,
    /// The candidates of the scored selection (the `active` accounts).
    candidates: Vec<AccountCandidate>,
    /// `candidates` and the `held` accounts', for the bound of a fallback.
    all_candidates: Vec<AccountCandidate>,
    admission: AdmissionInputs,
    now: chrono::DateTime<Utc>,
    selection: ah_credentials::AdmittedSelection,
}

impl ScoredRun {
    #[allow(clippy::too_many_arguments)]
    async fn new(
        config: &CredentialsConfig,
        agent: &AgentSoftware,
        active: &[Account],
        held: &[Account],
        repo_policy: Option<&EffectiveRepoLlmPolicy>,
        live_session_counts: &LiveSessionCounts,
        limits: &dyn LimitSnapshotSource,
        launch_class: LaunchClass,
        slots: usize,
    ) -> Result<Self> {
        // The operator's overdue-boost settings (`MAS-AREQ7`): `N`, `τ` and
        // `B` per agent and `N` per account, through the same library the
        // proxy host uses (`MAS-INV7`). A table that cannot be used fails the
        // launch naming the key rather than ranking on settings nobody chose.
        let overdue = config
            .overdue_boost_settings()
            .context("Invalid [credentials.selection.overdue-boost] setting")?;
        // The base weights carry the configured
        // `[credentials.selection] max-concurrent-per-account`, through the
        // function the proxy host uses (`MAS-INV7`).
        let weights = overdue.weights_for(config.selection_weights(), agent);
        let rotation = load_rotation_state(config)
            .await
            .context("Failed to load rotation state for scored-policy selection")?;
        let mut candidates: Vec<AccountCandidate> =
            candidates_with_live_counts(active, live_session_counts, limits);
        overdue.apply_to_candidates(&mut candidates);
        let mut all_candidates = candidates.clone();
        let mut held_candidates = candidates_with_live_counts(held, live_session_counts, limits);
        overdue.apply_to_candidates(&mut held_candidates);
        all_candidates.extend(held_candidates);
        let now = Utc::now();
        let admission = AdmissionInputs::new(launch_class);
        // With no account outside the held ones the scored selection has no
        // candidate (and the policy filter would refuse an empty set).
        let selection = if candidates.is_empty() {
            ah_credentials::AdmittedSelection::default()
        } else {
            select_assignments_admitted_with_repo_policy(
                &candidates,
                slots,
                &weights,
                &rotation,
                agent,
                now,
                repo_policy,
                &admission,
            )?
        };
        Ok(Self {
            weights,
            rotation,
            candidates,
            all_candidates,
            admission,
            now,
            selection,
        })
    }

    /// Whether the admission stage refused `name` (`MAS-INV2`): no fallback,
    /// hint or strategy may bind it.
    fn refused(&self, name: &str) -> bool {
        self.selection.denied.iter().any(|(denied, _)| denied == name)
    }

    /// Whether a new session may be bound to `account` without an override:
    /// the gate did not refuse it and it is below its concurrency bound
    /// ([`ah_credentials::within_new_binding_bound`], the bound the scored
    /// selection applies).
    fn may_bind(&self, account: &Account) -> bool {
        self.refusal(account).is_none()
    }

    /// Why a new session may not be bound to `account` without an override
    /// (`None` when [`Self::may_bind`]): the gate refused it, or it is at its
    /// concurrency bound (an account outside the run has no bound to be
    /// below).
    fn refusal(&self, account: &Account) -> Option<ImplicitChoiceRefusal> {
        if self.refused(&account.name) {
            return Some(ImplicitChoiceRefusal::Refused);
        }
        let within_bound =
            self.all_candidates.iter().find(|c| c.account.name == account.name).is_some_and(
                |candidate| {
                    ah_credentials::within_new_binding_bound(
                        candidate,
                        &self.weights,
                        &self.admission,
                        self.now,
                    )
                },
            );
        (!within_bound).then_some(ImplicitChoiceRefusal::AtBound)
    }
}

/// Select an account via the scored-policy strategy
/// (`SelectionStrategy::Balanced`): the scored selection of a [`ScoredRun`]
/// over `active_accounts` and `held`, decided by [`decide_scored`].
#[allow(clippy::too_many_arguments)]
async fn select_via_policy(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    held: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    live_session_counts: &LiveSessionCounts,
    limits: &dyn LimitSnapshotSource,
    launch_class: LaunchClass,
) -> Result<SelectedCredential> {
    let run = ScoredRun::new(
        config,
        agent,
        active_accounts,
        held,
        repo_policy,
        live_session_counts,
        limits,
        launch_class,
        1,
    )
    .await?;
    decide_scored(&run, agent, active_accounts, held, repo_policy, limits)
}

/// The scheduler's `Wait { eta, cause }` for a launch of `launch_class` that
/// no account can take now ([`AdmissionDeferredError`]), logged.
fn admission_wait_error(
    agent: &AgentSoftware,
    launch_class: LaunchClass,
    now: chrono::DateTime<Utc>,
    wait: &ah_credentials::AdmissionWait,
) -> anyhow::Error {
    let eta = now + chrono::Duration::milliseconds(wait.retry_after_ms);
    info!(
        agent = %agent.cli_arg(),
        launch_class = launch_class.as_str(),
        eta = %eta,
        eta_account = %wait.account_name,
        cause = wait.cause,
        "No account can take the launch now; the launch waits"
    );
    AdmissionDeferredError {
        agent: agent.cli_arg().to_string(),
        eta,
        eta_account: wait.account_name.clone(),
        cause: wait.cause,
    }
    .into()
}

/// The scored strategy's choice over `run`, converted into the M9
/// `SelectedCredential` shape: the end of [`select_via_policy`], and of
/// every other strategy that has no account with room.
///
/// `active_accounts` and `held` are those of `run`; `held` is reached only
/// when no account of `active_accounts` can take the launch. No fallback
/// binds an account at its concurrency bound
/// ([`ah_credentials::new_binding_bound`], the bound the scored selection
/// applies) or one the gate refused; when every account is at its bound the
/// library's outcome of `OD-25` applies
/// ([`ah_credentials::bound_exhausted_outcome`]): an interactive launch goes
/// above it with [`SelectionReason::CapOverride`], any other waits
/// ([`AdmissionDeferredError`], cause `concurrency_cap`).
fn decide_scored(
    run: &ScoredRun,
    agent: &AgentSoftware,
    active_accounts: &[Account],
    held: &[Account],
    repo_policy: Option<&EffectiveRepoLlmPolicy>,
    limits: &dyn LimitSnapshotSource,
) -> Result<SelectedCredential> {
    let ScoredRun {
        weights,
        rotation,
        candidates,
        all_candidates,
        admission,
        now,
        selection,
    } = run;
    let now = *now;
    let launch_class = admission.launch_class;
    let wait_error =
        |wait: &ah_credentials::AdmissionWait| admission_wait_error(agent, launch_class, now, wait);
    if let Some(wait) = &selection.deferred {
        return Err(wait_error(wait));
    }

    // Re-compute the per-candidate score so we can surface it for
    // observability. (The pure policy function discards the scores after
    // assignment; this is cheap and avoids changing its public shape.)
    let preferred_index = Some(rotation.peek_next_index(agent, candidates.len()));
    let mut scores: Vec<(String, f64)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, c)| {
            ah_credentials::score_account(c, weights, now, preferred_index, idx)
                .map(|s| (c.account.name.clone(), s))
        })
        .collect();
    scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    if let Some(assignment) = selection.assignments.first() {
        let chosen = active_accounts
            .iter()
            .find(|a| a.name == assignment.account_name)
            .cloned()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "policy returned unknown account {} not in candidate list",
                    assignment.account_name
                )
            })?;
        let admitted_as = selection.admissions.first().copied();
        if let Some(overridden @ SlotAdmission::Overridden { .. }) = admitted_as {
            warn!(
                account = %chosen.name,
                agent = %agent.cli_arg(),
                admission = overridden.as_str(),
                warning = %overridden.warning().unwrap_or_default(),
                "No account passes the admission gate; launching on the lowest-load account \
                 (overriding)"
            );
            return Ok(SelectedCredential {
                account: chosen,
                reason: SelectionReason::FiveHourOverride {
                    admission: overridden,
                },
            });
        }
        let chosen_score = scores
            .iter()
            .find(|(name, _)| name == &chosen.name)
            .map(|(_, s)| *s)
            .unwrap_or(0.0);
        let runner_up_score = scores.iter().find(|(name, _)| name != &chosen.name).map(|(_, s)| *s);
        // The reset-ordering question asked of the same admitted selection,
        // over the candidates and tiers the policy leaves.
        let (permitted, tiers) = match repo_policy {
            Some(policy) => {
                let filtered = filter_candidates_by_repo_policy(candidates, policy, agent)?;
                (filtered.candidates, filtered.tiers)
            }
            None => (candidates.clone(), Vec::new()),
        };
        let reset_ordering_decided = reset_ordering_decided_admitted(
            &permitted,
            weights,
            rotation,
            agent,
            now,
            &tiers,
            admission,
            &chosen.name,
        );
        info!(
            account = %chosen.name,
            agent = %agent.cli_arg(),
            score = chosen_score,
            runner_up = ?runner_up_score,
            reset_ordering_decided,
            admission = admitted_as.map_or("none", |a| a.as_str()),
            "Selected account via scored policy"
        );
        // The lone permitted account keeps the shortcut's reason, now that
        // the scored selection (its bound and its gate) placed it.
        if active_accounts.len() == 1 {
            return Ok(SelectedCredential {
                account: chosen,
                reason: SelectionReason::OnlyAccount,
            });
        }
        return Ok(SelectedCredential {
            account: chosen,
            reason: SelectionReason::Policy {
                score: chosen_score,
                runner_up_score,
                reset_ordering_decided,
                admission: admitted_as,
            },
        });
    }

    // The scored selection placed nothing and nothing was refused (a refusal
    // takes the gate's own outcome above): every account is at its
    // concurrency bound, in back-off, expired, or held at a limit. The
    // fallbacks keep the launcher functional, but never above an account's
    // bound and never onto an account the gate refused (the fail-safe cap
    // holds at every binding path). `active_accounts` and `held` are already
    // the repository-policy-permitted set, so no fallback leaves it.
    let may_bind = |account: &Account| run.may_bind(account);

    // 1. The most recently used account below its bound (honouring
    //    `preferred-accounts`).
    let below: Vec<Account> = active_accounts.iter().filter(|a| may_bind(a)).cloned().collect();
    if !below.is_empty() {
        warn!(
            agent = %agent.cli_arg(),
            candidate_count = active_accounts.len(),
            "Scored policy excluded every candidate; falling back to most-recently-used"
        );
        let fallback = select_most_recently_used(&best_preferred_tier(&below, repo_policy))?;
        return Ok(SelectedCredential {
            account: fallback.account,
            reason: SelectionReason::PolicyFallbackMostRecentlyUsed,
        });
    }

    // 2. Every other account is held at a limit (FC10): the one below its
    //    bound whose limit lifts first, so that a launch which must start
    //    anyway waits the least. Only while no account that is not held is
    //    merely at its bound: an account that cannot serve the session is no
    //    way around the cap (as at the proxy host's step 5).
    let active_at_bound = active_accounts.iter().any(|account| !run.refused(&account.name));
    if let Some((account, until)) = held
        .iter()
        .filter(|_| !active_at_bound)
        .filter(|account| may_bind(account))
        .filter_map(|account| {
            Some((
                account.clone(),
                limits.account_limits(account).limited_until(now)?,
            ))
        })
        .min_by_key(|(_, until)| *until)
    {
        warn!(
            account = %account.name,
            agent = %agent.cli_arg(),
            until = %until,
            "Every account is at a usage limit; selected the one whose limit lifts first"
        );
        return Ok(SelectedCredential {
            account,
            reason: SelectionReason::AllAtLimit { until },
        });
    }

    // 3. Every account it could still be bound to is at its bound: the
    //    outcome of `OD-25`, decided by the library the proxy host calls too.
    let at_bound: Vec<AccountCandidate> = all_candidates
        .iter()
        .filter(|candidate| !run.refused(&candidate.account.name))
        .cloned()
        .collect();
    let at_limit: Vec<bool> = at_bound
        .iter()
        .map(|candidate| held.iter().any(|account| account.name == candidate.account.name))
        .collect();
    let tiers: Vec<usize> = at_bound
        .iter()
        .map(|candidate| {
            repo_policy.map_or(0, |policy| {
                policy.preference_tier(&ConfiguredAccount::from_account(&candidate.account))
            })
        })
        .collect();
    match ah_credentials::bound_exhausted_outcome(
        &at_bound, &at_limit, &tiers, weights, admission, now,
    ) {
        Some(ah_credentials::BoundExhausted::Override { index, admission }) => {
            let account = at_bound[index].account.clone();
            warn!(
                account = %account.name,
                agent = %agent.cli_arg(),
                admission = admission.as_str(),
                warning = %admission.warning().unwrap_or_default(),
                "No account can take the launch within its concurrency cap; launching above it \
                 (overriding)"
            );
            Ok(SelectedCredential {
                account,
                reason: SelectionReason::CapOverride { admission },
            })
        }
        Some(ah_credentials::BoundExhausted::Wait(wait)) => Err(wait_error(&wait)),
        None => anyhow::bail!("No active accounts available for {:?}", agent),
    }
}

/// Select the most recently used account (default M5 behavior).
fn select_most_recently_used(accounts: &[Account]) -> Result<SelectedCredential> {
    // Accounts should already be sorted by last_used descending from active_accounts_for_agent
    let account = accounts
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("No accounts available"))?;

    debug!(
        account = %account.name,
        last_used = %account.last_used,
        "Selected most recently used account"
    );

    Ok(SelectedCredential {
        account,
        reason: SelectionReason::MostRecentlyUsed,
    })
}

/// Select account via round-robin rotation.
///
/// The rotation index is persisted in `rotation-state.toml` to ensure
/// consistent cycling across process restarts.
async fn select_round_robin(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    accounts: &[Account],
) -> Result<SelectedCredential> {
    let count = accounts.len();

    // Read, use and advance the rotation index under one hold of the
    // rotation-state lock, so parallel launches never get the same index.
    let index = advance_and_save(config, agent, count)
        .await
        .context("Failed to advance rotation state")?;

    let account = accounts
        .get(index)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Invalid rotation index {}", index))?;

    info!(
        account = %account.name,
        agent = %agent.cli_arg(),
        index = index,
        total = count,
        "Selected account via round-robin"
    );

    Ok(SelectedCredential {
        account,
        reason: SelectionReason::RoundRobin {
            index,
            total: count,
        },
    })
}

/// Select account with the highest remaining quota.
///
/// Reads each account's usage window from `limits` (the account limits
/// store in production). When no limit data is available for any account,
/// falls back to round-robin.
async fn select_highest_limit(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    accounts: &[Account],
    limits: &dyn LimitSnapshotSource,
) -> Result<SelectedCredential> {
    // Collect accounts with their remaining quota
    let mut accounts_with_limits: Vec<(&Account, Option<u64>)> = accounts
        .iter()
        .map(|a| (a, compute_remaining_quota(&limits.account_limits(a))))
        .collect();

    // Check if any account has limit data
    let has_any_limits = accounts_with_limits.iter().any(|(_, r)| r.is_some());

    if !has_any_limits {
        // No limit data available - fall back to round-robin
        warn!(
            agent = %agent.cli_arg(),
            "No limit data available for any account, falling back to round-robin. \
             Run 'ah credentials refresh-usage' to populate usage data."
        );
        let count = accounts.len();
        let index = advance_and_save(config, agent, count)
            .await
            .context("Failed to advance rotation state")?;
        let account = accounts[index].clone();

        return Ok(SelectedCredential {
            account,
            reason: SelectionReason::FallbackRoundRobin {
                index,
                total: count,
            },
        });
    }

    // Sort by remaining quota descending, then by last_used ascending (prefer least-recently-used for ties)
    accounts_with_limits.sort_by(|(a1, r1), (a2, r2)| {
        // Accounts without limit data go to the end
        match (r1, r2) {
            (Some(rem1), Some(rem2)) => {
                // Primary: higher remaining quota first
                match rem2.cmp(rem1) {
                    std::cmp::Ordering::Equal => {
                        // Tie-breaker: prefer least recently used
                        a1.last_used.cmp(&a2.last_used)
                    }
                    other => other,
                }
            }
            (Some(_), None) => std::cmp::Ordering::Less, // Accounts with data first
            (None, Some(_)) => std::cmp::Ordering::Greater, // Accounts without data last
            (None, None) => a1.last_used.cmp(&a2.last_used), // Tie-break by LRU
        }
    });

    let (selected_account, remaining) = accounts_with_limits
        .first()
        .ok_or_else(|| anyhow::anyhow!("No accounts available"))?;

    let account = (*selected_account).clone();
    let remaining_value = remaining.unwrap_or(0);

    info!(
        account = %account.name,
        agent = %agent.cli_arg(),
        remaining = remaining_value,
        "Selected account with highest remaining limit"
    );

    Ok(SelectedCredential {
        account,
        reason: SelectionReason::HighestLimit {
            remaining: remaining_value,
        },
    })
}

/// Compute an account's remaining quota: `requests_remaining` of its usage
/// window ([`AccountLimits::usage_window`]: the weekly window, else the rolling
/// 5-hour one), if available.
fn compute_remaining_quota(limits: &AccountLimits) -> Option<u64> {
    limits.usage_window().and_then(|rl| rl.requests_remaining)
}

/// Mark an account as used after selection.
///
/// This updates the `last_used` timestamp in the registry.
pub async fn mark_account_used(registry: &AccountRegistry, account_name: &str) -> Result<()> {
    registry
        .mark_account_used(account_name)
        .await
        .context("Failed to update last_used timestamp")?;
    registry.save().await.context("Failed to save registry")?;
    Ok(())
}

/// Get the next account that would be selected by round-robin without advancing.
///
/// This is useful for previewing which account would be selected.
pub async fn peek_round_robin_selection(
    config: &CredentialsConfig,
    agent: &AgentSoftware,
    accounts: &[Account],
) -> Result<Option<Account>> {
    if accounts.is_empty() {
        return Ok(None);
    }

    let state = load_rotation_state(config).await?;
    let index = state.peek_next_index(agent, accounts.len());

    Ok(accounts.get(index).cloned())
}

/// Everything logged at WARN or above while `run` runs, as the launcher's
/// formatter writes it (no colours). The `tokio::test` runtime polls the
/// future on this thread, so `tracing`'s thread-local default subscriber
/// sees the launcher's events. Shared by the tests of this module and of
/// [`super::account_resolution`].
#[cfg(test)]
pub(crate) async fn warnings_while<T>(run: impl std::future::Future<Output = T>) -> (T, String) {
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let value = run.await;
    drop(guard);
    let text = String::from_utf8_lossy(
        &captured.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
    .into_owned();
    (value, text)
}

/// Seeded readings shared by the SEL-T-136 tests of the launcher's binding
/// paths that hand their choice to another launch (the `ah review codebase`
/// fan-out, the Manager's manifest-only triage; EWS9 S3): an account with
/// room, one the 5-hour gate refuses and one the weekly gate refuses, each
/// checked by [`binding_path_fixtures::scheduled_wait_cause`] through the
/// scored selection so a test cannot pass on a fixture that misses its
/// premise. Production readings types and the production library only; the
/// readings are seeded in memory, no store is mocked.
#[cfg(test)]
pub(crate) mod binding_path_fixtures {
    use super::*;
    use ah_credentials::account_limits::WindowKind;
    use ah_credentials::{AccountStatus, InMemoryLimitSnapshots, RateLimitInfo};

    /// An active Claude account named `name`.
    pub(crate) fn active(name: &str) -> Account {
        let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
        account.status = AccountStatus::Active;
        account
    }

    /// `name`'s 5-hour window, `used` of 1 000 requests spent and resetting
    /// in `reset_in`, and its week 10 % used, resetting in 5 days.
    fn five_hour(limits: &mut InMemoryLimitSnapshots, name: &str, used: u64, reset_in: i64) {
        let now = Utc::now();
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Rolling5h,
            "",
            RateLimitInfo {
                requests_limit: Some(1_000),
                requests_remaining: Some(1_000 - used),
                reset_at: Some(now + chrono::Duration::minutes(reset_in)),
                window_seconds: Some(5 * 3_600),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Weekly,
            "",
            RateLimitInfo {
                usage_percent: Some(10),
                reset_at: Some(now + chrono::Duration::days(5)),
                window_seconds: Some(604_800),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
    }

    /// `name` with an unspent 5-hour window that resets in 30 minutes: the
    /// gate admits it, so only its concurrency bound (the configured cap)
    /// can stop a binding.
    pub(crate) fn with_room(limits: &mut InMemoryLimitSnapshots, name: &str) -> Account {
        five_hour(limits, name, 0, 30);
        active(name)
    }

    /// `name` with a 5-hour window the gate refuses with one live session:
    /// 95 % of its 1 000 requests spent and 4 hours left.
    pub(crate) fn refused_by_the_five_hour_gate(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
    ) -> Account {
        five_hour(limits, name, 950, 4 * 60);
        active(name)
    }

    /// `name` with no 5-hour limit (`absent`) and a weekly window the weekly
    /// gate refuses: 500 of 10 000 units left 50 hours before the reset, less
    /// than the reserve of `OD-37` (10 % at 48 hours or more), so no session
    /// fits. Not held at a limit (FC10): units remain.
    pub(crate) fn refused_by_the_weekly_gate(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
    ) -> Account {
        let now = Utc::now();
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Weekly,
            "",
            RateLimitInfo {
                requests_limit: Some(10_000),
                requests_remaining: Some(500),
                reset_at: Some(now + chrono::Duration::hours(50)),
                window_seconds: Some(604_800),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
        *limits = std::mem::take(limits).with_five_hour_limit(
            AgentSoftware::Claude,
            name,
            ah_account_limits::FiveHourLimitState::Absent,
        );
        active(name)
    }

    /// The fixtures' premise, checked through the scored selection: the
    /// `cause` a scheduled launch on `account` alone under `live` waits with,
    /// `None` when it is placed.
    pub(crate) async fn scheduled_wait_cause(
        config: &CredentialsConfig,
        account: &Account,
        live: &LiveSessionCounts,
        limits: &InMemoryLimitSnapshots,
    ) -> Option<&'static str> {
        let mut config = config.clone();
        config.selection_strategy = SelectionStrategy::Balanced;
        match select_credential_with_admission(
            &config,
            &AgentSoftware::Claude,
            std::slice::from_ref(account),
            None,
            live,
            limits,
            LaunchClass::Scheduled,
        )
        .await
        {
            Ok(_) => None,
            Err(error) => Some(
                error
                    .downcast_ref::<AdmissionDeferredError>()
                    .unwrap_or_else(|| panic!("{}: not a wait: {error:#}", account.name))
                    .cause,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::account_limits::WindowKind;
    use ah_credentials::{AccountStatus, InMemoryLimitSnapshots, PolicyWeights, RateLimitInfo};
    use chrono::{DateTime, Utc};
    use tempfile::TempDir;

    fn make_test_config(temp_dir: &TempDir) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(temp_dir.path().to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    fn make_account(name: &str, agent: AgentSoftware) -> Account {
        let mut account = Account::new(name.to_string(), agent);
        account.status = AccountStatus::Active;
        account
    }

    /// No account has an observed usage window.
    fn no_usage() -> InMemoryLimitSnapshots {
        InMemoryLimitSnapshots::new()
    }

    /// An active account with `remaining` of 1000 requests left, resetting at
    /// `reset_at`, its usage seeded into `limits` as the weekly and rolling
    /// 5-hour windows. Before the account limits store (AL9) one merged
    /// `telemetry.rate_limits` snapshot fed both, so every expected choice
    /// below is unchanged.
    fn make_account_with_limit(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
        agent: AgentSoftware,
        remaining: u64,
        reset_at: Option<DateTime<Utc>>,
    ) -> Account {
        let account = make_account(name, agent);
        let reading = RateLimitInfo {
            requests_limit: Some(1000),
            requests_remaining: Some(remaining),
            reset_at,
            usage_percent: None,
            ..RateLimitInfo::default()
        };
        for kind in [WindowKind::Weekly, WindowKind::Rolling5h] {
            limits.insert(agent, name, kind, "", reading.clone());
        }
        account
    }

    async fn setup_storage(temp_dir: &TempDir) {
        let storage_dir = temp_dir.path().join("credentials");
        tokio::fs::create_dir_all(&storage_dir).await.unwrap();
    }

    // =========================================================================
    // M9 Verification: Round-Robin Selection Tests
    // =========================================================================

    /// Test: Cycles through N accounts in order, wraps around.
    ///
    /// Verifies M9 Verification Requirement 1:
    /// "Unit tests for round-robin selection: cycles through N accounts in order,
    /// wraps around, skips inactive accounts."
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_round_robin_cycles_through_accounts() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::RoundRobin;

        let accounts = vec![
            make_account("account-1", AgentSoftware::Claude),
            make_account("account-2", AgentSoftware::Claude),
            make_account("account-3", AgentSoftware::Claude),
        ];

        // First selection: should get account-1 (index 0)
        let sel1 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel1.account.name, "account-1");

        // Second selection: should get account-2 (index 1)
        let sel2 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel2.account.name, "account-2");

        // Third selection: should get account-3 (index 2)
        let sel3 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel3.account.name, "account-3");

        // Fourth selection: should wrap to account-1 (index 0)
        let sel4 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(sel4.account.name, "account-1");
    }

    /// Test: Inactive accounts are skipped.
    ///
    /// Note: Inactive accounts should be filtered out BEFORE calling select_credential.
    /// This test verifies that the selection works correctly with pre-filtered accounts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_round_robin_uses_only_active_accounts() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::RoundRobin;

        // Only active accounts passed in
        let accounts = vec![
            make_account("active-1", AgentSoftware::Codex),
            make_account("active-2", AgentSoftware::Codex),
        ];

        // Should cycle between the two active accounts only
        let sel1 = select_credential(&config, &AgentSoftware::Codex, &accounts, &limits)
            .await
            .unwrap();
        let sel2 = select_credential(&config, &AgentSoftware::Codex, &accounts, &limits)
            .await
            .unwrap();
        let sel3 = select_credential(&config, &AgentSoftware::Codex, &accounts, &limits)
            .await
            .unwrap();

        assert_eq!(sel1.account.name, "active-1");
        assert_eq!(sel2.account.name, "active-2");
        assert_eq!(sel3.account.name, "active-1"); // Wrapped
    }

    /// Test: Single account is used directly without rotation.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_single_account_no_rotation() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::RoundRobin;

        let accounts = vec![make_account("only-one", AgentSoftware::Claude)];

        let selection = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();

        assert_eq!(selection.account.name, "only-one");
        assert!(matches!(selection.reason, SelectionReason::OnlyAccount));
    }

    // =========================================================================
    // M9 Verification: Highest-Limit Selection Tests
    // =========================================================================

    /// Test: Picks account with most remaining quota.
    ///
    /// Verifies M9 Verification Requirement 3:
    /// "Unit tests for highest-limit selection: picks account with most remaining quota"
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_highest_limit_picks_highest_remaining() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let mut limits = no_usage();
        config.selection_strategy = SelectionStrategy::HighestLimit;

        let accounts = vec![
            make_account_with_limit(&mut limits, "low", AgentSoftware::Claude, 100, None),
            make_account_with_limit(&mut limits, "high", AgentSoftware::Claude, 900, None),
            make_account_with_limit(&mut limits, "medium", AgentSoftware::Claude, 500, None),
        ];

        let selection = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();

        assert_eq!(selection.account.name, "high");
        assert!(matches!(
            selection.reason,
            SelectionReason::HighestLimit { remaining: 900 }
        ));
    }

    /// Test: Tie-breaking uses least-recently-used.
    ///
    /// Verifies M9 Verification Requirement 4:
    /// "Unit tests for tie-breaking in highest-limit: equal quotas resolved by
    /// least-recently-used."
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_highest_limit_tie_breaking_by_lru() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let mut limits = no_usage();
        config.selection_strategy = SelectionStrategy::HighestLimit;

        let mut accounts = vec![
            make_account_with_limit(&mut limits, "recent", AgentSoftware::Codex, 500, None),
            make_account_with_limit(&mut limits, "older", AgentSoftware::Codex, 500, None),
        ];

        // Make "older" have an older last_used time
        accounts[0].last_used = Utc::now();
        accounts[1].last_used = Utc::now() - chrono::Duration::days(1);
        // Fix created times
        accounts[0].created = accounts[0].last_used - chrono::Duration::hours(1);
        accounts[1].created = accounts[1].last_used - chrono::Duration::hours(1);

        let selection = select_credential(&config, &AgentSoftware::Codex, &accounts, &limits)
            .await
            .unwrap();

        // Should pick "older" because it was used less recently
        assert_eq!(selection.account.name, "older");
    }

    /// Test: Falls back to round-robin when no limit data available.
    ///
    /// Verifies M9 Verification Requirement 3 (fallback behavior):
    /// "Unit tests for highest-limit selection: ... falls back to round-robin
    /// when no limit data available."
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_highest_limit_fallback_to_round_robin() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::HighestLimit;

        // Accounts without any limit data
        let accounts = vec![
            make_account("account-a", AgentSoftware::Claude),
            make_account("account-b", AgentSoftware::Claude),
            make_account("account-c", AgentSoftware::Claude),
        ];

        // First selection - fallback to round-robin
        let sel1 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert!(matches!(
            sel1.reason,
            SelectionReason::FallbackRoundRobin { .. }
        ));

        // Should cycle through accounts
        let sel2 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        let sel3 = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();

        // Verify cycling (exact order depends on starting index)
        let names: Vec<_> = [sel1, sel2, sel3].iter().map(|s| s.account.name.clone()).collect();
        assert!(names.contains(&"account-a".to_string()));
        assert!(names.contains(&"account-b".to_string()));
        assert!(names.contains(&"account-c".to_string()));
    }

    /// Test: Accounts with limit data preferred over those without.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_highest_limit_prefers_accounts_with_data() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let mut limits = no_usage();
        config.selection_strategy = SelectionStrategy::HighestLimit;

        let accounts = vec![
            make_account("no-data", AgentSoftware::Claude),
            make_account_with_limit(&mut limits, "has-data", AgentSoftware::Claude, 100, None),
        ];

        let selection = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();

        // Should prefer account with limit data even if remaining is low
        assert_eq!(selection.account.name, "has-data");
    }

    // =========================================================================
    // Default Strategy Tests
    // =========================================================================

    /// Test: Default strategy uses most recently used.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_default_strategy_uses_most_recent() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let config = make_test_config(&temp_dir);
        let limits = no_usage();
        // selection_strategy defaults to Default

        let mut accounts = vec![
            make_account("older", AgentSoftware::Claude),
            make_account("newer", AgentSoftware::Claude),
        ];

        // Make "newer" more recently used
        accounts[0].last_used = Utc::now() - chrono::Duration::days(1);
        accounts[0].created = accounts[0].last_used - chrono::Duration::hours(1);
        accounts[1].last_used = Utc::now();
        accounts[1].created = accounts[1].last_used - chrono::Duration::hours(1);

        // Sort by last_used descending (as active_accounts_for_agent would)
        accounts.sort_by(|a, b| b.last_used.cmp(&a.last_used));

        let selection = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();

        assert_eq!(selection.account.name, "newer");
        assert!(matches!(
            selection.reason,
            SelectionReason::MostRecentlyUsed
        ));
    }

    // =========================================================================
    // Edge Cases
    // =========================================================================

    /// Test: Empty accounts returns error.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_empty_accounts_error() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let config = make_test_config(&temp_dir);
        let limits = no_usage();

        let accounts: Vec<Account> = vec![];

        let result = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits).await;
        assert!(result.is_err());
    }

    /// Test: peek_round_robin_selection doesn't advance state.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_peek_does_not_advance() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let config = make_test_config(&temp_dir);

        let accounts = vec![
            make_account("a", AgentSoftware::Claude),
            make_account("b", AgentSoftware::Claude),
        ];

        // Peek multiple times
        let peek1 = peek_round_robin_selection(&config, &AgentSoftware::Claude, &accounts)
            .await
            .unwrap();
        let peek2 = peek_round_robin_selection(&config, &AgentSoftware::Claude, &accounts)
            .await
            .unwrap();

        // Should return the same account each time
        assert_eq!(
            peek1.as_ref().map(|a| &a.name),
            peek2.as_ref().map(|a| &a.name)
        );
    }

    // =========================================================================
    // SelectionStrategy::Balanced — scored-policy selection
    // =========================================================================

    /// Test: Auto strategy picks one of the active accounts when no
    /// telemetry differentiates them (the no-adapter-yet case that's
    /// realistic today).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_auto_picks_an_active_account_with_no_telemetry() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::Balanced;

        let accounts = vec![
            make_account("a", AgentSoftware::Claude),
            make_account("b", AgentSoftware::Claude),
            make_account("c", AgentSoftware::Claude),
        ];
        let selected = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert!(
            ["a", "b", "c"].contains(&selected.account.name.as_str()),
            "Auto must pick one of the active accounts; got {:?}",
            selected.account.name
        );
        // Reason must be the Policy variant with a finite score.
        match selected.reason {
            SelectionReason::Policy {
                score,
                runner_up_score,
                ..
            } => {
                assert!(score.is_finite(), "score must be finite, got {score}");
                if let Some(runner) = runner_up_score {
                    assert!(
                        runner.is_finite(),
                        "runner-up score must be finite, got {runner}"
                    );
                }
            }
            other => panic!("expected Policy reason, got {other:?}"),
        }
    }

    /// Test: Auto strategy prefers an account with rate-limit headroom
    /// over a low-headroom one when telemetry is present. Mirrors the
    /// `score_account` unit test for the same property at the integration
    /// (whole-selector) layer.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_auto_prefers_high_headroom_account_when_telemetry_present() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let mut limits = no_usage();
        config.selection_strategy = SelectionStrategy::Balanced;

        let reset_at = Some(Utc::now() + chrono::Duration::hours(5));
        let low = make_account_with_limit(
            &mut limits,
            "low-headroom",
            AgentSoftware::Claude,
            10,
            reset_at,
        );
        let high = make_account_with_limit(
            &mut limits,
            "high-headroom",
            AgentSoftware::Claude,
            900,
            reset_at,
        );

        let accounts = vec![low, high];
        let selected = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(
            selected.account.name, "high-headroom",
            "Auto must prefer the higher-headroom account when telemetry is present; got {:?}",
            selected.account.name
        );
    }

    /// Test: Auto falls back to most-recently-used when every candidate
    /// is hard-excluded (e.g. all inside the verification back-off
    /// window). Surfaces the dedicated `PolicyFallbackMostRecentlyUsed`
    /// reason so operators can tell the failure mode at a glance.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_auto_falls_back_to_mru_when_policy_excludes_every_candidate() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::Balanced;

        let future = Utc::now() + chrono::Duration::hours(1);
        let mut a = make_account("a", AgentSoftware::Claude);
        a.telemetry.next_verify_after = Some(future);
        let mut b = make_account("b", AgentSoftware::Claude);
        b.telemetry.next_verify_after = Some(future);

        let accounts = vec![a, b];
        let selected = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert!(
            matches!(
                selected.reason,
                SelectionReason::PolicyFallbackMostRecentlyUsed
            ),
            "Auto must surface the fallback reason when policy excludes every candidate; got {:?}",
            selected.reason
        );
    }

    /// Test: With one active account the function short-circuits in the
    /// `OnlyAccount` branch BEFORE dispatching to the strategy, so the
    /// returned reason is `OnlyAccount` regardless of strategy. Pins
    /// that Auto doesn't change the single-account fast path.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_auto_short_circuits_single_account_to_only_account_reason() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut config = make_test_config(&temp_dir);
        let limits = no_usage();
        config.selection_strategy = SelectionStrategy::Balanced;

        let accounts = vec![make_account("solo", AgentSoftware::Claude)];
        let selected = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
            .await
            .unwrap();
        assert_eq!(selected.account.name, "solo");
        assert!(matches!(selected.reason, SelectionReason::OnlyAccount));
    }

    // =========================================================================
    // FC10: an account known to be at a limit
    // =========================================================================

    /// Seed `name`'s weekly window as at its limit: 100 % used, the reset
    /// `reset_in` ahead, observed 12 minutes ago (the fleet report's reading).
    fn seed_weekly_at_limit(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
        reset_in: chrono::Duration,
    ) {
        let now = Utc::now();
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Weekly,
            "",
            RateLimitInfo {
                usage_percent: Some(100),
                reset_at: Some(now + reset_in),
                window_seconds: Some(604_800),
                observed_at: now - chrono::Duration::minutes(12),
                ..RateLimitInfo::default()
            },
        );
    }

    /// FC10: whatever the strategy, a launch never selects an account whose
    /// weekly limit is reached (reset ahead) while an account with no data
    /// is active. The exhausted account is the most recently used one, so
    /// `default` (most recently used), the rotation's first index and the
    /// scored policy's rotation hint all used to land on it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_no_strategy_selects_an_account_at_its_limit_over_one_with_no_data() {
        let mut limits = no_usage();
        seed_weekly_at_limit(
            &mut limits,
            "exhausted",
            chrono::Duration::days(2) + chrono::Duration::hours(22),
        );
        let mut accounts: Vec<Account> = ["exhausted", "no-data-1", "no-data-2", "no-data-3"]
            .iter()
            .map(|name| make_account(name, AgentSoftware::Claude))
            .collect();
        // Most recently used first, as `resolve_account` sorts them.
        let base = Utc::now();
        for (age, account) in accounts.iter_mut().enumerate() {
            account.last_used = base - chrono::Duration::hours(age as i64);
        }

        for strategy in [
            SelectionStrategy::Balanced,
            SelectionStrategy::Default,
            SelectionStrategy::RoundRobin,
            SelectionStrategy::HighestLimit,
        ] {
            // A fresh rotation per strategy and per launch: each pick below
            // is the first launch's.
            for launch in 0..3 {
                let temp_dir = TempDir::new().unwrap();
                setup_storage(&temp_dir).await;
                let mut config = make_test_config(&temp_dir);
                config.selection_strategy = strategy;
                let selected =
                    select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
                        .await
                        .unwrap();
                assert_ne!(
                    selected.account.name, "exhausted",
                    "{strategy:?}, launch {launch}: {:?}",
                    selected.reason
                );
            }
        }

        // With only the exhausted account and one other, the other is used,
        // not the single-account shortcut's "only account".
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let config = make_test_config(&temp_dir);
        let selected = select_credential(&config, &AgentSoftware::Claude, &accounts[..2], &limits)
            .await
            .unwrap();
        assert_eq!(selected.account.name, "no-data-1");
    }

    /// FC10: when every account is at a limit the launch is not refused: the
    /// account whose limit lifts first is selected, with a reason that says
    /// so.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_when_every_account_is_at_its_limit_the_soonest_reset_is_selected() {
        let temp_dir = TempDir::new().unwrap();
        setup_storage(&temp_dir).await;
        let mut limits = no_usage();
        seed_weekly_at_limit(&mut limits, "late", chrono::Duration::days(4));
        seed_weekly_at_limit(&mut limits, "soon", chrono::Duration::hours(2));
        let accounts = vec![
            make_account("late", AgentSoftware::Claude),
            make_account("soon", AgentSoftware::Claude),
        ];
        for strategy in [SelectionStrategy::Balanced, SelectionStrategy::Default] {
            let mut config = make_test_config(&temp_dir);
            config.selection_strategy = strategy;
            let selected = select_credential(&config, &AgentSoftware::Claude, &accounts, &limits)
                .await
                .unwrap();
            assert_eq!(selected.account.name, "soon", "{strategy:?}");
            assert!(
                matches!(selected.reason, SelectionReason::AllAtLimit { .. }),
                "{strategy:?}: {:?}",
                selected.reason
            );
        }
    }

    // =========================================================================
    // RAR3: repository-policy-constrained selection (`RAR-AREQ4`)
    // =========================================================================

    mod repo_policy {
        use super::*;
        use crate::agent::account_resolution::{
            AccountResolutionConfig, ResolvedCredentials, resolve_account,
        };
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        use ah_credentials::config::{
            CredentialRoutingConfig, CredentialRoutingRule, GovernedRepo, RepoLlmPolicyConfig,
            RoutingLayer, RoutingMatchValue, RoutingRuleMatch, resolve_effective_repo_llm_policy,
        };
        use ah_credentials::test_utils::TestLog;
        use ah_credentials::{
            NoPermittedAccountError, RotationState, select_assignments,
            select_assignments_with_repo_policy,
        };

        const CORPORATE_REPO: &str = "company-a-api";

        fn configured(accounts: &[&Account]) -> Vec<ConfiguredAccount> {
            accounts.iter().map(|a| ConfiguredAccount::from_account(a)).collect()
        }

        /// The corporate repository allows only the corporate Claude accounts
        /// (trusted workspace-manifest policy); `preferred` adds a trusted
        /// user routing rule ranking one of them first.
        fn corporate_policy(
            accounts: &[&Account],
            preferred: Option<&str>,
        ) -> EffectiveRepoLlmPolicy {
            let repo = GovernedRepo::new(CORPORATE_REPO).with_layer(
                ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                RepoLlmPolicyConfig {
                    allowed_accounts: Some(vec![
                        "corp-claude".to_string(),
                        "corp-claude-2".to_string(),
                    ]),
                    ..RepoLlmPolicyConfig::default()
                },
            );
            let routing: Vec<RoutingLayer> = preferred
                .map(|preferred| {
                    RoutingLayer::new(
                        ScopeRef::new("user", ConfigScopeTier::Configured),
                        CredentialRoutingConfig {
                            default_unmatched_policy: None,
                            rules: vec![CredentialRoutingRule {
                                name: "company-a".to_string(),
                                matcher: RoutingRuleMatch {
                                    repo_id: Some(RoutingMatchValue::One(
                                        CORPORATE_REPO.to_string(),
                                    )),
                                    ..RoutingRuleMatch::default()
                                },
                                allowed_providers: None,
                                allowed_accounts: None,
                                preferred_accounts: Some(vec![preferred.to_string()]),
                            }],
                        },
                    )
                })
                .into_iter()
                .collect();
            resolve_effective_repo_llm_policy(&[repo], &routing, &configured(accounts))
                .expect("the corporate repository permits its corporate accounts")
        }

        /// An open-source repository nothing restricts.
        fn unconstrained_policy(accounts: &[&Account]) -> EffectiveRepoLlmPolicy {
            resolve_effective_repo_llm_policy(
                &[GovernedRepo::new("shared-oss")],
                &[],
                &configured(accounts),
            )
            .expect("an unconstrained repository permits every account")
        }

        fn healthy(limits: &mut InMemoryLimitSnapshots, name: &str, remaining: u64) -> Account {
            let reset_at = Some(Utc::now() + chrono::Duration::hours(5));
            make_account_with_limit(limits, name, AgentSoftware::Claude, remaining, reset_at)
        }

        fn cooling_down(mut account: Account, last_used_hours_ago: i64) -> Account {
            account.telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::hours(1));
            account.last_used = Utc::now() - chrono::Duration::hours(last_used_hours_ago);
            account.created = account.last_used - chrono::Duration::hours(1);
            account
        }

        fn candidates(
            accounts: &[Account],
            limits: &InMemoryLimitSnapshots,
        ) -> Vec<AccountCandidate> {
            candidates_with_live_counts(accounts, &LiveSessionCounts::new(), limits)
        }

        fn names(assignments: &[ah_credentials::AccountAssignment]) -> Vec<&str> {
            assignments.iter().map(|a| a.account_name.as_str()).collect()
        }

        async fn registry_with(config: &CredentialsConfig, accounts: &[Account]) {
            let registry = AccountRegistry::new(config.clone());
            registry.load().await.ok();
            for account in accounts {
                registry.add_account(account.clone()).await.unwrap();
                ah_credentials::storage::write_account_credentials(
                    config,
                    account,
                    &serde_json::json!({ "api_key": format!("test-key-{}", account.name) }),
                    None,
                    None,
                )
                .await
                .unwrap();
            }
            registry.save().await.unwrap();
        }

        fn resolution(
            policy: &EffectiveRepoLlmPolicy,
            limits: &InMemoryLimitSnapshots,
        ) -> AccountResolutionConfig {
            AccountResolutionConfig {
                explicit_account: None,
                agent: AgentSoftware::Claude,
                allow_interactive: false,
                task_account_hint: None,
                repo_policy: Some(policy.clone()),
                live_session_counts: Default::default(),
                limit_snapshots: std::sync::Arc::new(limits.clone()),
                persisted_affinity: None,
            }
        }

        fn refusal(error: &anyhow::Error) -> &NoPermittedAccountError {
            error
                .chain()
                .find_map(|cause| cause.downcast_ref::<NoPermittedAccountError>())
                .unwrap_or_else(|| panic!("expected NoPermittedAccountError, got {error:#}"))
        }

        /// RAR3 verification: `select_assignments` (ah-credentials) and
        /// `resolve_account` / `select_credential_with_repo_policy` (ah-cli)
        /// filter by the repository policy BEFORE the `OnlyAccount` shortcut
        /// and the `PolicyFallbackMostRecentlyUsed` fallback, and honour
        /// `preferred-accounts`.
        #[tokio::test]
        #[serial_test::parallel(env)]
        async fn test_selection_respects_repo_policy_across_only_account_and_mru_fallback() {
            let log = TestLog::new(
                "test_selection_respects_repo_policy_across_only_account_and_mru_fallback",
            );
            let agent = AgentSoftware::Claude;
            let weights = PolicyWeights::default();
            let rotation = RotationState::new();
            let now = Utc::now();

            // personal-claude has far more headroom than corp-claude.
            let mut limits = InMemoryLimitSnapshots::new();
            let personal = healthy(&mut limits, "personal-claude", 900);
            let corp = healthy(&mut limits, "corp-claude", 100);
            let corp_2 = healthy(&mut limits, "corp-claude-2", 100);
            let all = [&personal, &corp, &corp_2];
            let policy = corporate_policy(&all, None);
            assert_eq!(
                policy.allowed_accounts,
                vec!["corp-claude", "corp-claude-2"]
            );
            log.append(format!(
                "corporate policy permits {:?}",
                policy.allowed_accounts
            ));

            // ---- (1) A single configured personal account is refused, never
            // OnlyAccount.
            let temp_dir = TempDir::new().unwrap();
            setup_storage(&temp_dir).await;
            let mut config = make_test_config(&temp_dir);
            config.selection_strategy = SelectionStrategy::Balanced;
            let only_personal = vec![personal.clone()];
            let error = select_credential_with_repo_policy(
                &config,
                &agent,
                &only_personal,
                Some(&policy),
                &limits,
            )
            .await
            .expect_err("a lone personal account is refused for the corporate repository");
            log.append(format!("(1) select_credential: {error:#}"));
            assert_eq!(refusal(&error).candidates, vec!["personal-claude"]);
            assert_eq!(
                refusal(&error).permitted,
                vec!["claude:corp-claude", "claude:corp-claude-2"]
            );
            assert_eq!(refusal(&error).governed_repositories, vec![CORPORATE_REPO]);
            let error = select_assignments_with_repo_policy(
                &candidates(&only_personal, &limits),
                1,
                &weights,
                &rotation,
                &agent,
                now,
                &policy,
            )
            .expect_err("select_assignments refuses it too");
            assert_eq!(error.candidates, vec!["personal-claude"]);
            // Through the launch resolver, with the account on disk: refused,
            // and no fallback to ambient environment credentials.
            registry_with(&config, &only_personal).await;
            let error = resolve_account(&config, &resolution(&policy, &limits))
                .await
                .expect_err("resolve_account fails closed");
            log.append(format!("(1) resolve_account: {error:#}"));
            assert_eq!(refusal(&error).candidates, vec!["personal-claude"]);
            // An explicit --account personal-claude is refused as well.
            let explicit = AccountResolutionConfig {
                explicit_account: Some("personal-claude".to_string()),
                ..resolution(&policy, &limits)
            };
            let error = resolve_account(&config, &explicit)
                .await
                .expect_err("an explicit excluded account is refused");
            assert_eq!(refusal(&error).candidates, vec!["personal-claude"]);

            // ---- (2) Every permitted account is cooling down: the fallback is
            // the most recently used PERMITTED account, although the excluded
            // personal-claude is healthy and the most recently used overall.
            let mut fresh_personal = personal.clone();
            fresh_personal.last_used = Utc::now();
            fresh_personal.created = fresh_personal.last_used - chrono::Duration::hours(1);
            let cooling = vec![
                fresh_personal,
                cooling_down(corp.clone(), 1),
                cooling_down(corp_2.clone(), 2),
            ];
            // Unconstrained selection would hand the session to personal-claude.
            assert_eq!(
                names(&select_assignments(
                    &candidates(&cooling, &limits),
                    1,
                    &weights,
                    &rotation,
                    &agent,
                    now
                )),
                vec!["personal-claude"]
            );
            assert!(
                select_assignments_with_repo_policy(
                    &candidates(&cooling, &limits),
                    1,
                    &weights,
                    &rotation,
                    &agent,
                    now,
                    &policy,
                )
                .expect("permitted accounts exist")
                .is_empty(),
                "every permitted account is backed off"
            );
            let temp_dir = TempDir::new().unwrap();
            setup_storage(&temp_dir).await;
            let mut config = make_test_config(&temp_dir);
            config.selection_strategy = SelectionStrategy::Balanced;
            let selected = select_credential_with_repo_policy(
                &config,
                &agent,
                &cooling,
                Some(&policy),
                &limits,
            )
            .await
            .expect("falls back within the permitted accounts");
            log.append(format!(
                "(2) select_credential: {} ({})",
                selected.account.name, selected.reason
            ));
            assert_eq!(selected.account.name, "corp-claude");
            assert!(
                matches!(
                    selected.reason,
                    SelectionReason::PolicyFallbackMostRecentlyUsed
                ),
                "{:?}",
                selected.reason
            );
            registry_with(&config, &cooling).await;
            match resolve_account(&config, &resolution(&policy, &limits)).await.expect("resolves") {
                ResolvedCredentials::Account(account) => assert_eq!(account.name, "corp-claude"),
                ResolvedCredentials::EnvironmentFallback => panic!("expected corp-claude"),
            }

            // ---- (3) [personal-claude (higher health), corp-claude (permitted)]
            // selects corp-claude.
            let pair = vec![personal.clone(), corp.clone()];
            assert_eq!(
                names(
                    &select_assignments_with_repo_policy(
                        &candidates(&pair, &limits),
                        1,
                        &weights,
                        &rotation,
                        &agent,
                        now,
                        &policy,
                    )
                    .expect("corp-claude is permitted")
                ),
                vec!["corp-claude"]
            );
            let temp_dir = TempDir::new().unwrap();
            setup_storage(&temp_dir).await;
            let mut config = make_test_config(&temp_dir);
            config.selection_strategy = SelectionStrategy::Balanced;
            let selected =
                select_credential_with_repo_policy(&config, &agent, &pair, Some(&policy), &limits)
                    .await
                    .expect("selects");
            assert_eq!(selected.account.name, "corp-claude");
            registry_with(&config, &pair).await;
            match resolve_account(&config, &resolution(&policy, &limits)).await.expect("resolves") {
                ResolvedCredentials::Account(account) => assert_eq!(account.name, "corp-claude"),
                ResolvedCredentials::EnvironmentFallback => panic!("expected corp-claude"),
            }

            // `preferred-accounts`: with two permitted corporate accounts, the
            // preferred corp-claude-2 wins although corp-claude has more
            // headroom and personal-claude the most.
            // corp-claude's usage differs in this scenario only.
            let mut three_limits = limits.clone();
            let mut roomy_corp = healthy(&mut three_limits, "corp-claude", 600);
            roomy_corp.last_used = Utc::now();
            let three = vec![personal.clone(), roomy_corp, corp_2.clone()];
            let preferring = corporate_policy(&all, Some("corp-claude-2"));
            assert_eq!(preferring.preferred_accounts, vec!["corp-claude-2"]);
            assert_eq!(
                names(
                    &select_assignments_with_repo_policy(
                        &candidates(&three, &three_limits),
                        1,
                        &weights,
                        &rotation,
                        &agent,
                        now,
                        &preferring,
                    )
                    .expect("permitted")
                ),
                vec!["corp-claude-2"]
            );
            for strategy in [
                SelectionStrategy::Balanced,
                SelectionStrategy::Default,
                SelectionStrategy::HighestLimit,
                SelectionStrategy::RoundRobin,
            ] {
                let temp_dir = TempDir::new().unwrap();
                setup_storage(&temp_dir).await;
                let mut config = make_test_config(&temp_dir);
                config.selection_strategy = strategy;
                let selected = select_credential_with_repo_policy(
                    &config,
                    &agent,
                    &three,
                    Some(&preferring),
                    &three_limits,
                )
                .await
                .expect("selects");
                assert_eq!(selected.account.name, "corp-claude-2", "{strategy:?}");
            }
            // Without a preference the scored policy picks the roomier
            // corp-claude among the permitted accounts.
            assert_eq!(
                names(
                    &select_assignments_with_repo_policy(
                        &candidates(&three, &three_limits),
                        1,
                        &weights,
                        &rotation,
                        &agent,
                        now,
                        &policy,
                    )
                    .expect("permitted")
                ),
                vec!["corp-claude"]
            );

            // ---- Negative control: an unconstrained policy over the same
            // candidates selects personal-claude for its higher headroom.
            let open = unconstrained_policy(&all);
            assert!(!open.restricts());
            assert_eq!(
                names(
                    &select_assignments_with_repo_policy(
                        &candidates(&pair, &limits),
                        1,
                        &weights,
                        &rotation,
                        &agent,
                        now,
                        &open,
                    )
                    .expect("everything is permitted")
                ),
                vec!["personal-claude"]
            );
            let temp_dir = TempDir::new().unwrap();
            setup_storage(&temp_dir).await;
            let mut config = make_test_config(&temp_dir);
            config.selection_strategy = SelectionStrategy::Balanced;
            let selected =
                select_credential_with_repo_policy(&config, &agent, &pair, Some(&open), &limits)
                    .await
                    .expect("selects");
            log.append(format!(
                "negative control: {} ({})",
                selected.account.name, selected.reason
            ));
            assert_eq!(selected.account.name, "personal-claude");
            assert!(matches!(selected.reason, SelectionReason::Policy { .. }));
            let selected = select_credential_with_repo_policy(
                &config,
                &agent,
                &only_personal,
                Some(&open),
                &limits,
            )
            .await
            .expect("the lone account is permitted");
            assert!(matches!(selected.reason, SelectionReason::OnlyAccount));
        }
    }

    // =========================================================================
    // EWS8: the five-hour admission stage at the local launcher
    // =========================================================================

    /// Seed `name`'s rolling 5-hour window with counts (`C-hat` = 1 000
    /// requests), `used` of them spent, observed now and resetting in
    /// `reset_in`, and its weekly window 10 % used resetting in
    /// `weekly_reset_in`.
    fn seed_admission_windows(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
        used: u64,
        reset_in: chrono::Duration,
        weekly_reset_in: chrono::Duration,
    ) -> Account {
        let now = Utc::now();
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Rolling5h,
            "",
            RateLimitInfo {
                requests_limit: Some(1_000),
                requests_remaining: Some(1_000 - used),
                reset_at: Some(now + reset_in),
                window_seconds: Some(5 * 3_600),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Weekly,
            "",
            RateLimitInfo {
                usage_percent: Some(10),
                reset_at: Some(now + weekly_reset_in),
                window_seconds: Some(604_800),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
        make_account(name, AgentSoftware::Claude)
    }

    async fn balanced(temp_dir: &TempDir) -> CredentialsConfig {
        setup_storage(temp_dir).await;
        let mut config = make_test_config(temp_dir);
        config.selection_strategy = SelectionStrategy::Balanced;
        config
    }

    /// EWS8 (`MAS-INV1`, `MAS-INV2`, SEL-P-S10 at the local launcher): the
    /// account with the largest overdue boost is denied by the gate (95 % of
    /// its 5-hour window spent, 4 hours left, one live session), so the
    /// launcher picks the admitted one and says so in the reason.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_launcher_never_picks_an_account_the_gate_denies() {
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let mut limits = no_usage();
        let overdue = seed_admission_windows(
            &mut limits,
            "overdue",
            950,
            chrono::Duration::hours(4),
            chrono::Duration::hours(1),
        );
        let fresh = seed_admission_windows(
            &mut limits,
            "fresh",
            0,
            chrono::Duration::hours(4),
            chrono::Duration::days(6),
        );
        let live = LiveSessionCounts::from([("overdue".to_string(), 1)]);
        let selected = select_credential_with_load(
            &config,
            &AgentSoftware::Claude,
            &[overdue, fresh],
            None,
            &live,
            &limits,
        )
        .await
        .expect("selects");
        assert_eq!(selected.account.name, "fresh", "{}", selected.reason);
        assert!(
            matches!(
                selected.reason,
                SelectionReason::Policy {
                    admission: Some(SlotAdmission::Admitted { .. }),
                    ..
                }
            ),
            "{:?}",
            selected.reason
        );
        assert!(selected.reason.to_string().contains("five-hour admission passed"));
    }

    /// SEL-T-133 at the local launcher (the manager's answer of 2026-11-17;
    /// MUT-113): the interactive override is the documented way past the cap
    /// and is logged at WARN; a scheduled launch never passes the cap. Both
    /// accounts hold the launcher's cap of 2 live sessions on fresh, unspent
    /// windows with 5 hours left: the rung-4 burn of the cap admits exactly 2,
    /// so the gate denies both at their cap. An interactive launch proceeds on
    /// one of them, its third session, with `five_hour_override` and the
    /// warning in the log; a scheduled one gets the scheduler's `Wait` and
    /// logs no warning.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_override_above_the_cap_is_logged_and_scheduled_launches_wait() {
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let mut limits = no_usage();
        let accounts = vec![
            seed_admission_windows(
                &mut limits,
                "x",
                0,
                chrono::Duration::hours(5),
                chrono::Duration::days(6),
            ),
            seed_admission_windows(
                &mut limits,
                "y",
                0,
                chrono::Duration::hours(5),
                chrono::Duration::days(5),
            ),
        ];
        let cap = PolicyWeights::default().max_concurrent_per_account;
        let live = LiveSessionCounts::from([("x".to_string(), cap), ("y".to_string(), cap)]);
        let select = |class| {
            select_credential_with_admission(
                &config,
                &AgentSoftware::Claude,
                &accounts,
                None,
                &live,
                &limits,
                class,
            )
        };

        let (selected, logged) = warnings_while(select(LaunchClass::Interactive)).await;
        let selected = selected.expect("an interactive launch is never refused");
        let SelectionReason::FiveHourOverride { admission } = selected.reason else {
            panic!("not overridden: {:?}", selected.reason);
        };
        let SlotAdmission::Overridden { live_sessions, .. } = admission else {
            panic!("not overridden: {admission:?}");
        };
        assert_eq!(
            live_sessions, cap,
            "the override binds a session above the cap"
        );
        let warning = admission.warning().expect("an override carries its warning");
        let line = logged
            .lines()
            .find(|line| line.contains("five_hour_override"))
            .unwrap_or_else(|| panic!("the override was not logged at WARN: {logged:?}"));
        assert!(line.contains("WARN"), "{line}");
        assert!(
            line.contains(&format!("account={}", selected.account.name)),
            "{line}"
        );
        assert!(line.contains(&warning), "{line}");

        let (waited, logged) = warnings_while(select(LaunchClass::Scheduled)).await;
        let error = waited.expect_err("a scheduled launch never passes the cap: it waits");
        assert!(
            error.downcast_ref::<AdmissionDeferredError>().is_some(),
            "{error:#}"
        );
        assert!(logged.is_empty(), "a wait is no override: {logged:?}");
    }

    /// SEL-T-135 at the local launcher (`OD-40`, decided
    /// 2026-11-17; `MAS-AREQ9`; MUT-115, MUT-116): `verified` reports only its
    /// weekly window (5-hour state `unknown`), so the weekly gate decides it;
    /// the launcher's selection records `Admitted` on the weekly window and
    /// bounds it by the launcher's configured cap (`[credentials.selection]
    /// max-concurrent-per-account`, which the launcher reads; the shipped 2
    /// when unset), so it takes a slot below the cap and none at it, at the
    /// default cap and at a configured cap of 4. `stale`, whose 5-hour
    /// reading is 20 minutes old, records `StaleReading` under the shipped
    /// cap, whatever is configured.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_account_with_no_binding_window_takes_the_launchers_configured_cap() {
        use ah_credentials::admission::UnavailableReason;
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let now = Utc::now();
        let mut limits = no_usage();
        limits.insert(
            AgentSoftware::Claude,
            "verified",
            WindowKind::Weekly,
            "",
            RateLimitInfo {
                usage_percent: Some(40),
                reset_at: Some(now + chrono::Duration::days(3)),
                window_seconds: Some(604_800),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
        let stale = seed_admission_windows(
            &mut limits,
            "stale",
            0,
            chrono::Duration::hours(5),
            chrono::Duration::days(6),
        );
        limits.insert(
            AgentSoftware::Claude,
            "stale",
            WindowKind::Rolling5h,
            "",
            RateLimitInfo {
                requests_limit: Some(1_000),
                requests_remaining: Some(1_000),
                reset_at: Some(now + chrono::Duration::hours(5)),
                window_seconds: Some(5 * 3_600),
                observed_at: now - chrono::Duration::minutes(20),
                ..RateLimitInfo::default()
            },
        );
        let accounts = vec![make_account("verified", AgentSoftware::Claude), stale];
        let cap = PolicyWeights::default().max_concurrent_per_account;
        let mut configured = config.clone();
        configured.selection = Some(ah_credentials::config::CredentialSelectionConfig {
            max_concurrent_per_account: Some(4),
            ..Default::default()
        });
        async fn select_under(
            config: &CredentialsConfig,
            accounts: &[Account],
            limits: &InMemoryLimitSnapshots,
            verified_live: u32,
            stale_live: u32,
        ) -> Result<SelectedCredential> {
            let live = LiveSessionCounts::from([
                ("verified".to_string(), verified_live),
                ("stale".to_string(), stale_live),
            ]);
            select_credential_with_admission(
                config,
                &AgentSoftware::Claude,
                accounts,
                None,
                &live,
                limits,
                LaunchClass::Scheduled,
            )
            .await
        }
        let (config_ref, accounts_ref, limits_ref) = (&config, &accounts, &limits);
        let select = |verified_live: u32, stale_live: u32| async move {
            select_under(
                config_ref,
                accounts_ref,
                limits_ref,
                verified_live,
                stale_live,
            )
            .await
            .expect("selects")
        };
        // Both accounts at their bound: since EWS9 no fallback binds above it,
        // so the scheduled launch waits on the cap.
        let waits_on_the_cap = |result: Result<SelectedCredential>| {
            let error = result.map(|selected| selected.reason.to_string()).expect_err("a Wait");
            let wait = error.downcast_ref::<AdmissionDeferredError>().expect("a Wait");
            assert_eq!(wait.cause, ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE);
        };
        let admission = |selected: &SelectedCredential| match &selected.reason {
            SelectionReason::Policy { admission, .. } => *admission,
            other => panic!("not the scored policy: {other:?}"),
        };

        let verified = select(cap - 1, cap).await;
        assert_eq!(verified.account.name, "verified", "{}", verified.reason);
        assert!(
            matches!(
                admission(&verified),
                Some(SlotAdmission::Admitted {
                    window: ah_credentials::admission::GatingWindow::Weekly,
                    ..
                })
            ),
            "{}",
            verified.reason
        );
        let stale = select(cap, cap - 1).await;
        assert_eq!(stale.account.name, "stale", "{}", stale.reason);
        assert!(
            matches!(
                admission(&stale),
                Some(SlotAdmission::Unavailable {
                    why: UnavailableReason::StaleReading { .. },
                    window: ah_credentials::admission::GatingWindow::FiveHour,
                })
            ),
            "{:?}",
            stale.reason
        );
        waits_on_the_cap(select_under(&config, &accounts, &limits, cap, cap).await);

        // A configured cap of 4 is what the launcher applies to `verified`
        // (EWS5): three live sessions still take a slot, which the shipped
        // cap would refuse, and four do not. `stale` stays on the shipped 2.
        let three = select_under(&configured, &accounts, &limits, 3, cap).await.expect("selects");
        assert_eq!(three.account.name, "verified", "{}", three.reason);
        assert!(
            matches!(
                admission(&three),
                Some(SlotAdmission::Admitted {
                    window: ah_credentials::admission::GatingWindow::Weekly,
                    ..
                })
            ),
            "{}",
            three.reason
        );
        let four = select_under(&configured, &accounts, &limits, 4, cap - 1)
            .await
            .expect("selects");
        assert_eq!(four.account.name, "stale", "{}", four.reason);
        waits_on_the_cap(select_under(&configured, &accounts, &limits, 4, cap).await);
        // The same three live sessions at the default cap exclude `verified`.
        let default_cap = select(3, cap - 1).await;
        assert_eq!(default_cap.account.name, "stale", "{}", default_cap.reason);
    }

    /// EWS8, the no-pass rule at the local launcher (SEL-T-110, W7): when the
    /// gate denies every account, an interactive launch proceeds on the
    /// lowest-load account with `five_hour_override` and its warning, and a
    /// scheduled one gets the scheduler's `Wait` with the eta.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn with_no_admitted_account_interactive_overrides_and_scheduled_waits() {
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let mut limits = no_usage();
        let accounts = vec![
            seed_admission_windows(
                &mut limits,
                "x",
                900,
                chrono::Duration::hours(4),
                chrono::Duration::days(6),
            ),
            seed_admission_windows(
                &mut limits,
                "y",
                980,
                chrono::Duration::hours(4),
                chrono::Duration::days(6),
            ),
        ];
        let live = LiveSessionCounts::from([("x".to_string(), 1), ("y".to_string(), 1)]);
        let selected = select_credential_with_admission(
            &config,
            &AgentSoftware::Claude,
            &accounts,
            None,
            &live,
            &limits,
            LaunchClass::Interactive,
        )
        .await
        .expect("an interactive launch is never refused");
        assert_eq!(selected.account.name, "x", "the lowest load");
        let SelectionReason::FiveHourOverride { admission } = selected.reason else {
            panic!("not overridden: {:?}", selected.reason);
        };
        assert!(matches!(
            admission,
            SlotAdmission::Overridden {
                live_sessions: 1,
                eta_ms: Some(_),
                ..
            }
        ));
        assert!(
            SelectionReason::FiveHourOverride { admission }
                .to_string()
                .starts_with("five_hour_override: no account passes")
        );

        let before = Utc::now();
        let error = select_credential_with_admission(
            &config,
            &AgentSoftware::Claude,
            &accounts,
            None,
            &live,
            &limits,
            LaunchClass::Scheduled,
        )
        .await
        .expect_err("a scheduled launch waits");
        let wait = error.downcast_ref::<AdmissionDeferredError>().expect("a Wait");
        assert_eq!(wait.cause, "five_hour_admission");
        assert!(wait.eta > before && wait.eta <= before + chrono::Duration::hours(5));
    }

    // =========================================================================
    // EWS9: the fail-safe cap at the local launcher's fallbacks (the manager's
    // direction of 2026-11-17; SEL-T-136, MUT-120). The launcher's cap is the
    // configured `max-concurrent-per-account`, 2 when unset as here.
    // =========================================================================

    /// Seed `name` with an unspent 5-hour window that resets in 30 minutes,
    /// so the gate admits it and only its concurrency bound (2) can stop it.
    fn seed_admitted_until_its_cap(limits: &mut InMemoryLimitSnapshots, name: &str) -> Account {
        seed_admission_windows(
            limits,
            name,
            0,
            chrono::Duration::minutes(30),
            chrono::Duration::days(5),
        )
    }

    /// Seed `name` with a 5-hour window at its limit until `lifts_in`: held
    /// by FC10, never tested by the gate.
    fn seed_at_its_limit(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
        lifts_in: chrono::Duration,
    ) -> Account {
        seed_admission_windows(limits, name, 1_000, lifts_in, chrono::Duration::days(5))
    }

    async fn launch(
        config: &CredentialsConfig,
        accounts: &[Account],
        live: &LiveSessionCounts,
        limits: &InMemoryLimitSnapshots,
        class: LaunchClass,
    ) -> Result<SelectedCredential> {
        select_credential_with_admission(
            config,
            &AgentSoftware::Claude,
            accounts,
            None,
            live,
            limits,
            class,
        )
        .await
    }

    fn concurrency_wait(result: Result<SelectedCredential>) -> AdmissionDeferredError {
        let error = result.map(|selected| selected.reason.to_string()).expect_err("a Wait");
        error.downcast_ref::<AdmissionDeferredError>().cloned().expect("a Wait")
    }

    /// The single-account shortcut is no way past the cap or the gate: a lone
    /// account at its bound makes a scheduled launch wait (`concurrency_cap`)
    /// and an interactive one go above it with `cap_override`; a lone account
    /// the gate refuses makes a scheduled launch wait (`five_hour_admission`).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_single_account_shortcut_keeps_the_cap_and_the_gate() {
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let mut limits = no_usage();
        let lone = seed_admitted_until_its_cap(&mut limits, "lone");
        let at_cap = LiveSessionCounts::from([("lone".to_string(), 2)]);
        let wait = concurrency_wait(
            launch(
                &config,
                std::slice::from_ref(&lone),
                &at_cap,
                &limits,
                LaunchClass::Scheduled,
            )
            .await,
        );
        assert_eq!(wait.cause, ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE);
        assert_eq!(wait.eta_account, "lone");
        let selected = launch(
            &config,
            std::slice::from_ref(&lone),
            &at_cap,
            &limits,
            LaunchClass::Interactive,
        )
        .await
        .expect("an interactive launch is never refused");
        let SelectionReason::CapOverride { admission } = selected.reason else {
            panic!("not the cap override: {}", selected.reason);
        };
        assert!(matches!(
            admission,
            SlotAdmission::CapOverridden {
                live_sessions: 2,
                bound: 2,
                ..
            }
        ));
        // Below its bound the lone account is still the only account.
        let below = LiveSessionCounts::from([("lone".to_string(), 1)]);
        let selected = launch(
            &config,
            std::slice::from_ref(&lone),
            &below,
            &limits,
            LaunchClass::Scheduled,
        )
        .await
        .expect("selects");
        assert!(
            matches!(selected.reason, SelectionReason::OnlyAccount),
            "{}",
            selected.reason
        );

        let refused = seed_admission_windows(
            &mut limits,
            "refused",
            950,
            chrono::Duration::hours(4),
            chrono::Duration::days(5),
        );
        let one_live = LiveSessionCounts::from([("refused".to_string(), 1)]);
        let wait = concurrency_wait(
            launch(
                &config,
                &[refused],
                &one_live,
                &limits,
                LaunchClass::Scheduled,
            )
            .await,
        );
        assert_eq!(wait.cause, "five_hour_admission");
    }

    /// The most-recently-used fallback binds no account at its bound: with
    /// the most recently used account at its bound and the other backed off
    /// (no candidate of the scored selection) but below its bound, it takes
    /// the backed-off one; with both at their bound a scheduled launch waits
    /// and an interactive one takes `cap_override`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_most_recently_used_fallback_keeps_the_cap() {
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let mut limits = no_usage();
        let recent = seed_admitted_until_its_cap(&mut limits, "recent");
        let mut backed_off = seed_admitted_until_its_cap(&mut limits, "backed-off");
        backed_off.telemetry.next_verify_after = Some(Utc::now() + chrono::Duration::hours(1));
        let accounts = [recent.clone(), backed_off];
        let live = LiveSessionCounts::from([("recent".to_string(), 2)]);
        let selected = launch(&config, &accounts, &live, &limits, LaunchClass::Scheduled)
            .await
            .expect("selects");
        assert_eq!(selected.account.name, "backed-off", "{}", selected.reason);
        assert!(matches!(
            selected.reason,
            SelectionReason::PolicyFallbackMostRecentlyUsed
        ));

        let other = seed_admitted_until_its_cap(&mut limits, "other");
        let both = [recent, other];
        let full = LiveSessionCounts::from([("recent".to_string(), 2), ("other".to_string(), 2)]);
        let wait =
            concurrency_wait(launch(&config, &both, &full, &limits, LaunchClass::Scheduled).await);
        assert_eq!(wait.cause, ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE);
        let selected = launch(&config, &both, &full, &limits, LaunchClass::Interactive)
            .await
            .expect("an interactive launch is never refused");
        assert!(
            matches!(selected.reason, SelectionReason::CapOverride { .. }),
            "{}",
            selected.reason
        );
    }

    /// The every-account-at-its-limit fallback (FC10) binds no account at its
    /// bound: it takes the account whose limit lifts first among those below
    /// their bound, and with every one at its bound a scheduled launch waits.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_all_at_limit_fallback_keeps_the_cap() {
        let temp_dir = TempDir::new().unwrap();
        let config = balanced(&temp_dir).await;
        let mut limits = no_usage();
        let soon = seed_at_its_limit(&mut limits, "soon", chrono::Duration::minutes(10));
        let later = seed_at_its_limit(&mut limits, "later", chrono::Duration::hours(2));
        let accounts = [soon, later];
        let live = LiveSessionCounts::from([("soon".to_string(), 2)]);
        let selected = launch(&config, &accounts, &live, &limits, LaunchClass::Scheduled)
            .await
            .expect("selects");
        assert_eq!(selected.account.name, "later", "{}", selected.reason);
        assert!(matches!(
            selected.reason,
            SelectionReason::AllAtLimit { .. }
        ));

        let full = LiveSessionCounts::from([("soon".to_string(), 2), ("later".to_string(), 2)]);
        let wait = concurrency_wait(
            launch(&config, &accounts, &full, &limits, LaunchClass::Scheduled).await,
        );
        assert_eq!(wait.cause, ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE);
    }

    // =========================================================================
    // EWS9 S2b: the fail-safe cap at the launcher's other strategies (the
    // manager's direction of 2026-11-17; SEL-T-136). `default`, `round-robin`
    // and `highest-limit` order the accounts their own way, but none of them
    // binds a new session to an account at its concurrency bound or to one
    // the admission stage refused, and with no account left they end as the
    // scored strategy does (`bound_exhausted_outcome`, OD-25). The cap is the
    // configured `max-concurrent-per-account`, 2 when unset as here.
    // =========================================================================

    /// The strategies other than the scored one.
    const ORDERING_STRATEGIES: [SelectionStrategy; 3] = [
        SelectionStrategy::Default,
        SelectionStrategy::RoundRobin,
        SelectionStrategy::HighestLimit,
    ];

    async fn with_strategy(temp_dir: &TempDir, strategy: SelectionStrategy) -> CredentialsConfig {
        setup_storage(temp_dir).await;
        let mut config = make_test_config(temp_dir);
        config.selection_strategy = strategy;
        config
    }

    /// Seed `name` with a 5-hour window the gate refuses: 95 % of its
    /// 1 000 requests spent with 4 hours left (the fixture of
    /// [`the_launcher_never_picks_an_account_the_gate_denies`], with one live
    /// session).
    fn seed_refused(limits: &mut InMemoryLimitSnapshots, name: &str) -> Account {
        seed_admission_windows(
            limits,
            name,
            950,
            chrono::Duration::hours(4),
            chrono::Duration::days(5),
        )
    }

    /// The fixtures' premise, checked through the scored strategy (whose
    /// admission is tested above): a scheduled launch on `account` alone
    /// under `live` waits with `cause`, or is placed when `cause` is `None`.
    async fn premise(
        temp_dir: &TempDir,
        account: &Account,
        live: &LiveSessionCounts,
        limits: &InMemoryLimitSnapshots,
        cause: Option<&str>,
    ) {
        let config = balanced(temp_dir).await;
        let result = launch(
            &config,
            std::slice::from_ref(account),
            live,
            limits,
            LaunchClass::Scheduled,
        )
        .await;
        match cause {
            Some(cause) => assert_eq!(concurrency_wait(result).cause, cause, "{}", account.name),
            None => {
                result
                    .unwrap_or_else(|error| panic!("{} is not admitted: {error:#}", account.name));
            }
        }
    }

    /// `default` takes the most recently used account with room: not the
    /// most recently used one at its bound, nor one the gate refuses; with
    /// every account at its bound a scheduled launch waits on the cap and an
    /// interactive one goes above it only by `cap_override`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_default_strategy_keeps_the_cap_and_the_gate() {
        let temp_dir = TempDir::new().unwrap();
        let config = with_strategy(&temp_dir, SelectionStrategy::Default).await;
        let mut limits = no_usage();
        // Most recently used first, as `resolve_account` sorts them.
        let recent = seed_admitted_until_its_cap(&mut limits, "recent");
        let refused = seed_refused(&mut limits, "refused");
        let older = seed_admitted_until_its_cap(&mut limits, "older");
        let one_live = LiveSessionCounts::from([("refused".to_string(), 1)]);
        premise(
            &temp_dir,
            &refused,
            &one_live,
            &limits,
            Some("five_hour_admission"),
        )
        .await;

        let at_cap = LiveSessionCounts::from([("recent".to_string(), 2)]);
        let accounts = [recent.clone(), older.clone()];
        let selected = launch(&config, &accounts, &at_cap, &limits, LaunchClass::Scheduled)
            .await
            .expect("selects");
        assert_eq!(selected.account.name, "older", "{}", selected.reason);
        assert!(
            matches!(selected.reason, SelectionReason::MostRecentlyUsed),
            "{}",
            selected.reason
        );

        let accounts = [refused, older.clone()];
        let selected = launch(
            &config,
            &accounts,
            &one_live,
            &limits,
            LaunchClass::Scheduled,
        )
        .await
        .expect("selects");
        assert_eq!(selected.account.name, "older", "{}", selected.reason);

        let accounts = [recent, older];
        let full = LiveSessionCounts::from([("recent".to_string(), 2), ("older".to_string(), 2)]);
        let wait = concurrency_wait(
            launch(&config, &accounts, &full, &limits, LaunchClass::Scheduled).await,
        );
        assert_eq!(wait.cause, ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE);
        let selected = launch(&config, &accounts, &full, &limits, LaunchClass::Interactive)
            .await
            .expect("an interactive launch is never refused");
        assert!(
            matches!(selected.reason, SelectionReason::CapOverride { .. }),
            "{}",
            selected.reason
        );
    }

    /// `round-robin` rotates over the accounts with room only: with one
    /// account at its bound and one the gate refuses, every launch of the
    /// rotation takes the third.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_round_robin_strategy_keeps_the_cap_and_the_gate() {
        let temp_dir = TempDir::new().unwrap();
        let config = with_strategy(&temp_dir, SelectionStrategy::RoundRobin).await;
        let mut limits = no_usage();
        let accounts = [
            seed_admitted_until_its_cap(&mut limits, "room"),
            seed_admitted_until_its_cap(&mut limits, "at-cap"),
            seed_refused(&mut limits, "refused"),
        ];
        let live = LiveSessionCounts::from([("at-cap".to_string(), 2), ("refused".to_string(), 1)]);
        premise(
            &temp_dir,
            &accounts[2],
            &live,
            &limits,
            Some("five_hour_admission"),
        )
        .await;
        for turn in 0..4 {
            let selected = launch(&config, &accounts, &live, &limits, LaunchClass::Scheduled)
                .await
                .expect("selects");
            assert_eq!(
                selected.account.name, "room",
                "turn {turn}: {}",
                selected.reason
            );
            assert!(
                matches!(selected.reason, SelectionReason::RoundRobin { .. }),
                "turn {turn}: {}",
                selected.reason
            );
        }
    }

    /// Seed `name` with only a 5-hour window of `limit` requests, `used` of
    /// them spent, observed now and resetting in `reset_in`: the window the
    /// `highest-limit` strategy reads (`AccountLimits::usage_window`) and the
    /// gate decides on.
    fn seed_five_hour_counts(
        limits: &mut InMemoryLimitSnapshots,
        name: &str,
        limit: u64,
        used: u64,
        reset_in: chrono::Duration,
    ) -> Account {
        let now = Utc::now();
        limits.insert(
            AgentSoftware::Claude,
            name,
            WindowKind::Rolling5h,
            "",
            RateLimitInfo {
                requests_limit: Some(limit),
                requests_remaining: Some(limit - used),
                reset_at: Some(now + reset_in),
                window_seconds: Some(5 * 3_600),
                observed_at: now,
                ..RateLimitInfo::default()
            },
        );
        make_account(name, AgentSoftware::Claude)
    }

    /// `highest-limit` takes the account with the most requests left among
    /// those with room: not the one with the most left at its bound, nor the
    /// runner-up the gate refuses (95 % of a larger window spent).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_highest_limit_strategy_keeps_the_cap_and_the_gate() {
        let temp_dir = TempDir::new().unwrap();
        let config = with_strategy(&temp_dir, SelectionStrategy::HighestLimit).await;
        let mut limits = no_usage();
        let thirty_minutes = chrono::Duration::minutes(30);
        let accounts = [
            seed_five_hour_counts(&mut limits, "most", 1_000, 0, thirty_minutes),
            seed_five_hour_counts(
                &mut limits,
                "refused",
                10_000,
                9_500,
                chrono::Duration::hours(4),
            ),
            seed_five_hour_counts(&mut limits, "less", 1_000, 600, thirty_minutes),
        ];
        let live = LiveSessionCounts::from([("most".to_string(), 2), ("refused".to_string(), 1)]);
        premise(
            &temp_dir,
            &accounts[1],
            &live,
            &limits,
            Some("five_hour_admission"),
        )
        .await;
        premise(&temp_dir, &accounts[2], &live, &limits, None).await;
        let selected = launch(&config, &accounts, &live, &limits, LaunchClass::Scheduled)
            .await
            .expect("selects");
        assert_eq!(selected.account.name, "less", "{}", selected.reason);
        assert!(
            matches!(
                selected.reason,
                SelectionReason::HighestLimit { remaining: 400 }
            ),
            "{}",
            selected.reason
        );
    }

    /// The single-account shortcut of every other strategy is no way past
    /// the cap or the gate, as it is not for the scored one
    /// ([`the_single_account_shortcut_keeps_the_cap_and_the_gate`]).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_single_account_shortcut_of_every_strategy_keeps_the_cap_and_the_gate() {
        for strategy in ORDERING_STRATEGIES {
            let temp_dir = TempDir::new().unwrap();
            let config = with_strategy(&temp_dir, strategy).await;
            let mut limits = no_usage();
            let lone = seed_admitted_until_its_cap(&mut limits, "lone");
            let lone = std::slice::from_ref(&lone);
            let at_cap = LiveSessionCounts::from([("lone".to_string(), 2)]);
            let wait = concurrency_wait(
                launch(&config, lone, &at_cap, &limits, LaunchClass::Scheduled).await,
            );
            assert_eq!(
                wait.cause,
                ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE,
                "{strategy:?}"
            );
            let selected = launch(&config, lone, &at_cap, &limits, LaunchClass::Interactive)
                .await
                .expect("an interactive launch is never refused");
            assert!(
                matches!(
                    selected.reason,
                    SelectionReason::CapOverride {
                        admission: SlotAdmission::CapOverridden {
                            live_sessions: 2,
                            bound: 2,
                            ..
                        }
                    }
                ),
                "{strategy:?}: {}",
                selected.reason
            );
            let below = LiveSessionCounts::from([("lone".to_string(), 1)]);
            let selected = launch(&config, lone, &below, &limits, LaunchClass::Scheduled)
                .await
                .expect("selects");
            assert!(
                matches!(selected.reason, SelectionReason::OnlyAccount),
                "{strategy:?}: {}",
                selected.reason
            );

            let refused = seed_refused(&mut limits, "refused");
            let one_live = LiveSessionCounts::from([("refused".to_string(), 1)]);
            let wait = concurrency_wait(
                launch(
                    &config,
                    std::slice::from_ref(&refused),
                    &one_live,
                    &limits,
                    LaunchClass::Scheduled,
                )
                .await,
            );
            assert_eq!(wait.cause, "five_hour_admission", "{strategy:?}");
        }
    }

    /// The every-account-at-its-limit choice (FC10) of every other strategy
    /// takes, among the accounts below their bound, the one whose limit lifts
    /// first, and with every one at its bound a scheduled launch waits, as
    /// the scored strategy's does ([`the_all_at_limit_fallback_keeps_the_cap`]).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_all_at_limit_choice_of_every_strategy_keeps_the_cap() {
        for strategy in ORDERING_STRATEGIES {
            let temp_dir = TempDir::new().unwrap();
            let config = with_strategy(&temp_dir, strategy).await;
            let mut limits = no_usage();
            let soon = seed_at_its_limit(&mut limits, "soon", chrono::Duration::minutes(10));
            let later = seed_at_its_limit(&mut limits, "later", chrono::Duration::hours(2));
            let accounts = [soon, later];
            let live = LiveSessionCounts::from([("soon".to_string(), 2)]);
            let selected = launch(&config, &accounts, &live, &limits, LaunchClass::Scheduled)
                .await
                .expect("selects");
            assert_eq!(
                selected.account.name, "later",
                "{strategy:?}: {}",
                selected.reason
            );
            assert!(
                matches!(selected.reason, SelectionReason::AllAtLimit { .. }),
                "{strategy:?}: {}",
                selected.reason
            );

            let full = LiveSessionCounts::from([("soon".to_string(), 2), ("later".to_string(), 2)]);
            let wait = concurrency_wait(
                launch(&config, &accounts, &full, &limits, LaunchClass::Scheduled).await,
            );
            assert_eq!(
                wait.cause,
                ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE,
                "{strategy:?}"
            );
        }
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Account resolution engine for credential selection.
//!
//! Implements the M5 account resolution priority chain:
//! 1. Explicit CLI flag (`--account <name>`)
//! 2. Task metadata (if applicable)
//! 3. Config defaults (`credentials.defaults.<agent>`)
//! 4. Most-recent active account for agent type
//! 5. Interactive prompt (if multiple accounts, no default)
//! 6. Fallback to environment variables (existing behavior)
//!
//! Every step is constrained by the session's repository LLM policy when one
//! is given ([`AccountResolutionConfig::repo_policy`], `RAR-AREQ4`): an explicit
//! account outside the permitted set is refused, a task hint or configured
//! default outside it is skipped, implicit selection only ever sees permitted
//! accounts, and when the governed repositories restrict anything the
//! environment fallback is refused rather than launching on ambient
//! credentials nobody can attribute to a permitted account.
//!
//! Every implicit step is bounded by the fail-safe concurrency cap and the
//! admission stage of the selection library
//! (`specs/Credentials-Management.md` § Five-hour admission, "Every binding
//! path"): a task hint or configured default at its account's bound, or on an
//! account the gate refuses, is skipped, and the single-active-account
//! shortcut goes through the selection. Only the explicit `--account` (and the
//! person's pick at the interactive prompt) is outside them (`MAS-INV5`).

use ah_credentials::account_health::AccountHealthRecord;
use ah_credentials::config::EffectiveRepoLlmPolicy;
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig,
    NoPermittedAccountError, SelectionStrategy,
};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::io::Write;
use tracing::{debug, info, warn};

/// Result of account resolution, indicating how credentials should be obtained.
#[derive(Debug, Clone)]
pub enum ResolvedCredentials {
    /// Use a specific stored account with credentials copied from the registry.
    /// Boxed to avoid large enum variant size difference (Account includes telemetry).
    Account(Box<Account>),
    /// No stored account - fall back to environment variables / existing behavior
    EnvironmentFallback,
}

/// Configuration for account resolution
#[derive(Debug, Clone)]
pub struct AccountResolutionConfig {
    /// Explicit account from the CLI flag (highest priority): a bare name or
    /// alias, or an `<agent>:<name>` label ([`LaunchAccount::lookup_key`]),
    /// which matches only that agent's account.
    pub explicit_account: Option<String>,
    /// Agent type to resolve for
    pub agent: AgentSoftware,
    /// Whether interactive prompting is allowed
    pub allow_interactive: bool,
    /// Task metadata containing account hints (optional)
    pub task_account_hint: Option<String>,
    /// The effective LLM policy over the session's governed repositories
    /// (`GovernedRepos(S)`), when the launch has any. `None` leaves selection
    /// unconstrained (no repository content, or no policy configured).
    pub repo_policy: Option<EffectiveRepoLlmPolicy>,
    /// Live AH-managed sessions per account (`RAR4`), from the daemon session
    /// registry: the scored policy weighs each candidate by its real load.
    /// Empty when no registry is reachable.
    pub live_session_counts: ah_credentials::LiveSessionCounts,
    /// The accounts' usage windows (the account limits store of the daemon
    /// database, `specs/Account-Limits-Dashboard.md`, milestone AL9), which
    /// the scored and highest-limit strategies read. Empty when no database
    /// is reachable ([`no_limit_snapshots`]).
    pub limit_snapshots: std::sync::Arc<dyn ah_credentials::LimitSnapshotSource>,
    /// The session's persisted account affinity, for a continuation of a
    /// session that already ran (`RAR4`): its cumulative repository LLM policy
    /// narrows every choice here exactly like [`Self::repo_policy`] does.
    pub persisted_affinity: Option<ah_domain_types::SessionAccountAffinity>,
}

/// A usage source with no window: what account resolution reads when no
/// account limits store is reachable.
pub fn no_limit_snapshots() -> std::sync::Arc<dyn ah_credentials::LimitSnapshotSource> {
    std::sync::Arc::new(ah_credentials::StoreLimitSnapshots::default())
}

impl AccountResolutionConfig {
    /// Whether the repository policy (and the session's persisted policy)
    /// permits `account`.
    fn permits(&self, account: &Account) -> bool {
        self.repo_policy.as_ref().is_none_or(|policy| policy.permits_account(account))
            && crate::agent::session_affinity::persisted_permits(
                self.persisted_affinity.as_ref(),
                account,
            )
    }

    /// Until when `account` is known to be at a usage limit: a plan window
    /// reported at its limit whose reset is still ahead, read from
    /// [`Self::limit_snapshots`] (FC10). `None` when it is not known to be.
    fn limited_until(&self, account: &Account) -> Option<chrono::DateTime<chrono::Utc>> {
        self.limit_snapshots.account_limits(account).limited_until(chrono::Utc::now())
    }

    /// Whether the repository policy (or the session's persisted policy)
    /// restricts anything, so that ambient (unregistered) credentials cannot
    /// stand in for a permitted account.
    fn policy_restricts(&self) -> bool {
        self.repo_policy.as_ref().is_some_and(EffectiveRepoLlmPolicy::restricts)
            || crate::agent::session_affinity::persisted_restricts(self.persisted_affinity.as_ref())
    }
}

/// The fail-closed error for a launch whose governed repositories restrict LLM
/// accounts but for which no permitted stored account is available.
fn no_permitted_account(
    resolution_config: &AccountResolutionConfig,
    candidates: impl IntoIterator<Item = String>,
) -> anyhow::Error {
    match &resolution_config.repo_policy {
        Some(policy) => anyhow::Error::new(NoPermittedAccountError::new(
            &resolution_config.agent,
            candidates,
            policy,
        ))
        .context(
            "The session's governed repositories restrict which LLM accounts may see their \
             code, and no permitted account is available; add a permitted account with \
             'ah credentials add', or narrow the session's repositories",
        ),
        None => anyhow::anyhow!(
            "{}: no account permitted by the session's persisted repository LLM policy \
             (permitted: {}; history-exposed repositories: {}) is available",
            ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
            resolution_config
                .persisted_affinity
                .as_ref()
                .and_then(|a| a.effective_allowed_accounts.as_ref())
                .map_or_else(|| "any".to_string(), |accounts| accounts.join(", ")),
            resolution_config
                .persisted_affinity
                .as_ref()
                .map(|a| a.history_exposed_repositories.join(", "))
                .unwrap_or_default()
        ),
    }
}

/// Refuse a local launch of a login the remote LLM proxy holds, or of a
/// retired copy of one (`credential_held_by_llm_proxy`, decision Q25).
pub fn refuse_held_account(account: &Account) -> Result<()> {
    // An account listed from the vault whose secrets are all on other
    // devices (a metadata entry, decision Q68) names its holders.
    if let Some(refusal) = crate::credentials::vault_accounts::metadata_launch_refusal(account) {
        anyhow::bail!("{refusal}");
    }
    let Some(holder) = account.holder.as_ref() else {
        return Ok(());
    };
    if account.status == AccountStatus::Retired {
        anyhow::bail!(
            "credential_held_by_llm_proxy: account '{}' is a retired copy of a login that \
             device {} holds; it cannot be used (`ah credentials remove` deletes it)",
            account.name,
            holder.device
        );
    }
    anyhow::bail!(
        "credential_held_by_llm_proxy: account '{}' is held by the remote LLM proxy, which \
         refreshes it alone; a local launch would refresh it too. Launch through the proxy \
         (`[llm-proxy] url` pointing at it) instead",
        account.name
    )
}

/// Resolve which credential account to use for an agent session.
///
/// This function implements the M5 priority chain for account selection:
/// 1. Explicit CLI flag (`--account <name>`)
/// 2. Task metadata (if applicable)
/// 3. Config defaults (`credentials.defaults.<agent>`)
/// 4. Most-recent active account for agent type
/// 5. Interactive prompt (if multiple accounts, no default)
/// 6. Fallback to environment variables (existing behavior)
///
/// # Arguments
/// * `credentials_config` - Configuration for the credentials system
/// * `resolution_config` - Parameters for this resolution request
///
/// # Returns
/// * `ResolvedCredentials::Account(account)` - Use the specified stored account
/// * `ResolvedCredentials::EnvironmentFallback` - No stored account; use env vars
///
/// # Errors
/// An explicit `--account <name>` request fails closed: if the registry cannot
/// be loaded, or the named account is not in it, this returns an error rather
/// than falling back to environment credentials, so a pinned identity is never
/// silently replaced by an ambient one. A registry that cannot be loaded still
/// falls back to `EnvironmentFallback` when no account was explicitly requested
/// (priority 6 above).
pub async fn resolve_account(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
) -> Result<ResolvedCredentials> {
    resolve_account_noting(credentials_config, resolution_config, &mut None).await
}

/// [`resolve_account`], also handing back the [`AccountNotice`] the launch
/// printed, when it printed one: the caller records it on the session
/// (`AgentStartArgs`), so `ah session show`, the hub and the monitor see why
/// the session runs on an account known to be at a limit.
pub async fn resolve_account_with_notice(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
) -> Result<(ResolvedCredentials, Option<AccountNotice>)> {
    let mut notice = None;
    let resolved =
        resolve_account_noting(credentials_config, resolution_config, &mut notice).await?;
    Ok((resolved, notice))
}

async fn resolve_account_noting(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
    notice: &mut Option<AccountNotice>,
) -> Result<ResolvedCredentials> {
    let registry = AccountRegistry::new(credentials_config.clone());

    // Try to load the registry; if it fails or is empty, fall back to env vars.
    //
    // An implicit launch may legitimately have no readable registry, and
    // priority 6 below is exactly that documented fallback. An explicit
    // `--account <name>` request is different: the user pinned one identity, so
    // an unreadable registry must not silently launch the agent under whatever
    // ambient `OPENAI_API_KEY`/`ANTHROPIC_API_KEY` happens to be exported. That
    // case fails closed.
    //
    // Neither branch reports the load error itself, in an error or in a log.
    // `ah_credentials::Error::Toml` renders the TOML decoder diagnostic, which
    // quotes the offending line of `accounts.toml` verbatim — and that line can
    // be a secret. `CredentialReferenceError` is this crate's existing
    // secret-free classification for an unreadable credential store (see
    // `ah_credentials::references`); reuse it rather than leaking the registry
    // source to a user-facing error or a DEBUG sink.
    if registry.load().await.is_err() {
        if let Some(account_name) = &resolution_config.explicit_account {
            debug!(
                "Failed to load account registry while resolving explicit account '{}'",
                account_name
            );
            return Err(ah_credentials::CredentialReferenceError::Unavailable).with_context(|| {
                format!(
                    "Account '{}' was explicitly requested, but the credential account registry could not be loaded. \
                     Repair or restore the registry, or run 'ah credentials list' to inspect it.",
                    account_name
                )
            });
        }
        if resolution_config.policy_restricts() {
            // The governed repositories restrict accounts or providers, and
            // the ambient environment credentials cannot be attributed to a
            // permitted account. Fail closed.
            return Err(no_permitted_account(resolution_config, Vec::new())).context(
                "the credential account registry could not be loaded, so no permitted account \
                 can be selected for the session's governed repositories",
            );
        }
        warn!(
            agent = ?resolution_config.agent,
            "Could not load the credential account registry; continuing with environment credentials. Run 'ah health' to diagnose the account registry."
        );
        return Ok(ResolvedCredentials::EnvironmentFallback);
    }

    let agent = &resolution_config.agent;
    // Credentials-Management.md § Accounts their organization refuses: read
    // once for every path below.
    let refusals = store_organization_refusals(credentials_config).await;

    // Priority 1: Explicit CLI flag
    if let Some(account_name) = &resolution_config.explicit_account {
        debug!(
            "Resolving explicit account '{}' for agent {:?}",
            account_name, agent
        );

        // An `<agent>:<name>` label (what `ah accounts list` prints) names
        // exactly one account: that agent's, by name or alias, and nothing
        // else, so a stale or mistyped label never lands on a same-named
        // account of another agent. A bare name first tries an exact match by
        // (name, agent); then by alias or name across all agents (the
        // account implies the agent type).
        let label = LaunchAccount::parse(account_name).ok().filter(|label| label.agent.is_some());
        let found = match label {
            Some(LaunchAccount {
                agent: Some(label_agent),
                name,
            }) => registry.all_accounts().await.into_iter().find(|account| {
                account.agent == label_agent && (account.name == name || account.has_alias(&name))
            }),
            _ => match registry.find_account_by_name_and_agent(account_name, agent).await {
                Some(account) => Some(account),
                None => registry.find_account(account_name).await,
            },
        };
        if let Some(account) = found {
            // A held login is never used for a local launch, and never
            // projected into an AH-managed agent home, because the agent there
            // would refresh it too (`specs/Remote-LLM-Proxy-Held-Login-Custody.md`, Q25).
            refuse_held_account(&account)?;
            // An explicit account outside the governed repositories' permitted
            // set is refused (`RAR-AREQ4`): pinning an identity never bypasses
            // repository policy.
            if !resolution_config.permits(&account) {
                return Err(no_permitted_account(
                    resolution_config,
                    [account.name.clone()],
                ))
                .with_context(|| {
                    format!(
                        "Account '{}' was explicitly requested, but the session's governed \
                         repositories do not permit it",
                        account.name
                    )
                });
            }
            // FC10: an account the user named is used even when it is known
            // to be at a limit (the user asked for it), with a warning saying
            // so, since the agent will most likely report the limit at once.
            if let Some(until) = resolution_config.limited_until(&account) {
                warn!(
                    "Account '{}' for {:?} is at a usage limit until {}; using it because \
                     --account named it",
                    account.name,
                    account.agent,
                    until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                );
            }
            // A pin is the person's choice, so it never fails over: a pinned
            // account its organization refuses stops the launch, saying why
            // and how to clear it (§ Accounts their organization refuses,
            // rule 3).
            if let Some(reason) = organization_refusal_reason(&refusals, &account) {
                anyhow::bail!("{}", pinned_refusal_message(&account, &reason));
            }
            info!(
                "Using explicitly specified account '{}' for {:?}",
                account.name, account.agent
            );
            return Ok(ResolvedCredentials::Account(Box::new(account)));
        }

        // Account not found - this is an error for explicit specification.
        // When the name belongs to another agent's account and the launch's
        // agent is fixed (a label, or a launcher's narrowed bare name), say
        // so: "not found" alone reads as a typo, and the operator's account
        // exists.
        if let Ok(LaunchAccount {
            agent: Some(launched),
            name,
        }) = LaunchAccount::parse(account_name)
        {
            let other = registry
                .all_accounts()
                .await
                .into_iter()
                .find(|other| {
                    other.agent != launched && (other.name == name || other.has_alias(&name))
                })
                .map(|other| other.agent);
            if let Some(other) = other {
                anyhow::bail!(
                    "Account '{account_name}' not found. --account {name:?} names a {other} \
                     account, and this launch needs a {launched} account: {launched} cannot \
                     use another agent's credential, and the launch does not start {other} \
                     instead. Pass one of {launched}'s accounts (`ah accounts list` shows \
                     them), or launch {other}.{held}",
                    held = if ah_credentials::held::account_agents_serving(launched)
                        .contains(&other)
                    {
                        format!(
                            " A held {other} login serves {launched} only through a remote \
                             LLM proxy, never in a local launch.",
                            other = other.cli_arg(),
                            launched = launched.cli_arg(),
                        )
                    } else {
                        String::new()
                    },
                    other = other.cli_arg(),
                    launched = launched.cli_arg(),
                );
            }
        }
        anyhow::bail!(
            "Account '{}' not found. Run 'ah credentials list' to see available accounts.",
            account_name
        );
    }

    // Priority 2: Task metadata hint
    if let Some(task_account) = &resolution_config.task_account_hint {
        debug!(
            "Checking task metadata account hint '{}' for agent {:?}",
            task_account, agent
        );

        if let Some(account) = registry.find_account_by_name_and_agent(task_account, agent).await {
            if let Some(reason) = launch_unusable_reason(credentials_config, &account).await {
                // A hint never names an account the selection below would
                // not choose: one not active, out of good standing, or
                // without a credential this host can launch.
                warn!(
                    "Task metadata referenced account '{}' for {:?}, which this launch cannot use: {reason}; continuing resolution",
                    account.name, agent
                );
            } else if !resolution_config.permits(&account) {
                warn!(
                    "Task metadata referenced account '{}' for {:?}, which the session's governed repositories do not permit; continuing resolution",
                    account.name, agent
                );
            } else if let Some(reason) = organization_refusal_reason(&refusals, &account) {
                warn!(
                    "Task metadata referenced account '{}' for {:?}, which is not usable here: {reason}; continuing resolution",
                    account.name, agent
                );
            } else if let Some(until) = resolution_config.limited_until(&account) {
                // FC10: a hint is a preference; it never starts a launch on
                // an account known to be at a limit. Selection below prefers
                // any account that is not (and, when every account is, the
                // one whose limit lifts first).
                info!(
                    "Task metadata referenced account '{}' for {:?}, which is at a usage limit until {}; continuing resolution",
                    account.name, agent, until
                );
            } else if !pin_may_bind(credentials_config, resolution_config, &account).await? {
                // The fail-safe cap holds at every binding path: a hint is a
                // preference (rule 2), so it never binds a new session to an
                // account at its concurrency bound or one the admission stage
                // refuses; the launch spills to the selection below.
                info!(
                    "Task metadata referenced account '{}' for {:?}, which is at its concurrency cap or refused by admission; continuing resolution",
                    account.name, agent
                );
            } else if !has_launch_readable_credential_file(
                credentials_config,
                &account,
                "task metadata",
            )
            .await
            {
                warn!(
                    "Task metadata referenced account '{}' for {:?}, but its credential file is not launch-readable; continuing resolution",
                    account.name, agent
                );
            } else {
                info!(
                    "Using account '{}' from task metadata for {:?}",
                    account.name, agent
                );
                *notice = notice_for_preference(
                    credentials_config,
                    resolution_config,
                    &account,
                    "task's",
                )
                .await;
                return Ok(ResolvedCredentials::Account(Box::new(account)));
            }
        } else {
            // Task hint not found - warn but continue
            warn!(
                "Task metadata referenced account '{}' which was not found, continuing resolution",
                task_account
            );
        }
    }

    // Priority 3: Config defaults
    let agent_key = agent.cli_arg();
    if let Some(default_account) = credentials_config.default_account_for_agent(agent_key) {
        debug!(
            "Checking config default account '{}' for agent {:?}",
            default_account, agent
        );

        let mut default_account_found = false;

        if let Some(account) = registry.find_account_by_name_and_agent(default_account, agent).await
        {
            default_account_found = true;
            if let Some(reason) = launch_unusable_reason(credentials_config, &account).await {
                // As a hint: the default is skipped where the selection
                // below would not choose it.
                warn!(
                    "Config default account '{}' for {:?} cannot be used by this launch: {reason}, continuing resolution",
                    account.name, agent
                );
            } else if !resolution_config.permits(&account) {
                warn!(
                    "Config default account '{}' for {:?} is not permitted by the session's governed repositories, continuing resolution",
                    account.name, agent
                );
            } else if let Some(reason) = organization_refusal_reason(&refusals, &account) {
                warn!(
                    "Config default account '{}' for {:?} is not usable here: {reason}, continuing resolution",
                    account.name, agent
                );
            } else if let Some(until) = resolution_config.limited_until(&account) {
                // FC10: a configured default is a preference, never a pin to
                // an account known to be at a limit. Selection below prefers
                // any account that is not (and, when every account is, the
                // one whose limit lifts first).
                info!(
                    "Config default account '{}' for {:?} is at a usage limit until {}, continuing resolution",
                    account.name, agent, until
                );
            } else if !pin_may_bind(credentials_config, resolution_config, &account).await? {
                // A configured default is a preference too (rule 2): never a
                // new session above its account's concurrency bound or on an
                // account the admission stage refuses.
                info!(
                    "Config default account '{}' for {:?} is at its concurrency cap or refused by admission, continuing resolution",
                    account.name, agent
                );
            } else if has_launch_readable_credential_file(
                credentials_config,
                &account,
                "config default",
            )
            .await
            {
                info!(
                    "Using default account '{}' for {:?} from config",
                    account.name, agent
                );
                *notice = notice_for_preference(
                    credentials_config,
                    resolution_config,
                    &account,
                    "configured default",
                )
                .await;
                return Ok(ResolvedCredentials::Account(Box::new(account)));
            } else {
                warn!(
                    "Config default account '{}' for {:?} has no launch-readable credential file, continuing resolution",
                    account.name, agent
                );
            }
        }

        // Also check by alias
        if let Some(account) = registry.find_account(default_account).await {
            if &account.agent == agent && !resolution_config.permits(&account) {
                default_account_found = true;
                warn!(
                    "Config default account '{}' for {:?} (via alias) is not permitted by the session's governed repositories, continuing resolution",
                    account.name, agent
                );
            } else if &account.agent == agent {
                default_account_found = true;
                if let Some(reason) = launch_unusable_reason(credentials_config, &account).await {
                    warn!(
                        "Config default account '{}' for {:?} (via alias) cannot be used by this launch: {reason}, continuing resolution",
                        account.name, agent
                    );
                } else if let Some(reason) = organization_refusal_reason(&refusals, &account) {
                    warn!(
                        "Config default account '{}' for {:?} (via alias) is not usable here: {reason}, continuing resolution",
                        account.name, agent
                    );
                } else if let Some(until) = resolution_config.limited_until(&account) {
                    info!(
                        "Config default account '{}' for {:?} (via alias) is at a usage limit until {}, continuing resolution",
                        account.name, agent, until
                    );
                } else if !pin_may_bind(credentials_config, resolution_config, &account).await? {
                    info!(
                        "Config default account '{}' for {:?} (via alias) is at its concurrency cap or refused by admission, continuing resolution",
                        account.name, agent
                    );
                } else if has_launch_readable_credential_file(
                    credentials_config,
                    &account,
                    "config default alias",
                )
                .await
                {
                    info!(
                        "Using default account '{}' for {:?} from config (via alias)",
                        account.name, agent
                    );
                    *notice = notice_for_preference(
                        credentials_config,
                        resolution_config,
                        &account,
                        "configured default",
                    )
                    .await;
                    return Ok(ResolvedCredentials::Account(Box::new(account)));
                } else {
                    warn!(
                        "Config default account '{}' for {:?} resolved via alias but has no launch-readable credential file, continuing resolution",
                        account.name, agent
                    );
                }
            }
        }

        if !default_account_found {
            warn!(
                "Config default account '{}' not found for {:?}, continuing resolution",
                default_account, agent
            );
        }
    }

    // Priority 4: Most-recent active account for agent type
    let accounts = registry.accounts_for_agent(agent).await;
    // The accounts of the agent this launch cannot use, with why: the
    // account notice names them, so that a launch that starts on an account
    // at its limit says why accounts with room were not taken.
    let (mut active_accounts, mut unusable) =
        launch_usable_accounts(credentials_config, accounts).await;

    // Repository policy filters the candidates BEFORE the single-account
    // shortcut and any strategy, so neither can reach an excluded account.
    if resolution_config.repo_policy.is_some() || resolution_config.persisted_affinity.is_some() {
        let candidates: Vec<String> = active_accounts.iter().map(|a| a.name.clone()).collect();
        let (permitted, refused): (Vec<Account>, Vec<Account>) = active_accounts
            .into_iter()
            .partition(|account| resolution_config.permits(account));
        active_accounts = permitted;
        unusable.extend(refused.into_iter().map(|account| {
            (
                account,
                "the session's repository LLM policy does not permit it".to_string(),
            )
        }));
        if active_accounts.is_empty()
            && (!candidates.is_empty() || resolution_config.policy_restricts())
        {
            // Either every launchable account is excluded, or there is none
            // and the restricted governed repositories cannot fall back to
            // ambient credentials.
            return Err(no_permitted_account(resolution_config, candidates));
        }
    }

    // FC10, rule 5: every implicit choice among the stored accounts says, on
    // the terminal and before the agent starts, which accounts it considered
    // with their state and which it picked; the log lines here are not on the
    // terminal. The caller records the same notice on the session.
    let mut announce = |chosen: Option<&Account>, considered: &[Account]| {
        let made = AccountNotice::for_launch(
            agent,
            chosen,
            considered,
            &unusable,
            resolution_config.limit_snapshots.as_ref(),
            chrono::Utc::now(),
        );
        made.announce();
        *notice = Some(made);
    };
    match active_accounts.len() {
        0 => {
            debug!(
                "No active accounts with readable credential files for {:?}, falling back to env vars",
                agent
            );
            // Accounts exist but none can be used here (signed out, no
            // credential on this host, ...): say so. No account at all is the
            // ordinary environment-credential launch, which says nothing.
            if !unusable.is_empty() {
                announce(None, &[]);
            }
            Ok(ResolvedCredentials::EnvironmentFallback)
        }
        1 => {
            // The lone account is still a new binding: the selection decides
            // it under its concurrency bound and the admission stage, like any
            // other implicit choice (the fail-safe cap holds at every binding
            // path). An interactive launch is never refused, so it is the
            // launch's account in every case; above its bound only by the
            // selection's logged `cap_override`.
            let selected = crate::agent::credential_selection::select_credential_with_load(
                credentials_config,
                agent,
                &active_accounts,
                resolution_config.repo_policy.as_ref(),
                &resolution_config.live_session_counts,
                resolution_config.limit_snapshots.as_ref(),
            )
            .await
            .context("Failed to select credential")?;
            info!(
                "Using only active account '{}' for {:?} ({})",
                selected.account.name, agent, selected.reason
            );
            announce(Some(&selected.account), &active_accounts);
            Ok(ResolvedCredentials::Account(Box::new(selected.account)))
        }
        _ => {
            // Multiple accounts - apply selection strategy or prompt
            let mut sorted = active_accounts;
            sorted.sort_by(|a, b| b.last_used.cmp(&a.last_used));

            // Priority 5: Interactive prompt if allowed and using default strategy
            if resolution_config.allow_interactive
                && atty::is(atty::Stream::Stdin)
                && credentials_config.selection_strategy == SelectionStrategy::Default
            {
                return prompt_account_selection(&sorted).await;
            }

            // Non-interactive or non-default strategy: use configured selection strategy
            let selected = crate::agent::credential_selection::select_credential_with_load(
                credentials_config,
                agent,
                &sorted,
                resolution_config.repo_policy.as_ref(),
                &resolution_config.live_session_counts,
                resolution_config.limit_snapshots.as_ref(),
            )
            .await
            .context("Failed to select credential")?;

            info!(
                "Using account '{}' for {:?} ({})",
                selected.account.name, agent, selected.reason
            );
            announce(Some(&selected.account), &sorted);
            Ok(ResolvedCredentials::Account(Box::new(selected.account)))
        }
    }
}

/// Why this launch cannot use `account` on this host, as the selection judges
/// every candidate ([`launch_usable_accounts`]: its status and standing, an
/// organization refusal, a credential the launch cannot read); `None` when it
/// can. A task's hint and the configured default are held to the same test,
/// so neither chooses an account the selection would pass over
/// (`specs/Credentials-Management.md` § Account Resolution Algorithm; MAS-AREQ8).
async fn launch_unusable_reason(
    credentials_config: &CredentialsConfig,
    account: &Account,
) -> Option<String> {
    let (_, unusable) = launch_usable_accounts(credentials_config, vec![account.clone()]).await;
    unusable.into_iter().next().map(|(_, reason)| reason)
}

/// Whether a task's account hint or the configured default account may bind
/// this launch's new session to `account`: below its concurrency bound and not
/// refused by the admission stage, decided as the selection would for the
/// launch (an interactive one, as [`crate::agent::credential_selection::select_credential_with_load`]
/// selects). Neither is an operator's override: only `--account` is
/// (`specs/Credentials-Management.md` § Accounts known to be at a limit, rule
/// 2, and § Five-hour admission, "Every binding path"; `MAS-INV5`).
async fn pin_may_bind(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
    account: &Account,
) -> Result<bool> {
    crate::agent::credential_selection::implicit_choice_may_bind(
        credentials_config,
        &resolution_config.agent,
        account,
        &resolution_config.live_session_counts,
        resolution_config.limit_snapshots.as_ref(),
        ah_credentials::LaunchClass::Interactive,
    )
    .await
}

/// Split `accounts` into those a launch on this host can use and those it
/// cannot, each of the latter with why, in words for the account notice: an
/// account that is not active (a login marked expired is signed out), or
/// whose credential cannot be launched here ([`launch_unreadable_reason`]:
/// signed out, held by the remote proxy, not stored on this host, ...).
pub(crate) async fn launch_usable_accounts(
    credentials_config: &CredentialsConfig,
    accounts: Vec<Account>,
) -> (Vec<Account>, Vec<(Account, String)>) {
    let mut usable = Vec::new();
    let mut unusable = Vec::new();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let refusals = store_organization_refusals(credentials_config).await;
    for account in accounts {
        // MAS-AREQ8: an account whose standing is not `active` (disabled by
        // the operator, or by an automatic source) is never chosen, as one
        // whose status is not active is not.
        let standing = ah_credentials::standing::standing_of(&account);
        if !standing.is_active() {
            let reason = format!(
                "its standing is {}",
                ah_credentials::standing::describe_standing(&standing, now_ms)
            );
            unusable.push((account, reason));
            continue;
        }
        // Credentials-Management.md § Accounts their organization refuses,
        // rule 2: never an implicit choice, nor the every-account-at-limit
        // fallback, until the account is verified again.
        if let Some(reason) = organization_refusal_reason(&refusals, &account) {
            warn!(
                "Skipping implicit account '{}' for {:?}: {reason}",
                account.name, account.agent
            );
            unusable.push((account, reason));
            continue;
        }
        if account.status != AccountStatus::Active {
            let reason = if account.status == AccountStatus::Expired {
                "signed out: its login is marked expired".to_string()
            } else {
                format!(
                    "its status is {}",
                    format!("{:?}", account.status).to_lowercase()
                )
            };
            unusable.push((account, reason));
            continue;
        }
        match launch_unreadable_reason(credentials_config, &account, "implicit account selection")
            .await
        {
            None => usable.push(account),
            Some(reason) => {
                warn!(
                    "Skipping implicit account '{}' for {:?}: {reason}",
                    account.name, account.agent
                );
                unusable.push((account, reason));
            }
        }
    }
    (usable, unusable)
}

/// What a launch pinned to `account` prints when `reason` (an organization
/// refusal) stops it (§ Accounts their organization refuses, rule 3). It
/// must match none of the relaunch wrapper's retry patterns
/// (`dotfiles bin/ai-launch-retry`), or a pinned launch would be retried
/// forever on an account that refuses it.
fn pinned_refusal_message(account: &Account, reason: &str) -> String {
    format!(
        "ah: {} accounts: '{}' is pinned with --account, and {reason}; pin another account, or \
         run 'ah credentials verify {}' once the organization allows it again.",
        account.agent.cli_arg(),
        account.name,
        account.name
    )
}

/// The organization refusals recorded in the device's credential store
/// (`specs/Credentials-Management.md` § Accounts their organization refuses,
/// rules 1 and 2), by account id, after importing the refusal markers its
/// sandboxed sessions left. A store that cannot be resolved, a marker or
/// launch record that is dropped, and a refusal file that cannot be read are
/// each logged as a warning, never silently read as "no refusals".
async fn store_organization_refusals(
    credentials_config: &CredentialsConfig,
) -> BTreeMap<String, AccountHealthRecord> {
    let dir = match credentials_config.storage_dir() {
        Ok(dir) => dir,
        Err(error) => {
            warn!(%error, "no credential store: organization refusals cannot be read");
            return BTreeMap::new();
        }
    };
    let now_ms = ah_credentials::account_health::health_now_ms();
    match ah_credentials::account_health::import_organization_refusal_markers(&dir, now_ms).await {
        Ok(import) => {
            for account in &import.recorded {
                warn!(
                    account = %account,
                    "a sandboxed session met its organization's refusal; recorded"
                );
            }
            for why in &import.dropped {
                warn!("organization refusal markers: dropped {why}");
            }
        }
        Err(error) => warn!(%error, "could not import organization refusal markers"),
    }
    let (refusals, problems) = ah_credentials::account_health::organization_refusals_checked(&dir);
    for problem in problems {
        warn!("organization refusals: {problem}; read as no refusals");
    }
    refusals
}

/// Why `account` is not usable because its organization refuses the agent's
/// subscription login, in words for the account notice; `None` when no
/// refusal is recorded, or a successful verification the registry recorded
/// after the latest one ended it (rule 3, decision Q95).
fn organization_refusal_reason(
    refusals: &BTreeMap<String, AccountHealthRecord>,
    account: &Account,
) -> Option<String> {
    let record = refusals.get(&format!("{}:{}", account.agent.cli_arg(), account.name))?;
    let verified_after = match (
        account.telemetry.last_verified,
        account.telemetry.last_verify_result.as_ref(),
    ) {
        (Some(at), Some(ah_credentials::VerifyResult::Success)) => {
            record.refusal_ended_by_verification(at.timestamp_millis())
        }
        _ => false,
    };
    if verified_after {
        return None;
    }
    let since = chrono::DateTime::from_timestamp_millis(record.refused_since())
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_else(|| "an unknown time".to_string());
    Some(format!(
        "its organization refuses the agent's subscription login (since {since})"
    ))
}

/// The account notice of a continuation that re-bound `chosen` (its
/// persisted account, or the permitted fallback
/// [`crate::agent::session_affinity::LaunchAccountAffinity::rebind_continuation`]
/// chose): the same notice an implicit choice gives (rule 5), its first line
/// saying that the session resumes on `chosen`. Printed unless routine.
pub async fn notice_for_rebound(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
    chosen: &Account,
) -> Option<AccountNotice> {
    let made = notice_naming(credentials_config, resolution_config, chosen, |state| {
        format!(
            "resuming the session on its account '{}' ({state}).",
            chosen.name
        )
    })
    .await?;
    made.announce();
    Some(made)
}

/// The account notice of a launch that starts on `chosen` because a
/// preference named it (`source`: the "configured default" or the "task's"
/// account): the same notice an implicit choice gives (FC10, rule 5), its
/// first line naming the preference. Printed unless routine.
async fn notice_for_preference(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
    chosen: &Account,
    source: &str,
) -> Option<AccountNotice> {
    let made = notice_naming(credentials_config, resolution_config, chosen, |state| {
        format!(
            "starting on the {source} account '{}' ({state}).",
            chosen.name
        )
    })
    .await?;
    made.announce();
    Some(made)
}

/// The notice of an implicit choice of `chosen` (rule 5): every account of
/// the agent the launch could use, with its state, and every one it could
/// not, with why; its first line is `first` given `chosen`'s state. `None`
/// when the registry cannot be loaded. Not printed.
async fn notice_naming(
    credentials_config: &CredentialsConfig,
    resolution_config: &AccountResolutionConfig,
    chosen: &Account,
    first: impl FnOnce(&str) -> String,
) -> Option<AccountNotice> {
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await.ok()?;
    let accounts = registry.accounts_for_agent(&resolution_config.agent).await;
    let (usable, mut unusable) = launch_usable_accounts(credentials_config, accounts).await;
    let (considered, refused): (Vec<Account>, Vec<Account>) =
        usable.into_iter().partition(|account| resolution_config.permits(account));
    unusable.extend(refused.into_iter().map(|account| {
        (
            account,
            "the session's repository LLM policy does not permit it".to_string(),
        )
    }));
    let now = chrono::Utc::now();
    let limits = resolution_config.limit_snapshots.as_ref();
    let mut made = AccountNotice::for_launch(
        &resolution_config.agent,
        Some(chosen),
        &considered,
        &unusable,
        limits,
        now,
    );
    made.lines[0] = note_line(
        &resolution_config.agent,
        &first(&account_state(&limits.account_limits(chosen), now)),
    );
    Some(made)
}

/// What a launch says about the account it chose among the stored accounts
/// (`specs/Credentials-Management.md` § Accounts known to be at a limit,
/// FC10, rule 5): the account it starts on, every usable account it
/// considered with its state (room, full and its reset, stale or no data:
/// unknown, with the age of the reading), and every registry account of the
/// agent it could not use, with why (signed out, no credential here, ...).
/// Account names, window shares and times only; never a credential or a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountNotice {
    /// The account the launch starts on; `None` when no stored account was
    /// usable and the agent keeps its own login.
    pub account: Option<String>,
    /// When the chosen account's limit lifts, when it is known to be at one
    /// (every usable account is).
    pub limited_until: Option<chrono::DateTime<chrono::Utc>>,
    /// The notice, one line per entry, each prefixed `ah: <agent> accounts:`.
    pub lines: Vec<String>,
    /// Whether there was no choice to explain: one usable account, not at a
    /// limit, and no account passed over. A routine notice prints its first
    /// line only ([`Self::announce`]), so the ordinary single-account launch
    /// still names the account it runs on in one line.
    pub routine: bool,
}

impl AccountNotice {
    /// The notice of a launch of `agent` that starts on `chosen` (`None`: on
    /// the agent's own login) after considering `considered` (the usable
    /// accounts) and passing over `unusable`, read against `limits` at `now`.
    pub fn for_launch(
        agent: &AgentSoftware,
        chosen: Option<&Account>,
        considered: &[Account],
        unusable: &[(Account, String)],
        limits: &dyn ah_credentials::LimitSnapshotSource,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let prefix = format!("ah: {} accounts:", agent.cli_arg());
        let limited_until =
            chosen.and_then(|account| limits.account_limits(account).limited_until(now));
        let header = match (chosen, limited_until) {
            (Some(account), Some(until)) => format!(
                "{prefix} every usable account is at a usage limit; starting on '{}', whose \
                 limit lifts first, in {} (at {}). The agent will most likely report the limit \
                 at once.",
                account.name,
                short_duration(until - now),
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
            (Some(account), None) => format!(
                "{prefix} starting on '{}' ({}).",
                account.name,
                account_state(&limits.account_limits(account), now)
            ),
            (None, _) => {
                format!("{prefix} no stored account is usable here; the agent keeps its own login.")
            }
        };
        let mut lines = vec![header];
        for account in considered {
            lines.push(format!(
                "{prefix}   {}: {}",
                account.name,
                account_state(&limits.account_limits(account), now)
            ));
        }
        for (account, reason) in unusable {
            let known = limits.account_limits(account);
            let windows = if known == ah_credentials::AccountLimits::default() {
                String::new()
            } else {
                format!(" ({})", account_state(&known, now))
            };
            lines.push(format!(
                "{prefix}   {}: not usable here: {reason}{windows}",
                account.name
            ));
        }
        let routine = chosen.is_some()
            && considered.len() == 1
            && unusable.is_empty()
            && limited_until.is_none();
        Self {
            account: chosen.map(|account| account.name.clone()),
            limited_until,
            lines,
            routine,
        }
    }

    /// The notice of a remote-mode launch, whose account the remote LLM
    /// proxy host chose and bound (`account`, its name): one routine line
    /// naming it (FC10, rule 5).
    pub fn for_remote_launch(agent: &AgentSoftware, account: &str) -> Self {
        Self {
            account: Some(account.to_string()),
            limited_until: None,
            lines: vec![note_line(
                agent,
                &format!("the remote LLM proxy started the session on '{account}'."),
            )],
            routine: true,
        }
    }

    /// Print and return [`Self::for_remote_launch`] for the account the
    /// proxy host bound, given as its name or `<agent>:<name>` label.
    pub fn announce_remote(agent: &AgentSoftware, account: &str) -> Self {
        let notice = Self::for_remote_launch(agent, ah_domain_types::account_label(account));
        notice.announce();
        notice
    }

    /// Put `note` (one line about the choice, such as what the refresh of
    /// stale readings before it did) first in the notice, as
    /// [`Self::print_note`] printed it.
    pub fn add_note(&mut self, agent: &AgentSoftware, note: &str) {
        self.lines.insert(0, note_line(agent, note));
        self.routine = false;
    }

    /// Print one line of the notice ahead of it, with its prefix: a launch
    /// prints the refresh of stale readings when it ends, before choosing.
    #[allow(clippy::disallowed_methods)] // a notice for the person launching
    pub fn print_note(agent: &AgentSoftware, note: &str) {
        eprintln!("{}", note_line(agent, note));
    }

    /// The notice as one text, a line per entry.
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// The message of the session's durable log event: the
    /// `account_selection:` tag (with `every_account_at_limit:` when the
    /// launch starts on an account at its limit), then the notice.
    pub fn log_message(&self) -> String {
        let reason = if self.limited_until.is_some() {
            " every_account_at_limit:"
        } else {
            ""
        };
        format!("account_selection:{reason} {}", self.text())
    }

    /// Write the notice to stderr, which a recorded launch's terminal shows.
    #[allow(clippy::disallowed_methods)] // a notice for the person launching
    pub fn print(&self) {
        eprintln!("{}", self.text());
    }

    /// The lines a launch prints (FC10, rule 5): the whole notice, or only
    /// its first line, naming the account, when it is routine.
    pub fn announced_lines(&self) -> &[String] {
        if self.routine {
            &self.lines[..self.lines.len().min(1)]
        } else {
            &self.lines
        }
    }

    /// Write [`Self::announced_lines`] to stderr.
    #[allow(clippy::disallowed_methods)] // a notice for the person launching
    pub fn announce(&self) {
        for line in self.announced_lines() {
            eprintln!("{line}");
        }
    }
}

/// One prefixed line of the account notice.
fn note_line(agent: &AgentSoftware, note: &str) -> String {
    format!("ah: {} accounts: {note}", agent.cli_arg())
}

/// An account's state for the notice: `full: weekly 100%, resets in 3h27m,
/// read 10m ago`, `stale, unknown: weekly 2%, ..., read 2h39m ago` (older
/// than [`SELECTION_FRESHNESS_BUDGET`]: not full, not known to have room),
/// `room: weekly 40%, ...`, or `unknown: no data`.
fn account_state(
    limits: &ah_credentials::AccountLimits,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let mut parts = Vec::new();
    for (label, window) in [("weekly", &limits.weekly), ("5h", &limits.rolling_5h)] {
        let Some(window) = window else {
            continue;
        };
        let mut part = match (
            window.usage_percent,
            window.requests_remaining,
            window.requests_limit,
        ) {
            (Some(percent), _, _) => format!("{label} {percent}%"),
            (None, Some(remaining), Some(limit)) => format!("{label} {remaining}/{limit} left"),
            _ => format!("{label} usage unknown"),
        };
        if let Some(reset) = window.reset_at.filter(|reset| *reset > now) {
            part.push_str(&format!(", resets in {}", short_duration(reset - now)));
        }
        part.push_str(&format!(
            ", read {} ago",
            short_duration(now - window.observed_at)
        ));
        parts.push(part);
    }
    let newest = [limits.weekly.as_ref(), limits.rolling_5h.as_ref()]
        .into_iter()
        .flatten()
        .map(|window| window.observed_at)
        .max();
    if let Some(until) = limits.limited_until(now) {
        if parts.is_empty() {
            parts.push(format!(
                "a window is at its limit, resets in {}",
                short_duration(until - now)
            ));
        }
        return format!("full: {}", parts.join("; "));
    }
    match newest {
        None => "unknown: no data".to_string(),
        Some(read) if now - read > SELECTION_FRESHNESS_BUDGET => {
            format!("stale, unknown: {}", parts.join("; "))
        }
        Some(_) => format!("room: {}", parts.join("; ")),
    }
}

/// How old a reading may be before a launch refreshes it ahead of choosing:
/// the freshness budget of decision Q86 (`specs/Account-Limits-Dashboard.md`
/// § Staleness and presumed resets), 15 minutes.
pub const SELECTION_FRESHNESS_BUDGET: chrono::Duration = chrono::Duration::minutes(15);

/// The accounts (`<agent>:<name>`) among the active `accounts` whose readings
/// a launch refreshes before it chooses: those with no reading, or whose
/// newest weekly or 5-hour reading is older than
/// [`SELECTION_FRESHNESS_BUDGET`]. An account known to be at a limit is not
/// refreshed: a held limit does not age (FC10), and it is not chosen while
/// another is free whatever a refresh says.
pub fn stale_for_selection(
    accounts: &[Account],
    limits: &dyn ah_credentials::LimitSnapshotSource,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    accounts
        .iter()
        .filter(|account| account.status == AccountStatus::Active)
        .filter_map(|account| {
            let known = limits.account_limits(account);
            if known.limited_until(now).is_some() {
                return None;
            }
            let newest = [known.weekly.as_ref(), known.rolling_5h.as_ref()]
                .into_iter()
                .flatten()
                .map(|window| window.observed_at)
                .max();
            let stale = newest.is_none_or(|read| now - read > SELECTION_FRESHNESS_BUDGET);
            stale.then(|| ah_account_limits::account_id(account.agent, &account.name))
        })
        .collect()
}

/// `2d3h`, `3h27m`, `4h0m`, `10m`, `45s`: a duration for a one-line notice.
fn short_duration(duration: chrono::Duration) -> String {
    let secs = duration.num_seconds().max(0);
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    if days > 0 {
        format!("{days}d{hours}h")
    } else if hours > 0 {
        format!("{hours}h{minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{secs}s")
    }
}

/// Return whether an implicit account candidate has launch-readable credentials.
///
/// Account metadata can be left behind if a process saves `accounts.toml` but exits
/// before writing `keys/<account>/<agent>.*`, or if a partial/corrupt key file
/// remains after an interrupted write. Implicit resolution should not let that
/// stale metadata block environment-token launches; explicit `--account`
/// resolution still returns the account so the caller can report the precise
/// account-specific failure.
async fn has_launch_readable_credential_file(
    credentials_config: &CredentialsConfig,
    account: &Account,
    source: &str,
) -> bool {
    launch_unreadable_reason(credentials_config, account, source).await.is_none()
}

/// Why `account` cannot be launched on this host, in words for the launch's
/// account notice ([`AccountNotice`]), or `None` when it can be
/// ([`has_launch_readable_credential_file`]). The reason names the kind of
/// problem only: no path, no credential material.
async fn launch_unreadable_reason(
    credentials_config: &CredentialsConfig,
    account: &Account,
    source: &str,
) -> Option<String> {
    // A login the remote LLM proxy holds (or a retired copy of one) is never
    // launched locally: the agent would refresh it too (decision Q25); nor
    // is an account whose secrets are all on other devices (Q68).
    if account.holder.is_some() || account.is_metadata_entry() {
        warn!(
            "Skipping {} account '{}' for {:?}: held by the remote LLM proxy; launch through \
             the proxy instead",
            source, account.name, account.agent
        );
        return Some(if account.holder.is_some() {
            "held by the remote LLM proxy (launch through the proxy)".to_string()
        } else {
            "its credential is on other devices only".to_string()
        });
    }
    let path = match ah_credentials::storage::credential_file_path(
        credentials_config,
        &account.name,
        &account.agent,
        account.encrypted,
    ) {
        Ok(path) => path,
        Err(error) => {
            warn!(
                "Skipping {} account '{}' for {:?}: failed to derive credential path: {}",
                source, account.name, account.agent, error
            );
            return Some("its credential path cannot be derived".to_string());
        }
    };

    match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_file() => {
            // A launch reads the registry without a passphrase, so an
            // encrypted account would fail it ("Passphrase required for
            // encrypted account"). An implicit choice skips it for the next
            // account, or the environment / host login, rather than turn a
            // launch that would have run into one that fails. An explicit
            // `--account` never reaches this check and keeps its error.
            if account.encrypted {
                info!(
                    "Skipping {} account '{}' for {:?}: it is encrypted, and a launch cannot \
                     read it without a passphrase",
                    source, account.name, account.agent
                );
                return Some("it is encrypted, and a launch has no passphrase".to_string());
            }

            match ah_credentials::storage::read_account_credentials(
                credentials_config,
                account,
                None,
            )
            .await
            {
                Ok(payload) => {
                    let reason = signed_out_reason(account, &payload, chrono::Utc::now());
                    if let Some(reason) = &reason {
                        info!(
                            "Skipping {} account '{}' for {:?}: {reason}",
                            source, account.name, account.agent
                        );
                    }
                    reason
                }
                Err(error) => {
                    warn!(
                        "Skipping {} account '{}' for {:?}: credential file is not readable for launch: {}: {}",
                        source,
                        account.name,
                        account.agent,
                        path.display(),
                        error
                    );
                    Some("its stored credential cannot be read".to_string())
                }
            }
        }
        Ok(_) => {
            warn!(
                "Skipping {} account '{}' for {:?}: credential path is not a regular file: {}",
                source,
                account.name,
                account.agent,
                path.display()
            );
            Some("its credential path is not a regular file".to_string())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            debug!(
                "Skipping {} account '{}' for {:?}: credential file is missing: {}",
                source,
                account.name,
                account.agent,
                path.display()
            );
            Some("no credential is stored on this host".to_string())
        }
        Err(error) => {
            warn!(
                "Skipping {} account '{}' for {:?}: failed to inspect credential file {}: {}",
                source,
                account.name,
                account.agent,
                path.display(),
                error
            );
            Some("its credential file cannot be inspected".to_string())
        }
    }
}

/// Why the stored login `payload` of `account` is signed out at `now`
/// (`specs/Credentials-Management.md` § Accounts known to be at a limit,
/// rule 6), or `None` when nothing says it is: its refresh token, or its
/// issued token, is past its expiry; its access token expired and it has no
/// refresh token; or its last verification found the login expired. Only
/// the credential's non-secret metadata is read
/// ([`ah_credentials::account_limits::StoredCredentialMetadata`]).
fn signed_out_reason(
    account: &Account,
    payload: &serde_json::Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let metadata = ah_credentials::account_limits::StoredCredentialMetadata::from_payload(
        account.agent,
        payload,
    );
    let day = |at: chrono::DateTime<chrono::Utc>| at.format("%Y-%m-%d").to_string();
    if let Some(at) = metadata.refresh_expires_at.filter(|at| *at <= now) {
        return Some(format!("signed out: refresh token expired on {}", day(at)));
    }
    if let Some(at) = metadata.issued_token_expires_at.filter(|at| *at <= now) {
        return Some(format!(
            "signed out: its issued token expired on {}",
            day(at)
        ));
    }
    if !metadata.renewable {
        if let Some(at) = metadata.access_expires_at.filter(|at| *at <= now) {
            return Some(format!(
                "signed out: its access token expired on {} and it has no refresh token",
                day(at)
            ));
        }
    }
    if account.telemetry.last_verify_result == Some(ah_credentials::VerifyResult::Expired) {
        return Some("signed out: its last verification found the login expired".to_string());
    }
    None
}

/// Interactively prompt the user to select an account.
///
/// This function uses stderr for interactive prompts as it's a user-facing
/// selection dialog, not machine-parseable output.
#[allow(clippy::disallowed_methods)] // Interactive prompt needs direct stderr output
async fn prompt_account_selection(accounts: &[Account]) -> Result<ResolvedCredentials> {
    eprintln!("\nMultiple credential accounts available:");
    for (i, account) in accounts.iter().enumerate() {
        let status_indicator = match account.status {
            AccountStatus::Active => "\x1b[32m[active]\x1b[0m",
            AccountStatus::Expired => "\x1b[33m[expired]\x1b[0m",
            AccountStatus::Inactive => "\x1b[90m[inactive]\x1b[0m",
            AccountStatus::Error => "\x1b[31m[error]\x1b[0m",
            AccountStatus::Retired => "\x1b[90m[retired]\x1b[0m",
        };
        eprintln!(
            "  {}) {} {} (last used: {})",
            i + 1,
            account.name,
            status_indicator,
            account.last_used.format("%Y-%m-%d %H:%M")
        );
    }
    eprint!(
        "\nSelect account (1-{}), or press Enter for most recent: ",
        accounts.len()
    );
    std::io::stderr().flush()?;

    let mut input = String::new();
    std::io::stdin().read_line(&mut input).context("Failed to read user input")?;

    let input = input.trim();
    if input.is_empty() {
        // Default to most recent (first in sorted list)
        let account = accounts.first().unwrap().clone();
        info!(
            "User selected default (most recent) account '{}'",
            account.name
        );
        return Ok(ResolvedCredentials::Account(Box::new(account)));
    }

    match input.parse::<usize>() {
        Ok(n) if n >= 1 && n <= accounts.len() => {
            let account = accounts[n - 1].clone();
            info!("User selected account '{}'", account.name);
            Ok(ResolvedCredentials::Account(Box::new(account)))
        }
        _ => {
            anyhow::bail!(
                "Invalid selection '{}'. Expected 1-{} or empty for default.",
                input,
                accounts.len()
            );
        }
    }
}

/// Determine the effective agent type based on account resolution.
///
/// If an account is explicitly specified and found, its agent type takes precedence
/// over the default/CLI-specified agent type. This allows `--account my-claude-work`
/// to automatically select the Claude agent without requiring `--agent claude`.
pub fn effective_agent_for_account(
    cli_agent: AgentSoftware,
    resolved: &ResolvedCredentials,
) -> AgentSoftware {
    match resolved {
        ResolvedCredentials::Account(account) => {
            // Account's agent type takes precedence
            account.agent
        }
        ResolvedCredentials::EnvironmentFallback => {
            // Use CLI-specified agent
            cli_agent
        }
    }
}

/// What a launch's `--account` names, from either form an operator has in
/// hand: the bare name, or the `<agent>:<name>` label `ah accounts list`
/// prints (`specs/CLI/direct-launchers.md`, `--account`).
///
/// Everything downstream (the local registry lookup, a remote proxy's
/// capture-session request, a placed session's credential projection) takes
/// the bare name, and the remote proxy refuses a `:` in it, so the label is
/// reduced here, once, before any of them runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchAccount {
    /// The agent the label names, when it names one.
    pub agent: Option<AgentSoftware>,
    /// The bare account name (or alias).
    pub name: String,
}

impl LaunchAccount {
    /// Parse `--account <given>`. Every refusal says what was wrong and
    /// which forms are accepted, and happens before the launch has any side
    /// effect. The parsing is the shared account
    /// [`Selector`](ah_credentials::vault_account::Selector), so `--account`
    /// accepts the spellings `ah accounts show` and `ah credentials` accept.
    pub fn parse(given: &str) -> Result<Self> {
        use ah_credentials::vault_account::Selector;

        const FORMS: &str = "pass the account as `ah accounts list` prints it \
                             (`<agent>:<name>`) or as its bare name";
        let selector = Selector::parse(given).map_err(|error| {
            anyhow::anyhow!("--account {given:?} names no account: {error}; {FORMS}")
        })?;
        if selector.is_credential() {
            anyhow::bail!(
                "--account {given:?} names one credential of an account, and a launch takes a \
                 whole account; {FORMS}"
            );
        }
        Ok(Self {
            agent: selector.agent,
            name: selector.account,
        })
    }

    /// Refuse a label of another agent's account for a launch whose agent is
    /// fixed (`launched`: a per-agent launcher's own agent, the bridged agent
    /// of `--agent acp`, or the agent a remote proxy or a server is asked to
    /// run), naming both agents, rather than launching on an account of the
    /// same name that belongs to some other agent. A label names exactly one
    /// account, so it must be the launched agent's. A held Codex or grok
    /// login also serves OpenCode and Goose (decisions Q39, Q57), but by its
    /// bare name, which a proxy host resolves among the logins that serve the
    /// agent; the refusal says so. A `--agent acp` launch whose bridged agent
    /// is not known yet (`launched` is [`AgentSoftware::Acp`]) is not checked
    /// here; the label's agent still narrows its lookup.
    pub fn for_agent(self, given: &str, launched: AgentSoftware) -> Result<Self> {
        let foreign =
            self.agent.filter(|agent| launched != AgentSoftware::Acp && *agent != launched);
        if let Some(agent) = foreign {
            let family = ah_credentials::held::account_agents_serving(launched).contains(&agent);
            let hint = if family {
                format!(
                    "; a held {agent} login serves {launched} only through a remote LLM proxy, \
                     whose host resolves a bare --account name among the logins that serve \
                     {launched}, {launched}'s own accounts first",
                    agent = agent.cli_arg(),
                    launched = launched.cli_arg(),
                )
            } else {
                format!(
                    "; pass one of {launched}'s accounts (`ah accounts list` shows them), or \
                     launch {agent}",
                    agent = agent.cli_arg(),
                    launched = launched.cli_arg(),
                )
            };
            anyhow::bail!(
                "--account {given:?} names a {agent} account, and this launch needs a \
                 {launched} account{hint}",
                agent = agent.cli_arg(),
                launched = launched.cli_arg(),
            );
        }
        Ok(self)
    }

    /// The label form when the account names an agent, else the bare name:
    /// what [`resolve_account`] takes as an explicit account, so the label's
    /// agent narrows the lookup ([`AccountResolutionConfig::explicit_account`]).
    pub fn lookup_key(&self) -> String {
        match self.agent {
            Some(agent) => format!("{}:{}", agent.cli_arg(), self.name),
            None => self.name.clone(),
        }
    }
}

/// The bare account name `--account <given>` names for a launch of
/// `launched` ([`LaunchAccount::parse`], [`LaunchAccount::for_agent`]).
pub fn launch_account_name(given: &str, launched: AgentSoftware) -> Result<String> {
    Ok(LaunchAccount::parse(given)?.for_agent(given, launched)?.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::Account;
    use chrono::Utc;
    use tempfile::TempDir;

    fn make_test_config(temp_dir: &TempDir) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(temp_dir.path().to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    fn make_account(name: &str, agent: AgentSoftware, status: AccountStatus) -> Account {
        let mut account = Account::new(name.to_string(), agent);
        account.status = status;
        account
    }

    async fn write_test_credentials(config: &CredentialsConfig, account: &Account) {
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

    /// Verifies explicit account flag returns the specified account.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_explicit_account_resolution() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        // Create registry with test account
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let account = make_account("my-work", AgentSoftware::Claude, AccountStatus::Active);
        registry.add_account(account.clone()).await.unwrap();
        registry.save().await.unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: Some("my-work".to_string()),
            agent: AgentSoftware::Claude,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        match result {
            ResolvedCredentials::Account(resolved) => {
                assert_eq!(resolved.name, "my-work");
            }
            ResolvedCredentials::EnvironmentFallback => {
                panic!("Expected Account, got EnvironmentFallback");
            }
        }
    }

    /// An `<agent>:<name>` label names exactly that agent's account: it wins
    /// over a same-named account of the launched agent, and a label no
    /// account of its agent carries is not found, rather than falling back to
    /// a same-named account of another agent as a bare name does.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_explicit_account_label_names_only_its_agents_account() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        for agent in [AgentSoftware::Codex, AgentSoftware::Claude] {
            let account = make_account("work", agent, AccountStatus::Active);
            registry.add_account(account).await.unwrap();
        }
        registry.save().await.unwrap();
        let resolve = |explicit: &str| {
            let resolution_config = AccountResolutionConfig {
                explicit_account: Some(explicit.to_string()),
                agent: AgentSoftware::Codex,
                allow_interactive: false,
                task_account_hint: None,
                repo_policy: None,
                live_session_counts: Default::default(),
                limit_snapshots: no_limit_snapshots(),
                persisted_affinity: None,
            };
            let config = config.clone();
            async move { resolve_account(&config, &resolution_config).await }
        };
        let agent_of = |resolved: ResolvedCredentials| match resolved {
            ResolvedCredentials::Account(account) => (account.agent, account.name.clone()),
            ResolvedCredentials::EnvironmentFallback => panic!("expected an account"),
        };
        // Vacuity guard: the bare name resolves the launched agent's account.
        assert_eq!(
            agent_of(resolve("work").await.unwrap()),
            (AgentSoftware::Codex, "work".to_string())
        );
        assert_eq!(
            agent_of(resolve("claude:work").await.unwrap()),
            (AgentSoftware::Claude, "work".to_string())
        );
        let missing = resolve("gemini:work").await.unwrap_err();
        assert!(
            format!("{missing:#}").contains("'gemini:work' not found"),
            "{missing:#}"
        );
    }

    /// Verifies an explicit `--account` request never degrades into ambient
    /// environment credentials when the account registry cannot be loaded.
    ///
    /// A corrupt or unreadable `accounts.toml` must not silently launch the
    /// agent under a different provider identity than the one the user pinned.
    /// The implicit (no `--account`) path must keep falling back to the
    /// environment, which is documented priority 6 of the resolution chain.
    /// The implicit fallback must announce itself at WARN so the downgrade is
    /// not invisible, and neither path may leak the registry source — which can
    /// be a secret — into a returned error or into captured tracing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_explicit_account_registry_error_cannot_fall_back() {
        use tracing::instrument::WithSubscriber as _;
        struct FailureLog(std::path::PathBuf);
        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let bytes = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or_default();
                    let _ = writeln!(
                        std::io::stderr(),
                        "test log: {} ({bytes} bytes)",
                        self.0.display()
                    );
                }
            }
        }
        // One combined sink: neither the explicit rejection nor the implicit
        // fallback may record the registry source, so a single log covering
        // both paths is the stronger assertion.
        let log_path = std::env::temp_dir().join(format!(
            "ah-explicit-account-registry-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&log_path, "starting explicit registry failure regression\n").unwrap();
        let _failure_log = FailureLog(log_path.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(std::sync::Mutex::new(
                std::fs::OpenOptions::new().append(true).open(&log_path).unwrap(),
            ))
            .finish();
        // `tracing` decides once, globally, whether a callsite is interesting,
        // when the callsite is first hit. With a single live dispatcher it asks
        // only the hitting thread's default (`tracing_core::callsite`'s
        // `has_just_one` path), so under a plain `cargo test` another test's
        // thread hitting the registry-fallback `warn!` first, with no
        // subscriber, made it uninteresting for this test's scoped subscriber
        // too, and the warning never reached the log. A second live dispatcher
        // makes every first hit consult all of them, this one included.
        let _companion = tracing::Dispatch::new(tracing_subscriber::registry());
        let dispatch = tracing::Dispatch::new(subscriber);

        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let registry = AccountRegistry::new(config.clone());
        let account = make_account("selected", AgentSoftware::Codex, AccountStatus::Active);
        registry.add_account(account.clone()).await.unwrap();
        registry.save().await.unwrap();

        let mut resolution = AccountResolutionConfig {
            explicit_account: Some(account.name.clone()),
            agent: account.agent,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };
        assert!(
            matches!(
                resolve_account(&config, &resolution)
                    .with_subscriber(dispatch.clone())
                    .await
                    .unwrap(),
                ResolvedCredentials::Account(selected) if *selected == account
            ),
            "valid explicit account must resolve; log: {}",
            log_path.display()
        );

        std::fs::write(
            config.accounts_file().unwrap(),
            "secret = source-line-secret-canary INVALID",
        )
        .unwrap();

        for unreadable_directory in [false, true] {
            if unreadable_directory {
                std::fs::remove_file(config.accounts_file().unwrap()).unwrap();
                std::fs::create_dir(config.accounts_file().unwrap()).unwrap();
            }

            resolution.explicit_account = Some(account.name.clone());
            let error = resolve_account(&config, &resolution)
                .with_subscriber(dispatch.clone())
                .await
                .unwrap_err();
            assert_eq!(
                error.downcast_ref::<ah_credentials::CredentialReferenceError>(),
                Some(&ah_credentials::CredentialReferenceError::Unavailable),
                "registry failure must be typed and fail closed; log: {}",
                log_path.display()
            );
            assert!(
                format!("{error:#}").contains(&account.name),
                "explicit rejection must name the requested account; log: {}",
                log_path.display()
            );
            assert!(
                !format!("{error:?} {error:#}").contains("canary"),
                "registry source must not leak; log: {}",
                log_path.display()
            );

            resolution.explicit_account = None;
            assert!(
                matches!(
                    resolve_account(&config, &resolution)
                        .with_subscriber(dispatch.clone())
                        .await
                        .unwrap(),
                    ResolvedCredentials::EnvironmentFallback
                ),
                "implicit initial selection fallback must remain unchanged; log: {}",
                log_path.display()
            );
        }

        drop(dispatch);
        let captured = std::fs::read_to_string(&log_path).unwrap();
        assert!(captured.contains("Using explicitly specified account"));
        // The implicit fallback silently substitutes ambient environment
        // credentials for the user's stored identity, so it must stay visible
        // at default verbosity. Pin both halves: the operator-facing text, and
        // the level, so the event cannot regress to a DEBUG sink nobody reads.
        const FALLBACK_MESSAGE: &str = "Could not load the credential account registry; continuing with environment credentials.";
        let fallback_lines: Vec<&str> =
            captured.lines().filter(|line| line.contains(FALLBACK_MESSAGE)).collect();
        assert!(
            !fallback_lines.is_empty(),
            "implicit fallback must still report the documented env-var fallback; log: {}",
            log_path.display()
        );
        for line in &fallback_lines {
            assert!(
                line.contains("WARN"),
                "implicit fallback must be reported at WARN, not a lower level; got {line:?}; log: {}",
                log_path.display()
            );
        }
        // The message must stand on its own: `ah_credentials::Error::Toml`
        // renders the offending `accounts.toml` line verbatim, so raising the
        // level must not smuggle the registry source along with it.
        //
        // This assertion is deliberately over the WHOLE capture, not per matched
        // line. `toml::de::Error` renders a multi-line diagnostic, and the
        // offending source lands on a continuation line that does not contain
        // the fallback message -- a per-line filter looks precise and detects
        // nothing. A control that injected the load error as a field here
        // passed every per-line check while writing
        // `1 | secret = source-line-secret-canary INVALID` into the log.
        assert!(
            !captured.contains("canary"),
            "neither explicit rejection nor implicit fallback may log malformed secret source; log: {}",
            log_path.display()
        );
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&log_path).unwrap(),
            "valid explicit account resolved; corrupt/unreadable registry failed closed without source leakage; implicit fallback preserved"
        )
        .unwrap();
    }

    /// Verifies a registry that fails to load still yields the documented
    /// environment fallback when no account was explicitly requested.
    ///
    /// This is the regression guarding against over-correcting the explicit
    /// fail-closed guard into a fail-closed path for users with no usable
    /// registry at all.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_registry_load_failure_without_explicit_account_falls_back_to_env() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        let registry = AccountRegistry::new(config.clone());
        let account = make_account("unused", AgentSoftware::Codex, AccountStatus::Active);
        registry.add_account(account).await.unwrap();
        registry.save().await.unwrap();
        std::fs::write(
            config.accounts_file().unwrap(),
            "this is = not valid toml [",
        )
        .unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        assert!(matches!(result, ResolvedCredentials::EnvironmentFallback));
    }

    /// Verifies fallback to environment when no accounts exist.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fallback_to_env_when_no_accounts() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        let resolution_config = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Claude,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        assert!(matches!(result, ResolvedCredentials::EnvironmentFallback));
    }

    /// Verifies error when explicit account not found.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_explicit_account_not_found_error() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        // Create empty registry
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        registry.save().await.unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: Some("nonexistent".to_string()),
            agent: AgentSoftware::Claude,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("not found"));
    }

    /// A login the remote LLM proxy holds is refused for a local launch when
    /// selected explicitly (`credential_held_by_llm_proxy`, Q25) and is never
    /// picked implicitly, so it is never projected into an agent home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn held_login_is_refused_for_a_local_launch() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let mut account = make_account("held", AgentSoftware::Codex, AccountStatus::Active);
        account.holder = Some(ah_credentials::HolderRecord::new("dev-proxy", ""));
        write_test_credentials(&config, &account).await;
        registry.add_account(account).await.unwrap();
        registry.save().await.unwrap();
        let resolution = |explicit: Option<&str>| AccountResolutionConfig {
            explicit_account: explicit.map(str::to_string),
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };
        let error = resolve_account(&config, &resolution(Some("held")))
            .await
            .expect_err("an explicit held account is refused");
        assert!(
            format!("{error:#}").contains("credential_held_by_llm_proxy"),
            "{error:#}"
        );
        let implicit = resolve_account(&config, &resolution(None)).await.unwrap();
        assert!(matches!(implicit, ResolvedCredentials::EnvironmentFallback));
    }

    /// Verifies single active account is selected automatically.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_single_active_account_auto_selected() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let account = make_account("only-one", AgentSoftware::Codex, AccountStatus::Active);
        write_test_credentials(&config, &account).await;
        registry.add_account(account).await.unwrap();
        registry.save().await.unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        match result {
            ResolvedCredentials::Account(resolved) => {
                assert_eq!(resolved.name, "only-one");
            }
            ResolvedCredentials::EnvironmentFallback => {
                panic!("Expected Account, got EnvironmentFallback");
            }
        }
    }

    /// Verifies stale registry metadata does not block env-token Codex launches.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_single_active_account_without_key_file_falls_back_to_env() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let account = make_account("metadata-only", AgentSoftware::Codex, AccountStatus::Active);
        registry.add_account(account).await.unwrap();
        registry.save().await.unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        assert!(matches!(result, ResolvedCredentials::EnvironmentFallback));
    }

    /// Verifies corrupt stale registry credentials do not block env-token Codex launches.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_single_active_account_with_corrupt_key_file_falls_back_to_env() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let account = make_account(
            "metadata-corrupt",
            AgentSoftware::Codex,
            AccountStatus::Active,
        );
        let credential_path = ah_credentials::storage::credential_file_path(
            &config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .expect("credential file path");
        std::fs::create_dir_all(credential_path.parent().expect("credential parent"))
            .expect("create credential parent");
        std::fs::write(&credential_path, b"{not valid json").expect("write corrupt credential");
        registry.add_account(account).await.unwrap();
        registry.save().await.unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        assert!(matches!(result, ResolvedCredentials::EnvironmentFallback));
    }

    /// Verifies most recently used account selected in non-interactive mode.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_most_recent_selected_non_interactive() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);

        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();

        // Add older account - set created before last_used to pass validation
        let mut old_account = make_account("old", AgentSoftware::Claude, AccountStatus::Active);
        let old_time = Utc::now() - chrono::Duration::days(7);
        old_account.created = old_time;
        old_account.last_used = old_time;
        write_test_credentials(&config, &old_account).await;
        registry.add_account(old_account).await.unwrap();

        // Add newer account (uses current time for both created and last_used)
        let new_account = make_account("new", AgentSoftware::Claude, AccountStatus::Active);
        write_test_credentials(&config, &new_account).await;
        registry.add_account(new_account).await.unwrap();
        registry.save().await.unwrap();

        let resolution_config = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Claude,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };

        let result = resolve_account(&config, &resolution_config).await.unwrap();
        match result {
            ResolvedCredentials::Account(resolved) => {
                assert_eq!(resolved.name, "new");
            }
            ResolvedCredentials::EnvironmentFallback => {
                panic!("Expected Account, got EnvironmentFallback");
            }
        }
    }

    /// FC10 fixture: one active Claude account whose weekly limit is reached
    /// (100 %, reset 2 days 22 hours ahead, read 12 minutes ago) and three
    /// with no data, all with launch-readable credentials. The exhausted
    /// account is the most recently used one.
    async fn fc10_registry(
        config: &CredentialsConfig,
    ) -> std::sync::Arc<dyn ah_credentials::LimitSnapshotSource> {
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let now = Utc::now();
        for (age, name) in [
            "fc10-exhausted",
            "fc10-no-data-1",
            "fc10-no-data-2",
            "fc10-no-data-3",
        ]
        .iter()
        .enumerate()
        {
            let mut account = make_account(name, AgentSoftware::Claude, AccountStatus::Active);
            account.last_used = now - chrono::Duration::hours(age as i64);
            // The registry refuses an account used before it was created.
            account.created = account.last_used - chrono::Duration::hours(1);
            registry.add_account(account.clone()).await.unwrap();
            write_test_credentials(config, &account).await;
        }
        registry.save().await.unwrap();
        std::sync::Arc::new(ah_credentials::InMemoryLimitSnapshots::new().with_window(
            AgentSoftware::Claude,
            "fc10-exhausted",
            ah_credentials::account_limits::WindowKind::Weekly,
            ah_credentials::RateLimitInfo {
                usage_percent: Some(100),
                reset_at: Some(now + chrono::Duration::days(2) + chrono::Duration::hours(22)),
                window_seconds: Some(604_800),
                observed_at: now - chrono::Duration::minutes(12),
                ..ah_credentials::RateLimitInfo::default()
            },
        ))
    }

    fn fc10_resolution(
        limits: std::sync::Arc<dyn ah_credentials::LimitSnapshotSource>,
        explicit_account: Option<&str>,
    ) -> AccountResolutionConfig {
        AccountResolutionConfig {
            explicit_account: explicit_account.map(str::to_string),
            agent: AgentSoftware::Claude,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: limits,
            persisted_affinity: None,
        }
    }

    /// The fleet's mix of 2026-11-04 (issue
    /// `2026-11-04-a-launch-with-every-account-at-its-limit-hangs-blank-and-never-says-why`):
    /// two accounts at 100 % of their week, held (the most recently used of
    /// all), an account at 2 % read 2 h 39 min ago (stale), a signed-out
    /// account whose refresh token expired on 2026-10-14, and an account with
    /// no data. `stored` says which accounts have their credential on this
    /// host; the others are in the registry only.
    async fn fleet_mix_registry(
        config: &CredentialsConfig,
        stored: impl Fn(&str) -> bool,
    ) -> std::sync::Arc<dyn ah_credentials::LimitSnapshotSource> {
        use ah_credentials::RateLimitInfo;
        use ah_credentials::account_limits::WindowKind;
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let now = Utc::now();
        let names = [
            "full-soon",
            "full-late",
            "signed-out",
            "stale-2pct",
            "no-data",
        ];
        for (age, name) in names.iter().enumerate() {
            let mut account = make_account(name, AgentSoftware::Claude, AccountStatus::Active);
            account.last_used = now - chrono::Duration::hours(age as i64);
            account.created = account.last_used - chrono::Duration::hours(1);
            registry.add_account(account.clone()).await.unwrap();
            if !stored(name) {
                continue;
            }
            if *name == "signed-out" {
                // 2026-10-14T00:00:00Z, as on the fleet.
                let expired_ms = 1_791_936_000_000_i64;
                ah_credentials::storage::write_account_credentials(
                    config,
                    &account,
                    &serde_json::json!({ "claudeAiOauth": {
                        "accessToken": "invented-signed-out-access",
                        "refreshToken": "invented-signed-out-refresh",
                        "expiresAt": expired_ms - 3_600_000,
                        "refreshTokenExpiresAt": expired_ms,
                        "subscriptionType": "max"
                    }}),
                    None,
                    None,
                )
                .await
                .unwrap();
            } else {
                write_test_credentials(config, &account).await;
            }
        }
        registry.save().await.unwrap();
        let window =
            |percent: u8, reset_in: chrono::Duration, read_ago: chrono::Duration| RateLimitInfo {
                usage_percent: Some(percent),
                reset_at: Some(now + reset_in),
                observed_at: now - read_ago,
                ..RateLimitInfo::default()
            };
        let (hours, minutes) = (chrono::Duration::hours, chrono::Duration::minutes);
        std::sync::Arc::new(
            ah_credentials::InMemoryLimitSnapshots::new()
                .with_window(
                    AgentSoftware::Claude,
                    "full-soon",
                    WindowKind::Weekly,
                    window(100, hours(3) + minutes(27), minutes(10)),
                )
                .with_window(
                    AgentSoftware::Claude,
                    "full-late",
                    WindowKind::Weekly,
                    window(100, hours(21) + minutes(48), hours(4)),
                )
                .with_window(
                    AgentSoftware::Claude,
                    "stale-2pct",
                    WindowKind::Weekly,
                    window(2, hours(96), hours(2) + minutes(39)),
                ),
        )
    }

    /// The fleet's mix, every credential stored here: whatever the strategy,
    /// a launch starts on the stale account or the one with no data (both
    /// unknown), never on a full or the signed-out one, and its notice lists
    /// every account with its state and names the one it picked.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_the_fleet_mix_never_starts_on_a_full_or_signed_out_account() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = make_test_config(&temp_dir);
        let limits = fleet_mix_registry(&config, |_| true).await;
        for strategy in [
            SelectionStrategy::Balanced,
            SelectionStrategy::Default,
            SelectionStrategy::RoundRobin,
            SelectionStrategy::HighestLimit,
        ] {
            config.selection_strategy = strategy;
            let (resolved, notice) =
                resolve_account_with_notice(&config, &fc10_resolution(limits.clone(), None))
                    .await
                    .unwrap();
            let picked = resolved_name(resolved);
            assert!(
                picked == "stale-2pct" || picked == "no-data",
                "{strategy:?} picked {picked}"
            );
            let notice = notice.expect("an implicit choice explains itself");
            assert_eq!(notice.account.as_deref(), Some(picked.as_str()));
            assert_eq!(notice.limited_until, None);
            let text = notice.text();
            for needle in [
                format!("ah: claude accounts: starting on '{picked}' ("),
                "ah: claude accounts:   full-soon: full: weekly 100%, resets in 3h2".to_string(),
                "read 10m ago".to_string(),
                "ah: claude accounts:   full-late: full: weekly 100%, resets in 21h4".to_string(),
                "read 4h0m ago".to_string(),
                "ah: claude accounts:   stale-2pct: stale, unknown: weekly 2%, resets in 3d23h"
                    .to_string(),
                "read 2h39m ago".to_string(),
                "ah: claude accounts:   no-data: unknown: no data".to_string(),
                "ah: claude accounts:   signed-out: not usable here: signed out: refresh token \
                 expired on 2026-10-14"
                    .to_string(),
            ] {
                assert!(
                    text.contains(&needle),
                    "{strategy:?}: {needle:?} missing from:\n{text}"
                );
            }
            assert!(notice.log_message().starts_with("account_selection: ah: claude accounts:"));
        }
    }

    /// Only the full accounts and the signed-out one are stored here: the
    /// launch starts on the full account whose limit lifts first, says so,
    /// and names the others with why. With one full account alone usable,
    /// the single-account path says the same.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_launch_on_a_full_account_names_every_account_and_why() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let limits = fleet_mix_registry(&config, |name| {
            name.starts_with("full-") || name == "signed-out"
        })
        .await;
        let (resolved, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(limits.clone(), None))
                .await
                .unwrap();
        assert_eq!(resolved_name(resolved), "full-soon");
        let notice = notice.expect("a launch on a full account explains itself");
        assert_eq!(notice.account.as_deref(), Some("full-soon"));
        assert!(notice.limited_until.is_some());
        let text = notice.text();
        for needle in [
            "ah: claude accounts: every usable account is at a usage limit; starting on \
             'full-soon', whose limit lifts first, in 3h2",
            "ah: claude accounts:   full-late: full: weekly 100%, resets in 21h4",
            "ah: claude accounts:   signed-out: not usable here: signed out: refresh token \
             expired on 2026-10-14",
            "ah: claude accounts:   stale-2pct: not usable here: no credential is stored on this \
             host (stale, unknown: weekly 2%",
            "ah: claude accounts:   no-data: not usable here: no credential is stored on this host",
        ] {
            assert!(text.contains(needle), "{needle:?} missing from:\n{text}");
        }
        assert!(
            notice.log_message().starts_with("account_selection: every_account_at_limit: "),
            "{}",
            notice.log_message()
        );

        // One full account alone usable: the single-account shortcut.
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let limits = fleet_mix_registry(&config, |name| name == "full-late").await;
        let (resolved, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(limits, None))
                .await
                .unwrap();
        assert_eq!(resolved_name(resolved), "full-late");
        let text = notice.expect("the lone full account explains itself").text();
        assert!(
            text.contains("starting on 'full-late', whose limit lifts first"),
            "{text}"
        );
        assert!(text.contains("full-soon: not usable here"), "{text}");

        // Nothing stored here: the agent keeps its own login, and says why.
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let limits = fleet_mix_registry(&config, |_| false).await;
        let (resolved, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(limits, None))
                .await
                .unwrap();
        assert!(matches!(resolved, ResolvedCredentials::EnvironmentFallback));
        let text = notice.expect("an unusable registry explains itself").text();
        assert!(text.contains("no stored account is usable here"), "{text}");
    }

    /// A routine choice (one usable account, not at a limit, nothing passed
    /// over) is recorded but not printed; once another account is passed
    /// over, or the only account is full, the notice is printed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_single_account_with_room_is_a_routine_notice() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let only = make_account("only", AgentSoftware::Claude, AccountStatus::Active);
        registry.add_account(only.clone()).await.unwrap();
        write_test_credentials(&config, &only).await;
        registry.save().await.unwrap();
        let (resolved, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(no_limit_snapshots(), None))
                .await
                .unwrap();
        assert_eq!(resolved_name(resolved), "only");
        let notice = notice.expect("the choice is recorded");
        assert!(notice.routine, "{}", notice.text());
        assert_eq!(
            notice.text(),
            "ah: claude accounts: starting on 'only' (unknown: no data).\n\
             ah: claude accounts:   only: unknown: no data"
        );
        // A routine choice still prints the line naming the account.
        assert_eq!(
            notice.announced_lines(),
            ["ah: claude accounts: starting on 'only' (unknown: no data).".to_string()]
        );

        // An account not stored here is passed over: not routine.
        registry
            .add_account(make_account(
                "elsewhere",
                AgentSoftware::Claude,
                AccountStatus::Active,
            ))
            .await
            .unwrap();
        registry.save().await.unwrap();
        let (_, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(no_limit_snapshots(), None))
                .await
                .unwrap();
        let notice = notice.expect("the choice is recorded");
        assert!(!notice.routine, "{}", notice.text());
        assert!(
            notice.text().contains("elsewhere: not usable here: no credential is stored"),
            "{}",
            notice.text()
        );
        assert_eq!(
            notice.announced_lines(),
            notice.lines,
            "all of it is printed"
        );

        // A remote-mode launch names the account the proxy host bound.
        let remote = AccountNotice::for_remote_launch(&AgentSoftware::Claude, "host-bound");
        assert_eq!(
            remote.announced_lines(),
            [
                "ah: claude accounts: the remote LLM proxy started the session on 'host-bound'."
                    .to_string()
            ]
        );
        assert!(remote.log_message().starts_with("account_selection: "));

        // `--account` is the person's choice: no notice.
        let (resolved, notice) = resolve_account_with_notice(
            &config,
            &fc10_resolution(no_limit_snapshots(), Some("only")),
        )
        .await
        .unwrap();
        assert_eq!(resolved_name(resolved), "only");
        assert!(notice.is_none());
    }

    /// Credentials-Management.md § Accounts their organization refuses,
    /// rules 2 and 3: an account with a refusal recorded in the store is
    /// never chosen implicitly, even as the most recently used one or the
    /// task's hint, and the notice says why; `--account` pinning it stops the
    /// launch (rule 3); a successful verification recorded after the refusal
    /// ends it, and one recorded before does not.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_account_its_organization_refuses_is_never_chosen_implicitly() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let now = Utc::now();
        let mut refused = make_account("refused", AgentSoftware::Claude, AccountStatus::Active);
        refused.last_used = now;
        refused.created = now - chrono::Duration::hours(2);
        // Verified once, before the refusal: that does not end it.
        refused.telemetry.last_verified = Some(now - chrono::Duration::hours(1));
        refused.telemetry.last_verify_result = Some(ah_credentials::VerifyResult::Success);
        let mut free = make_account("free", AgentSoftware::Claude, AccountStatus::Active);
        free.last_used = now - chrono::Duration::hours(1);
        free.created = now - chrono::Duration::hours(2);
        for account in [&refused, &free] {
            registry.add_account(account.clone()).await.unwrap();
            write_test_credentials(&config, account).await;
        }
        registry.save().await.unwrap();
        let store = config.storage_dir().unwrap();
        ah_credentials::account_health::record_launch_organization_refusal(
            &store,
            "claude:refused",
            (now - chrono::Duration::minutes(30)).timestamp_millis(),
        )
        .await
        .unwrap();

        let (resolved, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(no_limit_snapshots(), None))
                .await
                .unwrap();
        assert_eq!(resolved_name(resolved), "free");
        let notice = notice.expect("the choice is recorded");
        assert!(!notice.routine, "{}", notice.text());
        assert!(
            notice.text().contains(
                "refused: not usable here: its organization refuses the agent's subscription \
                 login (since "
            ),
            "{}",
            notice.text()
        );

        let mut hinted = fc10_resolution(no_limit_snapshots(), None);
        hinted.task_account_hint = Some("refused".to_string());
        assert_eq!(
            resolved_name(resolve_account(&config, &hinted).await.unwrap()),
            "free"
        );

        // Pinned with --account: no failover, the launch stops and says why.
        let named = fc10_resolution(no_limit_snapshots(), Some("refused"));
        let error = format!("{:#}", resolve_account(&config, &named).await.unwrap_err());
        assert!(
            error.contains("'refused' is pinned with --account, and its organization refuses")
                && error.contains("run 'ah credentials verify refused'"),
            "{error}"
        );

        // Verified again after the refusal: usable again.
        registry.remove_account("refused").await.unwrap();
        refused.telemetry.last_verified = Some(now);
        registry.add_account(refused.clone()).await.unwrap();
        registry.save().await.unwrap();
        let (_, notice) =
            resolve_account_with_notice(&config, &fc10_resolution(no_limit_snapshots(), None))
                .await
                .unwrap();
        let notice = notice.expect("the choice is recorded");
        assert!(
            notice.lines.iter().any(|line| line.ends_with("   refused: unknown: no data")),
            "considered again: {}",
            notice.text()
        );
        assert!(!notice.text().contains("not usable"), "{}", notice.text());
    }

    /// Rule 3: the pinned stop's message matches none of the relaunch
    /// wrapper's retry or held patterns (`AI_LAUNCH_RETRY_RE` and
    /// `AI_LAUNCH_HELD_RE` defaults of dotfiles `bin/ai-launch-retry`), so
    /// the wrapper ends with the launch's status instead of retrying.
    #[test]
    fn the_pinned_refusal_message_is_never_retried_by_the_relaunch_wrapper() {
        let account = make_account("pinned", AgentSoftware::Claude, AccountStatus::Active);
        let message = pinned_refusal_message(
            &account,
            "its organization refuses the agent's subscription login (since \
             2026-12-19T06:03:00Z)",
        )
        .to_lowercase();
        for phrase in [
            "cannot be used",
            "agent is not started",
            "got no answer within",
            "connection refused",
            "could not connect",
            "no route to host",
            "temporary failure in name resolution",
            "network is unreachable",
            "unreachable",
            "timed out",
            "is held by live session",
            "pass --replace",
        ] {
            assert!(!message.contains(phrase), "{phrase:?} in {message:?}");
        }
        assert!(
            message.contains("ah credentials verify pinned"),
            "{message}"
        );
    }

    /// Rule 2's configured-default branches: a default naming the refused
    /// account, by its name or by an alias, is passed over like a hint, and
    /// the launch starts on the other account.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_configured_default_its_organization_refuses_is_passed_over() {
        for default in ["refused", "refused-alias"] {
            let temp_dir = TempDir::new().unwrap();
            let mut config = make_test_config(&temp_dir);
            config.default_accounts.insert("claude".to_string(), default.to_string());
            let registry = AccountRegistry::new(config.clone());
            registry.load().await.ok();
            let now = Utc::now();
            let mut refused = make_account("refused", AgentSoftware::Claude, AccountStatus::Active);
            refused.add_alias("refused-alias".to_string());
            refused.last_used = now;
            refused.created = now - chrono::Duration::hours(2);
            let mut free = make_account("free", AgentSoftware::Claude, AccountStatus::Active);
            free.last_used = now - chrono::Duration::hours(1);
            free.created = now - chrono::Duration::hours(2);
            for account in [&refused, &free] {
                registry.add_account(account.clone()).await.unwrap();
                write_test_credentials(&config, account).await;
            }
            registry.save().await.unwrap();
            ah_credentials::account_health::record_launch_organization_refusal(
                &config.storage_dir().unwrap(),
                "claude:refused",
                (now - chrono::Duration::minutes(5)).timestamp_millis(),
            )
            .await
            .unwrap();
            let resolved = resolve_account(&config, &fc10_resolution(no_limit_snapshots(), None))
                .await
                .unwrap();
            assert_eq!(resolved_name(resolved), "free", "default {default:?}");
        }
    }

    /// The refresh before selection asks for the accounts with a stale
    /// reading or none, never for one known to be at a limit or read within
    /// the freshness budget.
    #[test]
    fn test_stale_for_selection() {
        use ah_credentials::RateLimitInfo;
        use ah_credentials::account_limits::WindowKind;
        let now = Utc::now();
        let read = |percent: u8, ago: chrono::Duration| RateLimitInfo {
            usage_percent: Some(percent),
            reset_at: Some(now + chrono::Duration::hours(5)),
            observed_at: now - ago,
            ..RateLimitInfo::default()
        };
        let limits = ah_credentials::InMemoryLimitSnapshots::new()
            .with_window(
                AgentSoftware::Claude,
                "full",
                WindowKind::Weekly,
                read(100, chrono::Duration::hours(6)),
            )
            .with_window(
                AgentSoftware::Claude,
                "fresh",
                WindowKind::Weekly,
                read(30, chrono::Duration::minutes(2)),
            )
            .with_window(
                AgentSoftware::Claude,
                "stale",
                WindowKind::Weekly,
                read(2, chrono::Duration::hours(3)),
            );
        let accounts: Vec<Account> = ["full", "fresh", "stale", "none"]
            .iter()
            .map(|name| make_account(name, AgentSoftware::Claude, AccountStatus::Active))
            .chain([make_account(
                "expired",
                AgentSoftware::Claude,
                AccountStatus::Expired,
            )])
            .collect();
        assert_eq!(
            stale_for_selection(&accounts, &limits, now),
            vec!["claude:stale".to_string(), "claude:none".to_string()]
        );
    }

    fn resolved_name(resolved: ResolvedCredentials) -> String {
        match resolved {
            ResolvedCredentials::Account(account) => account.name,
            ResolvedCredentials::EnvironmentFallback => "<environment>".to_string(),
        }
    }

    /// FC10, requirements 1 and 3: a launch without `--account` never starts
    /// on the account known to be at its limit while accounts with no data
    /// are active, whatever the strategy, and even when that account is the
    /// configured default (`[credentials] default-accounts`) or a task's
    /// account hint: a pin is a preference, not a reason to start on a spent
    /// account. `--account` naming it is the user's explicit choice, and it
    /// is used.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_a_launch_skips_an_account_at_its_limit_unless_it_is_named() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = make_test_config(&temp_dir);
        let limits = fc10_registry(&config).await;

        for strategy in [
            SelectionStrategy::Balanced,
            SelectionStrategy::Default,
            SelectionStrategy::RoundRobin,
        ] {
            config.selection_strategy = strategy;
            let picked = resolved_name(
                resolve_account(&config, &fc10_resolution(limits.clone(), None)).await.unwrap(),
            );
            assert!(
                picked.starts_with("fc10-no-data-"),
                "{strategy:?}: {picked}"
            );
        }

        // The configured default is the exhausted account.
        config.selection_strategy = SelectionStrategy::Balanced;
        config
            .default_accounts
            .insert("claude".to_string(), "fc10-exhausted".to_string());
        let picked = resolved_name(
            resolve_account(&config, &fc10_resolution(limits.clone(), None)).await.unwrap(),
        );
        assert!(
            picked.starts_with("fc10-no-data-"),
            "configured default: {picked}"
        );

        // A task's account hint names it.
        let mut hinted = fc10_resolution(limits.clone(), None);
        hinted.task_account_hint = Some("fc10-exhausted".to_string());
        let picked = resolved_name(resolve_account(&config, &hinted).await.unwrap());
        assert!(picked.starts_with("fc10-no-data-"), "task hint: {picked}");

        // `--account` names it: used.
        let picked = resolved_name(
            resolve_account(
                &config,
                &fc10_resolution(limits.clone(), Some("fc10-exhausted")),
            )
            .await
            .unwrap(),
        );
        assert_eq!(picked, "fc10-exhausted");
    }

    // =========================================================================
    // EWS9 S2b: the fail-safe cap ahead of every strategy (the manager's
    // direction of 2026-11-17; SEL-T-136). The single-active-account shortcut,
    // a task's account hint and the configured default account are implicit
    // choices (rule 2 of "Accounts known to be at a limit": a pin is a
    // preference, only `--account` overrides): none of them binds a new
    // session to an account at its concurrency bound or to one the admission
    // stage refused. The launcher's cap is the configured
    // `max-concurrent-per-account`, 2 when unset as here; the scored strategy
    // decides the rest, so these tests isolate the resolution steps.
    // =========================================================================

    /// Two active Claude accounts with launch-readable credentials: `hinted`,
    /// the most recently used, which carries the alias `work`, and `spare`.
    async fn hinted_and_spare(config: &CredentialsConfig) {
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let now = Utc::now();
        for (age, name) in ["hinted", "spare"].iter().enumerate() {
            let mut account = make_account(name, AgentSoftware::Claude, AccountStatus::Active);
            account.last_used = now - chrono::Duration::hours(age as i64);
            account.created = account.last_used - chrono::Duration::hours(1);
            if *name == "hinted" {
                account.aliases = vec!["work".to_string()];
            }
            registry.add_account(account.clone()).await.unwrap();
            write_test_credentials(config, &account).await;
        }
        registry.save().await.unwrap();
    }

    /// `hinted`'s 5-hour window as the gate refuses it with one live session:
    /// 95 % of its 1 000 requests spent and 4 hours left, its week 10 % used.
    fn hinted_refused_by_the_gate() -> std::sync::Arc<dyn ah_credentials::LimitSnapshotSource> {
        use ah_credentials::RateLimitInfo;
        use ah_credentials::account_limits::WindowKind;
        let now = Utc::now();
        std::sync::Arc::new(
            ah_credentials::InMemoryLimitSnapshots::new()
                .with_window(
                    AgentSoftware::Claude,
                    "hinted",
                    WindowKind::Rolling5h,
                    RateLimitInfo {
                        requests_limit: Some(1_000),
                        requests_remaining: Some(50),
                        reset_at: Some(now + chrono::Duration::hours(4)),
                        window_seconds: Some(5 * 3_600),
                        observed_at: now,
                        ..RateLimitInfo::default()
                    },
                )
                .with_window(
                    AgentSoftware::Claude,
                    "hinted",
                    WindowKind::Weekly,
                    RateLimitInfo {
                        usage_percent: Some(10),
                        reset_at: Some(now + chrono::Duration::days(5)),
                        window_seconds: Some(604_800),
                        observed_at: now,
                        ..RateLimitInfo::default()
                    },
                ),
        )
    }

    /// The resolution of a launch with no `--account` under `limits`, with
    /// `hinted_live` live sessions on `hinted`.
    fn with_hinted_live(
        limits: std::sync::Arc<dyn ah_credentials::LimitSnapshotSource>,
        hinted_live: u32,
    ) -> AccountResolutionConfig {
        let mut resolution = fc10_resolution(limits, None);
        resolution.live_session_counts =
            ah_credentials::LiveSessionCounts::from([("hinted".to_string(), hinted_live)]);
        resolution
    }

    /// Where `pinned` (a task hint or a configured default naming `hinted`)
    /// takes the launch: `hinted` below its bound, `spare` at its bound or
    /// refused by the gate.
    async fn assert_the_pin_is_bounded(
        config: &CredentialsConfig,
        pinned: impl Fn(AccountResolutionConfig) -> AccountResolutionConfig,
        what: &str,
    ) {
        // Below its bound the pin is honoured, so the cases after it are not
        // decided by the strategy alone.
        for (limits, hinted_live, expected, case) in [
            (no_limit_snapshots(), 1, "hinted", "below its bound"),
            (no_limit_snapshots(), 2, "spare", "at its bound"),
            (
                hinted_refused_by_the_gate(),
                1,
                "spare",
                "refused by the gate",
            ),
        ] {
            let resolution = pinned(with_hinted_live(limits, hinted_live));
            let picked = resolved_name(resolve_account(config, &resolution).await.unwrap());
            assert_eq!(picked, expected, "{what} {case}");
        }
    }

    /// A task's account hint never binds a new session to an account at its
    /// bound or refused by the gate: the launch spills to the selection.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_task_hint_binds_no_account_at_its_cap_or_refused() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = make_test_config(&temp_dir);
        config.selection_strategy = SelectionStrategy::Balanced;
        hinted_and_spare(&config).await;
        assert_the_pin_is_bounded(
            &config,
            |mut resolution| {
                resolution.task_account_hint = Some("hinted".to_string());
                resolution
            },
            "task hint",
        )
        .await;
    }

    /// SEL-T-136 at the `ah review codebase` fan-out's later waves (EWS9 S3,
    /// MUT-120). The fan-out plans every reviewer's account once, before any
    /// reviewer starts, but the review loop starts them in waves
    /// (`runBounded`), so a reviewer of a later wave binds after sessions
    /// started meanwhile. Its planned account reaches its launcher as
    /// `--account-hint`, never as a named `--account`, and the launcher
    /// re-checks it at its own bind: taken while the account still has room,
    /// left for the selection once the account reached its bound or the gate
    /// refused it after the plan was made.
    ///
    /// No mocks: the production envelope rendering, the production
    /// launcher-flag parser and conversion, and the production resolution
    /// over a temporary registry with invented signed-in accounts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_later_wave_reviewer_rechecks_its_planned_account_at_its_bind() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Launcher {
            #[command(flatten)]
            flags: crate::common_agent_flags::CommonAgentFlags,
        }
        let temp_dir = TempDir::new().unwrap();
        let mut config = make_test_config(&temp_dir);
        config.selection_strategy = SelectionStrategy::Balanced;
        hinted_and_spare(&config).await;

        // The plan: the fan-out assigned `hinted` to a first-wave and a
        // later-wave reviewer.
        let common =
            crate::review::reparse(&["--agent=claude".to_string()]).expect("the invocation parses");
        let reviewers = ["first-wave".to_string(), "later-wave".to_string()];
        let planned = [Some("hinted".to_string()), Some("hinted".to_string())];
        let envelope =
            crate::review::launch_envelope_with_accounts(&common, &reviewers, &planned, "run-1")
                .expect("the envelope builds");
        let mut hints = Vec::new();
        for reviewer in &reviewers {
            // The executor drops its sandbox sentinel before the launcher
            // parses the line.
            let args: Vec<String> = envelope
                .launcher_args(Some(reviewer))
                .expect("the slot renders")
                .into_iter()
                .filter(|arg| arg != "__enable_sandbox")
                .collect();
            assert!(
                !args.iter().any(|arg| arg == "--account"),
                "{reviewer}: the planned account is no named --account: {args:?}"
            );
            let parsed = Launcher::try_parse_from(std::iter::once("ah".to_string()).chain(args))
                .expect("the reviewer's launcher parses its line");
            let start = parsed
                .flags
                .into_agent_start_args(AgentSoftware::Claude)
                .expect("the launch arguments convert");
            assert_eq!(start.account, None, "{reviewer}");
            hints.push(start.account_hint);
        }
        assert_eq!(
            hints,
            [Some("hinted".to_string()), Some("hinted".to_string())]
        );

        // Each reviewer's launcher binds under the load of its own moment.
        let mut decided = 0;
        for (limits, hinted_live, expected, case) in [
            (no_limit_snapshots(), 1, "hinted", "first wave, room left"),
            (no_limit_snapshots(), 2, "spare", "later wave, at its bound"),
            (
                hinted_refused_by_the_gate(),
                1,
                "spare",
                "later wave, refused by the gate",
            ),
        ] {
            let mut resolution = with_hinted_live(limits, hinted_live);
            resolution.task_account_hint = hints[1].clone();
            let picked = resolved_name(resolve_account(&config, &resolution).await.unwrap());
            assert_eq!(picked, expected, "{case}");
            decided += 1;
        }
        assert_eq!(decided, 3, "vacuity: every wave was decided");
    }

    /// The configured default account, named by its name or by its alias,
    /// never binds a new session to an account at its bound or refused by
    /// the gate: the launch spills to the selection.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_configured_default_binds_no_account_at_its_cap_or_refused() {
        for default in ["hinted", "work"] {
            let temp_dir = TempDir::new().unwrap();
            let mut config = make_test_config(&temp_dir);
            config.selection_strategy = SelectionStrategy::Balanced;
            config.default_accounts.insert("claude".to_string(), default.to_string());
            hinted_and_spare(&config).await;
            assert_the_pin_is_bounded(&config, |resolution| resolution, default).await;
        }
    }

    /// The single-active-account shortcut is no way past the cap: a lone
    /// account at its bound is still the launch's account (an interactive
    /// launch is never refused, and account resolution launches
    /// interactively), but only through the logged `cap_override` of the
    /// selection; below its bound nothing is overridden.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_lone_active_account_goes_above_its_cap_only_by_the_logged_override() {
        let temp_dir = TempDir::new().unwrap();
        let mut config = make_test_config(&temp_dir);
        config.selection_strategy = SelectionStrategy::Balanced;
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let lone = make_account("lone", AgentSoftware::Claude, AccountStatus::Active);
        registry.add_account(lone.clone()).await.unwrap();
        write_test_credentials(&config, &lone).await;
        registry.save().await.unwrap();
        let resolution = |live: u32| {
            let mut resolution = fc10_resolution(no_limit_snapshots(), None);
            resolution.live_session_counts =
                ah_credentials::LiveSessionCounts::from([("lone".to_string(), live)]);
            resolution
        };

        let below = resolution(1);
        let (resolved, logged) =
            crate::agent::credential_selection::warnings_while(resolve_account(&config, &below))
                .await;
        assert_eq!(resolved_name(resolved.unwrap()), "lone");
        assert!(!logged.contains("cap_override"), "{logged}");

        let at_cap = resolution(2);
        let (resolved, logged) =
            crate::agent::credential_selection::warnings_while(resolve_account(&config, &at_cap))
                .await;
        assert_eq!(resolved_name(resolved.unwrap()), "lone");
        let line = logged
            .lines()
            .find(|line| line.contains("cap_override"))
            .unwrap_or_else(|| panic!("no logged cap_override: {logged:?}"));
        assert!(
            line.contains("WARN") && line.contains("account=lone"),
            "{line}"
        );
    }

    /// Verifies effective_agent_for_account returns account's agent type.
    #[test]
    #[serial_test::parallel(env)]
    fn test_effective_agent_from_account() {
        let account = make_account("test", AgentSoftware::Claude, AccountStatus::Active);
        let resolved = ResolvedCredentials::Account(Box::new(account));

        // Even if CLI specified Codex, account's type (Claude) takes precedence
        let effective = effective_agent_for_account(AgentSoftware::Codex, &resolved);
        assert_eq!(effective, AgentSoftware::Claude);
    }

    /// Verifies effective_agent_for_account returns CLI agent on fallback.
    #[test]
    #[serial_test::parallel(env)]
    fn test_effective_agent_from_fallback() {
        let resolved = ResolvedCredentials::EnvironmentFallback;

        let effective = effective_agent_for_account(AgentSoftware::Codex, &resolved);
        assert_eq!(effective, AgentSoftware::Codex);
    }
    /// `--account` takes the `<agent>:<name>` label `ah accounts list` prints,
    /// for every agent, as its bare name; and the bare name as itself.
    #[test]
    #[serial_test::parallel(env)]
    fn the_label_accounts_list_prints_names_the_account_for_every_agent() {
        for agent in AgentSoftware::all() {
            let label = format!("{}:agy-20261020173213", agent.cli_arg());
            assert_eq!(
                launch_account_name(&label, *agent).unwrap(),
                "agy-20261020173213",
                "{label}"
            );
        }
        assert_eq!(
            launch_account_name("work-account", AgentSoftware::Claude).unwrap(),
            "work-account"
        );
    }

    /// A refused `--account` says why and names the accepted forms: another
    /// agent's label names both agents; a credential selector and a name the
    /// account rules refuse name the label form.
    #[test]
    #[serial_test::parallel(env)]
    fn a_refused_account_label_says_why() {
        let other = launch_account_name("codex:work", AgentSoftware::Claude)
            .unwrap_err()
            .to_string();
        assert!(
            other.contains("names a codex account") && other.contains("needs a claude account"),
            "{other}"
        );
        // A held Codex or grok login serves OpenCode and Goose (decisions Q39,
        // Q57) by its bare name; its label names the Codex or grok account,
        // so it is refused with that advice, and other agents' labels with
        // the general one.
        for launched in [AgentSoftware::Opencode, AgentSoftware::Goose] {
            for family in ["codex", "grok"] {
                let error = launch_account_name(&format!("{family}:work"), launched)
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("only through a remote LLM proxy"), "{error}");
            }
            let error = launch_account_name("claude:work", launched).unwrap_err().to_string();
            assert!(error.contains("launch claude"), "{error}");
        }
        for (given, why) in [
            ("claude:work/key-1", "one credential"),
            ("nope:work", "alphanumeric"),
            ("", "needs an account name"),
        ] {
            let error = launch_account_name(given, AgentSoftware::Claude).unwrap_err().to_string();
            assert!(
                error.contains(why) && error.contains("`<agent>:<name>`"),
                "{given:?}: {error}"
            );
        }
        // The label's agent is kept for a launch whose agent follows its
        // account (`ah agent start`).
        assert_eq!(
            LaunchAccount::parse("codex:work").unwrap(),
            LaunchAccount {
                agent: Some(AgentSoftware::Codex),
                name: "work".to_string(),
            }
        );
        assert_eq!(LaunchAccount::parse("work").unwrap().agent, None);
        // A `--agent acp` launch whose bridged agent is unknown is not
        // refused here; the label's agent still narrows its lookup.
        assert_eq!(
            launch_account_name("gemini:work", AgentSoftware::Acp).unwrap(),
            "work"
        );
    }

    /// An account whose standing is not `active` (`ah credentials disable`,
    /// or an automatic source: MAS-AREQ8) is never chosen implicitly, as an
    /// account whose status is not active is not: step-0 smoke 7
    /// (2026-12-08) chose an account its organization refuses after the
    /// operator had disabled it. Neither the configured default (by name or
    /// by alias) nor a task's hint chooses it either; a usable default is
    /// chosen with the account notice.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_account_not_in_good_standing_is_never_chosen_implicitly() {
        let temp_dir = TempDir::new().unwrap();
        let config = make_test_config(&temp_dir);
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.ok();
        let mut disabled = make_account("disabled", AgentSoftware::Codex, AccountStatus::Active);
        disabled.aliases = vec!["disabled-alias".to_string()];
        disabled.standing = Some(ah_credentials::standing::AccountStanding {
            state: ah_credentials::standing::StandingState::Disabled,
            detail: "organization refuses subscription access".into(),
            since_ms: 1_765_152_000_000,
            source: Some(ah_credentials::standing::StandingSource::Operator),
            actor: "m4/operator".into(),
        });
        write_test_credentials(&config, &disabled).await;
        registry.add_account(disabled.clone()).await.unwrap();
        registry.save().await.unwrap();
        let resolution = AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: None,
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };
        let only_disabled = resolve_account(&config, &resolution).await.unwrap();
        assert!(
            matches!(only_disabled, ResolvedCredentials::EnvironmentFallback),
            "a disabled account was chosen: {only_disabled:?}"
        );
        let (usable, unusable) = launch_usable_accounts(&config, vec![disabled]).await;
        assert!(usable.is_empty());
        assert!(unusable[0].1.contains("disabled"), "{:?}", unusable[0].1);

        let good = make_account("good", AgentSoftware::Codex, AccountStatus::Active);
        write_test_credentials(&config, &good).await;
        registry.add_account(good).await.unwrap();
        registry.save().await.unwrap();
        match resolve_account(&config, &resolution).await.unwrap() {
            ResolvedCredentials::Account(chosen) => assert_eq!(chosen.name, "good"),
            other => panic!("expected the account in good standing, got {other:?}"),
        }

        let with_hint = |hint: Option<&str>| AccountResolutionConfig {
            explicit_account: None,
            agent: AgentSoftware::Codex,
            allow_interactive: false,
            task_account_hint: hint.map(str::to_string),
            repo_policy: None,
            live_session_counts: Default::default(),
            limit_snapshots: no_limit_snapshots(),
            persisted_affinity: None,
        };
        let with_default = |name: &str| {
            let mut config = config.clone();
            config.default_accounts.insert("codex".to_string(), name.to_string());
            config
        };
        for (what, config, hint) in [
            ("the default, by name", with_default("disabled"), None),
            (
                "the default, by alias",
                with_default("disabled-alias"),
                None,
            ),
            ("the task's hint", config.clone(), Some("disabled")),
        ] {
            match resolve_account(&config, &with_hint(hint)).await.unwrap() {
                ResolvedCredentials::Account(chosen) => {
                    assert_eq!(
                        chosen.name, "good",
                        "the disabled account as {what} was chosen"
                    )
                }
                other => panic!("the disabled account as {what}: got {other:?}"),
            }
        }

        // Control: a usable default is chosen, and the launch says so.
        let (chosen, notice) = resolve_account_with_notice(&with_default("good"), &with_hint(None))
            .await
            .unwrap();
        assert!(
            matches!(&chosen, ResolvedCredentials::Account(account) if account.name == "good"),
            "{chosen:?}"
        );
        let notice = notice.expect("the account notice of the configured default");
        assert!(
            notice.lines[0].contains("starting on the configured default account 'good'"),
            "{:?}",
            notice.lines
        );
    }
}

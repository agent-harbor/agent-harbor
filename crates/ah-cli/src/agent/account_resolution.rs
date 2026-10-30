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

use ah_credentials::config::EffectiveRepoLlmPolicy;
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialsConfig,
    NoPermittedAccountError, SelectionStrategy,
};
use anyhow::{Context, Result};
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
    /// Explicit account name from CLI flag (highest priority)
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

    // Priority 1: Explicit CLI flag
    if let Some(account_name) = &resolution_config.explicit_account {
        debug!(
            "Resolving explicit account '{}' for agent {:?}",
            account_name, agent
        );

        // First try exact match by (name, agent); then by alias or name across
        // all agents (the account implies the agent type).
        let found = match registry.find_account_by_name_and_agent(account_name, agent).await {
            Some(account) => Some(account),
            None => registry.find_account(account_name).await,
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
            info!(
                "Using explicitly specified account '{}' for {:?}",
                account.name, account.agent
            );
            return Ok(ResolvedCredentials::Account(Box::new(account)));
        }

        // Account not found - this is an error for explicit specification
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
            if !resolution_config.permits(&account) {
                warn!(
                    "Task metadata referenced account '{}' for {:?}, which the session's governed repositories do not permit; continuing resolution",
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
            if !resolution_config.permits(&account) {
                warn!(
                    "Config default account '{}' for {:?} is not permitted by the session's governed repositories, continuing resolution",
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
                if let Some(until) = resolution_config.limited_until(&account) {
                    info!(
                        "Config default account '{}' for {:?} (via alias) is at a usage limit until {}, continuing resolution",
                        account.name, agent, until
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
    let mut active_accounts = Vec::new();
    for account in accounts.into_iter().filter(|a| a.status == AccountStatus::Active) {
        if has_launch_readable_credential_file(
            credentials_config,
            &account,
            "implicit account selection",
        )
        .await
        {
            active_accounts.push(account);
        } else {
            warn!(
                "Skipping implicit account '{}' for {:?} because its credential file is not launch-readable",
                account.name, agent
            );
        }
    }

    // Repository policy filters the candidates BEFORE the single-account
    // shortcut and any strategy, so neither can reach an excluded account.
    if resolution_config.repo_policy.is_some() || resolution_config.persisted_affinity.is_some() {
        let candidates: Vec<String> = active_accounts.iter().map(|a| a.name.clone()).collect();
        active_accounts.retain(|account| resolution_config.permits(account));
        if active_accounts.is_empty()
            && (!candidates.is_empty() || resolution_config.policy_restricts())
        {
            // Either every launchable account is excluded, or there is none
            // and the restricted governed repositories cannot fall back to
            // ambient credentials.
            return Err(no_permitted_account(resolution_config, candidates));
        }
    }

    match active_accounts.len() {
        0 => {
            debug!(
                "No active accounts with readable credential files for {:?}, falling back to env vars",
                agent
            );
            Ok(ResolvedCredentials::EnvironmentFallback)
        }
        1 => {
            let account = active_accounts.into_iter().next().unwrap();
            info!(
                "Using only active account '{}' for {:?}",
                account.name, agent
            );
            Ok(ResolvedCredentials::Account(Box::new(account)))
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
            if let crate::agent::credential_selection::SelectionReason::AllAtLimit { .. } =
                &selected.reason
            {
                // FC10: the launch starts on an account known to be at a limit
                // because every account is; the person launching should know
                // why the agent is likely to report the limit at once, and
                // when it lifts. The log above is not on the terminal.
                notify_all_accounts_at_limit(agent, &selected.account.name, &selected.reason);
            }
            Ok(ResolvedCredentials::Account(Box::new(selected.account)))
        }
    }
}

/// One line on stderr saying that every account of `agent` is at a usage
/// limit and that `account` was chosen because its limit lifts first
/// (`reason` is [`crate::agent::credential_selection::SelectionReason::AllAtLimit`],
/// whose `Display` names the time). Account names only; no credential.
#[allow(clippy::disallowed_methods)] // a one-line notice for the caller
fn notify_all_accounts_at_limit(
    agent: &AgentSoftware,
    account: &str,
    reason: &crate::agent::credential_selection::SelectionReason,
) {
    eprintln!(
        "ah: using {} account '{account}': {reason}",
        agent.cli_arg()
    );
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
    // A login the remote LLM proxy holds (or a retired copy of one) is never
    // launched locally: the agent would refresh it too (decision Q25); nor
    // is an account whose secrets are all on other devices (Q68).
    if account.holder.is_some() || account.is_metadata_entry() {
        warn!(
            "Skipping {} account '{}' for {:?}: held by the remote LLM proxy; launch through \
             the proxy instead",
            source, account.name, account.agent
        );
        return false;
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
            return false;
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
                return false;
            }

            match ah_credentials::storage::read_account_credentials(
                credentials_config,
                account,
                None,
            )
            .await
            {
                Ok(_) => true,
                Err(error) => {
                    warn!(
                        "Skipping {} account '{}' for {:?}: credential file is not readable for launch: {}: {}",
                        source,
                        account.name,
                        account.agent,
                        path.display(),
                        error
                    );
                    false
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
            false
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            debug!(
                "Skipping {} account '{}' for {:?}: credential file is missing: {}",
                source,
                account.name,
                account.agent,
                path.display()
            );
            false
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
            false
        }
    }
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
            SelectionStrategy::Auto,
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
        config.selection_strategy = SelectionStrategy::Auto;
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
}

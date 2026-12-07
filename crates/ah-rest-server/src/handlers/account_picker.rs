// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/account-picker`: what the account picker lists
//! (`specs/REST-Service/API.md` § "Account Picker Items";
//! `specs/Credentials-Management.md` § "Account picker", ACCP-AREQ1; milestone
//! M13 of `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The answer is the TUI's and the WebUI's one source for the picker, so both
//! show the same items in the same order with the same reasons.
//!
//! **Where the figures come from.** The accounts, their plan, their windows and
//! their availability are the account-limits answer for the agent
//! ([`read_limits_list`](super::account_limits::read_limits_list): on a device
//! daemon with a hub the hub's view, otherwise this server's store and
//! registry), so a headroom shown here is the figure the limits page shows.
//! Nothing is derived beyond choosing the binding window and reading `status`
//! and availability: an account with no reading has `null` headroom and reset.
//! The registry adds what the limits data does not say (an account that is
//! inactive or encrypted); only names, statuses and flags are read, never a
//! stored credential.
//!
//! **Why an account is disabled.** One reason per account, the first that
//! applies, in this order: `current` (the session's account now: the only
//! thing the operator needs to know about it), `unavailable` (signed out,
//! inactive, encrypted), `policy` (the repository LLM policy of the session, or
//! of `repo`, does not permit it), `limited` (a window at its limit, with its
//! reset). The strategies are the ones this server serves
//! ([`AccountStrategy::SERVED`]); the launches it starts accept those names and
//! `auto` as the alias of `balanced`.
//!
//! **Authorization.** An SDS5 data endpoint of the `account-limits` source
//! (`crate::data_auth`): it serves that source's data, so the same grants admit
//! it. A session the caller may not see, or that does not exist, is `404`.

use ah_account_limits_hub::ReadMode;
use ah_credentials::routing::{
    ConfiguredAccount, GovernedRepo, provider_for_agent, repo_policy_layers_from_resolved,
    routing_layers_from_resolved,
};
use ah_domain_types::{AccountStrategy, AgentSoftware, SessionAccountAffinity, account_label};
use ah_local_db::{SessionStore as DbSessionStore, TeamContext, TenantContext};
use ah_rest_api_contract::{
    AccountLimitWindow, AccountLimits, AccountLimitsQuery, AccountPickerAccount,
    AccountPickerDisabled, AccountPickerDisabledReason, AccountPickerHeadroom, AccountPickerItems,
    AccountPickerQuery, AccountPickerStrategy,
};
use axum::{
    Extension, Json,
    extract::{Query, State},
};

use crate::config::{DbLayerSelectors, resolve_database_configuration};
use crate::error::{ServerError, ServerResult};
use crate::handlers::account_limits::read_limits_list;
use crate::handlers::sessions::require_tenant_session;
use crate::state::AppState;

/// What the registry says about an account beyond the limits data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RegistryFacts {
    /// Why the registry rules the account out (`inactive`, `encrypted`, …),
    /// when it does.
    pub unavailable: Option<String>,
}

/// Which accounts the repository LLM policy in force permits.
pub(crate) enum PolicyView {
    /// No policy applies: every account is permitted.
    None,
    /// The session's recorded affinity (its effective allow-lists and the
    /// governing data sources).
    Session(Box<SessionAccountAffinity>),
    /// The policy resolved for `repo`: the permitted accounts, by
    /// `<agent>:<name>`.
    Repo { permitted: Vec<String> },
    /// The policy of `repo` permits no account at all (the governed
    /// repositories are disjoint); the message says so.
    Disjoint(String),
}

impl PolicyView {
    /// The message of the policy's refusal of `account`, or `None` when it
    /// permits it.
    fn refusal(&self, agent: AgentSoftware, account: &str) -> Option<String> {
        match self {
            PolicyView::None => None,
            PolicyView::Session(affinity) => {
                let provider = agent.upstream_provider_id();
                (!affinity.permits(account, provider))
                    .then(|| "not permitted by the repository policy".to_string())
            }
            PolicyView::Repo { permitted } => {
                let qualified = format!("{}:{account}", agent.cli_arg());
                (!permitted.contains(&qualified))
                    .then(|| "not permitted by the repository policy".to_string())
            }
            PolicyView::Disjoint(message) => Some(message.clone()),
        }
    }
}

/// `5-hour limit`, `weekly limit`, … for the window that holds an account at
/// its limit.
fn limit_name(window_kind: &str) -> &'static str {
    match window_kind {
        "rolling_5h" => "5-hour limit",
        "weekly" => "weekly limit",
        "daily" => "daily limit",
        "monthly" => "monthly limit",
        "per_minute" => "per-minute limit",
        _ => "usage limit",
    }
}

/// The window name the picker shows for the binding window.
fn headroom_window_name(window_kind: &str) -> Option<&'static str> {
    match window_kind {
        "rolling_5h" => Some("5h"),
        "weekly" => Some("weekly"),
        "daily" => Some("daily"),
        "monthly" => Some("monthly"),
        _ => None,
    }
}

/// The binding window of an account: among its account-wide limit windows
/// with a used share, the one with the least remaining share (the earlier
/// reset on a tie). `None` when the account has no reading.
fn binding_window(account: &AccountLimits) -> Option<(&AccountLimitWindow, &'static str, f64)> {
    account
        .windows
        .iter()
        .filter(|window| window.scope.is_empty())
        .filter_map(|window| {
            let name = headroom_window_name(&window.window_kind)?;
            let used = window.used_percent?;
            Some((window, name, ((100.0 - used) / 100.0).clamp(0.0, 1.0)))
        })
        .min_by(|(a, _, a_left), (b, _, b_left)| {
            a_left.total_cmp(b_left).then_with(|| {
                a.reset_at_ms.unwrap_or(i64::MAX).cmp(&b.reset_at_ms.unwrap_or(i64::MAX))
            })
        })
}

/// The plan as the limits data states it: the Claude plan label, else the
/// subscription tier the provider stated, else the plan string.
fn plan_of(account: &AccountLimits) -> Option<String> {
    account
        .plan
        .as_ref()
        .and_then(|plan| plan.label.clone())
        .or_else(|| {
            account.subscription.as_ref().and_then(|subscription| {
                subscription.raw_tier.clone().or_else(|| subscription.tier.clone())
            })
        })
        .or_else(|| account.plan_tier.clone())
        .filter(|plan| !plan.trim().is_empty())
}

/// What kind of credential the account holds.
fn auth_mode_of(account: &AccountLimits) -> Option<String> {
    let kind = account.credential_summary.as_ref()?.agent_credential.kind.as_deref()?;
    Some(
        match kind {
            "api_key" => "api_key",
            "issued_token" => "issued_token",
            "oauth" | "oauth_reusable" | "setup_token" | "browser_session" => "subscription",
            _ => return None,
        }
        .to_string(),
    )
}

/// Whether and why the limits data holds the account at a limit.
fn limited_reason(account: &AccountLimits, now_ms: i64) -> Option<AccountPickerDisabled> {
    let holding: Vec<&AccountLimitWindow> =
        account.windows.iter().filter(|window| window.status == "limited").collect();
    match (
        account.availability.state.as_str(),
        account.availability.available_at_ms,
    ) {
        ("at", Some(until)) => {
            // The window whose reset is the one the account waits for.
            let name = holding
                .iter()
                .find(|window| window.reset_at_ms == Some(until))
                .or_else(|| holding.first())
                .map(|window| limit_name(&window.window_kind))
                .unwrap_or("usage limit");
            Some(AccountPickerDisabled {
                reason: AccountPickerDisabledReason::Limited,
                message: format!(
                    "{name}, resets in {}",
                    ah_rest_api_contract::format_span_ms(until - now_ms)
                ),
                until_ms: Some(until),
            })
        }
        ("unknown", _)
            if account.availability.reason.as_deref() == Some("limited_reset_unknown") =>
        {
            let name = holding
                .first()
                .map(|window| limit_name(&window.window_kind))
                .unwrap_or("usage limit");
            Some(AccountPickerDisabled {
                reason: AccountPickerDisabledReason::Limited,
                message: format!("{name} reached, reset time unknown"),
                until_ms: None,
            })
        }
        _ => None,
    }
}

/// The picker's accounts for `agent`, from the limits `accounts` (already the
/// agent's, in the limits page's order). Pure: the clock, the registry's facts,
/// the policy and the session's account are inputs.
pub(crate) fn picker_accounts(
    agent: AgentSoftware,
    accounts: &[AccountLimits],
    registry: &dyn Fn(&str) -> RegistryFacts,
    policy: &PolicyView,
    current_account: Option<&str>,
    now_ms: i64,
) -> Vec<AccountPickerAccount> {
    accounts
        .iter()
        .map(|account| {
            let binding = binding_window(account);
            let is_current =
                current_account.is_some_and(|current| account_label(current) == account.name);
            let disabled = if is_current {
                Some(AccountPickerDisabled {
                    reason: AccountPickerDisabledReason::Current,
                    message: "the session's current account".to_string(),
                    until_ms: None,
                })
            } else if let Some(why) = registry(&account.name).unavailable {
                Some(AccountPickerDisabled {
                    reason: AccountPickerDisabledReason::Unavailable,
                    message: why,
                    until_ms: None,
                })
            } else if matches!(account.signed_in.as_str(), "signed_out" | "invalid") {
                Some(AccountPickerDisabled {
                    reason: AccountPickerDisabledReason::Unavailable,
                    message: if account.signed_in == "invalid" {
                        "credential invalid".to_string()
                    } else {
                        "signed out".to_string()
                    },
                    until_ms: None,
                })
            } else if let Some(message) = policy.refusal(agent, &account.name) {
                Some(AccountPickerDisabled {
                    reason: AccountPickerDisabledReason::Policy,
                    message,
                    until_ms: None,
                })
            } else {
                limited_reason(account, now_ms)
            };
            AccountPickerAccount {
                account: account.name.clone(),
                plan: plan_of(account),
                auth_mode: auth_mode_of(account),
                current: is_current,
                headroom: binding.map(|(_, name, remaining)| AccountPickerHeadroom {
                    window: name.to_string(),
                    remaining_fraction: remaining,
                }),
                resets_at_ms: binding.and_then(|(window, _, _)| window.reset_at_ms),
                disabled,
            }
        })
        .collect()
}

/// The strategies this server serves, the default first.
pub(crate) fn served_strategies() -> Vec<AccountPickerStrategy> {
    AccountStrategy::SERVED
        .into_iter()
        .map(|strategy| AccountPickerStrategy {
            name: strategy.name().to_string(),
            title: strategy.title().to_string(),
            description: strategy.description().to_string(),
            default: strategy.is_default(),
        })
        .collect()
}

/// What the registry says about each account, by name, for `agent`.
async fn registry_facts(
    state: &AppState,
    agent: AgentSoftware,
) -> std::collections::HashMap<String, RegistryFacts> {
    let mut facts = std::collections::HashMap::new();
    let Some(config) = state.config.credential_registry.as_ref() else {
        return facts;
    };
    // Never echo the error: a TOML diagnostic can quote a line of
    // `accounts.toml`, which can hold a secret. The limits answer has already
    // reported an unreadable registry; here the registry only adds reasons.
    let Ok(registry) = ah_credentials::storage::load_registry(config).await else {
        tracing::warn!("account picker: the credential registry could not be loaded");
        return facts;
    };
    for account in registry.accounts.iter().filter(|account| account.agent == agent) {
        let unavailable = match account.status {
            ah_credentials::AccountStatus::Active if account.encrypted => {
                Some("encrypted".to_string())
            }
            ah_credentials::AccountStatus::Active => None,
            ah_credentials::AccountStatus::Inactive => Some("inactive".to_string()),
            ah_credentials::AccountStatus::Expired => Some("credential expired".to_string()),
            ah_credentials::AccountStatus::Error => Some("credential in error".to_string()),
            ah_credentials::AccountStatus::Retired => {
                Some("retired (held by another device)".to_string())
            }
        };
        facts.insert(account.name.clone(), RegistryFacts { unavailable });
    }
    facts
}

/// The repository LLM policy of `repo` for `agent`'s `accounts`: the server's
/// database configuration layers (organization and team) resolved as an
/// admission resolves them, with `repo` as the one governed repository (its
/// URL is what routing rules match their `remote-glob` and `organization`
/// against). A policy that cannot be read refuses the launch's accounts rather
/// than permitting them (fail closed, as admission does).
async fn repo_policy(
    state: &AppState,
    tenant: &TenantContext,
    team: &TeamContext,
    repo: &str,
    agent: AgentSoftware,
    accounts: &[AccountLimits],
) -> PolicyView {
    let team_key = team.team().map(|team| team.as_str().to_string());
    let resolved = match resolve_database_configuration(
        &state.db,
        &DbLayerSelectors {
            org_id: tenant.org_id().as_str(),
            team_key: team_key.as_deref(),
            workspace_key: None,
            repo_key: None,
        },
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(error) => {
            tracing::warn!(%error, "account picker: cannot resolve the repository policy");
            return PolicyView::Disjoint("the repository policy could not be read".to_string());
        }
    };
    let layers = repo_policy_layers_from_resolved(&resolved.layers, Some(repo));
    let routing = routing_layers_from_resolved(&resolved.layers);
    let (layers, routing) = match (layers, routing) {
        (Ok(layers), Ok(routing)) => (layers, routing),
        (Err(error), _) | (_, Err(error)) => {
            tracing::warn!(%error, "account picker: the repository policy layers are malformed");
            return PolicyView::Disjoint("the repository policy could not be read".to_string());
        }
    };
    let mut governed = GovernedRepo::new(repo).with_remote(repo);
    governed.policy_layers = layers;
    let configured: Vec<ConfiguredAccount> = accounts
        .iter()
        .map(|account| {
            ConfiguredAccount::new(
                agent.cli_arg(),
                account.name.clone(),
                provider_for_agent(agent),
            )
        })
        .collect();
    match ah_credentials::config::resolve_effective_repo_llm_policy(
        std::slice::from_ref(&governed),
        &routing,
        &configured,
    ) {
        Ok(policy) => PolicyView::Repo {
            permitted: policy.permitted_accounts.iter().map(ConfiguredAccount::qualified).collect(),
        },
        Err(error) => {
            PolicyView::Disjoint(format!("the repository policy permits no account: {error}"))
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/account-picker",
    params(AccountPickerQuery),
    responses(
        (status = 200, description = "The strategies this server serves and every account of the agent, with plan, headroom, reset and why one cannot be chosen; never a secret", body = AccountPickerItems),
        (status = 400, description = "No `agent`, or one that names no agent"),
        (status = 401, description = "No data credential (`data-auth-required`)"),
        (status = 403, description = "A session token not granted `account-limits`"),
        (status = 404, description = "A session the caller may not see, or that does not exist"),
        (status = 503, description = "The credential registry, or neither the hub nor the local copy, could not be read")
    ),
    tag = "account-limits"
)]
/// `GET /api/v1/account-picker`.
pub async fn get_account_picker(
    Extension(tenant): Extension<TenantContext>,
    Extension(team): Extension<TeamContext>,
    State(state): State<AppState>,
    Query(query): Query<AccountPickerQuery>,
) -> ServerResult<Json<AccountPickerItems>> {
    let spelled = query.agent.as_deref().map(str::trim).filter(|agent| !agent.is_empty());
    let Some(spelled) = spelled else {
        return Err(ServerError::BadRequest("agent is required".to_string()));
    };
    let Some(agent) = AgentSoftware::from_config_spelling(spelled) else {
        return Err(ServerError::BadRequest(format!(
            "unknown agent {spelled:?}"
        )));
    };

    // The session first: a session the caller may not see is `404` before any
    // account is read.
    let mut pinned = false;
    let mut session_affinity = None;
    if let Some(session_id) = query.session_id.as_deref().filter(|id| !id.trim().is_empty()) {
        let session =
            require_tenant_session(&state, &tenant, session_id, "get_account_picker").await?;
        // "Launched with a named account": the launch's `agents[]` entry
        // carried `settings.account`.
        pinned = session
            .session
            .agent
            .settings
            .get(ah_domain_types::SETTING_ACCOUNT)
            .is_some_and(|account| account.as_str().is_some_and(|name| !name.trim().is_empty()));
        session_affinity = DbSessionStore::for_database(&state.db, &tenant)
            .account_affinity(session_id)
            .await
            .map_err(|error| ServerError::Internal(error.to_string()))?;
    }

    let limits = read_limits_list(
        &state,
        &tenant,
        &AccountLimitsQuery {
            agent: Some(agent.cli_arg().to_string()),
            ..AccountLimitsQuery::default()
        },
        ReadMode::Hub,
    )
    .await?;
    let accounts: Vec<AccountLimits> = limits
        .accounts
        .into_iter()
        .filter(|account| account.agent == agent.cli_arg())
        .collect();

    let policy = match (
        &session_affinity,
        query.repo.as_deref().filter(|r| !r.trim().is_empty()),
    ) {
        (Some(affinity), _) => PolicyView::Session(Box::new(affinity.clone())),
        (None, Some(repo)) => repo_policy(&state, &tenant, &team, repo, agent, &accounts).await,
        (None, None) => PolicyView::None,
    };
    let registry = registry_facts(&state, agent).await;
    let current = session_affinity
        .as_ref()
        .and_then(|affinity| affinity.associated_account.clone());

    let items = picker_accounts(
        agent,
        &accounts,
        &|name| registry.get(name).cloned().unwrap_or_default(),
        &policy,
        current.as_deref(),
        limits.now_ms,
    );
    Ok(Json(AccountPickerItems {
        agent: agent.cli_arg().to_string(),
        pinned,
        strategies: served_strategies(),
        accounts: items,
    }))
}

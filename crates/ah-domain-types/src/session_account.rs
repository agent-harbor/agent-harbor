// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable session-to-account affinity (`RAR-AREQ6`).
//!
//! LLM providers partition price- and quota-determining prompt caches per
//! upstream account or organization
//! (`specs/3rd-Party-Agents/Prompt-Caching.md`), so a session that changes
//! account pays a cold cache write for its whole conversation prefix. Agent
//! Harbor therefore binds every session durably to the account it runs on and
//! preserves that binding across fork, crash restore and executor migration
//! (`specs/Credentials-Management.md` § Session-to-Account Affinity and
//! Persistence, `specs/Session-Lifecycle.md` § Resume / Continuation and
//! Account Affinity).
//!
//! This module is the single, crate-neutral vocabulary for that binding:
//!
//! - [`SessionAccountAffinity`] — the persisted state (the `sessions` row
//!   columns `associated_account`, `associated_provider`, `account_lineage`,
//!   `effective_allowed_providers`, `effective_allowed_accounts` and
//!   `history_exposed_repositories`);
//! - [`SessionAccountEvent`] — the account-bearing session lifecycle events
//!   (`SessionStarted`, `SessionResumed`, `SessionWaitingForRateLimitReset`,
//!   `SessionRateLimitWaitCompleted`, `SessionAccountSwitched`) in the form the
//!   REST contract, the ACP bridge, the durable `session_events` log and the
//!   `.ahr` stream all convert to and from;
//! - [`AccountLineageReplay`] — the deterministic fold that reconstructs a
//!   session's current account and its lineage from those events.

use serde::{Deserialize, Serialize};

/// Why a session became bound to an account (one [`AccountLineageEntry`]).
///
/// The wire spelling is the `snake_case` name, which is also the `reason` the
/// `SessionAccountSwitched` event carries for the switch reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountLineageReason {
    /// The session's first binding, chosen at launch.
    Initial,
    /// A fork (or seeded continuation) inherited its parent's account so its
    /// first turn hits the parent's warm prompt cache.
    ForkInherited,
    /// The automated credential switcher rotated away from a rate- or
    /// usage-limited account (`RAR5`).
    RateLimit,
    /// The automated credential switcher rotated away from an account whose
    /// credential failed authentication (`RAR5`).
    AuthFailure,
    /// A `Dormant` session resumed after its bound account was deleted,
    /// deactivated or is no longer permitted, so a permitted alternate was
    /// bound.
    ResumeAccountUnavailable,
    /// A `switch-os` migration authorized with `--allow-account-switch` bound a
    /// permitted alternate because the associated account could not be
    /// materialized on the target executor.
    ExecutorMigration,
    /// The operator moved the session to another account before any fault
    /// (`POST /api/v1/sessions/{id}/account-switch`,
    /// `specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated
    /// switch).
    Operator,
}

impl AccountLineageReason {
    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::ForkInherited => "fork_inherited",
            Self::RateLimit => "rate_limit",
            Self::AuthFailure => "auth_failure",
            Self::ResumeAccountUnavailable => "resume_account_unavailable",
            Self::ExecutorMigration => "executor_migration",
            Self::Operator => "operator",
        }
    }

    /// Parse the wire spelling; `None` for an unknown reason.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "initial" => Self::Initial,
            "fork_inherited" => Self::ForkInherited,
            "rate_limit" => Self::RateLimit,
            "auth_failure" => Self::AuthFailure,
            "resume_account_unavailable" => Self::ResumeAccountUnavailable,
            "executor_migration" => Self::ExecutorMigration,
            "operator" => Self::Operator,
            _ => return None,
        })
    }

    /// `true` for the reasons a `SessionAccountSwitched` event may carry (a
    /// change of account on a running or resuming session), `false` for the
    /// bindings that start a session's lineage.
    pub fn is_switch(self) -> bool {
        !matches!(self, Self::Initial | Self::ForkInherited)
    }
}

impl std::fmt::Display for AccountLineageReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One binding in a session's account lineage: the account the session ran on
/// from `at_ms` until the next entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountLineageEntry {
    /// The Agent Harbor credential account label (never a secret).
    pub account: String,
    /// The account's upstream provider (`anthropic`, `openai`, ...), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Why the session became bound to this account.
    pub reason: AccountLineageReason,
    /// When the binding took effect, Unix milliseconds.
    pub at_ms: u64,
}

/// A session's durable account binding and the repository LLM policy it runs
/// under (`RAR-AREQ3`, `RAR-AREQ6`).
///
/// `None` allow-lists mean "unrestricted"; an empty list would mean "nothing
/// permitted" and never occurs for an admitted session (admission fails closed
/// with `DisjointRepositoryLlmPolicy` instead).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccountAffinity {
    /// The account the session is currently bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_account: Option<String>,
    /// The bound account's upstream provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub associated_provider: Option<String>,
    /// Every binding the session has had, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_lineage: Vec<AccountLineageEntry>,
    /// $\text{EffectiveProviders}(S)$ over $\text{GovernedRepos}(S)$, or `None`
    /// when no governed repository restricts providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_allowed_providers: Option<Vec<String>>,
    /// $\text{EffectiveAccounts}(S)$ over $\text{GovernedRepos}(S)$, or `None`
    /// when no governed repository restricts accounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_allowed_accounts: Option<Vec<String>>,
    /// The cumulative set of repositories whose code has entered the session's
    /// transcript, i.e. $\text{GovernedRepos}(S)$ once the session has run. A
    /// fork, resume, `--seed-from` or `--btw` continuation inherits it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_exposed_repositories: Vec<String>,
    /// The data sources whose content has entered the session's transcript
    /// (SDS7, `SDS-AREQ3`), each with the LLM governance it imposed when it
    /// joined: the session's **governing set** of data sources. Every account
    /// the session is bound to from then on must satisfy all of them
    /// ([`Self::permits`]), and a fork, resume or seeded continuation inherits
    /// them, exactly as it inherits `history_exposed_repositories`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub governing_data_sources: Vec<DataSourceGovernance>,
    /// The workspace facts of the session's launch ([`WorkspaceFacts`]),
    /// recorded beside the exposure set and not in it
    /// (`specs/Credentials-Management.md`, "What the record holds, and how it
    /// grows"): they do not decide which accounts may take the session over.
    /// `None` when no launch recorded them (a row or a recording written
    /// before they were recorded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_facts: Option<WorkspaceFacts>,
}

/// The workspace facts a session's launch records in its exposure record,
/// beside the exposure set (`specs/Credentials-Management.md`, "History
/// exposure, in general" and "What the record holds, and how it grows").
///
/// A repository the workspace includes and the session's view parks never
/// entered the session's context, so it is a fact about the workspace, not
/// part of $\text{HistoryExposedRepos}(S)$: these facts never narrow the
/// accounts that may take the session over. A forked, resumed or seeded
/// session records the facts of its own launch; it inherits its parent's
/// exposure set, not its parent's facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorkspaceFacts {
    /// The repositories the workspace includes, parked or not, in the
    /// workspace's order: their workspace ids where the launch reads a
    /// workspace, or the repository the native file of an imported session
    /// names for its working directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    /// Whether the session's view is a subset of the workspace: some
    /// repository the workspace includes is not in the view (parked, or not
    /// present in it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub view_is_subset: bool,
}

/// The wire code of a data-source read or account change that the session's
/// LLM governance refuses (`specs/Sensitive-Data-Sources.md` § "Session
/// availability", condition 3).
pub const DISJOINT_DATA_SOURCE_POLICY_CODE: &str = "disjoint-data-source-policy";

/// The prefix of a custom (self-hosted) provider's token, which also names
/// its single account (`custom:home-llm`; `ah_config_types::custom_llm_providers`).
pub const CUSTOM_ACCOUNT_PREFIX: &str = "custom:";

/// The LLM governance one data source imposes on the sessions that read it
/// (`[data-sources.<source>] allowed-providers` / `allowed-accounts`, SDS7),
/// recorded on the session when the source joins its governing set.
///
/// A snapshot, on purpose: the session's transcript holds what the source
/// allowed when it was read, and a later configuration change must not let
/// that content reach an account the source excluded then. `None` lists are
/// unrestricted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DataSourceGovernance {
    /// The source (`llm-chat-history`, `directory:finance`, …).
    pub source: String,
    /// The providers the source's content may reach (`anthropic`,
    /// `custom:home-llm`), or `None` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// The account tokens the source's content may reach (`personal`,
    /// `claude:personal`), or `None` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<Vec<String>>,
}

impl DataSourceGovernance {
    /// An unrestricted governance entry for `source`.
    pub fn unrestricted(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            allowed_providers: None,
            allowed_accounts: None,
        }
    }

    /// Whether the source restricts providers or accounts at all.
    pub fn restricts(&self) -> bool {
        self.allowed_providers.is_some() || self.allowed_accounts.is_some()
    }

    /// Whether `account` (a label or an `<agent>:<label>` token) on
    /// `provider` may receive the source's content.
    ///
    /// Fails closed: a restriction cannot be checked against an unknown
    /// account or provider (a session on ambient credentials), so an unknown
    /// one is refused whenever the matching list is restricted.
    ///
    /// A bare token (`personal`) names the account with that label under any
    /// agent software. A qualified token (`claude:personal`) names only that
    /// agent's account, as the launch resolver reads it
    /// (`ah_credentials::routing::ConfiguredAccount::matches_token`): the
    /// session records a bare label and its provider, so the token's agent is
    /// checked through the provider it reaches
    /// ([`crate::AgentSoftware::upstream_provider_id`]). Otherwise a source
    /// restricted to `claude:personal` would admit an OpenAI account that
    /// happens to be labelled `personal`.
    pub fn permits(&self, account: Option<&str>, provider: Option<&str>) -> bool {
        let account_ok = match (&self.allowed_accounts, account) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(allowed), Some(account)) => {
                let label = account_label(account);
                allowed.iter().any(|token| {
                    let token = token.trim();
                    // A custom provider's account (`custom:<id>`) is that
                    // provider and nothing else: a hosted account that
                    // happens to share the label does not satisfy it.
                    if token.starts_with(CUSTOM_ACCOUNT_PREFIX) {
                        return provider
                            .is_some_and(|provider| provider.trim().eq_ignore_ascii_case(token))
                            && account_label(token) == label;
                    }
                    if token == account {
                        return true;
                    }
                    match token.split_once(':') {
                        None => token == label,
                        Some((agent, token_label)) => {
                            token_label == label && qualified_token_names(agent, account, provider)
                        }
                    }
                })
            }
        };
        let provider_ok = match (&self.allowed_providers, provider) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(allowed), Some(provider)) => {
                allowed.iter().any(|p| p.trim().eq_ignore_ascii_case(provider.trim()))
            }
        };
        account_ok && provider_ok
    }
}

/// Why a data source cannot join a session's governing set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisjointDataSourceReason {
    /// The session's bound account (or its provider) is outside the source's
    /// allowed set.
    AccountOutsideSource {
        /// The bound account.
        account: String,
        /// Its provider, when known.
        provider: Option<String>,
    },
    /// The source restricts accounts or providers and the session has no
    /// bound account to check (ambient credentials).
    NoBoundAccount,
    /// The source's allowed accounts and the session's existing policy have
    /// nothing in common.
    EmptyAccountIntersection,
    /// The source's allowed providers and the session's existing policy have
    /// nothing in common.
    EmptyProviderIntersection,
}

/// A data source the session's LLM governance refuses
/// (`disjoint-data-source-policy`), naming the source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisjointDataSourcePolicy {
    /// The refused source.
    pub source: String,
    /// Why.
    pub reason: DisjointDataSourceReason,
}

impl std::fmt::Display for DisjointDataSourcePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{DISJOINT_DATA_SOURCE_POLICY_CODE}: data source {}: ",
            self.source
        )?;
        match &self.reason {
            DisjointDataSourceReason::AccountOutsideSource { account, provider } => {
                write!(f, "the session's LLM account {account}")?;
                if let Some(provider) = provider {
                    write!(f, " ({provider})")?;
                }
                f.write_str(" is not in the source's allowed providers and accounts")
            }
            DisjointDataSourceReason::NoBoundAccount => f.write_str(
                "the source restricts LLM providers or accounts and the session has no bound \
                 account to check against them",
            ),
            DisjointDataSourceReason::EmptyAccountIntersection => f.write_str(
                "no LLM account is allowed both by the source and by what the session already \
                 read",
            ),
            DisjointDataSourceReason::EmptyProviderIntersection => f.write_str(
                "no LLM provider is allowed both by the source and by what the session already \
                 read",
            ),
        }
    }
}

impl std::error::Error for DisjointDataSourcePolicy {}

/// Whether a qualified account token's agent (`claude` of `claude:personal`)
/// is the agent of the session's `account` (whose label already matched).
///
/// A qualified `account` names its agent and is compared directly. A bare
/// one is judged by its `provider`: the token's agent software must reach
/// exactly that provider ([`crate::AgentSoftware::upstream_provider_id`]).
/// An agent that can reach several providers (`opencode`) is not identified
/// by a provider, so only an account whose provider is unknown can be one of
/// its accounts. An unknown agent, or a fixed-provider agent against an
/// unknown provider, fails closed.
fn qualified_token_names(token_agent: &str, account: &str, provider: Option<&str>) -> bool {
    if let Some((account_agent, _)) = account.split_once(':') {
        return account_agent == token_agent;
    }
    let Some(agent) =
        crate::AgentSoftware::all().iter().find(|agent| agent.cli_arg() == token_agent)
    else {
        return false;
    };
    match (agent.upstream_provider_id(), provider) {
        (Some(expected), Some(actual)) => actual.trim().eq_ignore_ascii_case(expected),
        (Some(_), None) => false,
        (None, actual) => actual.is_none(),
    }
}

/// Whether two token lists share a token, comparing account labels when
/// `by_label` (an `<agent>:<label>` token names its label's account) and
/// provider ids case-insensitively otherwise.
fn token_lists_intersect(a: &[String], b: &[String], by_label: bool) -> bool {
    a.iter().any(|x| {
        b.iter().any(|y| {
            if by_label {
                x == y || account_label(x) == account_label(y)
            } else {
                x.trim().eq_ignore_ascii_case(y.trim())
            }
        })
    })
}

impl SessionAccountAffinity {
    /// `true` when the session has no binding and no recorded policy at all
    /// (a session launched before `RAR4`, or one that uses no stored account).
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Whether the persisted policy permits `account` (an unqualified label or
    /// an `<agent>:<account>` token, matched on its account part) on
    /// `provider` (when given).
    ///
    /// Since SDS7 the policy is the repository policy **and** the governance
    /// of every data source in the session's governing set
    /// ([`Self::governing_data_sources`]); a data source that restricts
    /// providers refuses an account whose provider is unknown.
    pub fn permits(&self, account: &str, provider: Option<&str>) -> bool {
        let label = account_label(account);
        let account_ok = self.effective_allowed_accounts.as_ref().is_none_or(|allowed| {
            allowed.iter().any(|token| token == account || account_label(token) == label)
        });
        let provider_ok = match (provider, self.effective_allowed_providers.as_ref()) {
            (Some(provider), Some(allowed)) => {
                allowed.iter().any(|p| p.eq_ignore_ascii_case(provider))
            }
            _ => true,
        };
        account_ok
            && provider_ok
            && self
                .governing_data_sources
                .iter()
                .all(|governance| governance.permits(Some(account), provider))
    }

    /// Add `governance`'s source to the session's governing set (SDS7):
    /// reading a source, or being granted a directory at launch, makes its
    /// content part of the transcript, so every later account must satisfy
    /// it.
    ///
    /// Refused, leaving the affinity unchanged, when the bound account is
    /// outside the source's allowed set, when the source restricts anything
    /// and no account is bound, or when the source's sets do not intersect
    /// the session's existing policy (`disjoint-data-source-policy`). Returns
    /// whether the governing set changed (a repeated read of the same source
    /// under the same governance does not).
    ///
    /// # Errors
    ///
    /// [`DisjointDataSourcePolicy`] naming the source and the reason.
    pub fn govern_data_source(
        &mut self,
        governance: DataSourceGovernance,
    ) -> Result<bool, DisjointDataSourcePolicy> {
        let refuse = |reason| DisjointDataSourcePolicy {
            source: governance.source.clone(),
            reason,
        };
        if let (Some(source), Some(session)) = (
            &governance.allowed_accounts,
            &self.effective_allowed_accounts,
        ) {
            if !token_lists_intersect(source, session, true) {
                return Err(refuse(DisjointDataSourceReason::EmptyAccountIntersection));
            }
        }
        if let (Some(source), Some(session)) = (
            &governance.allowed_providers,
            &self.effective_allowed_providers,
        ) {
            if !token_lists_intersect(source, session, false) {
                return Err(refuse(DisjointDataSourceReason::EmptyProviderIntersection));
            }
        }
        for existing in &self.governing_data_sources {
            if let (Some(source), Some(earlier)) =
                (&governance.allowed_accounts, &existing.allowed_accounts)
            {
                if !token_lists_intersect(source, earlier, true) {
                    return Err(refuse(DisjointDataSourceReason::EmptyAccountIntersection));
                }
            }
            if let (Some(source), Some(earlier)) =
                (&governance.allowed_providers, &existing.allowed_providers)
            {
                if !token_lists_intersect(source, earlier, false) {
                    return Err(refuse(DisjointDataSourceReason::EmptyProviderIntersection));
                }
            }
        }
        match self.associated_account.as_deref() {
            Some(account) => {
                if !governance.permits(Some(account), self.associated_provider.as_deref()) {
                    return Err(refuse(DisjointDataSourceReason::AccountOutsideSource {
                        account: account.to_string(),
                        provider: self.associated_provider.clone(),
                    }));
                }
            }
            None if governance.restricts() => {
                return Err(refuse(DisjointDataSourceReason::NoBoundAccount));
            }
            None => {}
        }
        if self.governing_data_sources.contains(&governance) {
            return Ok(false);
        }
        self.governing_data_sources.push(governance);
        Ok(true)
    }

    /// The names of the sources in the governing set, deduplicated, in the
    /// order they joined.
    pub fn governing_source_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = Vec::new();
        for governance in &self.governing_data_sources {
            if !names.contains(&governance.source.as_str()) {
                names.push(governance.source.as_str());
            }
        }
        names
    }

    /// Record the session's first binding (`reason` is normally
    /// [`AccountLineageReason::Initial`] or
    /// [`AccountLineageReason::ForkInherited`]). A repeated binding to the
    /// account already bound is a no-op, so re-announcing a binding (a relaunch
    /// of the same session) never grows the lineage.
    pub fn bind(
        &mut self,
        account: impl Into<String>,
        provider: Option<String>,
        reason: AccountLineageReason,
        at_ms: u64,
    ) {
        let account = account.into();
        if self.associated_account.as_deref() == Some(account.as_str()) {
            if self.associated_provider.is_none() {
                self.associated_provider = provider;
            }
            return;
        }
        self.associated_account = Some(account.clone());
        self.associated_provider = provider.clone();
        self.account_lineage.push(AccountLineageEntry {
            account,
            provider,
            reason,
            at_ms,
        });
    }

    /// Keep the exposure record `stored` already holds (the session row this
    /// affinity is about to replace): `specs/Credentials-Management.md`,
    /// "History exposure, in general", says the record grows during the
    /// session and never shrinks, and it decides which accounts may take the
    /// session over when its account pin breaks.
    ///
    /// - the exposed repositories and the governing data sources become the
    ///   union of both (this affinity's first, in order, then any of
    ///   `stored`'s it lacks);
    /// - each allow-list becomes the intersection of both, so it can only
    ///   narrow: `None` is unrestricted, so `None` ∩ X = X. An account token
    ///   is kept when the other list admits it (the same token, or the bare
    ///   label of a qualified `<agent>:<label>` token), so a bare `personal`
    ///   met with `claude:personal` keeps only `claude:personal`. Provider ids
    ///   compare case-insensitively. Disjoint lists leave an empty list, which
    ///   permits nothing (fail closed).
    ///
    /// The binding (account, provider, lineage) is not exposure and is left
    /// as this affinity has it.
    ///
    /// The workspace facts are not exposure either ("What the record holds,
    /// and how it grows"): they are the facts of a launch of the session, so
    /// facts this affinity carries (a launch's, a resume's own launch) are
    /// kept, and when it carries none (a projection, a fork's inheritance,
    /// a snapshot read before the launch recorded them) `stored`'s stay. They
    /// are never unioned: a resume in a smaller view records that view, and
    /// widening the recorded workspace from an earlier launch would describe a
    /// workspace no launch had.
    pub fn keep_exposure_of(&mut self, stored: &Self) {
        if self.workspace_facts.is_none() {
            self.workspace_facts.clone_from(&stored.workspace_facts);
        }
        for repository in &stored.history_exposed_repositories {
            if !self.history_exposed_repositories.contains(repository) {
                self.history_exposed_repositories.push(repository.clone());
            }
        }
        for governance in &stored.governing_data_sources {
            if !self.governing_data_sources.contains(governance) {
                self.governing_data_sources.push(governance.clone());
            }
        }
        self.effective_allowed_accounts = meet_allow_lists(
            self.effective_allowed_accounts.take(),
            stored.effective_allowed_accounts.as_deref(),
            account_list_admits,
        );
        self.effective_allowed_providers = meet_allow_lists(
            self.effective_allowed_providers.take(),
            stored.effective_allowed_providers.as_deref(),
            |list, provider| list.iter().any(|p| p.trim().eq_ignore_ascii_case(provider.trim())),
        );
    }

    /// Record a switch to `to` (a no-op when `to` is already bound).
    pub fn switch_to(
        &mut self,
        to: impl Into<String>,
        provider: Option<String>,
        reason: AccountLineageReason,
        at_ms: u64,
    ) {
        self.bind(to, provider, reason, at_ms);
    }

    /// The affinity a fork, `--btw` or `--seed-from` child of this session
    /// starts with when its governed repositories are its parent's (a timeline
    /// branch, an in-place reconstruction in the parent's working directory):
    /// the parent's account, provider, policy and cumulative history exposure,
    /// with a lineage that starts at the inherited binding. Not the parent's
    /// workspace facts: the child's own launch records those.
    ///
    /// When the child also adds repositories of its own, its policy must be
    /// resolved over $\text{RemainingRepos}(S_{\text{child}}) \cup
    /// \text{GovernedRepos}(S_{\text{parent}})$ instead
    /// (`ah_core::session_forker::resolve_fork_account_affinity`).
    pub fn inherited_by_fork(&self, at_ms: u64) -> Self {
        let mut child = Self {
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: self.effective_allowed_providers.clone(),
            effective_allowed_accounts: self.effective_allowed_accounts.clone(),
            history_exposed_repositories: self.history_exposed_repositories.clone(),
            governing_data_sources: self.governing_data_sources.clone(),
            // The child's own launch records its workspace facts; it inherits
            // the parent's exposure set, not the parent's facts (record 23).
            workspace_facts: None,
        };
        if let Some(account) = &self.associated_account {
            child.bind(
                account.clone(),
                self.associated_provider.clone(),
                AccountLineageReason::ForkInherited,
                at_ms,
            );
        }
        child
    }
}

/// The intersection of two allow-lists ([`SessionAccountAffinity::keep_exposure_of`]):
/// `None` is unrestricted, and otherwise a token of either list is kept when
/// the other list `admits` it, `incoming`'s tokens first, leaving out a
/// token the result already admits.
fn meet_allow_lists(
    incoming: Option<Vec<String>>,
    stored: Option<&[String]>,
    admits: impl Fn(&[String], &str) -> bool,
) -> Option<Vec<String>> {
    let Some(stored) = stored else {
        return incoming;
    };
    let Some(incoming) = incoming else {
        return Some(stored.to_vec());
    };
    let mut met: Vec<String> = Vec::new();
    let kept_incoming = incoming.iter().filter(|token| admits(stored, token));
    let kept_stored = stored.iter().filter(|token| admits(&incoming, token));
    for token in kept_incoming.chain(kept_stored) {
        // A token the result already admits adds nothing (the same token,
        // a provider in another case, a qualified token under its bare label).
        if !admits(&met, token) {
            met.push(token.clone());
        }
    }
    Some(met)
}

/// Whether an account allow-list admits `token`: it holds the token itself,
/// or the bare label of a qualified `<agent>:<label>` token (a bare label
/// names that label's account under any agent).
fn account_list_admits(list: &[String], token: &str) -> bool {
    let label = account_label(token);
    list.iter().any(|allowed| allowed == token || allowed == label)
}

/// The account part of an `<agent>:<account>` token (the whole token when it
/// is unqualified).
pub fn account_label(token: &str) -> &str {
    token.split_once(':').map_or(token, |(_, account)| account)
}

/// How a rate/usage-limit wait-out holds the session (`RAR5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitWaitMode {
    /// The proxy holds the in-flight request open until the reset.
    HoldInFlight,
    /// The session is parked `Dormant` with a scheduled resume at the reset.
    ParkDormant,
}

impl RateLimitWaitMode {
    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HoldInFlight => "hold_in_flight",
            Self::ParkDormant => "park_dormant",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "hold_in_flight" => Some(Self::HoldInFlight),
            "park_dormant" => Some(Self::ParkDormant),
            _ => None,
        }
    }
}

/// How a rate/usage-limit wait-out ended (`specs/Session-Lifecycle.md`
/// § Session Lifecycle Events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitWaitOutcome {
    /// The limit reset and the session continued on the same account.
    ResumedSameAccount,
    /// The wait was cancelled (the session was stopped while waiting).
    Cancelled,
    /// The retry after the reset failed and the switcher moved to a permitted
    /// alternate (a `SessionAccountSwitched` follows).
    SwitchedAfterRetryFailure,
}

impl RateLimitWaitOutcome {
    /// The stable wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ResumedSameAccount => "resumed_same_account",
            Self::Cancelled => "cancelled",
            Self::SwitchedAfterRetryFailure => "switched_after_retry_failure",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "resumed_same_account" => Some(Self::ResumedSameAccount),
            "cancelled" => Some(Self::Cancelled),
            "switched_after_retry_failure" => Some(Self::SwitchedAfterRetryFailure),
            _ => None,
        }
    }
}

/// The repository LLM policy a session started under, as recorded on
/// `SessionStarted` (allow-lists are `None` when unrestricted).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLlmPolicySummary {
    /// $\text{EffectiveProviders}(S)$, or `None` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// $\text{EffectiveAccounts}(S)$, or `None` when unrestricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<Vec<String>>,
    /// $\text{GovernedRepos}(S)$, the history a continuation inherits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history_exposed_repositories: Vec<String>,
}

impl SessionLlmPolicySummary {
    /// The policy part of a persisted affinity.
    pub fn of(affinity: &SessionAccountAffinity) -> Self {
        Self {
            allowed_providers: affinity.effective_allowed_providers.clone(),
            allowed_accounts: affinity.effective_allowed_accounts.clone(),
            history_exposed_repositories: affinity.history_exposed_repositories.clone(),
        }
    }
}

/// The account-bearing session lifecycle events, synchronized across the REST
/// contract (`ah_rest_api_contract::SessionEvent`), the ACP bridge, the durable
/// `session_events` log and the `.ahr` stream.
///
/// Account labels are Agent Harbor account names, never credential material,
/// so these events are safe to record and replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionAccountEvent {
    /// The session's first live process started bound to `account`.
    SessionStarted {
        /// The initially bound account (`None` for a session on ambient or
        /// custom-endpoint credentials).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// Its upstream provider.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// The repository LLM policy the session started under.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        policy: Option<SessionLlmPolicySummary>,
    },
    /// The session left `Dormant` and runs on `account` again.
    SessionResumed {
        /// The account the resumed process is bound to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// The switcher is waiting out a rate/usage limit on `account` (`RAR5`).
    SessionWaitingForRateLimitReset {
        /// The limited (and preserved) account.
        account: String,
        /// Its upstream provider, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// The exhausted window (`5h`, `7d`, ...), when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_window: Option<String>,
        /// The limit's reset time, Unix milliseconds.
        reset_at_ms: u64,
        /// The planned wait, seconds.
        wait_seconds: u64,
        /// Whether the turn is held in flight or the session is parked.
        mode: RateLimitWaitMode,
    },
    /// The wait-out finished (`RAR5`).
    SessionRateLimitWaitCompleted {
        /// The account the wait was on.
        account: String,
        /// How the wait ended.
        outcome: RateLimitWaitOutcome,
    },
    /// The session was rebound from `from_account` to `to_account`.
    SessionAccountSwitched {
        /// The previous account (`None` when the session had none recorded).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_account: Option<String>,
        /// The newly bound account.
        to_account: String,
        /// The new account's upstream provider, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// Why the switch happened.
        reason: AccountLineageReason,
    },
}

impl SessionAccountEvent {
    /// The event's type tag (`session_started`, `session_account_switched`,
    /// ...), shared by the REST contract's `type` field, the durable
    /// `session_events.kind` column and the ACP bridge's JSON `type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SessionStarted { .. } => "session_started",
            Self::SessionResumed { .. } => "session_resumed",
            Self::SessionWaitingForRateLimitReset { .. } => "session_waiting_for_rate_limit_reset",
            Self::SessionRateLimitWaitCompleted { .. } => "session_rate_limit_wait_completed",
            Self::SessionAccountSwitched { .. } => "session_account_switched",
        }
    }
}

/// The durable `session_events` form of a [`SessionAccountEvent`]: its row
/// `kind` and JSON payload.
pub type DurableAccountEvent = (String, String);

/// A decoded durable account event and its Unix-millisecond timestamp, or
/// `None` for a payload that carries no account information.
pub type DecodedAccountEvent = Option<(SessionAccountEvent, u64)>;

/// Encodes and decodes account-bearing lifecycle events in the durable
/// `session_events` form. The canonical codec is the REST contract's
/// (`ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC`): the log stores the
/// contract `SessionEvent` JSON that SSE consumers and the `.ahr` stream read.
/// Storage crates take a codec instead of depending on the contract crate.
#[derive(Debug, Clone, Copy)]
pub struct DurableAccountEventCodec {
    /// Encode an event that occurred at the given Unix-millisecond time.
    pub encode: fn(&SessionAccountEvent, u64) -> Result<DurableAccountEvent, serde_json::Error>,
    /// Decode a durable payload: `Ok(None)` for an event that carries no
    /// account information, otherwise the event and its timestamp.
    pub decode: fn(&str) -> Result<DecodedAccountEvent, serde_json::Error>,
}

/// An active wait-out, as reconstructed by [`AccountLineageReplay`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRateLimitWait {
    /// The account being waited on.
    pub account: String,
    /// The limit's reset time, Unix milliseconds.
    pub reset_at_ms: u64,
    /// Held in flight or parked.
    pub mode: RateLimitWaitMode,
}

/// The deterministic fold over [`SessionAccountEvent`]s that reconstructs a
/// session's current account, its lineage, its policy and any wait-out in
/// progress — from the durable `session_events` log or from an `.ahr`
/// recording alike.
///
/// Waiting out a limit never changes the account (that is its point, the
/// account's warm prompt cache is preserved), so only `SessionStarted`,
/// `SessionAccountSwitched` and a `SessionResumed` that names a different
/// account extend the lineage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountLineageReplay {
    affinity: SessionAccountAffinity,
    waiting: Option<ActiveRateLimitWait>,
}

impl AccountLineageReplay {
    /// An empty replay.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold `events` (each with its Unix-millisecond timestamp) in order.
    pub fn replay<'a>(events: impl IntoIterator<Item = (&'a SessionAccountEvent, u64)>) -> Self {
        let mut replay = Self::new();
        for (event, at_ms) in events {
            replay.apply(event, at_ms);
        }
        replay
    }

    /// Apply one event that occurred at `at_ms`.
    pub fn apply(&mut self, event: &SessionAccountEvent, at_ms: u64) {
        match event {
            SessionAccountEvent::SessionStarted {
                account,
                provider,
                policy,
            } => {
                if let Some(policy) = policy {
                    self.affinity.effective_allowed_providers = policy.allowed_providers.clone();
                    self.affinity.effective_allowed_accounts = policy.allowed_accounts.clone();
                    self.affinity.history_exposed_repositories =
                        policy.history_exposed_repositories.clone();
                }
                if let Some(account) = account {
                    self.affinity.bind(
                        account.clone(),
                        provider.clone(),
                        AccountLineageReason::Initial,
                        at_ms,
                    );
                }
            }
            SessionAccountEvent::SessionResumed { account } => {
                // A resume re-binds the persisted account; it is a lineage
                // change only when it is genuinely another account (which a
                // conforming producer announces with `SessionAccountSwitched`
                // first, making this a no-op).
                if let Some(account) = account {
                    self.affinity.switch_to(
                        account.clone(),
                        None,
                        AccountLineageReason::ResumeAccountUnavailable,
                        at_ms,
                    );
                }
                self.waiting = None;
            }
            SessionAccountEvent::SessionWaitingForRateLimitReset {
                account,
                reset_at_ms,
                mode,
                ..
            } => {
                self.waiting = Some(ActiveRateLimitWait {
                    account: account.clone(),
                    reset_at_ms: *reset_at_ms,
                    mode: *mode,
                });
            }
            SessionAccountEvent::SessionRateLimitWaitCompleted { .. } => {
                self.waiting = None;
            }
            SessionAccountEvent::SessionAccountSwitched {
                to_account,
                provider,
                reason,
                ..
            } => {
                self.affinity.switch_to(to_account.clone(), provider.clone(), *reason, at_ms);
                self.waiting = None;
            }
        }
    }

    /// The account the session is currently bound to.
    pub fn associated_account(&self) -> Option<&str> {
        self.affinity.associated_account.as_deref()
    }

    /// Every binding, oldest first.
    pub fn account_lineage(&self) -> &[AccountLineageEntry] {
        &self.affinity.account_lineage
    }

    /// The wait-out in progress, if any.
    pub fn active_wait(&self) -> Option<&ActiveRateLimitWait> {
        self.waiting.as_ref()
    }

    /// The reconstructed affinity.
    pub fn affinity(&self) -> &SessionAccountAffinity {
        &self.affinity
    }

    /// Consume the replay, yielding the reconstructed affinity.
    pub fn into_affinity(self) -> SessionAccountAffinity {
        self.affinity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `specs/Credentials-Management.md`, "History exposure, in general":
    /// merging a stored affinity unions the exposure, only narrows the
    /// allow-lists (`None` is unrestricted), meets a bare label with a
    /// qualified token at the qualified one, and keeps the incoming binding.
    #[test]
    fn keep_exposure_of_unions_exposure_and_only_narrows_allow_lists() {
        let strings = |values: &[&str]| values.iter().map(|v| (*v).to_string()).collect();
        let source = DataSourceGovernance::unrestricted("directory:finance");
        let mut stored = SessionAccountAffinity {
            effective_allowed_providers: Some(strings(&["Anthropic"])),
            effective_allowed_accounts: Some(strings(&["claude:personal", "corp"])),
            history_exposed_repositories: strings(&["api", "billing"]),
            governing_data_sources: vec![source.clone()],
            ..Default::default()
        };
        stored.bind("corp", None, AccountLineageReason::Initial, 1);
        let mut incoming = SessionAccountAffinity {
            effective_allowed_providers: None,
            effective_allowed_accounts: Some(strings(&["personal", "other"])),
            history_exposed_repositories: strings(&["docs", "api"]),
            ..Default::default()
        };
        incoming.bind("personal", None, AccountLineageReason::Initial, 2);
        incoming.keep_exposure_of(&stored);
        assert_eq!(
            incoming.history_exposed_repositories,
            strings(&["docs", "api", "billing"])
        );
        assert_eq!(incoming.governing_data_sources, vec![source]);
        assert_eq!(
            incoming.effective_allowed_providers,
            Some(strings(&["Anthropic"])),
            "unrestricted meets a list at the list"
        );
        assert_eq!(
            incoming.effective_allowed_accounts,
            Some(strings(&["claude:personal"])),
            "a bare label meets a qualified token at the qualified token"
        );
        assert_eq!(incoming.associated_account.as_deref(), Some("personal"));
        assert_eq!(incoming.account_lineage.len(), 1);

        // Providers compare case-insensitively; disjoint lists permit nothing.
        let mut narrower = SessionAccountAffinity {
            effective_allowed_providers: Some(strings(&["anthropic", "openai"])),
            effective_allowed_accounts: Some(strings(&["elsewhere"])),
            ..Default::default()
        };
        narrower.keep_exposure_of(&stored);
        assert_eq!(
            narrower.effective_allowed_providers,
            Some(strings(&["anthropic"]))
        );
        assert_eq!(narrower.effective_allowed_accounts, Some(Vec::new()));
    }

    /// FM2 Spec Changes record 23 (`specs/Credentials-Management.md`, "What
    /// the record holds, and how it grows"): the workspace facts are the
    /// launch's own. A write that carries facts records them (a later launch
    /// of the session, such as a resume, records its own); a write that
    /// carries none (a projection, a fork's inheritance) keeps the facts the
    /// row holds. They are not exposure: merging them never touches the
    /// exposure set or the allow-lists.
    #[test]
    fn test_workspace_facts_are_the_launchs_own_and_survive_a_write_without_them() {
        let launch = WorkspaceFacts {
            repositories: vec!["api".into(), "billing".into()],
            view_is_subset: true,
        };
        let stored = SessionAccountAffinity {
            history_exposed_repositories: vec!["api".into()],
            workspace_facts: Some(launch.clone()),
            ..Default::default()
        };
        let mut projection = SessionAccountAffinity::default();
        projection.keep_exposure_of(&stored);
        assert_eq!(
            projection.workspace_facts,
            Some(launch.clone()),
            "a write without facts keeps the row's"
        );
        assert_eq!(
            projection.history_exposed_repositories,
            vec!["api".to_string()]
        );

        let resumed = WorkspaceFacts {
            repositories: vec!["api".into(), "billing".into(), "docs".into()],
            view_is_subset: false,
        };
        let mut relaunch = SessionAccountAffinity {
            workspace_facts: Some(resumed.clone()),
            ..Default::default()
        };
        relaunch.keep_exposure_of(&stored);
        assert_eq!(
            relaunch.workspace_facts,
            Some(resumed),
            "a launch records its own facts"
        );
        assert_eq!(
            relaunch.history_exposed_repositories,
            vec!["api".to_string()],
            "the facts' repositories do not enter the exposure set"
        );
        assert_eq!(relaunch.effective_allowed_accounts, None);
    }

    /// Record 23: a fork (and a seed or a timeline branch, which inherit as
    /// a fork does) inherits its parent's exposure set but not its parent's
    /// workspace facts; its own launch records those.
    #[test]
    fn test_a_fork_inherits_the_exposure_set_but_not_the_workspace_facts() {
        let parent = SessionAccountAffinity {
            history_exposed_repositories: vec!["api".into()],
            workspace_facts: Some(WorkspaceFacts {
                repositories: vec!["api".into(), "personal".into()],
                view_is_subset: true,
            }),
            ..Default::default()
        };
        let child = parent.inherited_by_fork(3);
        assert_eq!(child.history_exposed_repositories, vec!["api".to_string()]);
        assert_eq!(child.workspace_facts, None);
    }

    /// An affinity (or handoff) written before the facts existed parses, with
    /// none; recorded facts round-trip, and empty facts (a workspace of no
    /// repository whose view is whole) are kept apart from none.
    #[test]
    fn test_workspace_facts_are_serde_compatible_with_older_records() {
        let old: SessionAccountAffinity = serde_json::from_str(
            r#"{"associated_account":"corp","history_exposed_repositories":["api"]}"#,
        )
        .expect("an older affinity parses");
        assert_eq!(old.workspace_facts, None);
        let recorded = SessionAccountAffinity {
            workspace_facts: Some(WorkspaceFacts {
                repositories: vec!["api".into()],
                view_is_subset: true,
            }),
            ..old.clone()
        };
        let text = serde_json::to_string(&recorded).expect("JSON");
        assert!(
            text.contains(r#""workspace_facts":{"repositories":["api"],"view_is_subset":true}"#),
            "{text}"
        );
        assert_eq!(
            serde_json::from_str::<SessionAccountAffinity>(&text).expect("parse"),
            recorded
        );
        let empty = SessionAccountAffinity {
            workspace_facts: Some(WorkspaceFacts::default()),
            ..Default::default()
        };
        let text = serde_json::to_string(&empty).expect("JSON");
        assert_eq!(text, r#"{"workspace_facts":{}}"#);
        assert_eq!(
            serde_json::from_str::<SessionAccountAffinity>(&text).expect("parse"),
            empty
        );
        assert!(!serde_json::to_string(&old).expect("JSON").contains("workspace_facts"));
    }

    #[test]
    fn bind_is_idempotent_and_switch_extends_lineage() {
        let mut affinity = SessionAccountAffinity::default();
        affinity.bind(
            "a",
            Some("anthropic".into()),
            AccountLineageReason::Initial,
            1,
        );
        affinity.bind("a", None, AccountLineageReason::Initial, 2);
        assert_eq!(affinity.account_lineage.len(), 1);
        affinity.switch_to("b", None, AccountLineageReason::RateLimit, 3);
        assert_eq!(affinity.associated_account.as_deref(), Some("b"));
        assert_eq!(affinity.account_lineage.len(), 2);
        assert_eq!(
            affinity.account_lineage[1].reason,
            AccountLineageReason::RateLimit
        );
    }

    #[test]
    fn permits_honours_qualified_tokens_and_providers() {
        let affinity = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["claude:corp".into()]),
            effective_allowed_providers: Some(vec!["anthropic".into()]),
            ..Default::default()
        };
        assert!(affinity.permits("corp", Some("anthropic")));
        assert!(affinity.permits("claude:corp", None));
        assert!(!affinity.permits("personal", None));
        assert!(!affinity.permits("corp", Some("openai")));
        assert!(SessionAccountAffinity::default().permits("anything", Some("xai")));
    }

    #[test]
    fn fork_inherits_account_policy_and_history() {
        let mut parent = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["corp".into()]),
            history_exposed_repositories: vec!["repo".into()],
            ..Default::default()
        };
        parent.bind("corp", None, AccountLineageReason::Initial, 1);
        parent.switch_to("corp-2", None, AccountLineageReason::RateLimit, 2);
        let child = parent.inherited_by_fork(5);
        assert_eq!(child.associated_account.as_deref(), Some("corp-2"));
        assert_eq!(child.history_exposed_repositories, vec!["repo".to_string()]);
        assert_eq!(child.account_lineage.len(), 1);
        assert_eq!(
            child.account_lineage[0].reason,
            AccountLineageReason::ForkInherited
        );
    }

    #[test]
    fn wire_spellings_round_trip() {
        for reason in [
            AccountLineageReason::Initial,
            AccountLineageReason::ForkInherited,
            AccountLineageReason::RateLimit,
            AccountLineageReason::AuthFailure,
            AccountLineageReason::ResumeAccountUnavailable,
            AccountLineageReason::ExecutorMigration,
            AccountLineageReason::Operator,
        ] {
            assert_eq!(AccountLineageReason::parse(reason.as_str()), Some(reason));
            assert_eq!(
                serde_json::to_value(reason).unwrap(),
                serde_json::json!(reason.as_str())
            );
        }
    }

    fn governance(
        source: &str,
        accounts: Option<&[&str]>,
        providers: Option<&[&str]>,
    ) -> DataSourceGovernance {
        let list = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
        DataSourceGovernance {
            source: source.to_string(),
            allowed_providers: providers.map(list),
            allowed_accounts: accounts.map(list),
        }
    }

    fn bound(account: &str, allowed: &[&str]) -> SessionAccountAffinity {
        let mut affinity = SessionAccountAffinity {
            effective_allowed_accounts: Some(allowed.iter().map(|a| a.to_string()).collect()),
            ..Default::default()
        };
        affinity.bind(
            account,
            Some("anthropic".into()),
            AccountLineageReason::Initial,
            1,
        );
        affinity
    }

    /// SDS7: a data source joins the governing set only when the bound account
    /// satisfies it and its sets meet what the session already holds; from
    /// then on every account the session may use satisfies it, and a fork
    /// carries it.
    #[test]
    fn test_a_data_source_joins_the_governing_set_and_pins_accounts() {
        let mut session = bound("acct-a", &["acct-a", "acct-b"]);
        assert!(
            session.permits("acct-b", Some("anthropic")),
            "before the read"
        );
        let source = governance("llm-chat-history", Some(&["claude:acct-a"]), None);
        assert_eq!(session.govern_data_source(source.clone()), Ok(true));
        assert_eq!(
            session.govern_data_source(source.clone()),
            Ok(false),
            "idempotent"
        );
        assert!(session.permits("acct-a", Some("anthropic")));
        assert!(!session.permits("acct-b", Some("anthropic")), "pinned to A");
        let fork = session.inherited_by_fork(2);
        assert_eq!(fork.governing_data_sources, vec![source]);
        assert!(!fork.permits("acct-b", Some("anthropic")));
        assert_eq!(session.governing_source_names(), vec!["llm-chat-history"]);

        // Refusals leave the affinity unchanged.
        let before = session.clone();
        for (candidate, reason) in [
            (
                governance("email", Some(&["acct-b"]), None),
                "EmptyAccountIntersection",
            ),
            (
                governance("email", None, Some(&["openai"])),
                "AccountOutsideSource",
            ),
        ] {
            let refused = session.govern_data_source(candidate).expect_err("refused");
            assert!(
                format!("{:?}", refused.reason).starts_with(reason),
                "{refused:?}"
            );
            assert!(refused.to_string().starts_with(DISJOINT_DATA_SOURCE_POLICY_CODE));
            assert_eq!(session, before);
        }
        let mut unbound = SessionAccountAffinity::default();
        assert_eq!(
            unbound
                .govern_data_source(governance("email", Some(&["acct-a"]), None))
                .map_err(|e| e.reason),
            Err(DisjointDataSourceReason::NoBoundAccount)
        );
        assert_eq!(
            unbound.govern_data_source(DataSourceGovernance::unrestricted("email")),
            Ok(true),
            "an unrestricted source needs no account"
        );
    }

    /// SDS7: a qualified token (`claude:fixture-label`) names only that agent's
    /// account, as the launch resolver reads it. An account of another agent
    /// that happens to share the label is refused, both at the source's
    /// `permits` and once the source is in a session's governing set; a bare
    /// token still admits the label under any agent.
    #[test]
    fn test_a_qualified_account_token_admits_only_that_agents_account() {
        let claude_only = governance("email", Some(&["claude:fixture-label"]), None);
        assert!(claude_only.permits(Some("fixture-label"), Some("anthropic")));
        assert!(claude_only.permits(Some("claude:fixture-label"), None));
        assert!(
            !claude_only.permits(Some("fixture-label"), Some("openai")),
            "a Codex account with the same label is another account"
        );
        assert!(!claude_only.permits(Some("codex:fixture-label"), Some("anthropic")));
        assert!(
            !claude_only.permits(Some("fixture-label"), None),
            "an unknown provider cannot be shown to be Claude's"
        );
        assert!(
            !governance("email", Some(&["no-such-agent:fixture-label"]), None)
                .permits(Some("fixture-label"), Some("anthropic")),
            "an unknown agent names no account"
        );
        // An agent without a fixed provider is identified only by an unknown one.
        let goose_only = governance("email", Some(&["goose:fixture-label"]), None);
        assert!(goose_only.permits(Some("fixture-label"), None));
        assert!(!goose_only.permits(Some("fixture-label"), Some("anthropic")));
        // A bare label names that label under every agent.
        let bare = governance("email", Some(&["fixture-label"]), None);
        assert!(bare.permits(Some("fixture-label"), Some("openai")));
        assert!(bare.permits(Some("codex:fixture-label"), Some("openai")));

        // In a governing set: a session on the OpenAI account cannot join the
        // source, and one on the Claude account that read it cannot switch to
        // the OpenAI account with the same label.
        let mut on_openai = SessionAccountAffinity::default();
        on_openai.bind(
            "fixture-label",
            Some("openai".into()),
            AccountLineageReason::Initial,
            1,
        );
        assert!(matches!(
            on_openai.govern_data_source(claude_only.clone()).map_err(|e| e.reason),
            Err(DisjointDataSourceReason::AccountOutsideSource { .. })
        ));
        let mut on_claude = SessionAccountAffinity::default();
        on_claude.bind(
            "fixture-label",
            Some("anthropic".into()),
            AccountLineageReason::Initial,
            1,
        );
        assert_eq!(on_claude.govern_data_source(claude_only), Ok(true));
        assert!(on_claude.permits("fixture-label", Some("anthropic")));
        assert!(!on_claude.permits("fixture-label", Some("openai")));
    }

    /// SDS7: `custom:<id>` names the custom provider's own account only; a
    /// hosted account with the same label does not satisfy it, and an unknown
    /// provider never satisfies a provider restriction.
    #[test]
    fn test_custom_provider_tokens_admit_only_that_provider() {
        let source = governance("directory:finance", Some(&["custom:home-llm"]), None);
        assert!(source.permits(Some("home-llm"), Some("custom:home-llm")));
        assert!(!source.permits(Some("home-llm"), Some("anthropic")));
        assert!(!source.permits(Some("home-llm"), None));
        assert!(!source.permits(None, Some("custom:home-llm")));
        let providers = governance("email", None, Some(&["anthropic"]));
        assert!(providers.permits(Some("any"), Some("Anthropic")));
        assert!(!providers.permits(Some("any"), None));
        assert!(DataSourceGovernance::unrestricted("email").permits(None, None));
    }
}

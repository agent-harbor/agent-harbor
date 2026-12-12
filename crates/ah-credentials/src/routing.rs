// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inputs of the repository LLM-policy resolver and the routing-rule
//! predicate (RAR2).
//!
//! `specs/Credentials-Management.md` §"Per-Repository Governance Metadata and
//! Declarative Routing Rules" is the normative text. This module owns three
//! things the resolver in [`crate::config::resolve_effective_repo_llm_policy`]
//! composes:
//!
//! 1. **What a repository is, for policy purposes** — [`GovernedRepo`]: its id,
//!    remote, path, and the ordered `[repo.llm-policy]` layers that mention it,
//!    each tagged with the scope (and trust tier) it came from.
//! 2. **What an account is, for policy purposes** — [`ConfiguredAccount`]: agent,
//!    label and the canonical upstream provider ([`provider_for_agent`]).
//! 3. **Whether a rule matches** — [`rule_matches`], over the repository's
//!    *trusted* attributes only ([`RepoMatchSubject`]).
//!
//! Layer extraction from a real `config-core` resolution is here too
//! ([`repo_policy_layers_from_resolved`], [`routing_layers_from_resolved`]) so the
//! session-admission wiring (RAR3) reads the same layers a test does.

use ah_config_types::custom_llm_providers::CUSTOM_PROVIDER_PREFIX;
use ah_config_types::llm_policy::{
    CredentialRoutingConfig, ManagerLlmPolicyConfig, RoutingMatchValue, RoutingRuleMatch,
    UpstreamLlmProvider, workspace_repository_llm_policy,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, intersect_policy_token_lists};
use ah_config_types::repo::RepoLlmPolicyConfig;
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use serde::Serialize;

/// The canonical upstream provider an agent's account talks to, when the agent
/// fixes one.
///
/// `None` for the bring-your-own-endpoint and bridge agents (`opencode`, `goose`,
/// `acp`, `qwen`, `amp`): their provider is a per-request fact the proxy enforces
/// on the actual target (`Credentials-Management.md` §"Account-to-provider
/// mapping"), so an account of theirs is never assumed to satisfy a provider
/// restriction — it is permitted only where providers are unrestricted.
pub fn provider_for_agent(agent: AgentSoftware) -> Option<UpstreamLlmProvider> {
    // The table lives with `AgentSoftware` so the session's data-source
    // governance (`ah_domain_types::DataSourceGovernance::permits`), which
    // cannot depend on this crate, reads the same mapping (SDS7).
    agent.upstream_provider_id().and_then(UpstreamLlmProvider::from_id)
}

/// The agent spelling of a custom provider's account (`custom:<id>`, SDS7).
pub const CUSTOM_PROVIDER_AGENT: &str = "custom";

/// The configured accounts a launch chooses from: the credential accounts plus
/// one account per custom provider the configuration defines (SDS7), so a
/// policy naming `custom:<id>` can be satisfied by the self-hosted model.
pub fn with_custom_provider_accounts<'a>(
    mut accounts: Vec<ConfiguredAccount>,
    custom_ids: impl IntoIterator<Item = &'a str>,
) -> Vec<ConfiguredAccount> {
    for id in custom_ids {
        let account = ConfiguredAccount::custom(id);
        if !accounts.contains(&account) {
            accounts.push(account);
        }
    }
    accounts
}

/// A configured credential account, reduced to what repository policy decides
/// on.
///
/// # Merged accounts
///
/// `ah credentials merge OLD --into TARGET` (`specs/Vault-Account-Credentials.md`
/// § Account identity, Q82 rule 5) **aliases** the old name; it rewrites no
/// policy, `default-accounts` entry or affinity record. "Policies,
/// `default-accounts` and affinity records naming the old name resolve through
/// the alias", so every token is matched against every name the account
/// answers to ([`Self::names`]), not its label alone:
///
/// * [`Self::aliases`]: the names merged into it (`TARGET` answers to `OLD`);
/// * [`Self::merged_into`]: on a device that holds a credential of `OLD`,
///   `OLD`'s registry entry stays and keeps launching under the old name
///   (phase 2 note 5); it is part of `TARGET`, so it answers to `TARGET` too.
///
/// One account's own record does not say everything: on that holder device
/// `TARGET` carries no alias (`OLD`'s entry keeps the name), and after a chain
/// `A → B → C` an entry kept as `A` names only `B`. [`resolve_merged_accounts`]
/// completes the names over a whole account list (chains and cycles
/// included); every resolver of this crate that is handed a list applies it
/// before matching.
///
/// # Identity
///
/// Equality and hashing compare the **account id**, never the derived
/// names: the agent and the label, which are together the key of the
/// account in the registry and in the vault (`acct/<label>/<agent>`), plus
/// the provider fields, which every view of one registry entry shares (a
/// custom provider's id stands in for the account it names, [`Self::custom`]).
/// So a view built with [`Self::new`] still equals the
/// [`Self::from_account`] view of the same registry entry, and two entries of
/// one merged account stay two accounts (`dedup`, `permits` and `rank` look
/// an entry up by that id, after matching by name).
#[derive(Clone, Debug, Serialize)]
pub struct ConfiguredAccount {
    /// The agent software spelling (`claude`, `codex`, …) used by
    /// agent-qualified tokens (`claude:company-a`).
    pub agent: String,
    /// The account label.
    pub name: String,
    /// The upstream provider the account sends requests to, when known.
    pub provider: Option<UpstreamLlmProvider>,
    /// SDS7: the custom (self-hosted) provider the account sends requests to
    /// (`[llm-providers.<id>]`, named `custom:<id>` in the routing
    /// vocabulary). Set only for the account a custom provider stands for
    /// ([`Self::custom`]); `provider` is `None` then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_provider: Option<String>,
    /// The other names this account answers to: the names of the accounts
    /// merged into it and any an operator added (`Account::aliases`), and,
    /// once [`resolve_merged_accounts`] has run over the account list, every
    /// name of the merged account this entry is part of. An alias counts
    /// whatever added it, so an operator's alias joins as a merge's does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// The account this registry entry was merged into (the vault's
    /// `merged_into`), for an entry kept on a device that holds one of its
    /// credentials. Agent-local: a merge joins accounts of one agent only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
}

/// The account id of the entry (see "Identity" on the type): agent, label
/// and provider. The derived names
/// ([`ConfiguredAccount::aliases`], [`ConfiguredAccount::merged_into`]) are
/// left out, so the same registry entry compares equal however its view was
/// built (`permits`, `rank` and `dedup` look accounts up by equality).
impl PartialEq for ConfiguredAccount {
    fn eq(&self, other: &Self) -> bool {
        self.agent == other.agent
            && self.name == other.name
            && self.provider == other.provider
            && self.custom_provider == other.custom_provider
    }
}

impl Eq for ConfiguredAccount {}

/// Consistent with the [`PartialEq`] above: the identity fields only.
impl std::hash::Hash for ConfiguredAccount {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.agent.hash(state);
        self.name.hash(state);
        self.provider.hash(state);
        self.custom_provider.hash(state);
    }
}

impl ConfiguredAccount {
    /// An account with an explicit provider.
    pub fn new(
        agent: impl Into<String>,
        name: impl Into<String>,
        provider: Option<UpstreamLlmProvider>,
    ) -> Self {
        Self {
            agent: agent.into(),
            name: name.into(),
            provider,
            custom_provider: None,
            aliases: Vec::new(),
            merged_into: None,
        }
    }

    /// SDS7: the account a custom provider `id` stands for. A self-hosted
    /// model is an LLM API URL without accounts of its own, so it is its own
    /// single account, `custom:<id>`: `allowed-accounts = ["custom:home-llm"]`
    /// names it, and so does `allowed-providers = ["custom:home-llm"]`.
    pub fn custom(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            agent: CUSTOM_PROVIDER_AGENT.to_string(),
            name: id.clone(),
            provider: None,
            custom_provider: Some(id),
            aliases: Vec::new(),
            merged_into: None,
        }
    }

    /// The provider token this account's requests go to (`anthropic`,
    /// `custom:home-llm`), when known.
    pub fn provider_token(&self) -> Option<String> {
        match (&self.custom_provider, self.provider) {
            (Some(id), _) => Some(format!("{CUSTOM_PROVIDER_PREFIX}{id}")),
            (None, Some(provider)) => Some(provider.id().to_string()),
            (None, None) => None,
        }
    }

    /// The policy view of a stored [`crate::types::Account`], with the names
    /// its merges gave it: its aliases and, for an entry kept after its
    /// account was merged away, the account it was merged into (Q82 rule 5).
    pub fn from_account(account: &crate::types::Account) -> Self {
        let mut view = Self::new(
            account.agent.cli_arg(),
            account.name.clone(),
            provider_for_agent(account.agent),
        );
        view.aliases = account
            .aliases
            .iter()
            .map(|alias| alias.trim())
            .filter(|alias| !alias.is_empty() && *alias != account.name)
            .map(str::to_string)
            .collect();
        view.merged_into = account
            .vault
            .as_ref()
            .and_then(|vault| vault.merged_into.as_deref())
            .map(str::trim)
            .filter(|target| !target.is_empty() && *target != account.name)
            .map(str::to_string);
        view
    }

    /// `<agent>:<name>`.
    pub fn qualified(&self) -> String {
        format!("{}:{}", self.agent, self.name)
    }

    /// Every name this account answers to: its label first, then the names
    /// merged into it, then the account it was merged into (see the type's
    /// "Merged accounts").
    pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
        std::iter::once(self.name.as_str())
            .chain(self.aliases.iter().map(String::as_str))
            .chain(self.merged_into.as_deref())
    }

    /// Whether `label` is one of [`Self::names`].
    pub fn answers_to(&self, label: &str) -> bool {
        self.names().any(|name| name == label)
    }

    /// Whether an account token (`allowed-accounts`, `preferred-accounts`, an
    /// account policy's key, `--account`, an affinity record) names this
    /// account: a bare label under any agent, or `<agent>:<label>` of this
    /// agent only, where the label is any of [`Self::names`]. A token naming
    /// a merged account's old name therefore still names it (Q82 rule 5): a
    /// denial keeps denying, and an allowance keeps allowing, the account the
    /// old one became.
    pub fn matches_token(&self, token: &str) -> bool {
        let token = token.trim();
        self.answers_to(token)
            || token
                .split_once(':')
                .is_some_and(|(agent, label)| agent == self.agent && self.answers_to(label))
    }

    /// Whether the account's provider is in `providers` (`None` = unrestricted).
    /// An account whose provider is unknown satisfies only an unrestricted set.
    pub fn provider_allowed(&self, providers: Option<&[String]>) -> bool {
        match providers {
            None => true,
            // SDS7: a custom provider is allowed by its own `custom:<id>` token.
            Some(allowed) => self.provider_token().is_some_and(|token| allowed.contains(&token)),
        }
    }
}

/// Complete the names of every account in `accounts` across its merges
/// (`specs/Vault-Account-Credentials.md` Q82 rule 5: "Policies,
/// `default-accounts` and affinity records naming the old name resolve
/// through the alias"), so that matching one account against a token sees
/// every name of the merged account it is part of.
///
/// The alias table is the list itself. An entry kept on a device after its
/// account was merged away ([`ConfiguredAccount::merged_into`]) is joined to
/// the entry its `merged_into` names, of the same agent: the entry with that
/// label, else the one carrying it as an alias (its account was merged on, a
/// chain). Joined entries form one merged account, whose names (labels,
/// aliases and `merged_into` targets of all of them) every member answers
/// to. So:
///
/// * on a device that holds `OLD`'s credential, `OLD` (kept, `merged_into =
///   TARGET`) and `TARGET` (no alias here) answer to both names, and a denial
///   of either covers both entries;
/// * a chain `A → B → C` with entries kept for `A` and `B` is one account
///   answering to `A`, `B` and `C`, also when `B`'s entry is gone and only
///   `C`'s alias `B` remains;
/// * a cycle (`A` merged into `B` on one device and `B` into `A` on another,
///   which the vault can hold) ends: the join is a union-find, so each entry
///   is visited once and the cycle is one account.
///
/// Only a recorded merge joins entries. A live account that merely shares a
/// name with another account's alias (a name re-created after its merge) is
/// not joined, so an allowance of one never extends to the other; a token
/// naming that shared name names both, as before. `merged_into` is a bare
/// label, so the join trusts its source to report a merge only into the
/// account that holds the name now: the vault view reports none into an
/// earlier account of the name, removed and created again since
/// ([`crate::vault_account::VaultSnapshot::merge_is_current`]), so a
/// re-created account is never joined to an old merge.
///
/// Idempotent, and it never changes what an entry is (equality is by agent,
/// label and provider), only the names it answers to.
pub fn resolve_merged_accounts(accounts: &[ConfiguredAccount]) -> Vec<ConfiguredAccount> {
    // Union-find over entry indices. `find` halves paths, so a long chain is
    // cheap and a cycle among `merged_into` records cannot loop: every union
    // links two roots, and roots only ever point at smaller roots.
    fn find(parent: &mut [usize], mut index: usize) -> usize {
        while parent[index] != index {
            parent[index] = parent[parent[index]];
            index = parent[index];
        }
        index
    }
    let mut parent: Vec<usize> = (0..accounts.len()).collect();
    for (index, account) in accounts.iter().enumerate() {
        let Some(target) = account.merged_into.as_deref() else {
            continue;
        };
        // A merge joins accounts of one agent only (`merge_requirements`
        // refuses two agents), so only this agent's entries are candidates:
        // the entry named `target` first, else the one `target` was merged
        // into in turn (it carries `target` as an alias).
        let same_agent = |other: &ConfiguredAccount| other.agent == account.agent;
        let joined = accounts
            .iter()
            .position(|other| same_agent(other) && other.name == target)
            .or_else(|| {
                accounts.iter().position(|other| {
                    same_agent(other) && other.aliases.iter().any(|alias| alias == target)
                })
            });
        if let Some(joined) = joined {
            let (a, b) = (find(&mut parent, index), find(&mut parent, joined));
            if a != b {
                // Link the larger root under the smaller one.
                parent[a.max(b)] = a.min(b);
            }
        }
    }

    let mut names: Vec<std::collections::BTreeSet<String>> =
        vec![std::collections::BTreeSet::new(); accounts.len()];
    for (index, account) in accounts.iter().enumerate() {
        let root = find(&mut parent, index);
        names[root].extend(account.names().map(str::to_string));
    }
    accounts
        .iter()
        .enumerate()
        .map(|(index, account)| {
            let root = find(&mut parent, index);
            let mut resolved = account.clone();
            resolved.aliases =
                names[root].iter().filter(|name| **name != account.name).cloned().collect();
            resolved
        })
        .collect()
}

/// One `[repo.llm-policy]` contribution for a repository, with the scope it came
/// from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RepoPolicyLayer {
    /// The contributing scope and its trust tier.
    pub scope: ScopeRef,
    /// The table as that scope wrote it.
    pub policy: RepoLlmPolicyConfig,
}

impl RepoPolicyLayer {
    /// Construct a layer.
    pub fn new(scope: ScopeRef, policy: RepoLlmPolicyConfig) -> Self {
        Self { scope, policy }
    }
}

/// One repository of a session's governed set
/// ($\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GovernedRepo {
    /// Workspace repository id; the name diagnostics report.
    pub id: String,
    /// The `origin` remote URL, when known. Routing rules match `remote-glob` /
    /// `remote-regex` on it, and a missing trusted `organization` is derived
    /// from it.
    pub remote_url: Option<String>,
    /// The repository's local path, for `path-glob`.
    pub path: Option<String>,
    /// The `[repo.llm-policy]` layers that mention this repository, **lowest
    /// precedence first**: trusted user/system/DB/workspace-manifest layers and
    /// the untrusted in-tree `.agents/config.toml` / `config.user.toml`.
    pub policy_layers: Vec<RepoPolicyLayer>,
}

impl GovernedRepo {
    /// A repository with no remote, path or policy layers.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            remote_url: None,
            path: None,
            policy_layers: Vec::new(),
        }
    }

    /// Builder: set the remote URL.
    pub fn with_remote(mut self, remote: impl Into<String>) -> Self {
        self.remote_url = Some(remote.into());
        self
    }

    /// Builder: set the local path.
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Builder: append a policy layer (call lowest precedence first).
    pub fn with_layer(mut self, scope: ScopeRef, policy: RepoLlmPolicyConfig) -> Self {
        self.policy_layers.push(RepoPolicyLayer::new(scope, policy));
        self
    }
}

/// One scope's `[credentials.routing]` table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoutingLayer {
    /// The scope (and tier) it came from. Rules from an untrusted scope are
    /// ignored by the resolver.
    pub scope: ScopeRef,
    /// The table.
    pub routing: CredentialRoutingConfig,
}

impl RoutingLayer {
    /// Construct a layer.
    pub fn new(scope: ScopeRef, routing: CredentialRoutingConfig) -> Self {
        Self { scope, routing }
    }
}

/// The repository attributes a routing rule may match on — the **trusted**
/// ones only. The resolver builds this from the policy floor's effective values,
/// so an attribute an untrusted scope wrote is not here at all.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct RepoMatchSubject {
    /// Repository id.
    pub repo_id: String,
    /// Remote URL.
    pub remote_url: Option<String>,
    /// Local path.
    pub path: Option<String>,
    /// Trusted classification.
    pub classification: Option<String>,
    /// Trusted organization, or the owner of the normalized remote.
    pub organization: Option<String>,
    /// Trusted tags.
    pub tags: Vec<String>,
}

/// A routing rule that could not be evaluated. Fails admission closed: treating
/// it as "no match" could let a later, more permissive rule in the same layer
/// apply instead.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuleEvaluationError {
    /// The field that failed (`remote-regex`, `remote-glob`, `path-glob`).
    pub field: &'static str,
    /// The pattern.
    pub pattern: String,
    /// Why.
    pub problem: String,
}

/// Whether a rule's `match` table matches `subject`: every present field must
/// match (AND), and a field matches when any of its values does.
pub fn rule_matches(
    matcher: &RoutingRuleMatch,
    subject: &RepoMatchSubject,
) -> Result<bool, RuleEvaluationError> {
    let RoutingRuleMatch {
        repo_id,
        remote_glob,
        remote_regex,
        organization,
        path_glob,
        classification,
        tags,
    } = matcher;
    let any = |field: &Option<RoutingMatchValue>, test: &dyn Fn(&str) -> bool| -> bool {
        field.as_ref().is_none_or(|value| value.values().into_iter().any(test))
    };

    if !any(repo_id, &|v| v == subject.repo_id) {
        return Ok(false);
    }
    if !any(organization, &|v| {
        subject.organization.as_deref().is_some_and(|org| org.eq_ignore_ascii_case(v))
    }) {
        return Ok(false);
    }
    if !any(classification, &|v| {
        subject.classification.as_deref() == Some(v)
    }) {
        return Ok(false);
    }
    if !any(tags, &|v| subject.tags.iter().any(|tag| tag == v)) {
        return Ok(false);
    }
    for (field, value, target) in [
        ("remote-glob", remote_glob, subject.remote_url.as_deref()),
        ("path-glob", path_glob, subject.path.as_deref()),
    ] {
        let Some(value) = value else { continue };
        let mut matched = false;
        for pattern in value.values() {
            let regex = glob_to_regex(pattern).map_err(|problem| RuleEvaluationError {
                field,
                pattern: pattern.to_string(),
                problem,
            })?;
            if target.is_some_and(|text| regex.is_match(text)) {
                matched = true;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    if let Some(value) = remote_regex {
        let mut matched = false;
        for pattern in value.values() {
            let regex = regex::Regex::new(pattern).map_err(|e| RuleEvaluationError {
                field: "remote-regex",
                pattern: pattern.to_string(),
                problem: e.to_string(),
            })?;
            if subject.remote_url.as_deref().is_some_and(|text| regex.is_match(text)) {
                matched = true;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Translate a routing glob into an anchored regular expression.
///
/// `*` (and `**`) match any run of characters **including `/`**, because the
/// spec's own example `*github.com[:/]company-a/*` must match the scheme and host
/// of `https://github.com/company-a/api`; `?` matches one character; `[...]` is
/// a character class (`[!...]` negated). Everything else is literal.
fn glob_to_regex(glob: &str) -> Result<regex::Regex, String> {
    let mut out = String::from("^");
    let mut chars = glob.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => {
                while chars.peek() == Some(&'*') {
                    chars.next();
                }
                out.push_str(".*");
            }
            '?' => out.push('.'),
            '[' => {
                let mut class = String::from("[");
                if chars.peek() == Some(&'!') {
                    chars.next();
                    class.push('^');
                }
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == ']' {
                        closed = true;
                        break;
                    }
                    if inner == '\\' || inner == '[' {
                        class.push('\\');
                    }
                    class.push(inner);
                }
                if !closed {
                    return Err(format!("unclosed character class in glob {glob:?}"));
                }
                class.push(']');
                out.push_str(&class);
            }
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    regex::Regex::new(&out).map_err(|e| e.to_string())
}

/// The owner segment of a Git remote URL (`company-a` for
/// `git@github.com:company-a/api.git`, `https://github.com/company-a/api`,
/// `ssh://git@host:22/company-a/api.git`).
///
/// This is the "normalized Git remote URL" source of `organization` the spec
/// lists among the trusted ones: the remote is what the repository was cloned
/// from, not something its committed files can claim.
pub fn remote_owner(remote: &str) -> Option<String> {
    let remote = remote.trim();
    let after_scheme = remote.split_once("://").map_or(remote, |(_, rest)| rest);
    // Drop credentials (`user@`), then split host from path at the first `/`, or
    // at the scp-style `:` when there is no scheme.
    let without_user = after_scheme.rsplit_once('@').map_or(after_scheme, |(_, r)| r);
    let path = if remote.contains("://") {
        without_user.split_once('/').map(|(_, path)| path)?
    } else if let Some((_, path)) = without_user.split_once(':') {
        path
    } else if without_user.starts_with(['/', '.', '~']) {
        // A local filesystem remote names no owner.
        return None;
    } else {
        without_user.split_once('/').map(|(_, path)| path)?
    };
    let owner = path.trim_start_matches('/').split('/').next()?;
    (!owner.is_empty()).then(|| owner.to_string())
}

/// The `[repo.llm-policy]` layers of one repository from a resolved
/// configuration's per-layer documents (`config_core::Resolved::layers`, already
/// pin-masked), lowest precedence first.
///
/// Each layer contributes its `repo.llm-policy` table and, when `repo_id` is
/// given, its `repositories.<repo_id>.llm-policy` workspace-membership entry.
/// The tier is the one the loader recorded for that layer, so a workspace file is
/// trusted only at its enrolled revision.
pub fn repo_policy_layers_from_resolved(
    layers: &[config_core::ResolvedLayer],
    repo_id: Option<&str>,
) -> Result<Vec<RepoPolicyLayer>, String> {
    repo_policy_layers(
        layers.iter().map(|layer| {
            (
                ScopeRef::new(layer.scope.policy_tag(), layer.tier),
                &layer.json,
            )
        }),
        repo_id,
    )
}

/// [`repo_policy_layers_from_resolved`] over the layer views a resolution hands
/// its catalogs (`ah_config_types::sandbox_profiles::EffectiveConfig`), which
/// carry the same scope, tier and pin-masked document.
pub fn repo_policy_layers_from_views(
    layers: &[ConfigLayerView],
    repo_id: Option<&str>,
) -> Result<Vec<RepoPolicyLayer>, String> {
    repo_policy_layers(
        layers.iter().map(|layer| (layer.scope.clone(), &layer.document)),
        repo_id,
    )
}

fn repo_policy_layers<'a>(
    layers: impl Iterator<Item = (ScopeRef, &'a serde_json::Value)>,
    repo_id: Option<&str>,
) -> Result<Vec<RepoPolicyLayer>, String> {
    let mut out = Vec::new();
    for (scope, json) in layers {
        if let Some(policy) = json.get("repo").and_then(|repo| repo.get("llm-policy")) {
            let policy: RepoLlmPolicyConfig = serde_json::from_value(policy.clone())
                .map_err(|e| format!("{}: repo.llm-policy: {e}", scope.tag))?;
            out.push(RepoPolicyLayer::new(scope.clone(), policy));
        }
        if let Some(repo_id) = repo_id {
            if let Some(policy) = workspace_repository_llm_policy(json, repo_id)
                .map_err(|e| format!("{}: {e}", scope.tag))?
            {
                out.push(RepoPolicyLayer::new(scope, policy));
            }
        }
    }
    Ok(out)
}

/// The `[credentials.routing]` table of every resolved layer that has one,
/// lowest precedence first.
pub fn routing_layers_from_resolved(
    layers: &[config_core::ResolvedLayer],
) -> Result<Vec<RoutingLayer>, String> {
    routing_layers(layers.iter().map(|layer| {
        (
            ScopeRef::new(layer.scope.policy_tag(), layer.tier),
            &layer.json,
        )
    }))
}

/// [`routing_layers_from_resolved`] over layer views.
pub fn routing_layers_from_views(layers: &[ConfigLayerView]) -> Result<Vec<RoutingLayer>, String> {
    routing_layers(layers.iter().map(|layer| (layer.scope.clone(), &layer.document)))
}

fn routing_layers<'a>(
    layers: impl Iterator<Item = (ScopeRef, &'a serde_json::Value)>,
) -> Result<Vec<RoutingLayer>, String> {
    let mut out = Vec::new();
    for (scope, json) in layers {
        if let Some(routing) =
            json.get("credentials").and_then(|credentials| credentials.get("routing"))
        {
            let routing: CredentialRoutingConfig = serde_json::from_value(routing.clone())
                .map_err(|e| format!("{}: credentials.routing: {e}", scope.tag))?;
            out.push(RoutingLayer::new(scope, routing));
        }
    }
    Ok(out)
}

/// The effective `[manager_agent.llm-policy]` over layer views
/// (`RAR-AREQ5`).
///
/// Only **trusted** layers count: the Manager's own credential policy decides
/// which account may read a multi-tenant workspace's manifest, so an in-tree
/// `.agents/config.toml` (untrusted) can neither switch the Manager into
/// manifest-only triage nor name the account it triages with. Across trusted
/// layers `triage-mode` takes the highest-precedence value and the
/// `allowed-providers` / `allowed-accounts` lists **intersect** (a more specific
/// trusted layer narrows, never widens, the same lattice as `[repo.llm-policy]`).
pub fn manager_llm_policy_from_views(
    layers: &[ConfigLayerView],
) -> Result<ManagerLlmPolicyConfig, String> {
    let mut effective = ManagerLlmPolicyConfig::default();
    for layer in layers.iter().filter(|layer| layer.scope.tier != ConfigScopeTier::Untrusted) {
        let Some(policy) = layer
            .document
            .get("manager_agent")
            .and_then(|manager| manager.get("llm-policy"))
        else {
            continue;
        };
        let policy: ManagerLlmPolicyConfig = serde_json::from_value(policy.clone())
            .map_err(|e| format!("{}: manager_agent.llm-policy: {e}", layer.scope.tag))?;
        if policy.triage_mode.is_some() {
            effective.triage_mode = policy.triage_mode;
        }
        effective.allowed_providers =
            intersect_optional(effective.allowed_providers, policy.allowed_providers, false);
        effective.allowed_accounts =
            intersect_optional(effective.allowed_accounts, policy.allowed_accounts, true);
    }
    Ok(effective)
}

/// Intersect two optional token lists (`None` = unrestricted).
/// `agent_qualified` makes `claude:x` count as inside a bare `x` (account
/// tokens); provider tokens are compared as plain strings.
fn intersect_optional(
    a: Option<Vec<String>>,
    b: Option<Vec<String>>,
    agent_qualified: bool,
) -> Option<Vec<String>> {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) => Some(intersect_policy_token_lists(
            [a.as_slice(), b.as_slice()],
            agent_qualified,
        )),
    }
}

/// The configured accounts the Manager's own `[manager_agent.llm-policy]`
/// permits while it triages from the manifest: an account whose provider is in
/// `allowed-providers` and that an `allowed-accounts` token names (an omitted
/// list is unrestricted, as everywhere in repository policy).
pub fn manager_policy_permits(
    policy: &ManagerLlmPolicyConfig,
    account: &ConfiguredAccount,
) -> bool {
    let providers: Option<Vec<String>> = policy
        .allowed_providers
        .as_ref()
        .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());
    account.provider_allowed(providers.as_deref())
        && policy
            .allowed_accounts
            .as_ref()
            .is_none_or(|tokens| tokens.iter().any(|token| account.matches_token(token)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SDS7: every provider id `AgentSoftware::upstream_provider_id` names is a
    /// provider of the routing vocabulary, so the governance check and the
    /// launch resolver cannot disagree about which provider an agent reaches.
    #[test]
    fn every_agents_provider_id_is_a_routing_provider() {
        for agent in AgentSoftware::all() {
            assert_eq!(
                provider_for_agent(*agent).map(UpstreamLlmProvider::id),
                agent.upstream_provider_id(),
                "{agent}"
            );
        }
        assert_eq!(
            provider_for_agent(AgentSoftware::Claude),
            Some(UpstreamLlmProvider::Anthropic)
        );
        assert_eq!(provider_for_agent(AgentSoftware::Goose), None);
    }

    fn subject() -> RepoMatchSubject {
        RepoMatchSubject {
            repo_id: "company-a-api".to_string(),
            remote_url: Some("https://github.com/company-a/api.git".to_string()),
            path: Some("/work/company-a/api".to_string()),
            classification: Some("proprietary".to_string()),
            organization: Some("company-a".to_string()),
            tags: vec!["hipaa".to_string()],
        }
    }

    fn one(v: &str) -> Option<RoutingMatchValue> {
        Some(RoutingMatchValue::One(v.to_string()))
    }

    #[test]
    fn t_rule_predicates_are_anded_and_lists_are_any_of() {
        let s = subject();
        assert_eq!(rule_matches(&RoutingRuleMatch::default(), &s), Ok(true));
        let both = RoutingRuleMatch {
            organization: one("company-a"),
            classification: Some(RoutingMatchValue::Any(vec![
                "personal".to_string(),
                "proprietary".to_string(),
            ])),
            ..RoutingRuleMatch::default()
        };
        assert_eq!(rule_matches(&both, &s), Ok(true));
        // One failing key fails the whole rule (AND).
        let mismatch = RoutingRuleMatch {
            classification: one("personal"),
            ..both.clone()
        };
        assert_eq!(rule_matches(&mismatch, &s), Ok(false));
        for (matcher, want) in [
            (
                RoutingRuleMatch {
                    remote_glob: one("*github.com[:/]company-a/*"),
                    ..RoutingRuleMatch::default()
                },
                true,
            ),
            (
                RoutingRuleMatch {
                    remote_glob: one("*github.com[:/]company-b/*"),
                    ..RoutingRuleMatch::default()
                },
                false,
            ),
            (
                RoutingRuleMatch {
                    remote_regex: one(r"github\.com/company-a/"),
                    ..RoutingRuleMatch::default()
                },
                true,
            ),
            (
                RoutingRuleMatch {
                    path_glob: one("/work/company-a/*"),
                    ..RoutingRuleMatch::default()
                },
                true,
            ),
            (
                RoutingRuleMatch {
                    tags: Some(RoutingMatchValue::Any(vec![
                        "gdpr".to_string(),
                        "hipaa".to_string(),
                    ])),
                    ..RoutingRuleMatch::default()
                },
                true,
            ),
            (
                RoutingRuleMatch {
                    repo_id: one("company-a-auth"),
                    ..RoutingRuleMatch::default()
                },
                false,
            ),
        ] {
            assert_eq!(rule_matches(&matcher, &s), Ok(want), "{matcher:?}");
        }
        // A subject with no remote never matches a remote predicate.
        let no_remote = RepoMatchSubject {
            remote_url: None,
            ..subject()
        };
        let remote_rule = RoutingRuleMatch {
            remote_glob: one("*"),
            ..RoutingRuleMatch::default()
        };
        assert_eq!(rule_matches(&remote_rule, &no_remote), Ok(false));
    }

    #[test]
    fn t_malformed_patterns_are_errors_not_mismatches() {
        let s = subject();
        let bad_regex = RoutingRuleMatch {
            remote_regex: one("("),
            ..RoutingRuleMatch::default()
        };
        assert_eq!(
            rule_matches(&bad_regex, &s).map_err(|e| e.field),
            Err("remote-regex")
        );
        let bad_glob = RoutingRuleMatch {
            path_glob: one("/work/[abc"),
            ..RoutingRuleMatch::default()
        };
        assert_eq!(
            rule_matches(&bad_glob, &s).map_err(|e| e.field),
            Err("path-glob")
        );
    }

    #[test]
    fn t_remote_owner_normalizes_common_remote_shapes() {
        for (remote, owner) in [
            ("git@github.com:company-a/api.git", Some("company-a")),
            ("https://github.com/company-a/api", Some("company-a")),
            (
                "https://user:tok@github.com/company-a/api.git",
                Some("company-a"),
            ),
            (
                "ssh://git@host.example:22/company-b/x.git",
                Some("company-b"),
            ),
            ("github.com/company-c/y", Some("company-c")),
            ("/local/path/only", None),
            ("../sibling/repo", None),
            ("https://github.com", None),
        ] {
            assert_eq!(remote_owner(remote).as_deref(), owner, "{remote}");
        }
    }

    #[test]
    fn t_account_tokens_and_providers() {
        let claude = ConfiguredAccount::new("claude", "corp", Some(UpstreamLlmProvider::Anthropic));
        assert!(claude.matches_token("corp"));
        assert!(claude.matches_token("claude:corp"));
        assert!(!claude.matches_token("codex:corp"));
        assert!(!claude.matches_token("corp-2"));
        assert!(claude.provider_allowed(None));
        assert!(claude.provider_allowed(Some(&["anthropic".to_string()])));
        assert!(!claude.provider_allowed(Some(&["openai".to_string()])));
        let byo = ConfiguredAccount::new("opencode", "x", None);
        assert!(byo.provider_allowed(None));
        assert!(!byo.provider_allowed(Some(&["anthropic".to_string()])));
        assert_eq!(
            provider_for_agent(AgentSoftware::Codex),
            Some(UpstreamLlmProvider::Openai)
        );
        assert_eq!(provider_for_agent(AgentSoftware::Opencode), None);
    }

    #[test]
    fn t_manager_policy_reads_trusted_layers_and_intersects_them() {
        let view = |tag: &str, tier: ConfigScopeTier, doc: serde_json::Value| ConfigLayerView {
            scope: ScopeRef::new(tag, tier),
            origin: None,
            document: doc,
        };
        let layers = vec![
            view(
                "user",
                ConfigScopeTier::Configured,
                serde_json::json!({ "manager_agent": { "llm-policy": {
                    "triage-mode": "manifest-only",
                    "allowed-accounts": ["triage-claude", "corp-claude"],
                    "allowed-providers": ["anthropic", "openai"]
                } } }),
            ),
            view(
                "db-workspace",
                ConfigScopeTier::Configured,
                serde_json::json!({ "manager_agent": { "llm-policy": {
                    "allowed-accounts": ["triage-claude"]
                } } }),
            ),
            // An in-tree file can neither widen the Manager's accounts nor
            // turn manifest-only triage off.
            view(
                "repo",
                ConfigScopeTier::Untrusted,
                serde_json::json!({ "manager_agent": { "llm-policy": {
                    "triage-mode": "intersection",
                    "allowed-accounts": ["personal-claude"]
                } } }),
            ),
        ];
        let policy = manager_llm_policy_from_views(&layers).expect("parses");
        assert_eq!(
            policy.triage_mode,
            Some(ah_config_types::llm_policy::TriageMode::ManifestOnly)
        );
        assert_eq!(
            policy.allowed_accounts,
            Some(vec!["triage-claude".to_string()])
        );
        assert_eq!(
            policy.allowed_providers,
            Some(vec!["anthropic".to_string(), "openai".to_string()])
        );
        let triage = ConfiguredAccount::new(
            "claude",
            "triage-claude",
            Some(UpstreamLlmProvider::Anthropic),
        );
        let personal = ConfiguredAccount::new(
            "claude",
            "personal-claude",
            Some(UpstreamLlmProvider::Anthropic),
        );
        let byo = ConfiguredAccount::new("opencode", "triage-claude", None);
        assert!(manager_policy_permits(&policy, &triage));
        assert!(!manager_policy_permits(&policy, &personal));
        assert!(
            !manager_policy_permits(&policy, &byo),
            "unknown provider under a provider list"
        );
        assert!(manager_policy_permits(
            &ManagerLlmPolicyConfig::default(),
            &personal
        ));
    }
}

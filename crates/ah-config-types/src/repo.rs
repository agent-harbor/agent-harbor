// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Repository-related configuration types

use serde::{Deserialize, Serialize};

// Alias for backward compatibility
pub type RepoConfig = RepoSection;

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct RepoInit {
    /// Version control system to use
    pub vcs: Option<Vcs>,
    /// Development environment type
    pub devenv: Option<DevEnv>,
    /// Whether to use devcontainers
    #[serde(default)]
    pub devcontainer: bool,
    /// Whether to use direnv
    #[serde(default)]
    pub direnv: bool,
    /// Task runner to use
    pub task_runner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct RepoSection {
    /// Supported agents - "all" or explicit array of agent names
    pub supported_agents: Option<SupportedAgents>,
    /// Repository initialization settings
    #[serde(default)]
    pub init: RepoInit,
    /// `[repo.llm-policy]`: which LLM providers and accounts may see this
    /// repository's code, and the attributes routing rules match on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_policy: Option<RepoLlmPolicyConfig>,
}

/// `[repo.llm-policy]` — per-repository LLM provider and account governance
/// (`RAR-AREQ1`, `RAR-AREQ2`; `specs/Credentials-Management.md` §"Per-Repository
/// Governance Metadata and Declarative Routing Rules").
///
/// The same table is read from every place the spec lets a repository's policy
/// come from: the in-tree `<repo>/.agents/config.toml` and
/// `<repo>/.agents/config.user.toml`, a trusted user/system/DB layer (where it
/// applies to every repository resolved under it), the DB repo and DB workspace
/// fragments, a workspace membership entry (`[repositories.<id>.llm-policy]`, see
/// [`crate::llm_policy::workspace_repository_llm_policy`]) and the plain-Git
/// materializer's membership file.
///
/// # Two kinds of field with two different trust rules
///
/// - `allowed-providers` / `allowed-accounts` **restrict**. Layers combine by set
///   intersection, and an untrusted in-tree scope may only *narrow* the set a
///   trusted scope established: `SecurityCriticalKey::RepoLlmPolicyAllowedProviders`
///   and `RepoLlmPolicyAllowedAccounts` in [`crate::policy_floor`]. An omitted
///   field is unrestricted (⊤) at that layer.
/// - `classification` / `organization` / `tags` **select** a routing rule. A value
///   from an untrusted scope is ignored, because a repository that could write
///   `classification = "personal"` into its own committed file could pick the
///   user's most permissive rule
///   (`SecurityCriticalKey::RepoLlmPolicyClassification` and friends).
///
/// Every field is a plain string (not a closed enum) on purpose: a spelling the
/// resolver does not know matches nothing and therefore narrows to nothing, while
/// a closed enum would make the whole layer fail schema validation — and a layer
/// that fails to load contributes *no* narrowing at all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct RepoLlmPolicyConfig {
    /// Repository classification matched by routing rules:
    /// `open-source` | `personal` | `proprietary`. Honoured only from trusted
    /// layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<String>,
    /// Owner/organization slug matched by routing rules. Honoured only from
    /// trusted layers; otherwise derived from the normalized Git remote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    /// Free-form tags matched by routing rules. Honoured only from trusted layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Upstream LLM providers allowed to see this repository's code (`anthropic`,
    /// `openai`, `google`, `xai`, `bedrock`, `vertex`, `cursor`, `github`,
    /// `openrouter`). Omitted means unrestricted at this layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// Named Agent Harbor credential accounts allowed to see this repository's
    /// code: an account label (`company-a`) or an agent-qualified token
    /// (`claude:company-a`). Omitted means unrestricted at this layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<Vec<String>>,
}

/// The `classification` values the routing spec names. Others are accepted and
/// simply match no rule that lists only these.
pub const REPO_CLASSIFICATIONS: &[&str] = &["open-source", "personal", "proprietary"];

impl RepoLlmPolicyConfig {
    /// Whether this layer restricts anything (as opposed to only carrying
    /// routing-match attributes, or nothing at all).
    pub fn restricts(&self) -> bool {
        self.allowed_providers.is_some() || self.allowed_accounts.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum SupportedAgents {
    All,
    List(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Vcs {
    Git,
    Hg,
    Fossil,
    Bzr,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum DevEnv {
    Nix,
    Spack,
    Bazel,
    Custom,
    #[serde(rename = "no")]
    No,
}

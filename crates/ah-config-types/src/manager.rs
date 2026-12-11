// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Three-part Manager context and persistent Manager session configuration.
//! Defaults follow `specs/Manager-Agent.md` §Configuration. These types are
//! shared with config-core's schema generator so nested tables stay closed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Paths relative to the workspace root repository.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct ManagerContextConfig {
    pub workspace_index_path: String,
    pub manager_journal_dir: String,
    pub manager_behavior_paths: Vec<String>,
}
impl Default for ManagerContextConfig {
    fn default() -> Self {
        Self {
            workspace_index_path: ".ah/workspace-index.md".into(),
            manager_journal_dir: ".ah/manager-journal".into(),
            manager_behavior_paths: vec!["AGENTS.md".into(), ".ah/manager".into()],
        }
    }
}

/// Workspace autonomy document and the signals used to adjust autonomy.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct ManagerAutonomyConfig {
    pub autonomy_doc_path: String,
    pub track_operator_response_latency: bool,
    pub track_concurrent_sessions: bool,
}
impl Default for ManagerAutonomyConfig {
    fn default() -> Self {
        Self {
            autonomy_doc_path: ".ah/autonomy.md".into(),
            track_operator_response_latency: true,
            track_concurrent_sessions: true,
        }
    }
}

/// Budget and conversation continuity for a campaign Manager.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct CampaignManagerConfig {
    pub context_token_budget: u64,
    pub manager_journal_window_tokens: u64,
    /// The journal a rolling restart keeps in the new seed.
    pub manager_journal_retain_tokens: u64,
    pub conversation_stickiness_secs: u64,
}
impl Default for CampaignManagerConfig {
    fn default() -> Self {
        Self {
            context_token_budget: 150_000,
            manager_journal_window_tokens: 30_000,
            manager_journal_retain_tokens: 15_000,
            conversation_stickiness_secs: 1_800,
        }
    }
}

/// How operator statements are distilled into durable workspace knowledge.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DistillationMode {
    Fork,
    Inline,
    #[default]
    Both,
    Off,
}
/// Whether distilled edits are reviewed before or after application.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DistillationApproval {
    #[default]
    PostHocReview,
    RequireApproval,
}
/// Operator-message distillation settings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct ManagerDistillationConfig {
    pub mode: DistillationMode,
    pub approval: DistillationApproval,
}

/// Server-started fleet Manager and the workspaces it oversees.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct FleetManagerConfig {
    pub enabled: bool,
    pub workspaces: Vec<String>,
    /// Absent means use `manager_agent.context.manager-journal-dir`.
    pub manager_journal_dir: Option<String>,
    pub context_token_budget: u64,
    pub manager_journal_window_tokens: u64,
    /// The journal a rolling restart keeps in the new seed.
    pub manager_journal_retain_tokens: u64,
    pub conversation_stickiness_secs: u64,
    pub agent: String,
    pub model: String,
}
impl Default for FleetManagerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            workspaces: vec!["*".into()],
            manager_journal_dir: None,
            context_token_budget: 200_000,
            manager_journal_window_tokens: 40_000,
            manager_journal_retain_tokens: 20_000,
            conversation_stickiness_secs: 1_800,
            agent: "claude".into(),
            model: "opus".into(),
        }
    }
}

/// `[manager_agent.llm-policy] triage-mode`.
#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum TriageMode {
    /// The Manager uses the full workspace's intersection like any session.
    #[default]
    Intersection,
    /// When the full workspace's intersection is empty the Manager triages from
    /// the manifest only, with member worktrees parked, under this section's own
    /// provider/account policy (`RAR-AREQ5`).
    ManifestOnly,
}

/// `[manager_agent.llm-policy]` — the Manager's own credential policy for
/// manifest-only triage of a workspace whose repositories have disjoint
/// policies.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ManagerLlmPolicyConfig {
    /// `intersection` (default) or `manifest-only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_mode: Option<TriageMode>,
    /// Providers the Manager may use while triaging from the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_providers: Option<Vec<String>>,
    /// Accounts the Manager may use while triaging from the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_accounts: Option<Vec<String>>,
}

/// `[manager_agent]` as far as this crate types it.
///
/// Context, autonomy, campaign, distillation and `llm-policy` are typed. Other
/// keys (`enabled`, `heartbeat_interval_secs`, `[manager_agent.heartbeat]`, …) belong to the
/// Manager Agent loop driver (`specs/Manager-Agent.md` §"Configuration"), so the
/// table deliberately does **not** deny unknown fields.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct ManagerAgentConfig {
    /// `[manager_agent.llm-policy]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_policy: Option<ManagerLlmPolicyConfig>,
    /// Three-part Manager context paths.
    #[serde(default)]
    pub context: ManagerContextConfig,
    /// Operator autonomy document and tracking signals.
    #[serde(default)]
    pub autonomy: ManagerAutonomyConfig,
    /// Persistent campaign Manager session settings.
    #[serde(default)]
    pub campaign: CampaignManagerConfig,
    /// Operator-message distillation policy.
    #[serde(default)]
    pub distillation: ManagerDistillationConfig,
    /// The seeded launch (`ah manager tui --workspace`).
    #[serde(default)]
    pub seed: ManagerSeedConfig,
}

/// `[manager_agent.seed]`: what the seeded launch adds to the Manager context
/// (`specs/Manager-Agent.md` § "The seed script"). Paths are relative to the
/// workspace root; a leading `~/` is the launching user's home.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct ManagerSeedConfig {
    /// A file appended to the product's Manager role prompt in the system
    /// prompt of the baseline and every fork of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt_path: Option<String>,
    /// The Manager's watches, armed in the operator's conversation fork.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<ManagerSeedWatch>,
    /// The variables of the launching environment that the baseline and its
    /// forks inherit, besides `PATH` and `SSH_AUTH_SOCK`, which they always
    /// do. Nothing else is copied, so a credential in the launching shell
    /// stays out of the Manager's sessions unless the workspace names it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inherit_env: Vec<String>,
    /// Variables only the operator's conversation fork inherits, such as a
    /// terminal multiplexer's (`TMUX`, `TMUX_PANE`): never the baseline or an
    /// event's fork, which run unwatched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub operator_env: Vec<String>,
    /// How the baseline and every fork of it are sandboxed: `local` (the
    /// default) is the local sandbox with the network allowed, `none` turns
    /// the sandbox off (operator ruling 2026-12-04). `ah manager tui
    /// --no-sandbox` overrides it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<ManagerSeedSandbox>,
}

/// `[manager_agent.seed] sandbox`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManagerSeedSandbox {
    /// The local sandbox with the network allowed.
    #[default]
    Local,
    /// No sandbox.
    None,
}

/// One watch: a command the operator's fork runs under its stream-watching
/// tool (`ah agent notifications …`, or any command that prints one event a line).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "kebab-case", deny_unknown_fields)]
pub struct ManagerSeedWatch {
    /// A short name the Manager knows the watch by.
    pub name: String,
    /// The command.
    pub command: String,
    /// What it watches, shown with each event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl FleetManagerConfig {
    /// Resolve the optional fleet override against the configured context path.
    pub fn journal_dir<'a>(&'a self, context: &'a ManagerContextConfig) -> &'a str {
        self.manager_journal_dir.as_deref().unwrap_or(&context.manager_journal_dir)
    }
}

/// Nullable Manager parent schema with direct nested-key diagnostics.
///
/// JSON configuration layers may represent an optional section as `null`. Deriving the schema
/// for `Option<ManagerAgentConfig>` introduces an `anyOf` around a reference,
/// which hides nested faults at the parent. Use the same object shape with a
/// nullable type so accepted null overlays and precise paths are both retained.
pub fn optional_manager_agent_schema(
    generator: &mut schemars::r#gen::SchemaGenerator,
) -> schemars::schema::Schema {
    nullable_object_schema(ManagerAgentConfig::json_schema(generator))
}

/// Nullable fleet parent schema, matching its optional typed configuration view.
pub fn optional_fleet_manager_schema(
    generator: &mut schemars::r#gen::SchemaGenerator,
) -> schemars::schema::Schema {
    nullable_object_schema(FleetManagerConfig::json_schema(generator))
}

// Both callers derive object schemas. Object keywords are ignored for null by
// JSON Schema, so the original properties and closed-table checks stay intact.
fn nullable_object_schema(schema: schemars::schema::Schema) -> schemars::schema::Schema {
    use schemars::schema::{InstanceType, Schema, SingleOrVec};
    let mut object = schema.into_object();
    object.instance_type = Some(SingleOrVec::Vec(vec![
        InstanceType::Object,
        InstanceType::Null,
    ]));
    Schema::Object(object)
}

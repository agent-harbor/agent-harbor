// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[execution-profiles.<name>]` — shared execution profiles.
//!
//! Normative text: `specs/Execution-Profiles.md` (§ "Profile schema", §
//! "Merge and narrowing rules", § "Capability vocabulary") and
//! `specs/Configuration.md` (§ "`[execution-profiles.<name>]`").
//!
//! An execution profile describes how one run executes: the workspace and the
//! repositories it may see, the sandbox profile, starting point, agent and
//! model, the capabilities and credential references it requests, network and
//! executor requirements, the spend and runtime ceilings, and delivery. A
//! profile *requests* resources; it is not an authorization grant (admission
//! authorizes the resolved contract).
//!
//! This module is the **schema**: [`ExecutionProfileBody`] is one profile table
//! (and the in-memory shape of an anonymous profile normalized from inline
//! launch fields), [`ExecutionBindingBody`] the execution keys of a binding
//! that selects a profile, and [`capabilities`] the closed capability
//! vocabulary. Merging, narrowing, normalization and publication live in the
//! `ah-execution-profiles` crate, which can see the REST contract this crate
//! cannot depend on.
//!
//! # Concurrency is not a profile field
//!
//! A profile describes one run. How many runs may overlap belongs to whatever
//! starts them (a trigger binding's `concurrency`, a schedule's
//! `concurrency_policy`, a delegated agent's `session_max_concurrent`), so
//! [`ExecutionProfileBody`] has no `concurrency` key and the schema refuses one
//! (`deny_unknown_fields`), while [`ExecutionBindingBody`] accepts it.
//!
//! # Objects in REST spelling
//!
//! A few fields carry an object that is, field for field, a REST
//! `CreateTaskRequest` member (`repository-source` is `repo`, `runtime`,
//! `task-executor`, `extras`, `executor.fleet`, `sub-sessions` is
//! `sub_session_launch` without its `supervisor`). They keep that object's REST
//! spelling, are schema-checked here only as objects, and are validated field
//! by field by the resolver against the REST type, so an inline launch and a
//! profile describe them identically.

use std::collections::BTreeMap;

use ah_domain_types::agent::AgentChoice;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::sandbox::SandboxConfig;
use crate::sandbox_profiles::NetworkSetting;
use crate::secret_shielding::SecretShieldingConfig;
use crate::sudo::SudoConfig;

/// The configuration key of the keyed profile table.
pub const PROFILES_KEY: &str = "execution-profiles";

/// The schema version of a profile body. Stored with every published revision
/// and part of its canonical JSON, so a schema change cannot make two
/// different definitions share a revision.
pub const SCHEMA_VERSION: u32 = 1;

/// A JSON object whose shape is checked by the resolver against a REST type.
pub type RestObject = Map<String, Value>;

/// One `[execution-profiles.<name>]` table.
///
/// Every field is optional: a layer sets only the fields it sets, and the
/// resolver merges layers field by field under each field's rule
/// (`specs/Execution-Profiles.md` § "Merge and narrowing rules"). The
/// struct's serde shape is the configuration shape (kebab-case), so it also
/// serves as the canonical in-memory profile.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ExecutionProfileBody {
    /// Free text shown in pickers. Not part of the published revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    // -- Workspace, projects, repositories ---------------------------------
    /// The enrolled workspace, by its `ws_<ULID>` identity or by its name
    /// within the team. A published revision records the identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Filesystem snapshot providers to prefer, in order (REST
    /// `workspace.snapshotPreference`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_preference: Option<Vec<String>>,
    /// The projects to materialize (replace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<String>>,
    /// **Grant**: the repositories the run may see. Intersected across every
    /// contributing layer and override, never merged by union.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<String>>,
    /// A single repository source in REST `repo` spelling (`mode`, `url`,
    /// `branch`, `commit`), for launches that name a repository rather than an
    /// enrolled workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<RestObjectSchema>")]
    pub repository_source: Option<RestObject>,
    /// A local directory to run in (REST `workspace_path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,

    // -- Sandbox, starting point, working copy ------------------------------
    /// A sandbox profile of the catalog (`[sandbox-profiles.<name>]`). A
    /// published revision pins the sandbox profile's normalized revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_profile: Option<String>,
    /// Per-run `[sandbox]` overrides (REST `sandbox`). The profile is selected
    /// by `sandbox-profile`, never by `sandbox.profile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<SandboxConfig>,
    /// The sudo broker settings (REST `sudo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sudo: Option<SudoConfig>,
    /// The outbound secret shielding manifest (REST `secretShielding`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_shielding: Option<SecretShieldingConfig>,
    /// The starting point: `clean`, `dirty`, or a starting point ID (REST
    /// `fromSnapshot`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_point: Option<String>,
    /// The working-copy mode (REST `working_copy_mode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_copy_mode: Option<String>,

    // -- Agent, model, prompt/policy resources -------------------------------
    /// Shorthand for one agent: its software, optionally `@version`.
    /// Exclusive with `agents`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The model of the `agent` shorthand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The full agent selection (REST `agents`). Exclusive with `agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<AgentChoice>>,
    /// The task executor in REST `taskExecutor` spelling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<RestObjectSchema>")]
    pub task_executor: Option<RestObject>,
    /// The per-task Extension overrides, in the REST `extensions` spelling
    /// (`CreateTaskRequest::extensions`).
    ///
    /// The key was `extras` before the Extensions rebrand. A configuration
    /// file's old key is renamed when its layer loads, and `ah config` warns of
    /// it (`ah_config_types::extensions::rename_retired_extras_keys`). A
    /// published revision is never rewritten, because its id is the hash of
    /// its document, so the old key is still accepted when one is read (this
    /// alias); a new revision is written with `extensions` only.
    #[serde(default, alias = "extras", skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<RestObjectSchema>")]
    pub extensions: Option<RestObject>,
    /// The Manager's auto-answer categories (REST `manager.autoAnswer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_answer: Option<Vec<String>>,
    /// The delegated-agent workspace template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_template: Option<String>,

    // -- Capabilities, credential references, network ------------------------
    /// **Grant**: connector operations the run may use, from the closed
    /// [`capabilities`] vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
    /// **Grant**: credential references released to the run. References only;
    /// never secret values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_refs: Option<Vec<String>>,
    /// **Grant**: the sensitive data sources the run may read
    /// (`llm-chat-history`, `email:alice@corp.example`, `directory:finance`;
    /// `specs/Sensitive-Data-Sources.md` § "Session availability"). Intersected
    /// like `capabilities`; an unset grant grants nothing. A source is readable
    /// only when its own `agent-access = "granted"` as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_sources: Option<Vec<String>>,
    /// **Grants**: tool scopes (each list is a grant).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ProfileTools>,
    /// The run's network allowance (narrowed, never widened).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<ProfileNetwork>,
    /// Whether a sandbox tier below the profile's may be used (narrowed:
    /// `false` wins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_lower_tier_sandbox: Option<bool>,
    /// Whether wildcard egress may be allowed (narrowed: `false` wins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_wildcard_egress: Option<bool>,

    // -- Executor requirements, fleet, resource limits -------------------------
    /// The runtime in REST `runtime` spelling (`type`, `devcontainerPath`,
    /// `resources`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<RestObjectSchema>")]
    pub runtime: Option<RestObject>,
    /// Executor requirements (added, never removed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<ProfileExecutor>,

    // -- Runtime and cost limits -----------------------------------------------
    /// The spend ceiling, in the shape of the REST `TaskBudget`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ProfileBudget>,
    /// The per-run runtime ceiling (`<n>s`, `<n>m`, `<n>h` or `<n>d`). It
    /// subsumes the scheduled-task `timeout_secs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime: Option<String>,

    // -- Delivery -----------------------------------------------------------------
    /// How results are delivered; `metadata-commits` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<ProfileDelivery>,

    // -- Sub-sessions ---------------------------------------------------------------
    /// How the run's sub-sessions are launched, in REST `sub_session_launch`
    /// spelling without `supervisor` (a runtime binding, not a setting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<RestObjectSchema>")]
    pub sub_sessions: Option<RestObject>,
}

/// The schema of a REST-spelled object: any JSON object.
#[derive(JsonSchema)]
#[allow(dead_code)] // schema-only
struct RestObjectSchema(BTreeMap<String, Value>);

/// Tool scopes. Each list is a grant: intersected across layers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProfileTools {
    /// Chat adapter installs the run may use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_installs: Option<Vec<String>>,
    /// Custom tools, per adapter install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub per_adapter: Option<BTreeMap<String, Vec<String>>>,
    /// Tools that are not bound to a network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_agnostic: Option<Vec<String>>,
    /// External MCP tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_mcp: Option<Vec<String>>,
}

/// The run's network allowance.
///
/// Modes are ordered from strictest to widest: `none` < `allowlist` <
/// `brokered` < `host`. Narrowing keeps the stricter mode; two allowlists
/// intersect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProfileNetwork {
    /// The mode.
    pub mode: NetworkSetting,
    /// Host patterns and CIDRs for `mode = "allowlist"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowlist: Option<Vec<String>>,
}

/// Executor requirements and fleet placement.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProfileExecutor {
    /// Executor features every executor running the work must advertise, in
    /// REST `requires` spelling (`{ feature = "gpu.cuda", versionReq = ">=12" }`
    /// or the explicit `RequiredFeature` form). Added, never removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<Vec<Value>>,
    /// Executors the work must run on (REST `fleet.requiredHosts`; what
    /// `ah task --executor` sends). Added, never removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_hosts: Option<Vec<String>>,
    /// Executors the work may also use (REST `fleet.optionalHosts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional_hosts: Option<Vec<String>>,
    /// The rest of the REST `fleet` object (`mode`, `shape`, `leader`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<RestObjectSchema>")]
    pub fleet: Option<RestObject>,
}

/// What a spend ceiling counts (the REST `BudgetUnit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProfileBudgetUnit {
    /// Tokens.
    #[default]
    Tokens,
    /// US dollars, priced from the model price table.
    Usd,
}

/// A spend ceiling in the shape of the REST `TaskBudget`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileBudget {
    /// What `total` counts; `tokens` by default.
    #[serde(default)]
    pub unit: ProfileBudgetUnit,
    /// The ceiling.
    pub total: f64,
}

/// How a run's results are delivered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileDeliveryMode {
    /// Commit the task's metadata on its branch (the default since task files
    /// were retired).
    #[default]
    MetadataCommits,
    /// Notify only; no metadata commits.
    NotifyOnly,
    /// Open a pull request.
    Pr,
    /// Push a branch.
    Branch,
    /// Produce a patch.
    Patch,
}

impl ProfileDeliveryMode {
    /// The configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MetadataCommits => "metadata-commits",
            Self::NotifyOnly => "notify-only",
            Self::Pr => "pr",
            Self::Branch => "branch",
            Self::Patch => "patch",
        }
    }

    /// The local launcher's delivery switches (`create_metadata_commits`,
    /// `notifications`) for the two local modes; `None` for the forge modes,
    /// which the server delivers.
    pub const fn local_flags(self) -> Option<(bool, bool)> {
        match self {
            Self::MetadataCommits => Some((true, false)),
            Self::NotifyOnly => Some((false, true)),
            Self::Pr | Self::Branch | Self::Patch => None,
        }
    }

    /// The local mode the launcher's switches select: metadata commits unless
    /// they are off, in which case only a notification is delivered.
    pub const fn from_local_flags(create_metadata_commits: bool) -> Self {
        if create_metadata_commits {
            Self::MetadataCommits
        } else {
            Self::NotifyOnly
        }
    }
}

/// Delivery settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ProfileDelivery {
    /// The mode.
    #[serde(default)]
    pub mode: ProfileDeliveryMode,
    /// The branch a `pr` or `branch` delivery targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
}

/// The execution keys of a binding that selects a profile (a trigger binding
/// today; `specs/Trigger-Bindings.md` § "Definition and configuration").
///
/// The binding owns its source authentication (`credential`) and its
/// concurrency; the profile owns what the run may use. The two credential
/// fields are deliberately separate keys of separate tables and are never
/// interchangeable (`specs/Execution-Profiles.md` § "Configuration and
/// revisions").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ExecutionBindingBody {
    /// The profile the binding launches with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_profile: Option<String>,
    /// The published profile revision the binding is pinned to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_profile_revision: Option<String>,
    /// Schema-validated overrides of the profile, under the same merge rules
    /// as a profile layer (grants intersected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_overrides: Option<ExecutionProfileBody>,
    /// The credential that authenticates the event source. Never released to
    /// the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// How overlapping runs are handled (`queue`, `skip`, `replace`,
    /// `parallel`). Owned by the binding, never by the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<BindingConcurrency>,
}

/// A binding's overlap policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BindingConcurrency {
    /// Run after the current run ends.
    Queue,
    /// Drop the new event.
    Skip,
    /// Stop the current run and start the new one.
    Replace,
    /// Run concurrently.
    Parallel,
}

// ---------------------------------------------------------------------------
// max-runtime
// ---------------------------------------------------------------------------

/// Parse a `max-runtime` value (`<n>s`, `<n>m`, `<n>h`, `<n>d`, n ≥ 1) into
/// seconds.
pub fn parse_max_runtime(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("max-runtime {text:?} has no unit (s, m, h or d)"))?;
    let (digits, unit) = text.split_at(split);
    let count: u64 = digits
        .parse()
        .map_err(|_| format!("max-runtime {text:?} does not start with a whole number"))?;
    let scale = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(format!("max-runtime {text:?} has an unknown unit {unit:?}")),
    };
    if count == 0 {
        return Err("max-runtime must be positive".to_string());
    }
    count
        .checked_mul(scale)
        .ok_or_else(|| format!("max-runtime {text:?} is too large"))
}

/// Render seconds as a `max-runtime` value in the largest exact unit, so
/// `1800` is `30m` and parsing the result gives the same seconds.
pub fn render_max_runtime(seconds: u64) -> String {
    for (unit, scale) in [("d", 86_400), ("h", 3_600), ("m", 60)] {
        if seconds >= scale && seconds.is_multiple_of(scale) {
            return format!("{}{unit}", seconds / scale);
        }
    }
    format!("{seconds}s")
}

// ---------------------------------------------------------------------------
// Capability vocabulary
// ---------------------------------------------------------------------------

/// The capability vocabulary: connector operations a run may be granted.
///
/// The vocabulary is scoped to the operations connectors and integration
/// bridges already expose (`specs/Execution-Profiles.md` § "Capability
/// vocabulary" lists the client operations behind each name). It is closed:
/// a name outside it fails validation with a field-level diagnostic, never
/// ignored. The `issues.`, `pulls.`, `branches.`, `discussions.`, `messages.`
/// and `attention.` prefixes do not collide with the Extra capability names
/// (`project.`, `network.`, `secret.`, …) or the project materializer's
/// (`network.fetch`, `credentials.repository`, …).
pub mod capabilities {
    /// Read issues and their comments (GitHub, GitLab, Linear).
    pub const ISSUES_READ: &str = "issues.read";
    /// Comment on issues (GitHub, GitLab notes, Linear).
    pub const ISSUES_COMMENT: &str = "issues.comment";
    /// Read pull and merge requests, their status and checks.
    pub const PULLS_READ: &str = "pulls.read";
    /// Comment on pull and merge requests, including review comments.
    pub const PULLS_COMMENT: &str = "pulls.comment";
    /// Open pull requests (forge write client).
    pub const PULLS_CREATE: &str = "pulls.create";
    /// Merge pull requests (forge write client).
    pub const PULLS_MERGE: &str = "pulls.merge";
    /// Read branches (forge write client).
    pub const BRANCHES_READ: &str = "branches.read";
    /// Create and delete branches (forge write client).
    pub const BRANCHES_WRITE: &str = "branches.write";
    /// Read discussions (GitHub).
    pub const DISCUSSIONS_READ: &str = "discussions.read";
    /// Comment on discussions (GitHub).
    pub const DISCUSSIONS_COMMENT: &str = "discussions.comment";
    /// Read chat and email messages (Slack, Email, Matrix, Zulip, WhatsApp,
    /// Telegram).
    pub const MESSAGES_READ: &str = "messages.read";
    /// Send chat and email messages.
    pub const MESSAGES_SEND: &str = "messages.send";
    /// Request human attention through notification routing.
    pub const ATTENTION_REQUEST: &str = "attention.request";

    /// Every name of the vocabulary.
    pub const VOCABULARY: &[&str] = &[
        ISSUES_READ,
        ISSUES_COMMENT,
        PULLS_READ,
        PULLS_COMMENT,
        PULLS_CREATE,
        PULLS_MERGE,
        BRANCHES_READ,
        BRANCHES_WRITE,
        DISCUSSIONS_READ,
        DISCUSSIONS_COMMENT,
        MESSAGES_READ,
        MESSAGES_SEND,
        ATTENTION_REQUEST,
    ];

    /// Whether `name` is in the vocabulary.
    pub fn is_known(name: &str) -> bool {
        VOCABULARY.contains(&name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_runtime_round_trips_through_the_largest_exact_unit() {
        for (text, seconds) in [("30m", 1_800), ("2h", 7_200), ("90s", 90), ("1d", 86_400)] {
            assert_eq!(parse_max_runtime(text), Ok(seconds));
            assert_eq!(render_max_runtime(seconds), text);
        }
        assert_eq!(render_max_runtime(3_600), "1h");
        for bad in ["", "30", "m", "0m", "1.5h", "3w", "-1m"] {
            assert!(parse_max_runtime(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn delivery_modes_map_the_local_launcher_switches() {
        assert_eq!(
            ProfileDeliveryMode::from_local_flags(true),
            ProfileDeliveryMode::MetadataCommits
        );
        assert_eq!(
            ProfileDeliveryMode::from_local_flags(false),
            ProfileDeliveryMode::NotifyOnly
        );
        assert_eq!(
            ProfileDeliveryMode::MetadataCommits.local_flags(),
            Some((true, false))
        );
        assert_eq!(
            ProfileDeliveryMode::NotifyOnly.local_flags(),
            Some((false, true))
        );
        assert_eq!(ProfileDeliveryMode::Pr.local_flags(), None);
        assert_eq!(
            ProfileDeliveryMode::default(),
            ProfileDeliveryMode::MetadataCommits
        );
    }
}

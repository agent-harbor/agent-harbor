// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inline launch fields ⇄ anonymous profiles (`specs/Execution-Profiles.md` §
//! "Inline-field normalization").
//!
//! Existing launch APIs keep their inline fields. Each one is split into an
//! **anonymous profile** — the fields that describe how the run executes — and
//! the **caller-owned input** that stays with the caller (the prompt, labels,
//! the channel a task arrived on, a provider API key, …). The split is
//! lossless: [`launch_request`] rebuilds the exact request from a profile and
//! the input, so a launch normalized here and resolved through the profile
//! machinery launches with the same parameters it was sent with.
//!
//! Every `CreateTaskRequest` field is classified in
//! [`normalize_create_task_request`], which destructures the request, and its
//! Manager block (`ManagerRequest`), without `..`: a new field does not
//! compile until it is classified here.
//!
//! Three shapes are normalized: `CreateTaskRequest` (REST, `ah task`, the SDK
//! and the WebUI), a scheduled task's target (`ScheduledTaskSpec`, whose task
//! payload is a `CreateTaskRequest` and whose `timeout_secs` is the profile's
//! `max-runtime`), and a delegated agent's execution settings.

use std::collections::{BTreeMap, HashMap};

use ah_config_types::execution_profiles::{
    ExecutionProfileBody, ProfileBudget, ProfileBudgetUnit, ProfileDelivery, ProfileDeliveryMode,
    ProfileExecutor, ProfileTools, parse_max_runtime, render_max_runtime,
};
use ah_domain_types::delegated_agent::DelegatedAgent;
use ah_domain_types::executor_features::RequiredFeature;
use ah_domain_types::scheduled_task::ScheduledTaskSpec;
use ah_domain_types::{AutoAnswerCategory, AutoAnswerTiming, QuestionAutomationMode};
use ah_rest_api_contract::fleet::FleetConfig;
use ah_rest_api_contract::{
    AgentChoice, BudgetUnit, ChannelOrigin, ContextFile, CreateTaskRequest, DeliveryConfig,
    DeliveryMode, DiagnosticCode, ExtensionsRequest, FieldDiagnostic, FieldOrigin,
    LaunchExecutionProfile, LlmProviderConfig, ManagerRequest, OutputConfig, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, StatisticsConfig, SubSessionLaunchEnvelope, SubSessionSupervisor,
    TaskBudget, TaskExecutorRequest, WebhookConfig, WorkspaceConfig,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::merge::Contribution;

/// Whether the launching tenant is one of many on a shared deployment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tenancy {
    /// A single-tenant deployment (a developer's machine, a self-hosted
    /// server): the caller is the operator.
    SingleTenant,
    /// A tenant of a multi-tenant deployment. Operator launch decisions (the
    /// sub-session launch envelope) are refused.
    MultiTenant,
}

/// An anonymous profile and the inline field each of its fields came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnonymousProfile {
    /// The profile.
    pub body: ExecutionProfileBody,
    /// Field path → the inline field it was normalized from.
    pub sources: BTreeMap<String, String>,
}

impl AnonymousProfile {
    /// One contribution per field, each tagged with its inline origin, so a
    /// diagnostic names the request field that set it.
    pub fn contributions(&self) -> Vec<Contribution> {
        let table = match serde_json::to_value(&self.body) {
            Ok(Value::Object(table)) => table,
            _ => Map::new(),
        };
        crate::rules::flatten(&table)
            .into_iter()
            .map(|(path, value)| {
                let field = self.sources.get(&path).cloned().unwrap_or_else(|| path.clone());
                Contribution {
                    origin: FieldOrigin::Inline { field },
                    table: crate::rules::unflatten([(path.as_str(), &value)]),
                }
            })
            .collect()
    }

    fn set(&mut self, path: &str, source: &str) {
        self.sources.insert(path.to_string(), source.to_string());
    }
}

/// The caller-owned fields of a `CreateTaskRequest`: everything that is not
/// how the run executes.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskLaunchInput {
    /// The prompt.
    pub prompt: String,
    /// The tenant; set by the server from the authenticated caller.
    pub org_id: Option<String>,
    /// The platform project the task is filed under.
    pub project_id: Option<String>,
    /// Caller labels.
    pub labels: HashMap<String, String>,
    /// The channel the task arrived on.
    pub origin: Option<ChannelOrigin>,
    /// Task event webhooks.
    pub webhooks: Vec<WebhookConfig>,
    /// The UI output configuration.
    pub output: OutputConfig,
    /// Token statistics gathering.
    pub statistics: Option<StatisticsConfig>,
    /// An inline LLM provider. Carries a secret (`apiKey`), so it is never a
    /// profile field: profiles carry credential references only.
    pub llm_provider: Option<LlmProviderConfig>,
    /// Context files the client selected.
    pub context_files: Option<Vec<String>>,
    /// Task context files to register.
    pub task_context_files: Option<Vec<ContextFile>>,
    /// Desktop session allocation.
    pub with_desktop: Option<String>,
    /// Whether the desktop session may be shared.
    pub allow_desktop_sharing: bool,
    /// The session events fan out to.
    pub parent_session_id: Option<String>,
    /// The priority the task's sessions start at
    /// (`specs/Inbox-Prioritization.md`, Session Priority): how the caller
    /// ranks the work, not how it executes.
    pub priority: Option<ah_domain_types::SessionPriority>,
    /// The front-end that creates the task (`specs/Session-Lifecycle.md`
    /// FES-AREQ10): who asked, not how the work executes.
    pub origin_front_end: Option<ah_domain_types::OriginFrontEnd>,
    /// The supervisor of the sub-session envelope: bound at launch.
    pub sub_session_supervisor: Option<SubSessionSupervisor>,
    /// The execution profile the launch names and its explicit overrides: the
    /// launch's selection, which admission resolves together with the inline
    /// fields. Neither a profile field nor launch input proper; carried so a
    /// rebuilt request names what the original named.
    pub execution_profile: Option<LaunchExecutionProfile>,
    /// The per-task tool allow-list (`CreateTaskRequest::allowed_tools`).
    ///
    /// Launch input rather than a profile field, like `llm_provider`: it is
    /// the dispatcher's statement of what this one launch may do, sent with
    /// every launch, and a profile cannot widen it. Carried here so a request
    /// rebuilt from its contract keeps it; dropping it would hand the agent
    /// every tool of its CLI while the caller believed it had bounded them.
    pub allowed_tools: Option<Vec<String>>,
    /// What completes the task's sessions
    /// (`CreateTaskRequest::completion_criteria`,
    /// `specs/Task-Completion-Criteria.md`).
    ///
    /// Launch input rather than a profile field: the task creator's statement
    /// of what "done" means for this one task, decided when it starts the task
    /// (TCC-AREQ1). Carried so a request rebuilt from its contract keeps it;
    /// dropping it would settle the task's sessions as if none were declared.
    pub completion_criteria: Option<ah_rest_api_contract::CompletionCriteria>,
    /// The inline sandbox's read-only carve-outs (`sandbox.ro-paths`).
    ///
    /// Launch input rather than a profile field: below a hidden path a
    /// read-only carve-out re-exposes what the hiding covered, so it is a
    /// per-launch setting and deliberately not a configuration or profile key
    /// (`ah_config_types::sandbox::SandboxConfig::ro_paths`). Left in the
    /// anonymous profile it would fail the profile schema and refuse every
    /// task that names one; carried here, the rebuilt request keeps it.
    pub sandbox_ro_paths: Vec<String>,
    /// Who answers a blocking question whose category the Manager may
    /// auto-answer (the Manager block's `questionAutomation`,
    /// `CreateTaskRequest::manager`). `None` is the default, `manager`.
    ///
    /// Launch input rather than a profile field: the profile schema carries
    /// only the block's categories (`auto-answer`). Carried so a request
    /// rebuilt from its contract keeps it; dropping it created an
    /// `oracle-consensus` task as a `manager` one, whose clarifying questions
    /// then wait in the human Inbox.
    pub question_automation: Option<QuestionAutomationMode>,
    /// When the Manager evaluates a waiting item (the Manager block's
    /// `autoAnswerTiming`, `specs/Inbox-Prioritization.md` §
    /// "Deadline-anchored timing"). `None` is the default, `elapsed`.
    ///
    /// Launch input for the same reason as
    /// [`question_automation`](Self::question_automation); dropping it
    /// evaluated a `cache-deadline` or `earliest` task on the elapsed
    /// schedule.
    pub auto_answer_timing: Option<AutoAnswerTiming>,
}

/// A launch split into its anonymous profile and caller-owned input.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedTaskLaunch {
    /// The anonymous profile.
    pub profile: AnonymousProfile,
    /// The caller-owned input.
    pub input: TaskLaunchInput,
}

fn to_object<T: Serialize>(value: &T) -> Map<String, Value> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn from_object<T: DeserializeOwned>(
    field: &str,
    rest_name: &str,
    object: &Map<String, Value>,
) -> Result<T, FieldDiagnostic> {
    serde_json::from_value(Value::Object(object.clone())).map_err(|_| {
        FieldDiagnostic::error(
            field,
            DiagnosticCode::SchemaViolation,
            format!("does not match the REST {rest_name} object"),
            Vec::new(),
        )
    })
}

fn default_repo() -> RepoConfig {
    RepoConfig {
        mode: RepoMode::None,
        url: None,
        branch: None,
        commit: None,
    }
}

fn default_runtime() -> RuntimeConfig {
    RuntimeConfig {
        runtime_type: RuntimeType::Local,
        devcontainer_path: None,
        resources: None,
    }
}

/// The `field` of a REST request, as an inline origin.
const REQUEST: &str = "CreateTaskRequest";

/// Split a `CreateTaskRequest` into its anonymous profile and caller-owned
/// input.
///
/// A multi-tenant tenant may not send `sub_session_launch`: the envelope is an
/// operator launch decision, refused here as it is by task creation.
pub fn normalize_create_task_request(
    request: &CreateTaskRequest,
    tenancy: Tenancy,
) -> Result<NormalizedTaskLaunch, Vec<FieldDiagnostic>> {
    // Exhaustive on purpose: a field added to the request does not compile
    // until it is classified as a profile field or caller-owned input.
    let CreateTaskRequest {
        budget,
        org_id,
        project_id,
        prompt,
        repo,
        runtime,
        workspace,
        workspace_path,
        working_copy_mode,
        sandbox,
        secret_shielding,
        sudo,
        agents,
        llm_provider,
        statistics,
        delivery,
        output,
        task_executor,
        manager,
        extensions: extras,
        labels,
        sub_session_launch,
        origin,
        webhooks,
        fleet,
        requires,
        from_snapshot,
        context_files,
        task_context_files,
        with_desktop,
        allow_desktop_sharing,
        parent_session_id,
        execution_profile,
        priority,
        origin_front_end,
        allowed_tools,
        completion_criteria,
    } = request;

    let mut diagnostics = Vec::new();
    let mut profile = AnonymousProfile::default();
    let body = &mut profile.body;
    let mut sources: Vec<(&str, &str)> = Vec::new();

    if let Some(budget) = budget {
        body.budget = Some(ProfileBudget {
            unit: match budget.unit {
                BudgetUnit::Tokens => ProfileBudgetUnit::Tokens,
                BudgetUnit::Usd => ProfileBudgetUnit::Usd,
            },
            total: budget.total,
        });
        sources.push(("budget", "budget"));
    }
    if *repo != default_repo() {
        body.repository_source = Some(to_object(repo));
        sources.push(("repository-source", "repo"));
    }
    if *runtime != default_runtime() {
        body.runtime = Some(to_object(runtime));
        sources.push(("runtime", "runtime"));
    }
    if let Some(workspace) = workspace {
        // Present-but-empty is a distinct request, so the preference list is
        // carried even when it is empty.
        body.workspace = workspace.id.clone();
        body.snapshot_preference = Some(workspace.snapshot_preference.clone());
        if workspace.id.is_some() {
            sources.push(("workspace", "workspace.id"));
        }
        sources.push(("snapshot-preference", "workspace.snapshotPreference"));
    }
    if let Some(path) = workspace_path {
        body.workspace_path = Some(path.clone());
        sources.push(("workspace-path", "workspace_path"));
    }
    if let Some(mode) = working_copy_mode {
        body.working_copy_mode = Some(mode.clone());
        sources.push(("working-copy-mode", "working_copy_mode"));
    }
    let mut sandbox_ro_paths = Vec::new();
    if let Some(sandbox) = sandbox {
        let mut rest = sandbox.clone();
        // Launch input, not a profile field (`TaskLaunchInput::sandbox_ro_paths`).
        sandbox_ro_paths = std::mem::take(&mut rest.ro_paths);
        match rest.profile.take() {
            Some(name) => {
                body.sandbox_profile = Some(name);
                sources.push(("sandbox-profile", "sandbox.profile"));
                if rest != Default::default() {
                    body.sandbox = Some(rest);
                    sources.push(("sandbox", "sandbox"));
                }
            }
            None => {
                body.sandbox = Some(rest);
                sources.push(("sandbox", "sandbox"));
            }
        }
    }
    if let Some(shielding) = secret_shielding {
        body.secret_shielding = Some(shielding.clone());
        sources.push(("secret-shielding", "secretShielding"));
    }
    if let Some(sudo) = sudo {
        body.sudo = Some(sudo.clone());
        sources.push(("sudo", "sudo"));
    }
    // `agents` is a required request field, and an empty list is how a
    // request says it names no agent (`ah exec` workflow tasks, a launch that
    // leaves the choice to its execution profile): no profile field.
    if !agents.is_empty() {
        body.agents = Some(agents.clone());
        sources.push(("agents", "agents"));
    }
    if let Some(delivery) = delivery {
        body.delivery = Some(ProfileDelivery {
            mode: match delivery.mode {
                DeliveryMode::Pr => ProfileDeliveryMode::Pr,
                DeliveryMode::Branch => ProfileDeliveryMode::Branch,
                DeliveryMode::Patch => ProfileDeliveryMode::Patch,
            },
            target_branch: delivery.target_branch.clone(),
        });
        sources.push(("delivery", "delivery"));
    }
    if let Some(executor) = task_executor {
        body.task_executor = Some(to_object(executor));
        sources.push(("task-executor", "taskExecutor"));
    }
    let mut question_automation = None;
    let mut auto_answer_timing = None;
    if let Some(manager) = manager {
        // Exhaustive like the request: a field added to the Manager block
        // does not compile until it is classified. Its question automation
        // and timing were added unclassified, and the rebuild dropped them.
        let ManagerRequest {
            auto_answer,
            question_automation: mode,
            auto_answer_timing: timing,
        } = manager;
        body.auto_answer = Some(
            auto_answer
                .iter()
                .filter_map(|category| serde_json::to_value(category).ok())
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect(),
        );
        sources.push(("auto-answer", "manager.autoAnswer"));
        // Launch input (`TaskLaunchInput::question_automation`).
        question_automation = *mode;
        auto_answer_timing = *timing;
    }
    if let Some(extras) = extras {
        body.extensions = Some(to_object(extras));
        sources.push(("extensions", "extensions"));
    }
    let mut supervisor = None;
    if let Some(envelope) = sub_session_launch {
        if tenancy == Tenancy::MultiTenant {
            diagnostics.push(FieldDiagnostic::error(
                "sub-sessions",
                DiagnosticCode::RefusedForTenant,
                "sub_session_launch is an operator launch decision and is not accepted from a \
                 tenant of a multi-tenant deployment",
                vec![FieldOrigin::Inline {
                    field: format!("{REQUEST}.sub_session_launch"),
                }],
            ));
        } else {
            let mut envelope = envelope.clone();
            supervisor = envelope.supervisor.take();
            body.sub_sessions = Some(to_object(&envelope));
            sources.push(("sub-sessions", "sub_session_launch"));
        }
    }
    if let Some(fleet) = fleet {
        let mut executor = body.executor.take().unwrap_or_default();
        let mut rest = fleet.clone();
        let required = std::mem::take(&mut rest.required_hosts);
        let optional = std::mem::take(&mut rest.optional_hosts);
        if !required.is_empty() {
            executor.required_hosts = Some(required);
            sources.push(("executor.required-hosts", "fleet.requiredHosts"));
        }
        if !optional.is_empty() {
            executor.optional_hosts = Some(optional);
            sources.push(("executor.optional-hosts", "fleet.optionalHosts"));
        }
        // The rest of the fleet object is implied by the hosts when it is the
        // default (what `ah task --executor` sends); otherwise, or when no
        // host is named, it is carried so the request round-trips.
        let hosts_named = executor.required_hosts.is_some() || executor.optional_hosts.is_some();
        if rest != FleetConfig::default() || !hosts_named {
            executor.fleet = Some(to_object(&rest));
            sources.push(("executor.fleet", "fleet"));
        }
        body.executor = Some(executor);
    }
    if !requires.is_empty() {
        let mut executor = body.executor.take().unwrap_or_default();
        executor.requires = Some(
            requires
                .iter()
                .filter_map(|feature| serde_json::to_value(feature).ok())
                .collect(),
        );
        body.executor = Some(executor);
        sources.push(("executor.requires", "requires"));
    }
    if let Some(starting_point) = from_snapshot {
        body.starting_point = Some(starting_point.clone());
        sources.push(("starting-point", "fromSnapshot"));
    }
    for (path, field) in sources {
        profile.set(path, &format!("{REQUEST}.{field}"));
    }
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    Ok(NormalizedTaskLaunch {
        profile,
        input: TaskLaunchInput {
            prompt: prompt.clone(),
            org_id: org_id.clone(),
            project_id: project_id.clone(),
            labels: labels.clone(),
            origin: origin.clone(),
            webhooks: webhooks.clone(),
            output: *output,
            statistics: statistics.clone(),
            llm_provider: llm_provider.clone(),
            context_files: context_files.clone(),
            task_context_files: task_context_files.clone(),
            with_desktop: with_desktop.clone(),
            allow_desktop_sharing: *allow_desktop_sharing,
            parent_session_id: parent_session_id.clone(),
            priority: *priority,
            origin_front_end: origin_front_end.clone(),
            sub_session_supervisor: supervisor,
            execution_profile: execution_profile.clone(),
            allowed_tools: allowed_tools.clone(),
            completion_criteria: completion_criteria.clone(),
            sandbox_ro_paths,
            question_automation,
            auto_answer_timing,
        },
    })
}

/// The agent selection of a profile: `agents`, or the `agent`/`model`
/// shorthand (`agent = "claude"` or `"claude@1.2"`). A profile that names
/// neither selects no agent — the REST request's empty `agents` list, which
/// task creation answers with its own defaults or refuses.
///
/// The shorthand selects exactly one agent. It is `<software>` or
/// `<software>@<version>`, and it expands to the flat configuration shape of
/// a single [`AgentChoice`] (`{ software, version, model }`), whose
/// deserializer resolves the software's spelling and supplies the defaults:
/// version `latest`, one instance, and the agent's own default model when
/// `model` is unset.
pub fn agent_selection(
    profile: &ExecutionProfileBody,
) -> Result<Vec<AgentChoice>, FieldDiagnostic> {
    if let Some(agents) = &profile.agents {
        return Ok(agents.clone());
    }
    let Some(agent) = &profile.agent else {
        return Ok(Vec::new());
    };
    let (software, version) = match agent.split_once('@') {
        Some((software, version)) => (software, Some(version)),
        None => (agent.as_str(), None),
    };
    // Both parts named, and one `@` only: an empty version would launch the
    // agent at no version at all.
    if software.is_empty()
        || version.is_some_and(|version| version.is_empty() || version.contains('@'))
    {
        return Err(FieldDiagnostic::error(
            "agent",
            DiagnosticCode::InvalidValue,
            "must be <software> or <software>@<version>",
            Vec::new(),
        ));
    }
    let mut flat = serde_json::json!({
        "software": software,
        "model": profile.model.clone().unwrap_or_default(),
    });
    if let Some(version) = version {
        flat["version"] = Value::String(version.to_string());
    }
    // One choice, carried as the request's list of one. Read as the list
    // itself, the object never parsed and every shorthand was refused.
    serde_json::from_value::<AgentChoice>(flat)
        .map(|choice| vec![choice])
        .map_err(|_| {
            FieldDiagnostic::error(
                "agent",
                DiagnosticCode::InvalidValue,
                format!("{software} is not an agent this build knows"),
                Vec::new(),
            )
        })
}

/// Rebuild a `CreateTaskRequest` from a resolved profile and the caller-owned
/// input: the inverse of [`normalize_create_task_request`].
pub fn launch_request(
    profile: &ExecutionProfileBody,
    input: &TaskLaunchInput,
) -> Result<CreateTaskRequest, Vec<FieldDiagnostic>> {
    let mut diagnostics = Vec::new();
    let d = &mut diagnostics;

    let repo = match &profile.repository_source {
        Some(object) => keep(
            d,
            from_object::<RepoConfig>("repository-source", "repo", object),
        )
        .unwrap_or_else(default_repo),
        None => default_repo(),
    };
    let runtime = match &profile.runtime {
        Some(object) => keep(
            d,
            from_object::<RuntimeConfig>("runtime", "runtime", object),
        )
        .unwrap_or_else(default_runtime),
        None => default_runtime(),
    };
    let workspace =
        (profile.workspace.is_some() || profile.snapshot_preference.is_some()).then(|| {
            WorkspaceConfig {
                id: profile.workspace.clone(),
                snapshot_preference: profile.snapshot_preference.clone().unwrap_or_default(),
            }
        });
    let mut sandbox = (profile.sandbox.is_some() || profile.sandbox_profile.is_some()).then(|| {
        let mut sandbox = profile.sandbox.clone().unwrap_or_default();
        sandbox.profile = profile.sandbox_profile.clone();
        sandbox
    });
    // The launch's own read-only carve-outs, never a profile's
    // (`TaskLaunchInput::sandbox_ro_paths`).
    if !input.sandbox_ro_paths.is_empty() {
        sandbox.get_or_insert_with(Default::default).ro_paths = input.sandbox_ro_paths.clone();
    }
    let agents = keep(d, agent_selection(profile)).unwrap_or_default();
    let delivery = match &profile.delivery {
        None => None,
        Some(delivery) => match delivery.mode {
            ProfileDeliveryMode::Pr => Some(DeliveryConfig {
                mode: DeliveryMode::Pr,
                target_branch: delivery.target_branch.clone(),
            }),
            ProfileDeliveryMode::Branch => Some(DeliveryConfig {
                mode: DeliveryMode::Branch,
                target_branch: delivery.target_branch.clone(),
            }),
            ProfileDeliveryMode::Patch => Some(DeliveryConfig {
                mode: DeliveryMode::Patch,
                target_branch: delivery.target_branch.clone(),
            }),
            // The REST task API delivers metadata commits when no forge
            // delivery is named: the default since task files were retired.
            ProfileDeliveryMode::MetadataCommits if delivery.target_branch.is_none() => None,
            ProfileDeliveryMode::MetadataCommits => {
                keep::<()>(
                    d,
                    Err(FieldDiagnostic::error(
                        "delivery.target-branch",
                        DiagnosticCode::InvalidValue,
                        "a target branch applies to pr and branch delivery only",
                        Vec::new(),
                    )),
                );
                None
            }
            ProfileDeliveryMode::NotifyOnly => {
                keep::<()>(
                    d,
                    Err(FieldDiagnostic::error(
                        "delivery.mode",
                        DiagnosticCode::InvalidValue,
                        "notify-only is a local launcher delivery; the REST task API delivers \
                     metadata commits or a forge delivery",
                        Vec::new(),
                    )),
                );
                None
            }
        },
    };
    let task_executor = profile.task_executor.as_ref().and_then(|object| {
        keep(
            d,
            from_object::<TaskExecutorRequest>("task-executor", "taskExecutor", object),
        )
    });
    // The Manager block: the profile's `auto-answer` categories and the
    // caller's question automation and timing (`TaskLaunchInput`). It is
    // rebuilt when either side sets something, so neither drops the other;
    // unset settings stay unset, which the server reads as their defaults.
    let manager = (profile.auto_answer.is_some()
        || input.question_automation.is_some()
        || input.auto_answer_timing.is_some())
    .then(|| ManagerRequest {
        auto_answer: profile
            .auto_answer
            .iter()
            .flatten()
            .filter_map(|name| {
                keep(
                    d,
                    serde_json::from_value::<AutoAnswerCategory>(Value::String(name.clone()))
                        .map_err(|_| {
                            FieldDiagnostic::error(
                                "auto-answer",
                                DiagnosticCode::InvalidValue,
                                format!("{name} is not an auto-answer category"),
                                Vec::new(),
                            )
                        }),
                )
            })
            .collect(),
        question_automation: input.question_automation,
        auto_answer_timing: input.auto_answer_timing,
    });
    let extras = profile.extensions.as_ref().and_then(|object| {
        keep(
            d,
            from_object::<ExtensionsRequest>("extensions", "extensions", object),
        )
    });
    let sub_session_launch = profile.sub_sessions.as_ref().and_then(|object| {
        keep(
            d,
            from_object::<SubSessionLaunchEnvelope>("sub-sessions", "sub_session_launch", object),
        )
        .map(|mut envelope| {
            envelope.supervisor = input.sub_session_supervisor.clone();
            envelope
        })
    });
    let executor = profile.executor.clone().unwrap_or_default();
    let fleet = executor_fleet(&executor, d);
    let requires: Vec<RequiredFeature> = executor
        .requires
        .iter()
        .flatten()
        .filter_map(|value| {
            keep(
                d,
                serde_json::from_value(value.clone()).map_err(|_| {
                    FieldDiagnostic::error(
                        "executor.requires",
                        DiagnosticCode::SchemaViolation,
                        "entries must be executor feature requirements",
                        Vec::new(),
                    )
                }),
            )
        })
        .collect();
    let budget = profile.budget.map(|budget| TaskBudget {
        unit: match budget.unit {
            ProfileBudgetUnit::Tokens => BudgetUnit::Tokens,
            ProfileBudgetUnit::Usd => BudgetUnit::Usd,
        },
        total: budget.total,
    });

    let request = CreateTaskRequest {
        budget,
        org_id: input.org_id.clone(),
        project_id: input.project_id.clone(),
        prompt: input.prompt.clone(),
        repo,
        runtime,
        workspace,
        workspace_path: profile.workspace_path.clone(),
        working_copy_mode: profile.working_copy_mode.clone(),
        sandbox,
        secret_shielding: profile.secret_shielding.clone(),
        sudo: profile.sudo.clone(),
        agents,
        llm_provider: input.llm_provider.clone(),
        statistics: input.statistics.clone(),
        delivery,
        output: input.output,
        task_executor,
        manager,
        extensions: extras,
        labels: input.labels.clone(),
        sub_session_launch,
        origin: input.origin.clone(),
        webhooks: input.webhooks.clone(),
        fleet,
        requires,
        from_snapshot: profile.starting_point.clone(),
        context_files: input.context_files.clone(),
        task_context_files: input.task_context_files.clone(),
        with_desktop: input.with_desktop.clone(),
        allow_desktop_sharing: input.allow_desktop_sharing,
        parent_session_id: input.parent_session_id.clone(),
        execution_profile: input.execution_profile.clone(),
        priority: input.priority,
        origin_front_end: input.origin_front_end.clone(),
        allowed_tools: input.allowed_tools.clone(),
        completion_criteria: input.completion_criteria.clone(),
    };
    if diagnostics.is_empty() {
        Ok(request)
    } else {
        Err(diagnostics)
    }
}

/// Keep a value, or record why it is missing.
fn keep<T>(
    diagnostics: &mut Vec<FieldDiagnostic>,
    result: Result<T, FieldDiagnostic>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(diagnostic) => {
            diagnostics.push(diagnostic);
            None
        }
    }
}

fn executor_fleet(executor: &ProfileExecutor, d: &mut Vec<FieldDiagnostic>) -> Option<FleetConfig> {
    let named = executor.required_hosts.is_some() || executor.optional_hosts.is_some();
    if executor.fleet.is_none() && !named {
        return None;
    }
    let mut fleet = match &executor.fleet {
        Some(object) => keep(
            d,
            from_object::<FleetConfig>("executor.fleet", "fleet", object),
        )?,
        None => FleetConfig::default(),
    };
    fleet.required_hosts = executor.required_hosts.clone().unwrap_or_default();
    fleet.optional_hosts = executor.optional_hosts.clone().unwrap_or_default();
    Some(fleet)
}

// ---------------------------------------------------------------------------
// Scheduled tasks
// ---------------------------------------------------------------------------

/// The caller-owned part of a scheduled task's target.
#[derive(Clone, Debug, PartialEq)]
pub enum ScheduledLaunchInput {
    /// A task fire: the caller-owned fields of its payload.
    Task(Box<TaskLaunchInput>),
    /// A synthetic inbound to a delegated agent. Its execution settings are
    /// the delegated agent's; the payload is caller-owned.
    DelegatedAgentInbound {
        /// The agent.
        agent_id: String,
        /// The scope key.
        scope_key: String,
        /// The inbound payload.
        inbound_payload_json: Value,
    },
}

/// Split a scheduled task's target and `timeout_secs` (which `max-runtime`
/// subsumes).
pub fn normalize_scheduled_task(
    target: &ScheduledTaskSpec,
    timeout_secs: Option<u32>,
    tenancy: Tenancy,
) -> Result<(AnonymousProfile, ScheduledLaunchInput), Vec<FieldDiagnostic>> {
    let (mut profile, input) = match target {
        ScheduledTaskSpec::Task { task_payload_json } => {
            let request: CreateTaskRequest = serde_json::from_value(task_payload_json.clone())
                .map_err(|_| {
                    vec![FieldDiagnostic::error(
                        "task_payload_json",
                        DiagnosticCode::SchemaViolation,
                        "the scheduled task payload is not a CreateTaskRequest",
                        Vec::new(),
                    )]
                })?;
            let normalized = normalize_create_task_request(&request, tenancy)?;
            (
                normalized.profile,
                ScheduledLaunchInput::Task(Box::new(normalized.input)),
            )
        }
        ScheduledTaskSpec::DelegatedAgentInbound {
            agent_id,
            scope_key,
            inbound_payload_json,
        } => (
            AnonymousProfile::default(),
            ScheduledLaunchInput::DelegatedAgentInbound {
                agent_id: agent_id.clone(),
                scope_key: scope_key.clone(),
                inbound_payload_json: inbound_payload_json.clone(),
            },
        ),
    };
    if let Some(seconds) = timeout_secs {
        if seconds == 0 {
            return Err(vec![FieldDiagnostic::error(
                "max-runtime",
                DiagnosticCode::InvalidValue,
                "timeout_secs must be positive",
                Vec::new(),
            )]);
        }
        profile.body.max_runtime = Some(render_max_runtime(u64::from(seconds)));
        profile.set("max-runtime", "ScheduledTask.timeout_secs");
    }
    Ok((profile, input))
}

/// Rebuild a scheduled task's target and `timeout_secs`.
pub fn scheduled_launch(
    profile: &ExecutionProfileBody,
    input: &ScheduledLaunchInput,
) -> Result<(ScheduledTaskSpec, Option<u32>), Vec<FieldDiagnostic>> {
    let timeout = match &profile.max_runtime {
        None => None,
        Some(text) => {
            let seconds = parse_max_runtime(text).map_err(|message| {
                vec![FieldDiagnostic::error(
                    "max-runtime",
                    DiagnosticCode::InvalidValue,
                    message,
                    Vec::new(),
                )]
            })?;
            Some(u32::try_from(seconds).map_err(|_| {
                vec![FieldDiagnostic::error(
                    "max-runtime",
                    DiagnosticCode::InvalidValue,
                    "is longer than a scheduled task's timeout can express",
                    Vec::new(),
                )]
            })?)
        }
    };
    let target = match input {
        ScheduledLaunchInput::Task(input) => {
            let request = launch_request(profile, input)?;
            ScheduledTaskSpec::Task {
                task_payload_json: serde_json::to_value(&request).map_err(|_| {
                    vec![FieldDiagnostic::error(
                        "task_payload_json",
                        DiagnosticCode::InvalidValue,
                        "the request does not serialize",
                        Vec::new(),
                    )]
                })?,
            }
        }
        ScheduledLaunchInput::DelegatedAgentInbound {
            agent_id,
            scope_key,
            inbound_payload_json,
        } => ScheduledTaskSpec::DelegatedAgentInbound {
            agent_id: agent_id.clone(),
            scope_key: scope_key.clone(),
            inbound_payload_json: inbound_payload_json.clone(),
        },
    };
    Ok((target, timeout))
}

// ---------------------------------------------------------------------------
// Delegated agents
// ---------------------------------------------------------------------------

/// Split a delegated agent's execution settings (workspace, sandbox profile,
/// workspace template, tool scope, sandbox relaxations) into an anonymous
/// profile. Its template, owner, monthly cost budget and session concurrency
/// stay with the agent (`specs/Execution-Profiles.md` § "Caller adapters").
pub fn normalize_delegated_agent(agent: &DelegatedAgent) -> AnonymousProfile {
    let mut profile = AnonymousProfile::default();
    let body = &mut profile.body;
    body.workspace = Some(agent.workspace_id.clone());
    body.sandbox_profile = Some(agent.sandbox_profile_id.clone());
    body.workspace_template = Some(agent.workspace_template_id.clone());
    body.tools = Some(ProfileTools {
        adapter_installs: Some(agent.ampa_adapter_installs.clone()),
        per_adapter: Some(agent.custom_tools_per_adapter.clone()),
        network_agnostic: Some(agent.network_agnostic_tools.clone()),
        external_mcp: Some(agent.external_mcp_tools.clone()),
    });
    body.allow_lower_tier_sandbox = Some(agent.allow_lower_tier_sandbox);
    body.allow_wildcard_egress = Some(agent.allow_wildcard_egress);
    for (path, field) in [
        ("workspace", "workspace_id"),
        ("sandbox-profile", "sandbox_profile_id"),
        ("workspace-template", "workspace_template_id"),
        ("tools.adapter-installs", "ampa_adapter_installs"),
        ("tools.per-adapter", "custom_tools_per_adapter"),
        ("tools.network-agnostic", "network_agnostic_tools"),
        ("tools.external-mcp", "external_mcp_tools"),
        ("allow-lower-tier-sandbox", "allow_lower_tier_sandbox"),
        ("allow-wildcard-egress", "allow_wildcard_egress"),
    ] {
        profile.set(path, &format!("DelegatedAgent.{field}"));
    }
    profile
}

/// Apply a resolved profile to a delegated agent: every execution setting the
/// profile resolves replaces the agent's; the rest of the agent is unchanged.
pub fn apply_to_delegated_agent(
    profile: &ExecutionProfileBody,
    agent: &DelegatedAgent,
) -> DelegatedAgent {
    let mut out = agent.clone();
    if let Some(workspace) = &profile.workspace {
        out.workspace_id = workspace.clone();
    }
    if let Some(sandbox) = &profile.sandbox_profile {
        out.sandbox_profile_id = sandbox.clone();
    }
    if let Some(template) = &profile.workspace_template {
        out.workspace_template_id = template.clone();
    }
    if let Some(tools) = &profile.tools {
        if let Some(installs) = &tools.adapter_installs {
            out.ampa_adapter_installs = installs.clone();
        }
        if let Some(per_adapter) = &tools.per_adapter {
            out.custom_tools_per_adapter = per_adapter.clone();
        }
        if let Some(tools) = &tools.network_agnostic {
            out.network_agnostic_tools = tools.clone();
        }
        if let Some(tools) = &tools.external_mcp {
            out.external_mcp_tools = tools.clone();
        }
    }
    if let Some(flag) = profile.allow_lower_tier_sandbox {
        out.allow_lower_tier_sandbox = flag;
    }
    if let Some(flag) = profile.allow_wildcard_egress {
        out.allow_wildcard_egress = flag;
    }
    out
}

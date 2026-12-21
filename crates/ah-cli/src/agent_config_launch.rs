// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared Agent Configuration at launch (SAC-M2;
//! `specs/Shared-Agent-Configuration/README.md` § "Delivery" and § "Capability
//! facets and the launch report"; `specs/CLI/agent-config.md`).
//!
//! The translation itself is `ah_agents::agent_config`'s. This module is the
//! wiring a launch and `ah agent-config preview` share:
//!
//! - [`plan_launch`] resolves the task's `[agent-config]` section with the
//!   consent the store records (`crate::agent_config_consent`), hands it and
//!   the task's enabled Extensions to the translator, and answers the consent
//!   questions only a launch can ask (a `prompt-file` template read now);
//! - [`apply_to_launch`] prints the report when asked, records it with the
//!   session, fails the launch for an undeliverable `required = true` item
//!   **before the agent starts**, and otherwise writes the planned files and
//!   adds rule 1's launch arguments, returning the guard that removes them
//!   when the session ends;
//! - [`AgentConfigArgs`] is `ah agent-config preview`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ah_agents::AgentLaunchConfig;
use ah_agents::agent_config::delivery::{
    AgentHome, DeliveredAgentConfig, DeliveryContext, DeliveryPlan,
};
use ah_agents::agent_config::hooks::HookRuntime;
use ah_agents::agent_config::report::{LaunchReport, ReportResult};
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, ExtensionInput, TargetAgent};
use ah_config_types::agent_config::{ConsentLookup, ConsentQuery};
use ah_config_types::policy_floor::{ConfigScopeTier, SessionPolicy};
use ah_domain_types::AgentSoftware;
use anyhow::Context as _;

use crate::agent::extensions_launch::ResolvedExtension;
use crate::agent::start;
use crate::agent_config_consent::ConsentTerms;

/// The name of the launch report file in the session's recording directory.
pub const LAUNCH_REPORT_FILE_NAME: &str = "agent-config-report.json";

/// The tool execution id of the `log` session event that carries the launch
/// report (`specs/Shared-Agent-Configuration/README.md` § "Capability facets
/// and the launch report").
pub const LAUNCH_REPORT_EVENT_ID: &str = "ah-agent-config-report";

/// Answers consent questions from a fixed set and records each question, so a
/// first planning pass learns which values only a launch can classify.
#[derive(Default)]
struct RecordingConsent {
    answers: HashSet<ConsentQuery>,
    asked: RefCell<Vec<ConsentQuery>>,
}

impl ConsentLookup for RecordingConsent {
    fn is_consented(&self, query: &ConsentQuery) -> bool {
        self.asked.borrow_mut().push(query.clone());
        self.answers.contains(query)
    }
}

/// A directory for this session's rule-1 artifacts:
/// `<AH_HOME>/agent-config/sessions/<unique>`. Not created here.
pub fn session_dir(state_root: &Path) -> PathBuf {
    state_root
        .join("agent-config")
        .join("sessions")
        .join(uuid::Uuid::new_v4().to_string())
}

/// Plan the Shared Agent Configuration of a launch of `target`, writing
/// nothing: resolve the section over `layers` with the consent `db` records,
/// translate it and the Extensions' pieces, and answer the consent questions
/// planning raised.
// Each argument is one independent input of the plan (what is configured,
// for which agent, where, under which policy and consent store, what the
// launch knows, and the terms of a consent, with how hooks run); bundling them into a struct used nowhere
// else would only rename the list.
#[allow(clippy::too_many_arguments)]
pub async fn plan_launch(
    layers: &[ah_config_types::sandbox_profiles::ConfigLayerView],
    extensions: &[ResolvedExtension],
    target: &TargetAgent,
    context: &DeliveryContext,
    session: SessionPolicy,
    db: Option<&ah_local_db::Database>,
    launch: &ah_agents::agent_config::LaunchFacts,
    terms: &ConsentTerms<'_>,
) -> PlannedLaunch {
    let resolution =
        crate::agent_config_consent::resolve_with_store(layers, session, db, terms).await;
    let hook_runtime = terms.hook_runtime();
    let extension_inputs: Vec<ExtensionInput<'_>> = extensions
        .iter()
        .map(|item| ExtensionInput {
            name: item.extra.name(),
            dir: &item.dir,
            manifest: &item.extra.manifest,
        })
        .collect();
    let first_consent = RecordingConsent::default();
    let first = ah_agents::agent_config::plan_for_launch(
        &AgentConfigInputs {
            resolution: &resolution,
            extensions: extension_inputs.clone(),
            consent: &first_consent,
            hook_runtime: hook_runtime.clone(),
        },
        target,
        context,
        launch,
    );
    let mut pending: Vec<ConsentQuery> = resolution.pending_consent().cloned().collect();
    let asked = first_consent.asked.take();
    if asked.is_empty() {
        return PlannedLaunch {
            plan: first,
            pending_consent: pending,
        };
    }
    let answers = crate::agent_config_consent::consented(db, &asked, terms).await;
    pending.extend(asked.into_iter().filter(|query| !answers.contains(query)));
    pending.sort();
    pending.dedup();
    let plan = ah_agents::agent_config::plan_for_launch(
        &AgentConfigInputs {
            resolution: &resolution,
            extensions: extension_inputs,
            consent: &answers,
            hook_runtime: hook_runtime.clone(),
        },
        target,
        context,
        launch,
    );
    PlannedLaunch {
        plan,
        pending_consent: pending,
    }
}

/// A plan and the consent questions it left unanswered (values withheld until
/// the user consents).
pub struct PlannedLaunch {
    /// The plan.
    pub plan: AgentConfigPlan,
    /// The withheld values' consent questions.
    pub pending_consent: Vec<ConsentQuery>,
}

/// The launch's view of the report: a remote executor delivers nothing yet,
/// so every line that would have reached the agent says so instead.
pub fn for_remote_executor(mut report: LaunchReport) -> LaunchReport {
    for line in &mut report.lines {
        if line.result.reached_agent() {
            line.result = ReportResult::Unsupported;
            line.native_name = None;
            line.detail = "remote executor: agent-config delivery inside the executor is not \
                           implemented yet"
                .to_string();
        }
    }
    report
}

/// The error a launch fails with when a `required = true` item cannot be
/// delivered; the report is in the message.
pub fn required_failure(report: &LaunchReport) -> Option<anyhow::Error> {
    let failures = report.launch_failures();
    if failures.is_empty() {
        return None;
    }
    let names: Vec<String> =
        failures.iter().map(|line| format!("{} {}", line.kind, line.name)).collect();
    Some(anyhow::anyhow!(
        "refusing to launch {}: required agent-config item(s) cannot be delivered: {}\n{}",
        report.agent,
        names.join(", "),
        report.render_text()
    ))
}

/// The consent store, opened only when a repository or workspace layer sets
/// `[agent-config]` — the only layers whose values need consent — so a launch
/// with user-only configuration never touches the daemon database.
async fn open_consent_store_if_needed(
    layers: &[ah_config_types::sandbox_profiles::ConfigLayerView],
) -> Option<ah_local_db::Database> {
    let needs_consent = layers.iter().any(|layer| {
        layer.scope.tier == ah_config_types::policy_floor::ConfigScopeTier::Untrusted
            && layer
                .document
                .get(ah_config_types::agent_config::AGENT_CONFIG_SECTION)
                .is_some()
    });
    if !needs_consent {
        return None;
    }
    ah_local_db::Database::open_daemon_default().await.ok()
}

/// What a launch keeps until the session ends: the delivered files, removed
/// when it drops.
pub struct AgentConfigSessionGuard {
    delivered: DeliveredAgentConfig,
}

impl AgentConfigSessionGuard {
    /// The session directory of the delivered files, if one was written.
    pub fn session_dir(&self) -> Option<&Path> {
        self.delivered.session_dir()
    }

    /// Remove the delivered files now (before an `exec` or `process::exit`
    /// that would skip `Drop`). Idempotent.
    pub fn teardown_now(&mut self) {
        self.delivered.teardown();
    }
}

/// What [`apply_to_launch`] leaves the launch: the guard of the delivered
/// files, and what the proxy the agent's traffic passes is to deliver.
#[derive(Default)]
pub struct AppliedAgentConfig {
    /// The delivered files, removed when the session ends; `None` when
    /// nothing was written.
    pub guard: Option<AgentConfigSessionGuard>,
    /// The report keys of the values for which the proxy turns Antigravity
    /// CLI's `enable-customization-kind-rule` on
    /// (`specs/Shared-Agent-Configuration/Proxy-Delivery.md` § "Antigravity
    /// CLI's experiment flag"); empty: no edit. The launch hands them to the
    /// capture wrapper as its `ProxyDeliverySpec`.
    pub experiment_flag: Vec<String>,
}

/// Write the report where the session's records live:
/// `<recordings root>/<session id>/agent-config-report.json`.
fn record_report(report: &LaunchReport, session_id: Option<&str>) {
    tracing::info!(
        target: "ah::agent::agent_config",
        report = %report.to_json(),
        "agent-config launch report"
    );
    let Some(session_id) = session_id else {
        return;
    };
    let Some(dir) = ah_core::session_report_file::session_artifacts_dir(session_id)
        .and_then(|artifacts| artifacts.parent().map(Path::to_path_buf))
    else {
        return;
    };
    let path = dir.join(LAUNCH_REPORT_FILE_NAME);
    let result = std::fs::create_dir_all(&dir).and_then(|()| {
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&report.to_json()).unwrap_or_default(),
        )
    });
    if let Err(error) = result {
        tracing::warn!(
            target: "ah::agent::agent_config",
            path = %path.display(),
            %error,
            "could not record the agent-config launch report with the session"
        );
    }
}

/// Carry the report in the session's events: one `info` `log` event with
/// tool execution id [`LAUNCH_REPORT_EVENT_ID`] whose message is the report's
/// text, sent over the session's task manager socket. Best effort, like the
/// launch's other lifecycle events: a session whose channel is gone still has
/// the recorded file.
pub async fn emit_report_event(report: &LaunchReport, socket: &Path, session_id: &str) {
    if let Err(error) = crate::agent::start::emit_session_log_to_task_manager_socket(
        socket,
        session_id,
        report.render_text(),
        Some(LAUNCH_REPORT_EVENT_ID),
    )
    .await
    {
        tracing::warn!(
            target: "ah::agent::agent_config",
            socket = %socket.display(),
            session_id,
            %error,
            "could not send the agent-config launch report as a session event"
        );
    }
}

/// What [`apply_to_launch`] needs from the launch.
pub struct LaunchFacts<'a> {
    /// The agent and its probed version.
    pub target: TargetAgent,
    /// Whether the home is Agent Harbor-managed (`--home-isolation isolated`).
    pub managed_home: bool,
    /// Agent Harbor's state root (`AH_HOME`).
    pub state_root: PathBuf,
    /// The session id, when the launch has one.
    pub session_id: Option<&'a str>,
    /// The session's event channel, when the launch has one: its task manager
    /// socket and session id.
    pub event_channel: Option<(&'a Path, &'a str)>,
    /// `--show-agent-config`.
    pub show: bool,
    /// Whether the agent runs on a remote executor.
    pub remote: bool,
    /// Whether the launch may ask the user for consent on the terminal
    /// (interactive, with a terminal on standard input and standard error).
    pub may_prompt: bool,
    /// The configuration layers of the task.
    pub layers: &'a [ah_config_types::sandbox_profiles::ConfigLayerView],
    /// The task's enabled Extensions.
    pub extensions: &'a [ResolvedExtension],
    /// What a consent covers, with the `ah` hook registrations run and the
    /// command execution shells.
    pub consent_terms: ConsentTerms<'a>,
    /// The prompt the user gave a headless (one-shot) launch that composes
    /// its first turn from it, as given: its one turn is whatever the launch
    /// puts in front of it followed by this line
    /// ([`report_headless_command_prompt`]). `None` for an interactive
    /// launch, a continuation and a launch without a prompt.
    pub headless_launch_prompt: Option<&'a str>,
    /// The ah-lib overlay chain the task's trusted layers select: the model
    /// tiers read ah-lib's world data through it
    /// (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
    /// reasoning effort).
    pub world_data: ah_lib_loader::AhLib,
    /// Whether an LLM API proxy relays the agent's model traffic
    /// (`ah_agents::agent_config::LaunchFacts::proxy_in_path`).
    pub proxy_in_path: bool,
}

/// Shared Agent Configuration for one launch: plan, report, refuse a launch
/// with an undeliverable required item, deliver, and add rule 1's arguments,
/// variables and default model to `config`. Returns the guard that tears
/// delivery down when the session ends, and what the proxy is to deliver.
pub async fn apply_to_launch(
    facts: LaunchFacts<'_>,
    config: &mut AgentLaunchConfig,
) -> anyhow::Result<AppliedAgentConfig> {
    // Rule 2 writes only into a home Agent Harbor manages: `--home-isolation
    // isolated` AND a launch home that is not the caller's own (the adapters'
    // own test, `AgentLaunchConfig::uses_isolated_home`) AND an agent whose
    // process runs with that home. The GUI launchers reach the user's own
    // application, which reads the user's home whatever home the launch
    // names (`delivery::launch_home`, SAC-M9), so their files fall back to
    // the workspace.
    let home = ah_agents::agent_config::delivery::launch_home(
        facts.target.agent,
        facts.managed_home && config.uses_isolated_home(),
        config.home_dir.clone(),
        ah_core::resolve_real_user_home(),
    );
    let context = DeliveryContext {
        session_dir: session_dir(&facts.state_root),
        home,
        workspace: config.working_dir.clone(),
        first_turn: config.prompt.is_some(),
    };
    let db = open_consent_store_if_needed(facts.layers).await;
    let session = SessionPolicy::from_env();
    // What the launch tells the emitters: the model it names itself
    // (`--model`, a `default-agents` entry's `model`), so a configured default
    // model stays unused and the effort is clamped to it; and whether it
    // drives the agent over ACP on stdio, whose command takes fewer flags
    // (Session-Settings.md).
    let launch = ah_agents::agent_config::LaunchFacts {
        model: config.model.clone().filter(|model| !model.trim().is_empty()),
        acp_stdio: config.acp_stdio_command.is_some() || config.acp_binary.is_some(),
        // The launch's own approval posture (its unattended flag or tool
        // allow-list), which permission rules compose with (SAC-M6).
        launcher_approval: Some(ah_agents::agent_config::permissions::launcher_approval(
            facts.target.agent,
            config,
        )),
        // The variables the launch adds for the agent, over the inherited
        // environment: where the agent reads its own configuration from.
        env: config.env_vars.clone(),
        // A flag only one launch mode takes (`mcode exec --max-steps`) is
        // reported unsupported in the other; the value never changes.
        non_interactive: Some(config.output_config.non_interactive || !config.interactive),
        world_data: Some(facts.world_data.clone()),
        proxy_in_path: Some(facts.proxy_in_path),
        // The skills and MCP servers the launch hands the agent; the Cursor
        // launchers' are delivered here (SEC-914,
        // `ah_agents::agent_config::launch_pieces`).
        skills: config.skill_files.clone(),
        mcp_servers: config.mcp_servers.clone(),
    };
    let mut planned = plan_launch(
        facts.layers,
        facts.extensions,
        &facts.target,
        &context,
        session,
        db.as_ref(),
        &launch,
        &facts.consent_terms,
    )
    .await;
    // Consent at launch (README § Security): an interactive launch asks about
    // each withheld value, records the answers, and plans again; a
    // non-interactive one proceeds without them, reporting them withheld.
    if let (true, Some(db)) = (facts.may_prompt && !planned.pending_consent.is_empty(), &db) {
        let granted = crate::agent_config_consent::prompt_for_consent(
            &planned.pending_consent,
            db,
            &facts.consent_terms,
        )
        .await?;
        if granted > 0 {
            planned = plan_launch(
                facts.layers,
                facts.extensions,
                &facts.target,
                &context,
                session,
                Some(db),
                &launch,
                &facts.consent_terms,
            )
            .await;
        }
    }
    let plan = planned.plan;
    let mut report = if facts.remote {
        for_remote_executor(plan.report.clone())
    } else {
        plan.report.clone()
    };
    if let Some(typed) = facts.headless_launch_prompt {
        report_headless_command_prompt(
            &mut report,
            typed,
            config.prompt.as_deref(),
            plan.delivery.first_turn.is_some(),
        );
    }
    if report.is_empty() {
        return Ok(AppliedAgentConfig::default());
    }
    if facts.show {
        // `--show-agent-config` is the operator asking for the report on the
        // terminal (specs/CLI/agent-config.md), not a diagnostic.
        #[allow(clippy::disallowed_methods)]
        {
            eprint!("{}", report.render_text());
        }
    }
    record_report(&report, facts.session_id);
    if let Some((socket, session_id)) = facts.event_channel {
        emit_report_event(&report, socket, session_id).await;
    }
    if let Some(error) = required_failure(&report) {
        return Err(error);
    }
    // The proxy's part: a remote executor's agent passes no local proxy.
    let experiment_flag = if facts.remote {
        Vec::new()
    } else {
        plan.delivery.experiment_flag.clone()
    };
    if facts.remote || !plan.delivery.affects_launch() {
        return Ok(AppliedAgentConfig {
            guard: None,
            experiment_flag,
        });
    }
    let delivered = plan.deliver().context("delivering agent-config to the agent")?;
    config.agent_config_args.extend(plan.launch_args().iter().cloned());
    // Session settings (SAC-M7): variables of the agent process, and the
    // configured default model when the launch names none.
    config.env_vars.extend(plan.delivery.env.iter().cloned());
    if config.model.as_deref().is_none_or(|model| model.trim().is_empty()) {
        if let Some(model) = &plan.delivery.model {
            config.model = Some(model.clone());
        }
    }
    hand_text_to_launch(&plan.delivery, config);
    // SAC-M6: the permission values the adapter merges into its own
    // arguments and settings. Set only when a permission value reaches the
    // agent; a launch without one keeps `None` and today's flags.
    config.agent_config_permissions = plan.permissions().cloned();
    // Hook entries the adapter merges after Agent Harbor's own hooks
    // (`specs/Shared-Agent-Configuration/Hooks.md` § Native registration);
    // the session guard of a registration in a shared managed home is one
    // of the variables above.
    config.agent_config_hooks = plan.delivery.launch_hooks.clone();
    Ok(AppliedAgentConfig {
        guard: Some(AgentConfigSessionGuard { delivered }),
        experiment_flag,
    })
}

/// A command named by the launch prompt of a headless launch whose one turn
/// carries text in front of that line is `partial`, not `delivered`
/// (operator decision, 2026-12-09;
/// `specs/Shared-Agent-Configuration/Commands.md` "A command as the launch
/// prompt"). A headless launch has no running session for the recorder to
/// type the line into, so the line follows the session preamble (and any
/// other launch-time text) in the same turn, where an agent that recognises a
/// command only at the start of a turn does not expand it: the command is in
/// the agent, but the launch prompt does not run it.
///
/// `typed` is the prompt as the user gave it; the line names the command
/// whose `native_name` (`/review`, `/prompts:review`) is its first word.
/// `composed` is the first turn the launch built, and `first_turn_text`
/// whether the delivery plan prepends instructions to it as well. Text is in
/// front of the line when either holds: the composed turn is more than the
/// line, or the plan adds to it. An agent with a system-prompt channel
/// (`lite`, `full`) gets the system text there, so its composed turn is the
/// line alone and, with no first-turn instructions, its command stays
/// `delivered`: the line starts its turn and is expanded.
pub(crate) fn report_headless_command_prompt(
    report: &mut LaunchReport,
    typed: &str,
    composed: Option<&str>,
    first_turn_text: bool,
) {
    let line = typed.trim();
    let Some(word) = line.split_whitespace().next().filter(|word| word.starts_with('/')) else {
        return;
    };
    let in_front = first_turn_text || composed.is_some_and(|composed| composed.trim() != line);
    if !in_front {
        return;
    }
    for item in report.lines.iter_mut().filter(|item| {
        item.kind == "command"
            && item.result == ReportResult::Delivered
            && item.native_name.as_deref() == Some(word)
    }) {
        item.result = ReportResult::Partial;
        item.detail = format!(
            "the headless launch's prompt {word:?} follows Agent Harbor's session preamble in \
             its one turn, and an agent that recognises a command only at the start of a turn \
             does not expand it there"
        );
    }
}

/// Hand the plan's text to the launch: the text appended to the system
/// prompt (`lite`) and the text prepended to the initial user turn
/// (`specs/Shared-Agent-Configuration/Instructions-and-Rules.md` § Delivery).
///
/// A system prompt the launch already carries (a role prompt, in either
/// mode) keeps its mode and gains the text after its own; otherwise the text
/// becomes an appended (`lite`) system prompt. The planner prepends to the
/// first turn only when the launch has one, so a launch without a prompt
/// gets no first-turn text here.
fn hand_text_to_launch(plan: &DeliveryPlan, config: &mut AgentLaunchConfig) {
    if let Some(text) = &plan.system_prompt {
        match &mut config.system_prompt {
            Some(existing) => {
                existing.text.push_str("\n\n");
                existing.text.push_str(text);
            }
            None => {
                config.system_prompt = Some(ah_agents::traits::AgentSystemPrompt {
                    text: text.clone(),
                    append: true,
                });
            }
        }
    }
    if let (Some(text), Some(prompt)) = (&plan.first_turn, config.prompt.as_mut()) {
        *prompt = format!("{text}\n\n{prompt}");
    }
}

/// The pieces `config` and `extensions` hand this launch that only
/// agent-config delivers, each as an error names it: the launch's skills and
/// MCP servers for an agent whose launcher leaves them to agent-config (the
/// Cursor launchers, `ah_agents::agent_config::launch_pieces`; every other
/// launcher delivers its own), from any source (flags, Extensions, a task
/// handed over by the server), and every enabled Extension's agent-config
/// pieces (`[[commands]]`, `[[instructions]]`, `[[subagents]]`,
/// `[[hooks]]`), which nothing else delivers.
fn pieces_only_agent_config_delivers(
    agent: AgentSoftware,
    config: &AgentLaunchConfig,
    extensions: &[ResolvedExtension],
) -> Vec<String> {
    use ah_agents::agent_config::launch_pieces;

    let mut pieces = Vec::new();
    if launch_pieces::skill_sites(agent).is_some() && !config.skill_files.is_empty() {
        let names: Vec<&str> = config.skill_files.iter().map(|skill| skill.name.as_str()).collect();
        pieces.push(format!("the skills {}", names.join(", ")));
    }
    if launch_pieces::delivers_mcp_servers(agent) && !config.mcp_servers.is_empty() {
        let names: Vec<&str> =
            config.mcp_servers.iter().map(|server| server.name.as_str()).collect();
        pieces.push(format!("the MCP servers {}", names.join(", ")));
    }
    for extension in extensions {
        if extension.extra.manifest.agent_config_pieces().any() {
            pieces.push(format!(
                "the agent-config pieces of the Extension {}",
                extension.reference
            ));
        }
    }
    pieces
}

/// The configuration this launch's agent-config is planned from, given how
/// loading it went (`loaded`). When it did not load:
///
/// - a launch that carries pieces only agent-config delivers
///   ([`pieces_only_agent_config_delivers`]) is refused, with an error that
///   names those pieces and the load failure, so it never runs without
///   them unnoticed;
/// - any other launch goes on without agent-config, with a warning. Its
///   skills and MCP servers reach the agent through its own launcher, and
///   the launch reports the load failure where it reads the configuration
///   for its other settings.
fn configuration_for_agent_config(
    loaded: anyhow::Result<crate::config::ConfigResult>,
    agent: AgentSoftware,
    config: &AgentLaunchConfig,
    extensions: &[ResolvedExtension],
) -> anyhow::Result<Option<crate::config::ConfigResult>> {
    let error = match loaded {
        Ok(result) => return Ok(Some(result)),
        Err(error) => error,
    };
    let pieces = pieces_only_agent_config_delivers(agent, config, extensions);
    if !pieces.is_empty() {
        anyhow::bail!(
            "refusing to launch: the configuration did not load, so agent-config cannot deliver \
             {} to the agent: {error:#}",
            pieces.join("; ")
        );
    }
    tracing::warn!(
        target: "ah::agent::agent_config",
        error = %error,
        "configuration did not load; no agent-config is delivered"
    );
    Ok(None)
}

// ---------------------------------------------------------------------------
// The launch's entry point
// ---------------------------------------------------------------------------

impl start::AgentStartArgs {
    /// [`Self::apply_agent_config`], and hand its delivery guard to the
    /// launch's Extensions teardown guard (creating one when the launch has
    /// none) with [`ExtensionsTeardownGuard::hold_until_agent_exits`], so the
    /// launch never `exec`s the agent and the delivered files are removed
    /// after the agent exits
    /// (`specs/Shared-Agent-Configuration/README.md` § "Delivery").
    ///
    /// [`ExtensionsTeardownGuard::hold_until_agent_exits`]:
    ///     crate::agent::extensions_launch::ExtensionsTeardownGuard::hold_until_agent_exits
    pub(crate) async fn attach_agent_config(
        &self,
        agent_software: AgentSoftware,
        executor: &dyn ah_agents::AgentExecutor,
        extensions: &[ResolvedExtension],
        config: &mut AgentLaunchConfig,
        teardown: &mut Option<crate::agent::extensions_launch::ExtensionsTeardownGuard>,
    ) -> anyhow::Result<()> {
        if let Some(delivered) =
            self.apply_agent_config(agent_software, executor, extensions, config).await?
        {
            teardown
                .get_or_insert_with(|| {
                    crate::agent::extensions_launch::ExtensionsTeardownGuard::for_injected(
                        Vec::new(),
                    )
                })
                .hold_until_agent_exits(Box::new(delivered));
        }
        Ok(())
    }

    /// Shared Agent Configuration for this launch (SAC-M2): translate the
    /// task's `[agent-config]` section and the enabled Extensions' pieces for
    /// `agent_software`, print the launch report with `--show-agent-config`,
    /// record it with the session, refuse the launch when a `required = true`
    /// item cannot be delivered, and deliver the rest
    /// (`apply_to_launch`).
    ///
    /// Every local launch is planned, whether or not any layer has an
    /// `[agent-config]` section or an Extension contributes a piece: the
    /// default `agents-md = true` applies to it, and its report has the
    /// `agents-md` line (`specs/Shared-Agent-Configuration/README.md`
    /// § "Capability facets and the launch report"; SAC-AREQ6). Every other
    /// concept plans nothing without a section or a piece. A remote launch
    /// with neither is not planned: delivery inside a remote executor is not
    /// implemented, so it would only report that.
    pub(crate) async fn apply_agent_config(
        &self,
        agent_software: AgentSoftware,
        executor: &dyn ah_agents::AgentExecutor,
        extensions: &[crate::agent::extensions_launch::ResolvedExtension],
        config: &mut AgentLaunchConfig,
    ) -> anyhow::Result<Option<AgentConfigSessionGuard>> {
        use ah_agents::agent_config::TargetAgent;

        let repo_path = self.session_repo_root();
        // A configuration that did not load refuses a launch carrying
        // pieces only agent-config delivers; any other launch
        // goes on without agent-config, with a warning.
        let Some(config_result) = configuration_for_agent_config(
            crate::config::load_config(repo_path.as_deref(), None, None),
            agent_software,
            config,
            extensions,
        )?
        else {
            return Ok(None);
        };
        let has_pieces =
            extensions.iter().any(|item| item.extra.manifest.agent_config_pieces().any());
        let has_section = config_result.effective.layers().iter().any(|layer| {
            layer
                .document
                .get(ah_config_types::agent_config::AGENT_CONFIG_SECTION)
                .is_some()
        });
        if !has_pieces && !has_section && self.is_remote_executor_launch() {
            return Ok(None);
        }
        // Whether a proxy that can carry the proxy delivery relays the
        // agent's model traffic, as the launch decides it for the proxy's own
        // work: the `agents-md` chain takes its last resort without one
        // (Proxy-Delivery.md § Where proxy delivery ranks).
        let proxy_in_path = self.agent_config_proxy_in_path(agent_software);
        // A ZCode probe may open its GUI; its facet does not depend on the
        // version. The version the launch already probed (its notification
        // hook, its monitor bootstrap) is reused; one probed here is kept for
        // request capture, which would otherwise probe again.
        let known = config
            .notification_hook
            .as_ref()
            .map(|hook| hook.agent_version.clone())
            .or_else(|| {
                self.monitor_bootstrap.as_ref().map(|spec| Some(spec.agent_version.clone()))
            });
        let version = if agent_software == AgentSoftware::Zcode {
            None
        } else if let Some(known) = known {
            known
        } else {
            let probed =
                start::probe_agent_version(executor, start::AGENT_VERSION_PROBE_TIMEOUT).await;
            let _ = self.agent_config_probed_version.set(probed.clone());
            probed
        };
        let applied = apply_to_launch(
            LaunchFacts {
                target: TargetAgent::new(agent_software, version),
                managed_home: self.home_isolation.enabled(),
                state_root: start::ah_managed_state_root()?,
                session_id: self.session_id.as_deref(),
                event_channel: self.task_manager_socket.as_deref().zip(self.session_id.as_deref()),
                show: self.show_agent_config,
                remote: self.is_remote_executor_launch(),
                may_prompt: !self.non_interactive
                    && std::io::IsTerminal::is_terminal(&std::io::stdin())
                    && std::io::IsTerminal::is_terminal(&std::io::stderr()),
                layers: config_result.effective.layers(),
                extensions,
                consent_terms: ConsentTerms::of(&config_result)?,
                headless_launch_prompt: self.prompt.as_deref().filter(|_| {
                    self.launch_is_one_shot(agent_software) && self.composes_first_turn()
                }),
                world_data: crate::extensions_resolve::builtin_ah_lib(
                    &config_result.resolved_json,
                    &config_result.provenance,
                ),
                proxy_in_path,
            },
            config,
        )
        .await?;
        // Handed to the capture wrapper with the launch's
        // `ProxyDeliverySpec` (Proxy-Delivery.md § Start and lifecycle).
        if !applied.experiment_flag.is_empty() {
            let _ = self.agent_config_experiment_flag.set(applied.experiment_flag);
        }
        if let Some(dir) = applied.guard.as_ref().and_then(AgentConfigSessionGuard::session_dir) {
            let _ = self.agent_config_session_dir.set(dir.to_path_buf());
        }
        Ok(applied.guard)
    }
}

/// What hook registrations run: this `ah` (by absolute path, so the agent's
/// `PATH` does not decide it) and the command execution shells the loaded
/// configuration resolves for the hooks of each tier
/// ([`crate::config::command_shell_for`]), fixed into the session's snapshot at
/// launch.
///
/// # Errors
///
/// When a layer of the user or an administrator names no usable interpreter.
pub(crate) fn hook_runtime(config: &crate::config::ConfigResult) -> anyhow::Result<HookRuntime> {
    let shell_for = |tier| -> anyhow::Result<Vec<String>> {
        let shell =
            crate::config::command_shell_for(config, tier, SessionPolicy::from_env())?.shell;
        Ok(std::iter::once(shell.program())
            .chain(shell.args().iter().map(std::ffi::OsString::as_os_str))
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect())
    };
    Ok(HookRuntime {
        ah_program: ah_core::agent_executor::ah_full_path()
            .unwrap_or_else(|_| HookRuntime::default().ah_program),
        command_shell: shell_for(ConfigScopeTier::Untrusted)?,
        own_command_shell: shell_for(ConfigScopeTier::Configured)?,
    })
}

/// The enabled Extensions a launch of `agent` from `repo_root` would take,
/// for `ah agent-config preview`: the launch's own resolution
/// ([`AgentStartArgs::resolve_effective_extras`]) with no `--with`/`--without`.
fn preview_effective_extensions(
    agent: AgentSoftware,
    repo_root: Option<String>,
) -> anyhow::Result<Vec<crate::agent::extensions_launch::ResolvedExtension>> {
    use clap::Parser as _;

    #[derive(clap::Parser)]
    struct PreviewLaunch {
        #[command(flatten)]
        args: start::AgentStartArgs,
    }
    let mut argv = vec![
        "ah".to_string(),
        "--agent".to_string(),
        agent.cli_arg().to_string(),
    ];
    if let Some(root) = repo_root {
        argv.push("--cwd".to_string());
        argv.push(root);
    }
    let launch = PreviewLaunch::try_parse_from(argv)
        .map_err(|error| anyhow::anyhow!("preparing the preview's launch arguments: {error}"))?;
    Ok(launch
        .args
        .resolve_effective_extras()?
        .map(|(_, _, resolved, _)| resolved)
        .unwrap_or_default())
}

// ---------------------------------------------------------------------------
// `ah agent-config`
// ---------------------------------------------------------------------------

/// `ah agent-config`: what the `[agent-config]` section delivers to an agent.
#[derive(clap::Args, Clone, Debug)]
pub struct AgentConfigArgs {
    /// The subcommand.
    #[command(subcommand)]
    pub command: AgentConfigCommand,
}

/// `ah agent-config` subcommands.
#[derive(clap::Subcommand, Clone, Debug)]
pub enum AgentConfigCommand {
    /// Print the launch report for an agent without launching anything.
    Preview(PreviewArgs),
}

/// `ah agent-config preview`.
#[derive(clap::Args, Clone, Debug)]
pub struct PreviewArgs {
    /// The agent, as `ah <agent>` and `--agent` spell it (claude, codex,
    /// gemini, cursor-cli, …).
    #[arg(long)]
    pub agent: String,
    /// Report for this agent version instead of the installed one.
    #[arg(long = "agent-version")]
    pub agent_version: Option<String>,
    /// Whose home the launch would run the agent with (`isolated`, the
    /// default, or `host`), which decides the delivery locations.
    #[arg(long = "home-isolation", value_enum, default_value = "isolated")]
    pub home_isolation: crate::agent::start::HomeIsolationMode,
}

impl AgentConfigArgs {
    /// Run the subcommand. `repo`, `config_file` and `json` are `ah`'s global
    /// `--repo`, `--config` and `--json`.
    pub async fn run(
        &self,
        repo: Option<String>,
        config_file: Option<&str>,
        json: bool,
    ) -> anyhow::Result<()> {
        match &self.command {
            AgentConfigCommand::Preview(args) => args.run(repo, config_file, json).await,
        }
    }
}

impl PreviewArgs {
    async fn run(
        &self,
        repo: Option<String>,
        config_file: Option<&str>,
        json: bool,
    ) -> anyhow::Result<()> {
        let agent = AgentSoftware::from_str_flexible(&self.agent).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown agent '{}' (use an `ah <agent>` spelling)",
                self.agent
            )
        })?;
        let root = crate::config_commands::config_repo_root(repo.as_deref());
        let root_text = root.as_ref().map(|path| path.to_string_lossy().into_owned());
        let config = crate::config::load_config(root_text.as_deref(), config_file, None)?;
        let workspace = match &root {
            Some(root) => root.clone(),
            None => std::env::current_dir().context("reading the current directory")?,
        };
        let version = match &self.agent_version {
            Some(version) => Some(version.clone()),
            // A ZCode probe may open its GUI; never run one to preview.
            None if agent == AgentSoftware::Zcode => None,
            None => match crate::agent::start::local_agent_executor(agent) {
                Some(executor) => {
                    crate::agent::start::probe_agent_version(
                        executor.as_ref(),
                        crate::agent::start::AGENT_VERSION_PROBE_TIMEOUT,
                    )
                    .await
                }
                None => None,
            },
        };
        let state_root = crate::agent::start::ah_managed_state_root()?;
        // As a launch decides it (`apply_to_launch`): a GUI application runs
        // with the user's own home whatever the isolation.
        let home = if self.home_isolation.enabled()
            && ah_agents::agent_config::delivery::runs_with_launch_home(agent)
        {
            AgentHome::Managed(
                crate::agent::start::AgentStartArgs::managed_agent_home_path(&state_root, agent),
            )
        } else {
            AgentHome::Host(
                ah_core::resolve_real_user_home()
                    .ok_or_else(|| anyhow::anyhow!("could not determine the user's home"))?,
            )
        };
        let context = DeliveryContext {
            session_dir: session_dir(&state_root),
            home,
            workspace,
            // A preview shows a launch given a prompt: instructions that can
            // only travel in the first user turn are reported there.
            first_turn: true,
        };
        let extensions = preview_effective_extensions(agent, root_text)?;
        let db = open_consent_store_if_needed(config.effective.layers()).await;
        // No consent is asked for or recorded: a preview changes nothing.
        let plan = plan_launch(
            config.effective.layers(),
            &extensions,
            &TargetAgent::new(agent, version),
            &context,
            SessionPolicy::from_env(),
            db.as_ref(),
            // A preview names no model and is not an ACP launch; its model
            // tiers read the world data of the chain its layers select.
            &ah_agents::agent_config::LaunchFacts {
                world_data: Some(crate::extensions_resolve::builtin_ah_lib(
                    &config.resolved_json,
                    &config.provenance,
                )),
                ..Default::default()
            },
            &ConsentTerms::of(&config)?,
        )
        .await
        .plan;
        // The report is the command's output (specs/CLI/agent-config.md).
        #[allow(clippy::disallowed_methods)]
        if json {
            println!("{}", serde_json::to_string_pretty(&plan.report.to_json())?);
        } else {
            print!("{}", plan.report.render_text());
        }
        if let Some(error) = required_failure(&plan.report) {
            // The report is already printed; exit non-zero as the launch
            // would, naming the items.
            let failures: Vec<String> = plan
                .report
                .launch_failures()
                .iter()
                .map(|line| format!("{} {}", line.kind, line.name))
                .collect();
            drop(error);
            anyhow::bail!(
                "a launch of {} would fail: required item(s) cannot be delivered: {}",
                plan.report.agent,
                failures.join(", ")
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_agents::agent_config::report::ReportLine;

    fn line(result: ReportResult, required: bool) -> ReportLine {
        ReportLine {
            key: "agent-config.commands.review".into(),
            kind: "command".into(),
            name: "review".into(),
            result,
            detail: "d".into(),
            native_name: Some("/review".into()),
            layer: "user layer".into(),
            required,
        }
    }

    #[test]
    fn a_remote_executor_reports_nothing_delivered() {
        let mut report = LaunchReport::new("claude", None);
        report.push(line(ReportResult::Delivered, true));
        let remote = for_remote_executor(report);
        assert_eq!(remote.lines[0].result, ReportResult::Unsupported);
        assert!(
            required_failure(&remote).is_some(),
            "a required item fails a remote launch"
        );
    }

    #[test]
    fn the_plans_text_reaches_the_launch() {
        let plan = DeliveryPlan {
            system_prompt: Some("INSTRUCTIONS".to_string()),
            first_turn: Some("FIRST".to_string()),
            ..DeliveryPlan::default()
        };
        // A role prompt in `full` mode keeps its mode and gains the text.
        let mut config = AgentLaunchConfig::new("/home")
            .prompt("do the task")
            .system_prompt("ROLE", false);
        hand_text_to_launch(&plan, &mut config);
        let system = config.system_prompt.as_ref().expect("a system prompt");
        assert_eq!(system.text, "ROLE\n\nINSTRUCTIONS");
        assert!(!system.append, "the role prompt's mode is kept");
        assert_eq!(config.prompt.as_deref(), Some("FIRST\n\ndo the task"));

        // No system prompt yet: the text is appended (`lite`). No prompt: no
        // first turn is invented.
        let mut config = AgentLaunchConfig::new("/home");
        hand_text_to_launch(&plan, &mut config);
        let system = config.system_prompt.as_ref().expect("a system prompt");
        assert_eq!(system.text, "INSTRUCTIONS");
        assert!(system.append);
        assert!(config.prompt.is_none());
    }

    /// A headless launch whose prompt names a delivered command reports it
    /// `partial` when its one turn carries anything in front of the line
    /// (operator decision, 2026-12-09; Commands.md "A command as the launch
    /// prompt"); the line alone keeps `delivered`, and every other line is
    /// left as it was.
    #[test]
    fn a_headless_command_prompt_behind_the_preamble_is_partial() {
        const TYPED: &str = "/review src/lib.rs";
        let other = |name: &str, result| ReportLine {
            key: format!("agent-config.commands.{name}"),
            name: name.into(),
            native_name: Some(format!("/{name}")),
            ..line(result, false)
        };
        let report = || {
            let mut report = LaunchReport::new("gemini", None);
            report.push(line(ReportResult::Delivered, true));
            report.push(other("deploy", ReportResult::Delivered));
            report.push(ReportLine {
                kind: "rule".into(),
                native_name: Some("/review".into()),
                ..line(ReportResult::Delivered, false)
            });
            report
        };
        let behind = format!("# Agent Harbor Environment System Instructions\n\n{TYPED}");

        let mut partial = report();
        report_headless_command_prompt(&mut partial, TYPED, Some(&behind), false);
        assert_eq!(partial.lines[0].result, ReportResult::Partial);
        assert!(
            partial.lines[0].detail.contains("session preamble")
                && partial.lines[0].detail.contains("\"/review\""),
            "{}",
            partial.lines[0].detail
        );
        assert!(
            required_failure(&partial).is_none(),
            "a partial command reached the agent"
        );
        assert_eq!(
            partial.lines[1].result,
            ReportResult::Delivered,
            "another command"
        );
        assert_eq!(
            partial.lines[2].result,
            ReportResult::Delivered,
            "not a command"
        );

        // Only first-turn instructions in front: partial too.
        let mut instructions = report();
        report_headless_command_prompt(&mut instructions, TYPED, Some(TYPED), true);
        assert_eq!(instructions.lines[0].result, ReportResult::Partial);

        // The line alone (an agent with a system-prompt channel): delivered.
        for alone in [TYPED, " /review src/lib.rs\n"] {
            let mut bare = report();
            report_headless_command_prompt(&mut bare, TYPED, Some(alone), false);
            assert_eq!(bare, report(), "{alone:?}");
        }
        // A prompt that names no command, or another one, changes nothing.
        for typed in ["review src/lib.rs", "/missing src/lib.rs", "  "] {
            let mut untouched = report();
            report_headless_command_prompt(&mut untouched, typed, Some(&behind), true);
            assert_eq!(untouched, report(), "{typed:?}");
        }
        // A command already reported otherwise keeps its line.
        let mut unsupported = LaunchReport::new("copilot", None);
        unsupported.push(line(ReportResult::Unsupported, false));
        let before = unsupported.clone();
        report_headless_command_prompt(&mut unsupported, TYPED, Some(&behind), true);
        assert_eq!(unsupported, before);
    }

    #[test]
    fn the_required_failure_carries_the_report() {
        let mut report = LaunchReport::new("gemini", None);
        report.push(line(ReportResult::Unsupported, true));
        let message = required_failure(&report).unwrap().to_string();
        assert!(message.contains("command review"), "{message}");
        assert!(message.contains("agent-config launch report"), "{message}");
    }

    /// The report reaches the session's event stream as one `log` event, over
    /// a real IPC socket read with the task manager's own wire decoder.
    #[tokio::test]
    async fn the_report_is_carried_in_the_sessions_events() {
        use ah_core::task_manager_wire::TaskManagerMessage;

        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("task-manager.sock");
        let mut listener = ah_ipc::IpcListener::bind(&socket).expect("bind IPC listener");
        let reader = tokio::spawn(async move {
            let mut stream = listener.accept().await.expect("accept");
            let register = TaskManagerMessage::read_from(&mut stream).await.expect("register");
            let event = TaskManagerMessage::read_from(&mut stream).await.expect("event");
            (register, event)
        });
        let mut report = LaunchReport::new("gemini", Some("0.68.0".into()));
        report.push(line(ReportResult::Unsupported, true));
        emit_report_event(&report, &socket, "session-7").await;
        let (register, event) = tokio::time::timeout(std::time::Duration::from_secs(5), reader)
            .await
            .expect("the reader finishes")
            .expect("the reader does not panic");
        match register {
            TaskManagerMessage::RegisterRunner(payload) => {
                assert_eq!(payload.session_id, b"session-7");
            }
            other => panic!("expected RegisterRunner, got {other:?}"),
        }
        match event {
            TaskManagerMessage::SessionEvent(ah_rest_api_contract::types::SessionEvent::Log(
                log,
            )) => {
                assert_eq!(
                    log.tool_execution_id.as_deref(),
                    Some(LAUNCH_REPORT_EVENT_ID.as_bytes())
                );
                assert_eq!(log.message.as_slice(), report.render_text().as_bytes());
            }
            other => panic!("expected a SessionEvent::Log, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_missing_event_channel_does_not_fail_the_launch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let report = LaunchReport::new("gemini", None);
        // No listener: the send fails, is logged, and returns.
        emit_report_event(&report, &dir.path().join("absent.sock"), "s").await;
    }

    /// The launch takes the interpreter of the user's hooks from the user's file
    /// and the one of the repository's from the repository's, and a consent
    /// names the repository's folder.
    #[test]
    #[serial_test::serial(env)]
    fn the_hooks_of_each_layer_get_its_interpreter() {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir().expect("temp dir");
        let (ah_home, repo) = (root.path().join("ah-home"), root.path().join("repo"));
        std::fs::create_dir_all(&ah_home).expect("mkdir ah-home");
        std::fs::create_dir_all(repo.join(".agents")).expect("mkdir .agents");
        for (path, shell) in [
            (ah_home.join("config.toml"), "own-sh"),
            (repo.join(".agents").join("config.toml"), "repo-sh"),
        ] {
            let line = format!("command-execution-shell = \"{shell} -c\"\n");
            std::fs::write(path, line).expect("write a configuration");
        }
        // `EnvSnapshot` restores the variables.
        unsafe {
            std::env::set_var("HOME", root.path());
            std::env::set_var("AH_HOME", &ah_home);
            std::env::remove_var("AH_USER_CONFIG_LOCATION");
            std::env::remove_var("AH_COMMAND_EXECUTION_SHELL");
            std::env::remove_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV);
        }

        let config = crate::config::load_config(repo.to_str(), None, None).expect("loads");
        let terms = ConsentTerms::of(&config).expect("the terms");
        let runtime = terms.hook_runtime();
        assert_eq!(runtime.command_shell, ["repo-sh", "-c"]);
        assert_eq!(runtime.own_command_shell, ["own-sh", "-c"]);
    }

    #[test]
    fn the_recording_consent_records_and_answers() {
        let query = ConsentQuery {
            key: "k".into(),
            text: "t".into(),
            scope: "repo".into(),
            defined_by: ConfigScopeTier::Untrusted,
        };
        let consent = RecordingConsent {
            answers: HashSet::from([query.clone()]),
            asked: RefCell::default(),
        };
        assert!(consent.is_consented(&query));
        assert_eq!(consent.asked.take(), vec![query]);
    }

    /// A configuration load that failed, as `crate::config::load_config`
    /// reports one.
    fn failed_load() -> anyhow::Result<crate::config::ConfigResult> {
        Err(anyhow::anyhow!(
            "the task configuration this launch was handed cannot be read: gone"
        ))
    }

    fn cursor_launch() -> AgentLaunchConfig {
        AgentLaunchConfig::new(std::path::Path::new("/nonexistent-home"))
    }

    /// A Cursor launch carrying a skill, with a configuration that
    /// did not load, is refused, and the error names the skill and the load
    /// failure.
    #[test]
    fn a_launch_skill_with_a_configuration_that_did_not_load_refuses_the_launch() {
        for agent in [AgentSoftware::CursorCli, AgentSoftware::Cursor] {
            let config = cursor_launch().skill(ah_agents::SkillConfig {
                name: "notes".to_string(),
                content: "---\nname: notes\n---\nbody\n".to_string(),
            });
            let refused = configuration_for_agent_config(failed_load(), agent, &config, &[])
                .err()
                .expect("the launch is refused");
            let text = format!("{refused:#}");
            assert!(
                text.contains("notes") && text.contains("cannot be read: gone"),
                "{text}"
            );
        }
    }

    /// A Cursor launch carrying an MCP server, with a configuration
    /// that did not load, is refused, and the error names the server and the
    /// load failure.
    #[test]
    fn a_launch_mcp_server_with_a_configuration_that_did_not_load_refuses_the_launch() {
        let config = cursor_launch().mcp_server(ah_agents::mcp_config::McpServerConfig {
            name: "tools".to_string(),
            transport_type: ah_agents::mcp_config::McpTransportType::Stdio,
            command: Some("tools-mcp".to_string()),
            args: None,
            url: None,
            env: None,
            headers: None,
            timeout: None,
            tools: None,
        });
        let refused =
            configuration_for_agent_config(failed_load(), AgentSoftware::CursorCli, &config, &[])
                .err()
                .expect("the launch is refused");
        let text = format!("{refused:#}");
        assert!(
            text.contains("tools") && text.contains("cannot be read: gone"),
            "{text}"
        );
    }

    /// An enabled Extension's agent-config piece (a command), with
    /// a configuration that did not load, refuses the launch of any agent.
    #[test]
    fn an_extension_command_with_a_configuration_that_did_not_load_refuses_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("extra.toml"),
            "name = \"reviews\"\nversion = \"1.0.0\"\ndescription = \"reviews\"\n\
             [[commands]]\nname = \"review\"\ndescription = \"review\"\nprompt = \"Review $ARGUMENTS\"\n",
        )
        .unwrap();
        let extension = ResolvedExtension {
            reference: "reviews".to_string(),
            extra: ah_extensions::load_extension(dir.path()).unwrap(),
            dir: dir.path().to_path_buf(),
        };
        let refused = configuration_for_agent_config(
            failed_load(),
            AgentSoftware::Claude,
            &cursor_launch(),
            std::slice::from_ref(&extension),
        )
        .err()
        .expect("the launch is refused");
        assert!(format!("{refused:#}").contains("reviews"), "{refused:#}");
    }

    /// With a configuration that did not load, a launch with
    /// nothing only agent-config delivers still starts (with the warning):
    /// a Cursor launch with no skill or MCP server, and a launch of an agent
    /// whose launcher delivers its own skills and MCP servers.
    #[test]
    fn a_launch_with_nothing_to_deliver_and_a_configuration_that_did_not_load_starts() {
        let started = configuration_for_agent_config(
            failed_load(),
            AgentSoftware::CursorCli,
            &cursor_launch(),
            &[],
        );
        assert!(matches!(started, Ok(None)), "{:?}", started.as_ref().err());
        let config = cursor_launch().skill(ah_agents::SkillConfig {
            name: "notes".to_string(),
            content: "body\n".to_string(),
        });
        let started =
            configuration_for_agent_config(failed_load(), AgentSoftware::Claude, &config, &[]);
        assert!(matches!(started, Ok(None)), "{:?}", started.as_ref().err());
    }
}

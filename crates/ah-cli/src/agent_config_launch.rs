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
use ah_config_types::policy_floor::SessionPolicy;
use ah_domain_types::AgentSoftware;
use anyhow::Context as _;

use crate::agent::extensions_launch::ResolvedExtension;
use crate::agent::start;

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
// launch knows, and how hooks run); bundling them into a struct used nowhere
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
    hook_runtime: &HookRuntime,
) -> PlannedLaunch {
    let resolution = crate::agent_config_consent::resolve_with_store(layers, session, db).await;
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
    let answers = crate::agent_config_consent::consented(db, &asked).await;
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

/// Ask the user, on the terminal, about each withheld value; record every
/// grant. Returns how many were granted.
async fn prompt_for_consent(
    pending: &[ConsentQuery],
    db: &ah_local_db::Database,
) -> anyhow::Result<usize> {
    use std::io::{BufRead as _, Write as _};

    let mut granted = 0;
    for query in pending {
        let mut stderr = std::io::stderr();
        writeln!(
            stderr,
            "agent-config: the {} layer sets the security-critical value {}:",
            query.scope, query.key
        )?;
        for line in query.text.lines() {
            writeln!(stderr, "    {line}")?;
        }
        write!(
            stderr,
            "Allow it for this and later sessions while it is unchanged? [y/N] "
        )?;
        stderr.flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        if matches!(answer.trim(), "y" | "Y" | "yes" | "YES" | "Yes") {
            crate::agent_config_consent::record_consent(db, query).await?;
            granted += 1;
        }
    }
    Ok(granted)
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
    /// Remove the delivered files now (before an `exec` or `process::exit`
    /// that would skip `Drop`). Idempotent.
    pub fn teardown_now(&mut self) {
        self.delivered.teardown();
    }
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
    /// (interactive, with a terminal on standard input).
    pub may_prompt: bool,
    /// The configuration layers of the task.
    pub layers: &'a [ah_config_types::sandbox_profiles::ConfigLayerView],
    /// The task's enabled Extensions.
    pub extensions: &'a [ResolvedExtension],
    /// The `ah` hook registrations run and the command execution shell.
    pub hook_runtime: HookRuntime,
    /// Agent Harbor's session preamble, when the launch may carry it in the
    /// agent's native instruction file instead of the first user turn
    /// ([`SessionPreamble`]).
    pub session_preamble: Option<SessionPreamble>,
}

/// Agent Harbor's session preamble of a launch whose agent has no
/// system-prompt channel, split from the first user turn the launch composed
/// (`specs/Configuration.md` § "System Prompt Modes & Delivery Channels").
///
/// When the instructions emitter places it in the agent's native
/// instruction file ([`ah_agents::agent_config::LaunchFacts::session_preamble`]),
/// [`apply_to_launch`] gives the agent `typed` alone as its first turn, so a
/// prompt that is a command line (`/review src/lib.rs`) reaches the agent as
/// that line. Otherwise the composed turn is left as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPreamble {
    /// Everything the launch put in front of the prompt.
    pub text: String,
    /// The prompt as the user gave it.
    pub typed: String,
}

impl SessionPreamble {
    /// Split `composed`, a first user turn built by putting text in front of
    /// `typed`, into that text and `typed`. `None` when `composed` does not
    /// end with `typed` on a line of its own (something else rewrote the
    /// prompt, so it is not split), when nothing is in front of it, or when
    /// `typed` is blank.
    ///
    /// Every step that composes the turn only prepends: the prompt snapshot's
    /// preamble and the sub-session reporting fragment (`"\n\n"`), the
    /// notification section (placed after the system text, which is in
    /// front), and the request broker's preambles (`"\n"`).
    pub fn split(composed: &str, typed: &str) -> Option<Self> {
        if typed.trim().is_empty() {
            return None;
        }
        let front = composed.strip_suffix(typed)?.strip_suffix('\n')?;
        let text = front.trim();
        (!text.is_empty()).then(|| Self {
            text: text.to_string(),
            typed: typed.to_string(),
        })
    }
}

/// Shared Agent Configuration for one launch: plan, report, refuse a launch
/// with an undeliverable required item, deliver, and add rule 1's arguments,
/// variables and default model to `config`. Returns the guard that tears delivery down when the session ends.
pub async fn apply_to_launch(
    facts: LaunchFacts<'_>,
    config: &mut AgentLaunchConfig,
) -> anyhow::Result<Option<AgentConfigSessionGuard>> {
    // Rule 2 writes only into a home Agent Harbor manages: `--home-isolation
    // isolated` AND a launch home that is not the caller's own (the adapters'
    // own test, `AgentLaunchConfig::uses_isolated_home`).
    let home = if facts.managed_home && config.uses_isolated_home() {
        AgentHome::Managed(config.home_dir.clone())
    } else {
        AgentHome::Host(config.home_dir.clone())
    };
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
        // Only for a launch whose delivery can write the file; a remote
        // executor writes nothing, so its preamble stays in the first turn.
        session_preamble: facts
            .session_preamble
            .as_ref()
            .filter(|_| !facts.remote)
            .map(|preamble| preamble.text.clone()),
    };
    let mut planned = plan_launch(
        facts.layers,
        facts.extensions,
        &facts.target,
        &context,
        session,
        db.as_ref(),
        &launch,
        &facts.hook_runtime,
    )
    .await;
    // Consent at launch (README § Security): an interactive launch asks about
    // each withheld value, records the answers, and plans again; a
    // non-interactive one proceeds without them, reporting them withheld.
    if let (true, Some(db)) = (facts.may_prompt && !planned.pending_consent.is_empty(), &db) {
        if prompt_for_consent(&planned.pending_consent, db).await? > 0 {
            planned = plan_launch(
                facts.layers,
                facts.extensions,
                &facts.target,
                &context,
                session,
                Some(db),
                &launch,
                &facts.hook_runtime,
            )
            .await;
        }
    }
    let mut plan = planned.plan;
    let report = if facts.remote {
        for_remote_executor(plan.report.clone())
    } else {
        plan.report.clone()
    };
    // The session preamble travels in the instruction file only when the
    // plan placed it there (never for a remote executor, see above).
    let mut preamble_in_file = facts
        .session_preamble
        .as_ref()
        .zip(plan.delivery.session_preamble_file.clone())
        .filter(|_| !facts.remote);
    if report.is_empty() && preamble_in_file.is_none() {
        return Ok(None);
    }
    // The preamble is not an `agent-config` value: a launch that delivers it
    // and nothing else has no report to show or record.
    if !report.is_empty() {
        if facts.show {
            // `--show-agent-config` is the operator asking for the report on
            // the terminal (specs/CLI/agent-config.md), not a diagnostic.
            #[allow(clippy::disallowed_methods)]
            {
                eprint!("{}", report.render_text());
            }
        }
        record_report(&report, facts.session_id);
        if let Some((socket, session_id)) = facts.event_channel {
            emit_report_event(&report, socket, session_id).await;
        }
    }
    if let Some(error) = required_failure(&report) {
        return Err(error);
    }
    if facts.remote || !plan.delivery.affects_launch() {
        return Ok(None);
    }
    let delivered = match plan.deliver() {
        Ok(delivered) => delivered,
        Err(error) => {
            let error = anyhow::Error::new(error).context("delivering agent-config to the agent");
            let Some((_, file)) = &preamble_in_file else {
                return Err(error);
            };
            // The preamble must never cost the launch (specs/Configuration.md
            // § "The session preamble of an `assembly` launch"): plan again
            // without it. When that plan places no file at the preamble's
            // path, the file existed only for the preamble, and the launch
            // proceeds with the preamble in front of the first user turn,
            // where `config.prompt` still has it. When the user's own
            // instructions need the file too, their delivery fails as it did
            // before the preamble moved into it.
            let without_preamble = ah_agents::agent_config::LaunchFacts {
                session_preamble: None,
                ..launch.clone()
            };
            let fallback = plan_launch(
                facts.layers,
                facts.extensions,
                &facts.target,
                &context,
                session,
                db.as_ref(),
                &without_preamble,
                &facts.hook_runtime,
            )
            .await
            .plan;
            if fallback.delivery.files.iter().any(|planned| planned.path == *file) {
                return Err(error);
            }
            tracing::warn!(
                target: "ah::agent::agent_config",
                file = %file.display(),
                error = %format!("{error:#}"),
                "could not deliver the session preamble in the agent's instruction file; it stays \
                 in front of the first user turn"
            );
            preamble_in_file = None;
            plan = fallback;
            if !plan.delivery.affects_launch() {
                return Ok(None);
            }
            plan.deliver().context("delivering agent-config to the agent")?
        }
    };
    if let Some((preamble, file)) = preamble_in_file {
        // The file now holds the preamble: the first user turn is exactly
        // what the user typed (`hand_text_to_launch` below still puts any
        // first-turn instructions in front of it, which a placed file never
        // leaves).
        tracing::info!(
            target: "ah::agent::agent_config",
            file = %file.display(),
            "the session preamble travels in the agent's instruction file; the first user turn \
             is the launch's prompt"
        );
        config.prompt = Some(preamble.typed.clone());
    }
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
    Ok(Some(AgentConfigSessionGuard { delivered }))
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
    /// The agent's version is probed only when there is something to report:
    /// a launch without `[agent-config]` or Extension pieces costs one
    /// configuration read and nothing else.
    pub(crate) async fn apply_agent_config(
        &self,
        agent_software: AgentSoftware,
        executor: &dyn ah_agents::AgentExecutor,
        extensions: &[crate::agent::extensions_launch::ResolvedExtension],
        config: &mut AgentLaunchConfig,
    ) -> anyhow::Result<Option<AgentConfigSessionGuard>> {
        use ah_agents::agent_config::TargetAgent;

        let repo_path = self.session_repo_root();
        let config_result = match crate::config::load_config(repo_path.as_deref(), None, None) {
            Ok(result) => result,
            Err(error) => {
                // The launch reads the same configuration elsewhere and
                // reports its errors there; agent-config delivers nothing
                // from a configuration that did not load.
                tracing::warn!(
                    target: "ah::agent::agent_config",
                    error = %error,
                    "configuration did not load; no agent-config is delivered"
                );
                return Ok(None);
            }
        };
        let has_pieces =
            extensions.iter().any(|item| item.extra.manifest.agent_config_pieces().any());
        let has_section = config_result.effective.layers().iter().any(|layer| {
            layer
                .document
                .get(ah_config_types::agent_config::AGENT_CONFIG_SECTION)
                .is_some()
        });
        let session_preamble =
            self.session_preamble_for_instruction_file(agent_software, config)?;
        if !has_pieces && !has_section && session_preamble.is_none() {
            return Ok(None);
        }
        // A ZCode probe may open its GUI; its facet does not depend on the
        // version.
        let version = if agent_software == AgentSoftware::Zcode {
            None
        } else {
            start::probe_agent_version(executor, start::AGENT_VERSION_PROBE_TIMEOUT).await
        };
        apply_to_launch(
            LaunchFacts {
                target: TargetAgent::new(agent_software, version),
                managed_home: self.home_isolation.enabled(),
                state_root: start::ah_managed_state_root()?,
                session_id: self.session_id.as_deref(),
                event_channel: self.task_manager_socket.as_deref().zip(self.session_id.as_deref()),
                show: self.show_agent_config,
                remote: self.is_remote_executor_launch(),
                may_prompt: !self.non_interactive
                    && std::io::IsTerminal::is_terminal(&std::io::stdin()),
                layers: config_result.effective.layers(),
                extensions,
                hook_runtime: hook_runtime(&config_result),
                session_preamble,
            },
            config,
        )
        .await
    }

    /// The session preamble this launch may carry in the agent's native
    /// instruction file instead of the first user turn
    /// (`specs/Configuration.md` § "System Prompt Modes & Delivery
    /// Channels"): `Some` only for a launch that composed a first turn from
    /// a prompt the user gave (a fresh or seeded launch, not a continuation,
    /// not an empty start, whose preamble rides its first follow-up), of an
    /// agent the session's system text has no channel on, in an Agent
    /// Harbor-managed home on this host. Whether the file is usable is the
    /// planner's (`apply_to_launch`).
    ///
    /// # Errors
    ///
    /// A prompt snapshot whose recorded delivery is unknown.
    pub(crate) fn session_preamble_for_instruction_file(
        &self,
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Option<SessionPreamble>> {
        if !self.home_isolation.enabled()
            || self.is_remote_executor_launch()
            || !self.composes_first_turn()
        {
            return Ok(None);
        }
        let (Some(typed), Some(composed)) = (self.prompt.as_deref(), config.prompt.as_deref())
        else {
            return Ok(None);
        };
        let has_channel = match self.resolve_prompt_snapshot()? {
            Some(snapshot) => {
                snapshot.delivery_for(agent)?
                    != ah_prompt_assembly::role::RolePromptDelivery::Assembly
            }
            None => agent.supports_append_system_prompt() || agent.supports_replace_system_prompt(),
        };
        if has_channel {
            return Ok(None);
        }
        Ok(SessionPreamble::split(composed, typed))
    }
}

/// What hook registrations run: this `ah` (by absolute path, so the agent's
/// `PATH` does not decide it) and the command execution shell the loaded
/// configuration resolves (`specs/Configuration.md` § Command execution
/// shell), both fixed into the session's snapshot at launch.
fn hook_runtime(config: &crate::config::ConfigResult) -> HookRuntime {
    let shell = crate::config::command_shell(&config.command_execution);
    let mut command_shell = vec![shell.program().to_string_lossy().into_owned()];
    command_shell.extend(shell.args().iter().map(|arg| arg.to_string_lossy().into_owned()));
    HookRuntime {
        ah_program: ah_core::agent_executor::ah_full_path()
            .unwrap_or_else(|_| HookRuntime::default().ah_program),
        command_shell,
    }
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
        let home = if self.home_isolation.enabled() {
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
            // A preview names no model and is not an ACP launch.
            &ah_agents::agent_config::LaunchFacts::default(),
            &hook_runtime(&config),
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
    fn a_composed_turn_splits_into_its_preamble_and_the_typed_prompt() {
        let typed = "/review src/lib.rs";
        let split =
            SessionPreamble::split(&format!("BASE\n\nTASK\n\n{typed}"), typed).expect("a preamble");
        assert_eq!(split.text, "BASE\n\nTASK");
        assert_eq!(split.typed, typed);
        // The broker's preambles join with one newline.
        assert_eq!(
            SessionPreamble::split(&format!("SUDO\n{typed}"), typed).map(|split| split.text),
            Some("SUDO".to_string())
        );
        // Nothing in front, a rewritten prompt, a prompt glued to the text,
        // and a blank prompt are not split.
        assert_eq!(SessionPreamble::split(typed, typed), None);
        assert_eq!(
            SessionPreamble::split("BASE\n\nsomething else", typed),
            None
        );
        assert_eq!(SessionPreamble::split(&format!("BASE{typed}"), typed), None);
        assert_eq!(SessionPreamble::split("BASE\n\n", ""), None);
        assert_eq!(SessionPreamble::split(&format!("\n\n{typed}"), typed), None);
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

    #[test]
    fn the_recording_consent_records_and_answers() {
        let query = ConsentQuery {
            key: "k".into(),
            text: "t".into(),
            scope: "repo".into(),
        };
        let consent = RecordingConsent {
            answers: HashSet::from([query.clone()]),
            asked: RefCell::default(),
        };
        assert!(consent.is_consented(&query));
        assert_eq!(consent.asked.take(), vec![query]);
    }
}

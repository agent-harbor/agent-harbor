// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One-shot LLM calls (specs/One-Shot-LLM-Calls.md): Agent Harbor asks a
//! model one short question for itself, with no agent session around it, by
//! launching the user's own agent CLI non-interactively through `ah`.
//!
//! A call goes through the same launch as `ah <agent> --non-interactive`, so
//! it gets that launch's account selection and request capture. The agent
//! runs with its tools off, in a fresh scratch directory that is removed
//! afterwards, with a closed standard input, on the tier's model, and under
//! the caller's deadline. The answer is read from the agent's own JSON output
//! mode and, for `answer = json`, validated against the caller's schema. Every
//! way it can fail is a typed [`OneShotFailure`]; nothing in an answer chooses
//! anything: the library returns it and does nothing else with it.
//!
//! The callers are strategy 4 of voice correction (Voice-Transcription.md)
//! and the conversation-kind router (External-Conversation-Routing.md,
//! CKR-AREQ1). The local daemon and the desktop voice pipeline link it.

pub mod answer;
pub mod failure;
pub mod launch;
pub mod request;
pub mod schema;
pub mod table;
pub mod warm;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ah_agents::agent_config::model_tiers::ModelTiers;
use ah_agents::agent_config::{LaunchFacts, TargetAgent};
use ah_config_types::agent_config::AgentConfigResolution;
use ah_domain_types::AgentSoftware;
use ah_lib_loader::AhLib;
use ah_world_data::ModelTier;
use serde_json::Value;

pub use failure::OneShotFailure;
pub use launch::Launcher;
pub use request::{AnswerForm, ModelChoice, OneShotRequest, Principal};
pub use schema::AnswerSchema;
pub use table::OneShotTable;

use answer::AgentOutput;
use launch::{LaunchEnd, LaunchInput};
use warm::{TurnEnd, WarmKey, WarmSession};

pub use warm::WarmSettings;

/// The model `tier` names for `agent` at `version` (SAC-M14,
/// `specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
/// reasoning effort): the operator's `agent-config.model-tiers` in `config`
/// when it sets the tier, otherwise the tier's models in `world`'s provider
/// catalog for the agent's provider, limited to the models that version of
/// the agent offers. One resolver decides it for every caller
/// ([`ah_agents::agent_config::model_tiers::ModelTiers`]); this only turns
/// its refusal into the call's failure, `no_fast_model` for `fast` and
/// `no_tier_model` otherwise, carrying the resolver's reason. Every LLM
/// provider has a fast model, so that refusal is a gap in the world data or
/// in the agent's own catalog, not a missing model.
pub fn tier_model(
    config: &AgentConfigResolution,
    world: &AhLib,
    tier: &str,
    agent: AgentSoftware,
    version: Option<&str>,
) -> Result<String, OneShotFailure> {
    let refused = |message: String| OneShotFailure::NoTierModel {
        tier: tier.to_string(),
        message,
    };
    let parsed = ModelTier::parse(tier).ok_or_else(|| {
        refused(format!(
            "`{tier}` is not a model tier (fast, balanced or strongest)"
        ))
    })?;
    let target = TargetAgent::new(agent, version.map(str::to_string));
    let launch = LaunchFacts {
        world_data: Some(world.clone()),
        ..LaunchFacts::default()
    };
    ModelTiers::new(config, &target, &launch)
        .resolve_tier(parsed)
        .map(|used| used.model)
        .map_err(refused)
}

/// A call's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Text(String),
    Json(Value),
}

/// A successful call (specs/One-Shot-LLM-Calls.md § Outputs).
#[derive(Debug, Clone, PartialEq)]
pub struct OneShotAnswer {
    pub answer: Answer,
    pub agent: AgentSoftware,
    pub agent_version: String,
    /// The model that answered, as the agent reports it, or the model the
    /// call asked for when the agent does not report one.
    pub model: String,
    /// The account's registry id. `None` until `ah` reports a launch's
    /// serving account to its caller (agent-harbor issue 2026-12-09 "a
    /// one-shot ah launch tells its caller neither the serving account nor
    /// why it found none"); the usage record keeps it meanwhile.
    pub account: Option<String>,
    pub latency: Duration,
    /// The usage, as the agent reports it.
    pub usage: Option<Value>,
    /// The warm session's turn that answered, or `None` for a cold call.
    pub warm_turn: Option<u32>,
}

/// Text `ah` prints when no account can serve a launch. `ah` reports these as
/// text only (the issue above); they are matched here, in one place, until it
/// reports a typed outcome.
const NO_ACCOUNT_MARKERS: &[&str] = &[
    // The recorder stops an agent at its login prompt
    // (ah_agents::one_shot::no_login_message).
    "has no login on this host",
    // Admission deferred (crates/ah-cli/src/agent/credential_selection.rs).
    "account can take another session now",
];

/// The one-shot caller: the table, the operator's agent configuration and
/// the world data its tiers resolve through, how `ah` is run, the agents'
/// versions as probed once, and the warm sessions it keeps.
pub struct OneShot {
    table: OneShotTable,
    config: AgentConfigResolution,
    world: AhLib,
    launcher: Launcher,
    versions: Mutex<HashMap<AgentSoftware, String>>,
    warm: Option<WarmSettings>,
    sessions: tokio::sync::Mutex<HashMap<WarmKey, WarmSession>>,
}

impl OneShot {
    /// A caller that makes cold calls only, resolving tiers through `config`
    /// (the operator's resolved agent configuration) and the world data
    /// embedded in this build.
    pub fn new(table: OneShotTable, config: AgentConfigResolution, launcher: Launcher) -> Self {
        Self {
            table,
            config,
            world: AhLib::embedded(),
            launcher,
            versions: Mutex::new(HashMap::new()),
            warm: None,
            sessions: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Read world data through `world`, the ah-lib overlay chain the
    /// operator's trusted configuration selects, instead of the embedded copy.
    pub fn with_world_data(mut self, world: AhLib) -> Self {
        self.world = world;
        self
    }

    /// The model `choice` names for `agent` at its installed `version`.
    fn model_for(
        &self,
        choice: &ModelChoice,
        agent: AgentSoftware,
        version: &str,
    ) -> Result<String, OneShotFailure> {
        match choice {
            ModelChoice::Named(model) => Ok(model.clone()),
            ModelChoice::Tier(tier) => {
                tier_model(&self.config, &self.world, tier, agent, Some(version))
            }
        }
    }

    /// Serve calls from warm sessions where the agent's row has a multi-turn
    /// mode; other agents keep cold calls.
    pub fn with_warm_sessions(mut self, settings: WarmSettings) -> Self {
        self.warm = Some(settings);
        self
    }

    /// Make one call.
    pub async fn call(&self, request: &OneShotRequest) -> Result<OneShotAnswer, OneShotFailure> {
        let start = Instant::now();
        let deadline = start + request.deadline;
        let agent_name = request.agent.cli_arg();
        if !self.table.knows(agent_name) {
            return Err(OneShotFailure::NoOneShotMode(format!(
                "{agent_name} has no row in the one-shot table"
            )));
        }
        let version = self.agent_version(request.agent, deadline).await?;
        // The tier resolves for the version installed (SAC-M14), so after the probe.
        let model = self.model_for(&request.model, request.agent, &version)?;
        let row = self.table.row(agent_name, &version).ok_or_else(|| {
            OneShotFailure::NoOneShotMode(format!(
                "the one-shot table has no row for {agent_name} {version}"
            ))
        })?;
        let schema = match &request.answer {
            AnswerForm::Json(schema) => Some(schema),
            AnswerForm::Text => None,
        };
        let prompt = request.prompt();
        let call = Call {
            row,
            agent: agent_name,
            model: &model,
            schema,
            prompt: &prompt,
            deadline,
            wait: request.deadline,
        };
        tracing::debug!(purpose = %request.purpose, agent = agent_name, %model, "one-shot call");
        let (output, warm_turn) = match self.warm {
            Some(settings) if !row.warm_args.is_empty() => {
                let (output, turn) = self.ask_warm(settings, &call, &version).await?;
                (output, Some(turn))
            }
            _ => (self.ask_cold(&call).await?, None),
        };
        let answer = match &request.answer {
            AnswerForm::Text => {
                Answer::Text(output.text.clone().unwrap_or_default().trim().to_string())
            }
            AnswerForm::Json(schema) => {
                let raw = output.text.clone().unwrap_or_default();
                let value =
                    output.structured.clone().or_else(|| schema::json_in_text(&raw)).ok_or_else(
                        || OneShotFailure::InvalidAnswer {
                            message: "the answer holds no JSON value".to_string(),
                            raw: raw.clone(),
                        },
                    )?;
                schema.validate(&value).map_err(|violations| OneShotFailure::InvalidAnswer {
                    message: format!("the answer does not match the schema: {violations}"),
                    raw: raw.clone(),
                })?;
                Answer::Json(value)
            }
        };
        Ok(OneShotAnswer {
            answer,
            agent: request.agent,
            agent_version: version,
            model: output.model.unwrap_or(model),
            account: None,
            latency: start.elapsed(),
            usage: output.usage,
            warm_turn,
        })
    }

    /// One cold launch.
    async fn ask_cold(&self, call: &Call<'_>) -> Result<AgentOutput, OneShotFailure> {
        let call_dir = tempfile::Builder::new()
            .prefix("ah-oneshot-")
            .tempdir()
            .map_err(|error| OneShotFailure::Error(format!("the scratch directory: {error}")))?;
        let plan = launch::plan(
            call.row,
            &self.launcher,
            LaunchInput {
                agent: call.agent,
                model: call.model,
                prompt: call.prompt,
                schema: call.schema,
            },
            call_dir.path(),
        );
        let end = launch::run(&self.launcher, &plan, call_dir, call.deadline)
            .await
            .map_err(|error| OneShotFailure::Error(format!("launching ah: {error}")))?;
        match end {
            LaunchEnd::TimedOut => Err(call.timeout()),
            LaunchEnd::Exited {
                success,
                code,
                stdout,
                stderr,
            } => {
                let output = answer::read_output(call.row.output, &stdout);
                let both = format!("{stdout}\n{stderr}");
                answered(output, success, code, &both)
            }
        }
    }

    /// One question to the warm session for this call's agent, model and
    /// schema, started if there is none (or it is spent). Returns the
    /// session's turn number.
    async fn ask_warm(
        &self,
        settings: WarmSettings,
        call: &Call<'_>,
        version: &str,
    ) -> Result<(AgentOutput, u32), OneShotFailure> {
        let key = WarmKey {
            agent: call.agent.to_string(),
            model: call.model.to_string(),
            schema: call.schema.map(|schema| schema.text().to_string()),
        };
        let taken = self.sessions.lock().await.remove(&key);
        let mut session = match taken {
            Some(session) if !session.is_spent(&settings, Instant::now()) => session,
            other => {
                if let Some(spent) = other {
                    spent.retire();
                }
                self.start_warm(call, version)?
            }
        };
        match session.ask(call.prompt, call.row, call.deadline).await {
            TurnEnd::Answered(output) => {
                let turn = session.turns();
                if session.is_spent(&settings, Instant::now()) {
                    // Replace it now, so the next question does not pay the
                    // launch's set-up.
                    session.retire();
                    match self.start_warm(call, version) {
                        Ok(fresh) => self.keep(key, fresh).await,
                        Err(error) => {
                            tracing::warn!(%error, "one-shot: restarting a warm session failed")
                        }
                    }
                } else {
                    self.keep(key, session).await;
                }
                answered(Some(output), true, Some(0), "").map(|output| (output, turn))
            }
            TurnEnd::TimedOut => {
                session.retire();
                Err(call.timeout())
            }
            TurnEnd::Broken(why) => {
                session.retire();
                if NO_ACCOUNT_MARKERS.iter().any(|marker| why.contains(marker)) {
                    Err(OneShotFailure::NoAccount(why))
                } else {
                    Err(OneShotFailure::HarnessFailed(why))
                }
            }
        }
    }

    fn start_warm(&self, call: &Call<'_>, version: &str) -> Result<WarmSession, OneShotFailure> {
        WarmSession::start(
            call.row,
            &self.launcher,
            call.agent,
            call.model,
            call.schema,
            version.to_string(),
        )
        .map_err(|error| OneShotFailure::Error(format!("starting a warm session: {error}")))
    }

    /// Keep a session for its key; a second session started meanwhile for the
    /// same key (two concurrent calls) is retired.
    async fn keep(&self, key: WarmKey, session: WarmSession) {
        if let Some(extra) = self.sessions.lock().await.insert(key, session) {
            extra.retire();
        }
    }

    /// Start the warm session a caller will need, before its first question:
    /// when dictation is turned on, or the new-conversation input is shown
    /// (§ Latency, "Warm sessions").
    pub async fn prewarm(
        &self,
        agent: AgentSoftware,
        model: &ModelChoice,
        answer: &AnswerForm,
    ) -> Result<(), OneShotFailure> {
        if self.warm.is_none() {
            return Ok(());
        }
        let agent_name = agent.cli_arg();
        let version = self
            .agent_version(
                agent,
                Instant::now() + ah_agents::installed_version::VERSION_PROBE_TIMEOUT,
            )
            .await?;
        let model = self.model_for(model, agent, &version)?;
        let Some(row) =
            self.table.row(agent_name, &version).filter(|row| !row.warm_args.is_empty())
        else {
            return Ok(());
        };
        let schema = match answer {
            AnswerForm::Json(schema) => Some(schema),
            AnswerForm::Text => None,
        };
        let key = WarmKey {
            agent: agent_name.to_string(),
            model: model.clone(),
            schema: schema.map(|s| s.text().to_string()),
        };
        if self.sessions.lock().await.contains_key(&key) {
            return Ok(());
        }
        let call = Call {
            row,
            agent: agent_name,
            model: &model,
            schema,
            prompt: "",
            deadline: Instant::now(),
            wait: Duration::ZERO,
        };
        let session = self.start_warm(&call, &version)?;
        self.keep(key, session).await;
        Ok(())
    }

    /// End the warm sessions that have been idle for the configured time.
    /// A caller runs this on a timer; a spent session is also replaced at its
    /// next question.
    pub async fn close_idle(&self) {
        let Some(settings) = self.warm else {
            return;
        };
        let now = Instant::now();
        let mut sessions = self.sessions.lock().await;
        let idle: Vec<WarmKey> = sessions
            .iter()
            .filter(|(_, session)| {
                session.is_spent(
                    &WarmSettings {
                        max_turns: u32::MAX,
                        ..settings
                    },
                    now,
                )
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in idle {
            if let Some(session) = sessions.remove(&key) {
                session.retire();
            }
        }
    }

    /// End every warm session.
    pub async fn shutdown(&self) {
        for (_, session) in self.sessions.lock().await.drain() {
            session.retire();
        }
    }

    /// The installed version of the binary an `ah` launch of `agent` runs,
    /// probed once per agent.
    async fn agent_version(
        &self,
        agent: AgentSoftware,
        deadline: Instant,
    ) -> Result<String, OneShotFailure> {
        if let Some(version) = self.versions.lock().expect("versions").get(&agent) {
            return Ok(version.clone());
        }
        let name = agent.cli_arg();
        let resolution = ah_agents::binary_resolver::launch_resolution(agent).ok_or_else(|| {
            OneShotFailure::NoOneShotMode(format!("{name} is not launched from a local executable"))
        })?;
        let binary = ah_agents::installed_version::launch_binary(
            resolution.binary,
            resolution.override_env_var,
        )
        .map_err(|error| OneShotFailure::HarnessFailed(error.to_string()))?;
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(ah_agents::installed_version::VERSION_PROBE_TIMEOUT);
        let version =
            ah_agents::installed_version::version_of(&binary, timeout)
                .await
                .map_err(|error| match error {
                    ah_agents::installed_version::VersionProbeError::TimedOut { .. } => {
                        OneShotFailure::Timeout(format!("probing {name}'s version: {error}"))
                    }
                    other => OneShotFailure::HarnessFailed(other.to_string()),
                })?;
        self.versions.lock().expect("versions").insert(agent, version.clone());
        Ok(version)
    }
}

/// One call's settled parameters.
struct Call<'a> {
    row: &'a table::OneShotRow,
    agent: &'a str,
    model: &'a str,
    schema: Option<&'a AnswerSchema>,
    prompt: &'a str,
    deadline: Instant,
    wait: Duration,
}

impl Call<'_> {
    fn timeout(&self) -> OneShotFailure {
        OneShotFailure::Timeout(format!(
            "{} gave no answer within {} ms",
            self.agent,
            self.wait.as_millis()
        ))
    }
}

/// The agent's output as an answer, or the failure it shows: `no_account`
/// where `ah` said no account could serve, `harness_failed` for a non-zero
/// exit, the agent's own error, or no answer at all.
fn answered(
    output: Option<AgentOutput>,
    success: bool,
    code: Option<i32>,
    printed: &str,
) -> Result<AgentOutput, OneShotFailure> {
    let reported_error = output.as_ref().and_then(|output| output.error.clone());
    let has_answer = output
        .as_ref()
        .is_some_and(|output| output.text.is_some() || output.structured.is_some());
    if success && reported_error.is_none() && has_answer {
        return Ok(output.expect("has an answer"));
    }
    if NO_ACCOUNT_MARKERS.iter().any(|marker| printed.contains(marker)) {
        return Err(OneShotFailure::NoAccount(last_line(printed)));
    }
    let why = reported_error.unwrap_or_else(|| match (success, code) {
        (false, Some(code)) => format!("ah exited with {code}: {}", last_line(printed)),
        (false, None) => format!("ah was killed: {}", last_line(printed)),
        (true, _) => "the agent printed no answer".to_string(),
    });
    Err(OneShotFailure::HarnessFailed(why))
}

/// The last non-empty line of `text`, for a short failure message.
fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(300)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The operator's agent configuration from literal layer documents,
    /// resolved by the real resolver (as SAC-M14's own tests build theirs).
    fn configuration(layers: &[(&str, &str)]) -> AgentConfigResolution {
        use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
        use ah_config_types::sandbox_profiles::ConfigLayerView;
        let views: Vec<ConfigLayerView> = layers
            .iter()
            .map(|(tag, text)| ConfigLayerView {
                scope: ScopeRef::new(*tag, ConfigScopeTier::Configured),
                origin: None,
                document: serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap())
                    .unwrap(),
            })
            .collect();
        resolve_agent_config(&views, SessionPolicy::UNRESTRICTED, &NoConsent)
    }

    /// What SAC-M14's resolver itself makes of `tier` for this agent
    /// version, so these tests name no model the world data may change.
    fn resolver_says(
        config: &AgentConfigResolution,
        tier: &str,
        agent: AgentSoftware,
        version: &str,
    ) -> Result<String, String> {
        let target = TargetAgent::new(agent, Some(version.to_string()));
        ModelTiers::new(config, &target, &LaunchFacts::default())
            .resolve_tier(ModelTier::parse(tier).expect("a tier"))
            .map(|used| used.model)
    }

    /// With nothing configured, a tier resolves from ah-lib's world data for
    /// the agent's installed version (SAC-M14): Codex and Claude Code both
    /// have a fast model, so `no_fast_model` is not the answer for them.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unconfigured_tier_resolves_from_the_world_data() {
        let config = configuration(&[]);
        let world = ah_lib_loader::AhLib::embedded();
        for (agent, version) in [
            (AgentSoftware::Codex, "0.169.0"),
            (AgentSoftware::Codex, "0.167.1"),
            (AgentSoftware::Claude, "2.1.322"),
        ] {
            let expected = resolver_says(&config, "fast", agent, version)
                .unwrap_or_else(|reason| panic!("{agent:?} {version}: {reason}"));
            assert!(!expected.is_empty());
            assert_eq!(
                tier_model(&config, &world, "fast", agent, Some(version)).expect("a fast model"),
                expected,
                "{agent:?} {version}"
            );
        }
    }

    /// The operator's `agent-config.model-tiers` wins over the world data.
    #[test]
    #[serial_test::parallel(env)]
    fn the_operators_tier_overrides_the_world_data() {
        let config = configuration(&[(
            "user",
            "[agent-config.model-tiers.fast]\ncodex = \"the-operators-fast-model\"\n",
        )]);
        let world = ah_lib_loader::AhLib::embedded();
        assert_eq!(
            tier_model(
                &config,
                &world,
                "fast",
                AgentSoftware::Codex,
                Some("0.169.0")
            )
            .expect("the configured model"),
            "the-operators-fast-model"
        );
    }

    /// A tier the resolver cannot fill fails with the resolver's reason:
    /// `no_fast_model` for `fast`, `no_tier_model` for another tier, and a
    /// name that is not a tier is refused the same way.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unresolved_tier_fails_with_the_resolvers_reason() {
        let config = configuration(&[]);
        let world = ah_lib_loader::AhLib::embedded();
        let reason = resolver_says(&config, "fast", AgentSoftware::Grok, "1.0.77")
            .expect_err("grok records no catalog");
        let fast = tier_model(&config, &world, "fast", AgentSoftware::Grok, Some("1.0.77"))
            .expect_err("no fast model for grok");
        assert_eq!(fast.code(), "no_fast_model");
        assert!(fast.to_string().contains(&reason), "{fast}");
        let unknown = tier_model(&config, &world, "fast", AgentSoftware::Codex, None)
            .expect_err("an unknown codex version has no catalog");
        assert_eq!(unknown.code(), "no_fast_model");
        let other = tier_model(
            &config,
            &world,
            "strongest",
            AgentSoftware::Grok,
            Some("1.0.77"),
        )
        .expect_err("no strongest model for grok");
        assert_eq!(other.code(), "no_tier_model");
        let not_a_tier = tier_model(
            &config,
            &world,
            "quick",
            AgentSoftware::Claude,
            Some("2.1.322"),
        )
        .expect_err("not a tier");
        assert_eq!(not_a_tier.code(), "no_tier_model");
    }

    fn request(agent: AgentSoftware, model: ModelChoice) -> OneShotRequest {
        OneShotRequest {
            principal: Principal {
                user: "u".into(),
                tenant: "t".into(),
            },
            purpose: "test".into(),
            agent,
            model,
            system: "S".into(),
            input: "Q".into(),
            answer: AnswerForm::Text,
            deadline: Duration::from_secs(5),
            context: None,
        }
    }

    /// A call whose tier resolves to no model fails before anything is
    /// launched (the launcher points at no program, so a launch would fail
    /// with another code). The agent has a row and the version is the one
    /// the caller probed (seeded here at the row's minimum, so no agent
    /// binary is run); the tier is a name the resolver cannot fill for any
    /// agent, so the failure does not depend on the world data's contents.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_missing_tier_model_fails_without_a_launch() {
        let launcher = Launcher {
            ah_program: "/nonexistent/ah".into(),
            ..Launcher::default()
        };
        let table = OneShotTable::load(&ah_lib_loader::AhLib::embedded()).expect("table");
        let one_shot = OneShot::new(table, configuration(&[]), launcher);
        one_shot
            .versions
            .lock()
            .expect("versions")
            .insert(AgentSoftware::Claude, "2.1.322".into());
        let failure = one_shot
            .call(&request(
                AgentSoftware::Claude,
                ModelChoice::Tier("quick".into()),
            ))
            .await
            .expect_err("no model for a tier the resolver cannot fill");
        assert_eq!(failure.code(), "no_tier_model");
    }

    /// An agent with no row fails with `no_one_shot_mode`, before its
    /// version is probed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_agent_without_a_row_has_no_one_shot_mode() {
        let table = OneShotTable::load(&ah_lib_loader::AhLib::embedded()).expect("table");
        let one_shot = OneShot::new(table, configuration(&[]), Launcher::default());
        let failure = one_shot
            .call(&request(AgentSoftware::Amp, ModelChoice::Named("m".into())))
            .await
            .expect_err("amp has no row");
        assert_eq!(failure.code(), "no_one_shot_mode");
    }

    /// The prompt is the instructions, then the question.
    #[test]
    #[serial_test::parallel(env)]
    fn the_prompt_joins_system_and_input() {
        let request = request(AgentSoftware::Claude, ModelChoice::default());
        assert_eq!(request.prompt(), "S\n\nQ");
        let bare = OneShotRequest {
            system: " ".into(),
            ..request
        };
        assert_eq!(bare.prompt(), "Q");
    }

    /// The no-account markers match `ah`'s own refusal text.
    #[test]
    #[serial_test::parallel(env)]
    fn the_no_login_marker_matches_ahs_message() {
        let message = ah_agents::one_shot::no_login_message(AgentSoftware::AntiGravity)
            .expect("agy has a login message");
        assert!(
            NO_ACCOUNT_MARKERS.iter().any(|marker| message.contains(marker)),
            "{message}"
        );
    }
}

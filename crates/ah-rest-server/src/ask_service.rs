// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server-side `ah ask` primitive behind `POST /api/v1/ask`.
//!
//! The refinement and generation loops in `ah-lib/` are TypeScript. They decide
//! *what* to ask and *what to do with the answer*; they must never decide *how*
//! a provider is reached. Provider discovery, browser profiles, MITM-proxy
//! injection and third-party agent session lifetime are server-side concerns
//! (`Task-Orchestration-SDK.md` §"Credentials never cross the SDK boundary"),
//! so the loops call `sdk.ask()` and this endpoint does the work.
//!
//! The fan-out engine itself lives in the CLI binary — it is the only crate
//! that pulls in the browser-automation stack and the agent-CLI adapters — so
//! the engine is injected as an [`AskService`] on [`crate::state::AppState`] at
//! daemon startup, exactly like [`crate::vm_session_launcher::VmSessionLauncher`].
//! A server with no engine installed answers with a clear "not configured"
//! error rather than pretending the ask succeeded.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Thinking modality, mirroring the `ah ask` modality flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AskModality {
    /// `--instant`: no extended reasoning.
    Instant,
    /// `--deep-think`: extended reasoning, no web research.
    DeepThink,
    /// `--deep-research`: the deepest pass; the default for review rounds.
    #[default]
    DeepResearch,
}

/// One ask, as the SDK sends it.
///
/// Every field mirrors an `ah ask` flag so an operator can reason about the
/// endpoint using the CLI they already know. Credentials are conspicuously
/// absent: the caller never supplies them and never sees them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskRequest {
    /// The question. Carried in the body, not argv, because generation prompts
    /// routinely exceed every platform's argv limit.
    pub prompt: String,
    /// Restrict to one chat service.
    #[serde(default)]
    pub service: Option<String>,
    /// Fan out to every online service with a configured browser profile.
    #[serde(default)]
    pub all: bool,
    /// Also query local agents with active credentials.
    #[serde(default)]
    pub with_agents: bool,
    /// Query only local agents.
    #[serde(default)]
    pub only_agents: bool,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Allow managed login acquisition when a profile's session has expired.
    #[serde(default)]
    pub allow_login: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub browser_profile: Option<String>,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub modality: AskModality,
    /// Run in a temporary chat so the round neither reads nor writes
    /// cross-conversation memory — required for reviewer independence.
    #[serde(default)]
    pub incognito: bool,
    /// The shape the answer must have
    /// (`Task-Orchestration-SDK.md` §"Structured results", `ask` with a schema).
    ///
    /// The schema NEVER widens what an ask can reach: no provider selection, no
    /// credential, no endpoint. It constrains the answer's shape and nothing
    /// else — a parsing contract, not a capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<serde_json::Value>,
    /// How many times a provider whose answer did not validate is re-asked with
    /// the errors fed back, before it is reported as unable to satisfy the
    /// schema. Defaults to
    /// [`crate::output_schema::DEFAULT_OUTPUT_REPAIR_ATTEMPTS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_repair_attempts: Option<u32>,
}

/// One provider's answer, mirroring an `ah ask --json` `results[]` entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskProviderResult {
    pub provider: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The VALIDATED answer, when the ask declared a `schema`.
    ///
    /// Present only when this provider's answer satisfied the schema. A provider
    /// that could not is reported through `error` with `value` absent, so a
    /// four-way fan-out where three answered in shape is still a success and
    /// names the one that could not — the existing fan-out contract, extended to
    /// shape rather than replaced by it.
    ///
    /// Absent (not `null`) when the ask declared no schema: there is nothing to
    /// have validated, and a `null` there would read as "validated to nothing".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

/// The provider fan-out, as a hook the daemon installs.
#[async_trait]
pub trait AskService: Send + Sync {
    /// Fan out to the selected providers and return one record each.
    ///
    /// A provider that fails is reported as a result carrying `error`, not as
    /// an `Err` — a fan-out where three of four providers answered is a
    /// success. `Err` is reserved for "the ask could not be attempted".
    async fn ask(&self, request: &AskRequest) -> Result<Vec<AskProviderResult>, String>;
}

/// The default: no engine installed.
pub struct UnconfiguredAskService;

#[async_trait]
impl AskService for UnconfiguredAskService {
    async fn ask(&self, _request: &AskRequest) -> Result<Vec<AskProviderResult>, String> {
        Err("no ask engine is configured on this server; \
             `ah ask` requires a daemon started by the `ah` binary"
            .to_string())
    }
}

/// Convenience: build the default unconfigured service.
pub fn unconfigured_ask_service() -> Arc<dyn AskService> {
    Arc::new(UnconfiguredAskService)
}

// =============================================================================
// Rate accounting
// =============================================================================

/// Per-task ask accounting.
///
/// `ask` is the one SDK capability that spends real money on the user's behalf,
/// and unlike `spawnSession` it is deliberately NOT role-gated: reviewers,
/// triage passes and consolidation sub-agents all legitimately need it, and a
/// role gate there would push loop authors into laundering asks through a
/// manager session. The exposure that gate would have covered — a
/// prompt-injected session fanning out without bound — is covered here instead,
/// by counting every ask against its task and refusing past a ceiling.
///
/// The counter is per-process and in-memory: it bounds a runaway loop, which is
/// the realistic failure, not a determined attacker who can restart the daemon.
#[derive(Debug)]
pub struct AskAccounting {
    counts: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    limit: u64,
}

/// Asks a single task may make before the endpoint starts refusing.
///
/// A full `--until-converged` campaign is bounded by `MAX_ROUNDS` (25) ×
/// subsystems × reviewers-per-round, so a real campaign lands well under this;
/// a loop that reaches it is looping, not working.
pub const DEFAULT_ASK_LIMIT_PER_TASK: u64 = 2000;

impl Default for AskAccounting {
    fn default() -> Self {
        Self::with_limit(DEFAULT_ASK_LIMIT_PER_TASK)
    }
}

impl AskAccounting {
    pub fn with_limit(limit: u64) -> Self {
        Self {
            counts: std::sync::Mutex::new(std::collections::HashMap::new()),
            limit,
        }
    }

    /// Charge one ask to `task_id`, returning the new total, or `Err` with the
    /// ceiling once the task has spent its allowance.
    pub fn charge(&self, task_id: &str) -> Result<u64, u64> {
        let mut counts = match self.counts.lock() {
            Ok(counts) => counts,
            // A poisoned counter must not become a bypass: refuse instead.
            Err(poisoned) => poisoned.into_inner(),
        };
        let spent = counts.entry(task_id.to_string()).or_insert(0);
        if *spent >= self.limit {
            return Err(self.limit);
        }
        *spent += 1;
        Ok(*spent)
    }

    /// Asks charged to `task_id` so far.
    pub fn spent(&self, task_id: &str) -> u64 {
        self.counts
            .lock()
            .map(|counts| counts.get(task_id).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }
}

// =============================================================================
// Test stub
// =============================================================================

/// An ask engine that replays a canned answer and records every request.
///
/// Lives in the production crate (not behind `#[cfg(test)]`) so the
/// integration tests in `ah-rest-server/tests/` can install one without going
/// through dev-dependencies — the same arrangement as
/// [`crate::vm_session_launcher::StubVmSessionLauncher`].
pub struct StubAskService {
    pub calls: tokio::sync::Mutex<Vec<AskRequest>>,
    answer: String,
    fail_with: Option<String>,
    /// Per-provider answer scripts, consumed one entry per call to that
    /// provider. The last entry repeats once the script runs out, so
    /// "never in shape" is one entry rather than a guess at the repair budget.
    scripted: Option<std::collections::HashMap<String, Vec<String>>>,
    /// How many times each provider has been asked, so a script can advance.
    turns: std::sync::Mutex<std::collections::HashMap<String, usize>>,
}

impl StubAskService {
    pub fn answering(answer: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            calls: tokio::sync::Mutex::new(Vec::new()),
            answer: answer.into(),
            fail_with: None,
            scripted: None,
            turns: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    pub fn failing(error: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            calls: tokio::sync::Mutex::new(Vec::new()),
            answer: String::new(),
            fail_with: Some(error.into()),
            scripted: None,
            turns: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// A fan-out whose providers answer from their OWN scripts, turn by turn.
    ///
    /// Keyed by provider name, never by arrival order: a schema repair re-asks
    /// one provider while its siblings are already done, so an ordinal script
    /// would answer whichever request happened to land next. See
    /// `E2E-Orchestration-SDK-Testing-Design.md` §"The determinism rule".
    pub fn scripted(script: Vec<(&str, Vec<&str>)>) -> Arc<Self> {
        Arc::new(Self {
            calls: tokio::sync::Mutex::new(Vec::new()),
            answer: String::new(),
            fail_with: None,
            scripted: Some(
                script
                    .into_iter()
                    .map(|(provider, turns)| {
                        (
                            provider.to_string(),
                            turns.into_iter().map(str::to_string).collect(),
                        )
                    })
                    .collect(),
            ),
            turns: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    pub async fn prompts(&self) -> Vec<String> {
        self.calls.lock().await.iter().map(|call| call.prompt.clone()).collect()
    }

    fn next_turn(&self, provider: &str) -> usize {
        let mut turns = match self.turns.lock() {
            Ok(turns) => turns,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entry = turns.entry(provider.to_string()).or_insert(0);
        let turn = *entry;
        *entry += 1;
        turn
    }
}

#[async_trait]
impl AskService for StubAskService {
    async fn ask(&self, request: &AskRequest) -> Result<Vec<AskProviderResult>, String> {
        self.calls.lock().await.push(request.clone());
        if let Some(error) = &self.fail_with {
            return Err(error.clone());
        }
        let record = |provider: String, content: String| AskProviderResult {
            provider,
            content,
            model: Some("stub-model".to_string()),
            duration_ms: Some(0),
            error: None,
            conversation_id: None,
            value: None,
        };
        let Some(scripted) = self.scripted.as_ref() else {
            return Ok(vec![record(
                request.service.clone().unwrap_or_else(|| "stub".to_string()),
                self.answer.clone(),
            )]);
        };

        // `include` narrows a fan-out to named providers; a schema repair uses it
        // to re-ask exactly the provider that failed.
        let mut results = Vec::new();
        for (provider, turns) in scripted {
            if !request.include.is_empty() && !request.include.iter().any(|name| name == provider) {
                continue;
            }
            let turn = self.next_turn(provider);
            let content = turns.get(turn).or_else(|| turns.last()).cloned().unwrap_or_default();
            results.push(record(provider.clone(), content));
        }
        results.sort_by(|left, right| left.provider.cmp(&right.provider));
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn accounting_is_per_task_and_bounded() {
        let accounting = AskAccounting::with_limit(2);
        assert_eq!(accounting.charge("t-1"), Ok(1));
        assert_eq!(accounting.charge("t-1"), Ok(2));
        // The third ask for t-1 is refused, and names the ceiling.
        assert_eq!(accounting.charge("t-1"), Err(2));
        // A different task still has its own full allowance: one runaway
        // campaign must not silence every other task on the daemon.
        assert_eq!(accounting.charge("t-2"), Ok(1));
        assert_eq!(accounting.spent("t-1"), 2);
        assert_eq!(accounting.spent("never-asked"), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn modality_round_trips_over_the_wire_in_the_sdk_vocabulary() {
        // The TypeScript side sends the same kebab-case tokens the CLI flags
        // use, so an operator reading a request body recognises `ah ask`.
        let json = serde_json::to_string(&AskModality::DeepResearch).unwrap();
        assert_eq!(json, "\"deep-research\"");
        assert_eq!(
            serde_json::from_str::<AskModality>("\"deep-think\"").unwrap(),
            AskModality::DeepThink
        );
        // An ask that names no modality gets the deepest pass, matching the
        // review default in `Spec-Writing.md`.
        let request: AskRequest = serde_json::from_str(r#"{"prompt":"hi"}"#).unwrap();
        assert_eq!(request.modality, AskModality::DeepResearch);
        assert!(!request.only_agents);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unconfigured_service_refuses_rather_than_faking_an_answer() {
        let err = UnconfiguredAskService
            .ask(&AskRequest {
                prompt: "hi".to_string(),
                ..AskRequest::default()
            })
            .await
            .unwrap_err();
        assert!(err.contains("no ask engine is configured"), "{err}");
    }
}

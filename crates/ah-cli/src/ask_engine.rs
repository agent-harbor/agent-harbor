// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`AskService`] implementation behind `POST /api/v1/ask`.
//!
//! `ah ask` and the REST endpoint are the same fan-out: discover providers,
//! query them in parallel, return one record each. The difference is only who
//! calls it and what they do with the answers — the CLI renders them, the
//! endpoint serialises them.
//!
//! It lives here rather than in `ah-rest-server` because this crate is the only
//! one that links the browser-automation stack and the agent-CLI adapters. The
//! daemon installs it on `AppState` at startup, exactly as it installs a
//! `VmSessionLauncher`; a server built without the CLI keeps the unconfigured
//! service and says so.
//!
//! This placement is what keeps credentials off the SDK boundary. The
//! TypeScript loops in `ah-lib/` name providers and a modality; browser
//! profiles, login acquisition and third-party agent session lifetime are
//! resolved here, in the process that owns them.

use crate::config::Config;
use crate::parallel_query::{self, AgentLlmEndpoint, QueryConfig};
use crate::provider_discovery::{self, AgentAuthPolicy, SelectionMode};
use ah_config_types::ask::{AskConfig, ThinkingLevel};
use ah_rest_server::ask_service::{AskModality, AskProviderResult, AskRequest, AskService};
use async_trait::async_trait;
use clap::ValueEnum;
use tracing::debug;

/// The real fan-out, driven by the daemon's resolved configuration.
pub struct CliAskService {
    ask_config: AskConfig,
    /// The deployment's LLM proxy, if it configured one. Local agent CLIs are
    /// pinned at it so their credentials are the deployment's, not the
    /// caller's — this is what lets an ask carry no secret at any layer above.
    agent_llm_endpoint: Option<AgentLlmEndpoint>,
}

impl CliAskService {
    /// Build the service from a resolved [`Config`] and the deployment's LLM
    /// proxy URL (`execution.default_llm_provider_url`), if it has one.
    pub fn new(config: &Config, llm_provider_url: Option<String>) -> Self {
        Self::with_model(config, llm_provider_url, None)
    }

    /// As [`Self::new`], plus the model that proxy serves
    /// (`execution.default_model`).
    ///
    /// Separate constructor rather than a changed signature because most
    /// callers have no model to declare, and the ones that do are the ones that
    /// configured a proxy. See [`AgentLlmEndpoint::model`] for why a model is
    /// not optional for every agent.
    pub fn with_model(
        config: &Config,
        llm_provider_url: Option<String>,
        model: Option<String>,
    ) -> Self {
        Self {
            ask_config: config.ask().cloned().unwrap_or_default(),
            agent_llm_endpoint: Self::endpoint(llm_provider_url, model),
        }
    }

    /// Build the service from configuration loaded off disk.
    ///
    /// The daemon has no `Config` in hand at the point it wires `AppState`, and
    /// a failure to read `config.toml` must not stop the daemon from starting —
    /// asks then run on the documented defaults, which is what the CLI does for
    /// an absent `[ask]` section anyway.
    pub fn from_ambient_config(llm_provider_url: Option<String>) -> Self {
        Self::from_ambient_config_with_model(llm_provider_url, None)
    }

    /// As [`Self::from_ambient_config`], plus the model that proxy serves.
    pub fn from_ambient_config_with_model(
        llm_provider_url: Option<String>,
        model: Option<String>,
    ) -> Self {
        let ask_config = crate::config::load_config(None, None, None)
            .ok()
            .and_then(|resolved| resolved.config.ask().cloned())
            .unwrap_or_default();
        Self {
            ask_config,
            agent_llm_endpoint: Self::endpoint(llm_provider_url, model),
        }
    }

    fn endpoint(
        llm_provider_url: Option<String>,
        model: Option<String>,
    ) -> Option<AgentLlmEndpoint> {
        llm_provider_url
            .filter(|url| !url.trim().is_empty())
            .map(|base_url| AgentLlmEndpoint {
                base_url,
                // The proxy holds the real provider credential. The agent still
                // needs *some* key present or it falls back to an interactive
                // login no daemon can complete, so it gets a placeholder that only
                // has to satisfy that check.
                api_key: Some(PROXY_PLACEHOLDER_KEY.to_string()),
                model: model.filter(|model| !model.trim().is_empty()),
            })
    }

    /// What an agent counts as usable here.
    fn auth_policy(&self) -> AgentAuthPolicy {
        if self.agent_llm_endpoint.is_some() {
            AgentAuthPolicy::ProvidedByProxy
        } else {
            AgentAuthPolicy::RequireLocalCredentials
        }
    }
}

/// The key handed to a proxied agent CLI. Not a secret and not treated as one:
/// the proxy authenticates upstream on the deployment's behalf.
const PROXY_PLACEHOLDER_KEY: &str = "ah-proxy-managed";

/// Map the SDK's modality to the browser adapter's reasoning level.
///
/// `deep-research` is the service's separate multi-step research feature; it
/// also raises the reasoning level, matching `ah ask --deep-research`'s
/// documented "defaults thinking to deep-think".
fn thinking_level_for(modality: AskModality) -> ThinkingLevel {
    match modality {
        AskModality::Instant => ThinkingLevel::Instant,
        AskModality::DeepThink | AskModality::DeepResearch => ThinkingLevel::DeepThink,
    }
}

/// Pick the provider-selection mode from the request's flags, mirroring the
/// precedence `ah ask` applies to `--only-agents` / `--all` / `--service`.
fn selection_mode(request: &AskRequest) -> Result<SelectionMode, String> {
    if request.only_agents {
        return Ok(SelectionMode::OnlyAgents);
    }
    if request.all {
        return Ok(SelectionMode::All);
    }
    match request.service.as_deref() {
        // Reuse the CLI's own `--service` parser so the endpoint accepts
        // exactly the names `ah ask --service` does, case-insensitively.
        Some(name) => <crate::cloud_coding::ChatService as ValueEnum>::from_str(name, true)
            .map(SelectionMode::Specific)
            .map_err(|_| format!("unknown chat service '{name}'")),
        None => Ok(SelectionMode::First),
    }
}

#[async_trait]
impl AskService for CliAskService {
    async fn ask(&self, request: &AskRequest) -> Result<Vec<AskProviderResult>, String> {
        let mode = selection_mode(request)?;

        let browser_profile = request
            .browser_profile
            .as_deref()
            .or(self.ask_config.browser_profile.as_deref());

        let chat_services = if matches!(mode, SelectionMode::OnlyAgents) {
            Vec::new()
        } else {
            provider_discovery::discover_chat_services(browser_profile)
        };
        let agents = if request.with_agents || matches!(mode, SelectionMode::OnlyAgents) {
            provider_discovery::discover_agents(self.auth_policy()).await
        } else {
            Vec::new()
        };

        let providers = provider_discovery::select_providers(
            chat_services,
            agents,
            &self.ask_config.service_preference_or_default(),
            &self.ask_config.agent_preference_or_default(),
            &mode,
            request.with_agents,
            (!request.include.is_empty()).then_some(request.include.as_slice()),
            (!request.exclude.is_empty()).then_some(request.exclude.as_slice()),
        );

        if providers.is_empty() {
            return Err("No available providers found.\n\n\
                 To set up a browser profile:\n  \
                 ah browser-profiles create default && ah browser-profiles login\n\n\
                 To use local agents:\n  \
                 pass onlyAgents\n\n\
                 To allow managed login acquisition:\n  \
                 pass allowLogin"
                .to_string());
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "ask endpoint selected providers"
        );

        let query_config = QueryConfig {
            timeout_secs: request.timeout_seconds.unwrap_or_else(|| {
                if matches!(request.modality, AskModality::DeepResearch) {
                    DEEP_RESEARCH_TIMEOUT_SECS
                } else {
                    self.ask_config.timeout_or_default()
                }
            }),
            stream: request.stream,
            deep_research: matches!(request.modality, AskModality::DeepResearch),
            thinking_level: thinking_level_for(request.modality),
            // An ask over REST always starts a fresh chat. Continuation is a
            // per-conversation affordance of the interactive CLI; a loop that
            // needs prior context puts it in the prompt.
            continuation: crate::cloud_coding::ChatContinuation {
                conversation_id: None,
                continue_session: false,
            },
            browser_engine: crate::browser_engine::BrowserEngine::resolve(None)
                .map_err(|err| format!("failed to resolve browser engine: {err}"))?,
            incognito: request.incognito,
            // A daemon has no human at a terminal, so a login surface no one
            // can complete must never be raised: fail fast unless the caller
            // explicitly asked for managed login acquisition.
            non_interactive: !request.allow_login,
            agent_llm_endpoint: self.agent_llm_endpoint.clone(),
        };

        let results = parallel_query::query_parallel(&request.prompt, &providers, &query_config)
            .await
            .into_iter()
            .map(|result| AskProviderResult {
                provider: result.provider,
                content: result.content,
                model: result.model,
                duration_ms: result.duration_ms,
                error: result.error,
                conversation_id: result.conversation_id,
            })
            .collect();

        Ok(results)
    }
}

/// Deep research is a multi-step browse-and-plan pass; the CLI gives it ten
/// minutes by default and so does the endpoint.
const DEEP_RESEARCH_TIMEOUT_SECS: u64 = 600;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_mode_follows_the_cli_precedence() {
        let only_agents = AskRequest {
            only_agents: true,
            all: true,
            service: Some("chatgpt".to_string()),
            ..AskRequest::default()
        };
        assert!(matches!(
            selection_mode(&only_agents).unwrap(),
            SelectionMode::OnlyAgents
        ));

        let all = AskRequest {
            all: true,
            service: Some("chatgpt".to_string()),
            ..AskRequest::default()
        };
        assert!(matches!(selection_mode(&all).unwrap(), SelectionMode::All));

        let specific = AskRequest {
            service: Some("gemini".to_string()),
            ..AskRequest::default()
        };
        assert!(matches!(
            selection_mode(&specific).unwrap(),
            SelectionMode::Specific(crate::cloud_coding::ChatService::Gemini)
        ));

        assert!(matches!(
            selection_mode(&AskRequest::default()).unwrap(),
            SelectionMode::First
        ));

        // A typo names a service that does not exist; say so rather than
        // silently falling back to whatever provider happens to be first.
        let err = selection_mode(&AskRequest {
            service: Some("chatgtp".to_string()),
            ..AskRequest::default()
        })
        .unwrap_err();
        assert!(err.contains("chatgtp"), "{err}");
    }

    // Whether a local agent counts as usable is the whole credentials
    // question. With a proxy configured the deployment holds the credential,
    // so demanding a local login would reject exactly the agents it can drive
    // — and would push per-agent secrets back out to every caller.
    #[test]
    fn a_configured_proxy_is_what_makes_an_agent_usable() {
        let service = |url: Option<&str>| CliAskService {
            ask_config: AskConfig::default(),
            // No model: what this test is about is that the URL alone decides
            // usability. A deployment that names a proxy but no model is the
            // common case, and it must still make its agents usable.
            agent_llm_endpoint: CliAskService::endpoint(url.map(str::to_string), None),
        };

        let proxied = service(Some("http://127.0.0.1:9/v1"));
        assert_eq!(proxied.auth_policy(), AgentAuthPolicy::ProvidedByProxy);
        // The agent is handed the proxy's placeholder, never a real secret.
        assert_eq!(
            proxied.agent_llm_endpoint.as_ref().unwrap().api_key.as_deref(),
            Some(PROXY_PLACEHOLDER_KEY)
        );

        assert_eq!(
            service(None).auth_policy(),
            AgentAuthPolicy::RequireLocalCredentials
        );

        // A blank URL is not a proxy. Treating it as one would silently accept
        // unauthenticated agents and pin them at nothing.
        let blank = service(Some("   "));
        assert_eq!(
            blank.auth_policy(),
            AgentAuthPolicy::RequireLocalCredentials
        );
        assert!(blank.agent_llm_endpoint.is_none());
    }

    // `--deep-research` raises the reasoning level as well as turning on the
    // multi-step feature; `--instant` must not.
    #[test]
    fn modality_maps_onto_the_reasoning_level() {
        assert_eq!(
            thinking_level_for(AskModality::Instant),
            ThinkingLevel::Instant
        );
        assert_eq!(
            thinking_level_for(AskModality::DeepThink),
            ThinkingLevel::DeepThink
        );
        assert_eq!(
            thinking_level_for(AskModality::DeepResearch),
            ThinkingLevel::DeepThink
        );
    }
}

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
use ah_agents::llm_credentials::AgentCredential;
use ah_config_types::ask::{AskConfig, ThinkingLevel};
use ah_rest_server::ask_service::{AskModality, AskProviderResult, AskRequest, AskService};
use async_trait::async_trait;
use clap::ValueEnum;
use tracing::debug;

/// The real fan-out, driven by the daemon's resolved configuration.
pub struct CliAskService {
    ask_config: AskConfig,
    /// The deployment's LLM proxy, if it configured one. Local agent CLIs are
    /// pinned at it so an ask carries no secret at any layer above — the proxy
    /// authenticates upstream. Pinning is unconditional; which credential the
    /// agent presents to the proxy is not (see [`AgentLlmEndpoint::api_key`]).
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
        let configured_key =
            Self::configured_key_for(config.llm_provider(), llm_provider_url.as_deref());
        Self {
            ask_config: config.ask().cloned().unwrap_or_default(),
            agent_llm_endpoint: Self::endpoint_with_credential(
                llm_provider_url,
                model,
                configured_key,
            ),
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
        let resolved = crate::config::load_config(None, None, None).ok();
        let ask_config = resolved
            .as_ref()
            .and_then(|resolved| resolved.config.ask().cloned())
            .unwrap_or_default();
        // The deployment's own credential for this endpoint, if its config
        // declares one. Absent a config file there is none, and the operator's
        // exported credential (or the placeholder) applies instead.
        let configured_key = resolved.as_ref().and_then(|resolved| {
            Self::configured_key_for(resolved.config.llm_provider(), llm_provider_url.as_deref())
        });
        Self {
            ask_config,
            agent_llm_endpoint: Self::endpoint_with_credential(
                llm_provider_url,
                model,
                configured_key,
            ),
        }
    }

    /// The endpoint local agent CLIs are pinned to, plus the credential the
    /// DEPLOYMENT configured for it, if it configured one.
    ///
    /// `configured_key` is a real credential — an `[[llm-provider]]` preset's
    /// `api-key-file` / `api-key-env` / `api-key` for this base URL. It is a
    /// deliberate deployment choice and therefore displaces whatever the
    /// operator exported. With no such preset the agent keeps the operator's
    /// own credential and only falls back to [`PROXY_PLACEHOLDER_KEY`] when
    /// there is none — see [`ah_agents::llm_credentials`] and
    /// `specs/LLM-Request-Capture.md`.
    pub(crate) fn endpoint_with_credential(
        llm_provider_url: Option<String>,
        model: Option<String>,
        configured_key: Option<String>,
    ) -> Option<AgentLlmEndpoint> {
        llm_provider_url
            .filter(|url| !url.trim().is_empty())
            .map(|base_url| AgentLlmEndpoint {
                base_url,
                api_key: match configured_key
                    .map(|key| key.trim().to_string())
                    .filter(|key| !key.is_empty())
                {
                    Some(key) => AgentCredential::Configured(key),
                    // No deployment credential. The agent still needs *some*
                    // key present or it falls back to an interactive login no
                    // daemon can complete, so it gets a placeholder that only
                    // has to satisfy that check — and only where the operator
                    // has not exported a credential of their own.
                    None => AgentCredential::Placeholder(PROXY_PLACEHOLDER_KEY.to_string()),
                },
                model: model.filter(|model| !model.trim().is_empty()),
            })
    }

    /// The credential a `[[llm-provider]]` preset declares for `base_url`.
    ///
    /// The presets are the documented place a deployment names a real provider
    /// credential (`specs/Configuration.md` §"LLM Provider Presets",
    /// resolution order `api-key-file > api-key-env > api-key`). Matched by base
    /// URL rather than by name because the ask fan-out is handed a URL — the
    /// deployment's proxy — and not the alias it may have been written as.
    ///
    /// A preset that cannot be read is not an error here: the ask still runs,
    /// with the operator's own credential or the placeholder.
    pub(crate) fn configured_key_for(
        presets: &[ah_config_types::llm_provider::LlmProviderPreset],
        base_url: Option<&str>,
    ) -> Option<String> {
        let base_url = base_url?.trim().trim_end_matches('/');
        presets
            .iter()
            .find(|preset| preset.base_url.trim().trim_end_matches('/') == base_url)
            .and_then(|preset| match preset.resolve_api_key() {
                Ok(key) => key,
                Err(error) => {
                    debug!(
                        preset = %preset.name,
                        %error,
                        "could not resolve the [[llm-provider]] preset's api key; \
                         falling back to the operator's own credential"
                    );
                    None
                }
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

/// The LAST-RESORT value handed to a proxied agent CLI.
///
/// Not a secret, not a credential, and not treated as one: it exists only
/// because several CLIs refuse to launch without *some* key and fall back to an
/// interactive login no daemon can complete. It is used when the deployment
/// configured no credential AND the operator exported none — an operator who
/// exported one keeps it, and it reaches the proxy verbatim. See
/// [`ah_agents::llm_credentials`].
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
            uploads: Vec::new(),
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
            // A daemon has no terminal: the record goes to its log only.
            delivery_log: Default::default(),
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
                // Shape is not this layer's business. Neither transport the
                // fan-out has — a browser chat session, an agent CLI — exposes a
                // response-format knob, so the schema is enforced where the ONE
                // validator lives: `ah_rest_server::output_schema`, called by the
                // `/ask` handler after this returns. Filling `value` here would
                // be a second validator disagreeing with the first.
                value: None,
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn a_configured_proxy_is_what_makes_an_agent_usable() {
        let service = |url: Option<&str>| CliAskService {
            ask_config: AskConfig::default(),
            // No model: what this test is about is that the URL alone decides
            // usability. A deployment that names a proxy but no model is the
            // common case, and it must still make its agents usable.
            agent_llm_endpoint: CliAskService::endpoint_with_credential(
                url.map(str::to_string),
                None,
                None,
            ),
        };

        let proxied = service(Some("http://127.0.0.1:9/v1"));
        assert_eq!(proxied.auth_policy(), AgentAuthPolicy::ProvidedByProxy);
        // The agent is handed the proxy's placeholder, never a real secret —
        // and it is marked AS a placeholder, which is what keeps it from
        // displacing a credential the operator exported for themselves.
        assert_eq!(
            proxied.agent_llm_endpoint.as_ref().unwrap().api_key,
            AgentCredential::Placeholder(PROXY_PLACEHOLDER_KEY.to_string())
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

    /// A `[[llm-provider]]` preset for the deployment's endpoint supplies a
    /// REAL credential, and a real credential is not a placeholder.
    ///
    /// That is the whole difference: the deployment's key is a deliberate
    /// choice and displaces whatever the caller exported, while the placeholder
    /// exists only so a CLI that demands a key will start and must never
    /// displace anything. See `ah_agents::llm_credentials`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_preset_for_the_endpoint_supplies_a_real_credential() {
        use ah_config_types::llm_provider::LlmProviderPreset;

        let presets = vec![
            LlmProviderPreset::new("other", "https://elsewhere.example/v1")
                .with_api_key("not-this-one"),
            LlmProviderPreset::new("work-proxy", "http://127.0.0.1:9/v1")
                .with_api_key("sk-deployment"),
        ];

        assert_eq!(
            CliAskService::endpoint_with_credential(
                Some("http://127.0.0.1:9/v1".to_string()),
                None,
                CliAskService::configured_key_for(&presets, Some("http://127.0.0.1:9/v1")),
            )
            .unwrap()
            .api_key,
            AgentCredential::Configured("sk-deployment".to_string())
        );

        // A trailing slash is the same endpoint, not a different one.
        assert_eq!(
            CliAskService::configured_key_for(&presets, Some("http://127.0.0.1:9/v1/")).as_deref(),
            Some("sk-deployment")
        );

        // No preset for this endpoint: the caller's own credential stands, and
        // the placeholder is only a fallback for when they have none.
        assert_eq!(
            CliAskService::configured_key_for(&presets, Some("http://127.0.0.1:10/v1")),
            None
        );
        assert_eq!(
            CliAskService::endpoint_with_credential(
                Some("http://127.0.0.1:10/v1".to_string()),
                None,
                None,
            )
            .unwrap()
            .api_key,
            AgentCredential::Placeholder(PROXY_PLACEHOLDER_KEY.to_string())
        );

        // A preset that declares no key is not a credential.
        let keyless = vec![LlmProviderPreset::new("local", "http://127.0.0.1:9/v1")];
        assert_eq!(
            CliAskService::configured_key_for(&keyless, Some("http://127.0.0.1:9/v1")),
            None
        );
    }

    // `--deep-research` raises the reasoning level as well as turning on the
    // multi-step feature; `--instant` must not.
    #[test]
    #[serial_test::parallel(env)]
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

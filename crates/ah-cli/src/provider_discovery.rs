// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider discovery for `ah ask` and `ah research` commands.
//!
//! Discovers which chat services have authenticated browser profiles and which
//! local agent CLIs have active credentials.

use crate::cloud_coding::ChatService;
use crate::health::agents::collect_agent_health;
use agent_browser_profiles::{self, DiscoveredProfile, load_profile, resolve_profile_dir};
use ah_config_types::research::ResearchService;
use tracing::{debug, warn};

/// A discovered provider that can answer questions.
#[derive(Debug, Clone)]
pub(crate) enum Provider {
    /// A browser-automated chat service with a profile.
    ChatService {
        service: ChatService,
        profile: DiscoveredProfile,
    },
    /// A local agent CLI (e.g., claude, codex).
    Agent { name: String },
}

impl Provider {
    /// Get the display name for this provider.
    pub fn name(&self) -> &str {
        match self {
            Provider::ChatService { service, .. } => match service {
                ChatService::ChatGpt => "chatgpt",
                ChatService::Claude => "claude",
                ChatService::Gemini => "gemini",
                ChatService::Grok => "grok",
            },
            Provider::Agent { name } => name,
        }
    }
}

/// Discover which chat services have authenticated browser profiles.
///
/// Scans browser profiles to find services with valid login sessions.
pub(crate) fn discover_chat_services(
    browser_profile: Option<&str>,
) -> Vec<(ChatService, DiscoveredProfile)> {
    let all_services = [
        ChatService::ChatGpt,
        ChatService::Claude,
        ChatService::Gemini,
        ChatService::Grok,
    ];

    let mut available = Vec::new();

    // Resolve profile name: use explicit or "default"
    let profile_name = browser_profile.unwrap_or("default");

    let profile_dir = match resolve_profile_dir(Some(profile_name)) {
        Ok(dir) => dir,
        Err(e) => {
            debug!(error = %e, "Failed to resolve browser profile directory");
            return available;
        }
    };

    let profile = match load_profile(&profile_dir) {
        Ok(p) => p,
        Err(e) => {
            debug!(error = %e, "Failed to load browser profile");
            return available;
        }
    };

    // Check which services have login expectations in this profile
    for service in &all_services {
        let expected_origin = service.expected_origin();
        let has_login = profile
            .metadata
            .login_expectations
            .iter()
            .any(|exp| exp.origins.iter().any(|o| o.contains(expected_origin)));

        if has_login {
            debug!(service = %service, "Found authenticated browser profile");
            available.push((*service, profile.clone()));
        }
    }

    available
}

/// Discover local agents with active credentials.
pub(crate) async fn discover_agents() -> Vec<String> {
    let statuses = collect_agent_health(None).await;
    statuses
        .into_iter()
        .filter(|s| s.available && s.authenticated)
        .map(|s| s.name)
        .collect()
}

/// Mode for provider selection.
#[derive(Debug, Clone)]
pub(crate) enum SelectionMode {
    /// Use first available service (default for `ah ask`)
    First,
    /// Use all available services
    All,
    /// Only use local agents
    OnlyAgents,
    /// Use a specific service
    Specific(ChatService),
}

/// Select providers based on available services, preferences, and filters.
pub(crate) fn select_providers(
    chat_services: Vec<(ChatService, DiscoveredProfile)>,
    agents: Vec<String>,
    service_preference: &[ResearchService],
    agent_preference: &[String],
    mode: &SelectionMode,
    with_agents: bool,
    include: Option<&[String]>,
    exclude: Option<&[String]>,
) -> Vec<Provider> {
    let mut providers = Vec::new();

    match mode {
        SelectionMode::Specific(service) => {
            // Use only the specific service
            if let Some((_, profile)) = chat_services.iter().find(|(s, _)| s == service) {
                providers.push(Provider::ChatService {
                    service: *service,
                    profile: profile.clone(),
                });
            } else {
                warn!(service = %service, "Requested service not available in browser profile");
            }
        }
        SelectionMode::First => {
            // Pick the first available service based on preference order
            for pref in service_preference {
                let chat_service = research_service_to_chat_service(*pref);
                if let Some((_, profile)) = chat_services.iter().find(|(s, _)| *s == chat_service) {
                    providers.push(Provider::ChatService {
                        service: chat_service,
                        profile: profile.clone(),
                    });
                    break;
                }
            }
            // Also add first agent if --with-agents
            if with_agents {
                for pref in agent_preference {
                    if agents.contains(pref) {
                        providers.push(Provider::Agent { name: pref.clone() });
                        break;
                    }
                }
            }
        }
        SelectionMode::All => {
            // Add all available services in preference order
            for pref in service_preference {
                let chat_service = research_service_to_chat_service(*pref);
                if let Some((_, profile)) = chat_services.iter().find(|(s, _)| *s == chat_service) {
                    providers.push(Provider::ChatService {
                        service: chat_service,
                        profile: profile.clone(),
                    });
                }
            }
            // Also add agents if --with-agents
            if with_agents {
                for pref in agent_preference {
                    if agents.contains(pref) {
                        providers.push(Provider::Agent { name: pref.clone() });
                    }
                }
            }
        }
        SelectionMode::OnlyAgents => {
            // Only agents in preference order
            for pref in agent_preference {
                if agents.contains(pref) {
                    providers.push(Provider::Agent { name: pref.clone() });
                }
            }
        }
    }

    // Apply include/exclude filters
    if let Some(include_list) = include {
        providers.retain(|p| include_list.iter().any(|i| i.eq_ignore_ascii_case(p.name())));
    }
    if let Some(exclude_list) = exclude {
        providers.retain(|p| !exclude_list.iter().any(|e| e.eq_ignore_ascii_case(p.name())));
    }

    providers
}

/// Convert ResearchService config enum to ChatService CLI enum.
fn research_service_to_chat_service(service: ResearchService) -> ChatService {
    match service {
        ResearchService::Chatgpt => ChatService::ChatGpt,
        ResearchService::Claude => ChatService::Claude,
        ResearchService::Gemini => ChatService::Gemini,
        ResearchService::Grok => ChatService::Grok,
    }
}

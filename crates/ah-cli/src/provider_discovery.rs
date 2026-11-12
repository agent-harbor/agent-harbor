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
use std::collections::HashMap;
use tracing::{debug, warn};

/// A discovered provider that can answer questions.
#[derive(Debug, Clone)]
pub(crate) enum Provider {
    /// A browser-automated chat service with a profile.
    ///
    /// `profile` is boxed because [`DiscoveredProfile`] embeds the full v2
    /// metadata payload (which is significantly larger than the [`Agent`]
    /// variant), so we keep the enum stack footprint small.
    ChatService {
        service: ChatService,
        profile: Box<DiscoveredProfile>,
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

const ALL_SERVICES: [ChatService; 4] = [
    ChatService::ChatGpt,
    ChatService::Claude,
    ChatService::Gemini,
    ChatService::Grok,
];

/// Discover which chat services have authenticated browser profiles.
///
/// When `browser_profile` is specified, only that profile is scanned.
/// When `None`, all profiles in the base directory are scanned and the best
/// profile for each service is returned (see [`discover_from_profiles_in`]).
pub(crate) fn discover_chat_services(
    browser_profile: Option<&str>,
) -> Vec<(ChatService, DiscoveredProfile)> {
    if let Some(name) = browser_profile {
        return discover_from_single_profile(name);
    }

    discover_from_all_profiles()
}

/// Scan a single named profile for available services.
fn discover_from_single_profile(profile_name: &str) -> Vec<(ChatService, DiscoveredProfile)> {
    let mut available = Vec::new();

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

    available.extend(
        services_offered_by(&profile)
            .into_iter()
            .map(|(service, _)| (service, profile.clone())),
    );
    available
}

/// Scan all profiles in the base directory and return the best profile per service.
fn discover_from_all_profiles() -> Vec<(ChatService, DiscoveredProfile)> {
    let base_dir = match agent_browser_profiles::resolve_base_dir() {
        Ok(dir) => dir,
        Err(e) => {
            debug!(error = %e, "Failed to resolve browser profiles base directory");
            return Vec::new();
        }
    };
    discover_from_profiles_in(&base_dir)
}

/// Scan every profile under `base_dir` and return the best profile per service.
///
/// When several profiles offer the same service, one whose cookie store holds
/// the service's session cookies wins over one that only lists the service in
/// its metadata: a listed origin says the profile was logged in once, and
/// `ah credentials pull` can hold a profile's cookies back (a device-bound
/// session) while its metadata still lists the service. Among equals,
/// "default" is preferred, then the first name alphabetically.
fn discover_from_profiles_in(base_dir: &std::path::Path) -> Vec<(ChatService, DiscoveredProfile)> {
    if !base_dir.exists() {
        debug!("Browser profiles directory does not exist");
        return Vec::new();
    }

    let entries = match std::fs::read_dir(base_dir) {
        Ok(entries) => entries,
        Err(e) => {
            debug!(error = %e, "Failed to read browser profiles directory");
            return Vec::new();
        }
    };

    // Every (service, profile, holds the session cookies) found across the profiles.
    let mut all_offers: Vec<(ChatService, DiscoveredProfile, bool)> = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };

        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let profile = match load_profile(&path) {
            Ok(p) => p,
            Err(e) => {
                debug!(path = %path.display(), error = %e, "Skipping profile");
                continue;
            }
        };

        for (service, has_cookies) in services_offered_by(&profile) {
            all_offers.push((service, profile.clone(), has_cookies));
        }
    }

    let mut best: HashMap<ChatService, (DiscoveredProfile, bool)> = HashMap::new();
    for (service, profile, has_cookies) in all_offers {
        let better = match best.get(&service) {
            None => true,
            Some((existing, existing_has_cookies)) => {
                offer_rank(&profile, has_cookies) > offer_rank(existing, *existing_has_cookies)
            }
        };
        if better {
            best.insert(service, (profile, has_cookies));
        }
    }

    best.into_iter()
        .map(|(service, (profile, has_cookies))| {
            debug!(
                service = %service,
                profile = %profile.name,
                has_cookies,
                "Chose browser profile for service"
            );
            (service, profile)
        })
        .collect()
}

/// How good a profile's offer of a service is; a greater rank wins.
fn offer_rank(
    profile: &DiscoveredProfile,
    has_cookies: bool,
) -> (bool, bool, std::cmp::Reverse<&str>) {
    (
        has_cookies,
        profile.name == "default",
        std::cmp::Reverse(profile.name.as_str()),
    )
}

/// The services a profile offers (it lists them in its metadata or holds
/// their session cookies), each with whether its session cookies are present.
fn services_offered_by(profile: &DiscoveredProfile) -> Vec<(ChatService, bool)> {
    let mut offered = Vec::new();
    let service_names = ["ChatGPT", "Claude", "Gemini", "Grok"];
    let cookie_statuses =
        crate::health::cookie_check::verify_profile_cookies(&profile.path, &service_names);

    for service in &ALL_SERVICES {
        let expected_origin = service.expected_origin();
        let has_login = profile
            .metadata
            .login_expectations
            .iter()
            .any(|exp| exp.origins.iter().any(|o| o.contains(expected_origin)))
            || profile
                .metadata
                .authenticated_origins
                .keys()
                .any(|o| o.contains(expected_origin));

        let display_name = match service {
            ChatService::ChatGpt => "ChatGPT",
            ChatService::Claude => "Claude",
            ChatService::Gemini => "Gemini",
            ChatService::Grok => "Grok",
        };
        let has_cookies = cookie_statuses.iter().any(|(name, status)| {
            name.eq_ignore_ascii_case(display_name) && status.is_authenticated()
        });

        if has_login || has_cookies {
            debug!(
                service = %service,
                profile = %profile.name,
                has_cookies,
                "Found authenticated browser profile"
            );
            offered.push((*service, has_cookies));
        }
    }
    offered
}

/// What it takes for a local agent to count as usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentAuthPolicy {
    /// The agent must hold its own working credentials. This is the developer
    /// path: `ah ask --with-agents` on a laptop reaches the provider directly,
    /// so an agent that is installed but not logged in would only fail slowly.
    RequireLocalCredentials,
    /// Availability is enough, because the deployment pins every agent at its
    /// own LLM proxy and the proxy holds the credential. Requiring a local
    /// login here would reject exactly the agents the deployment can drive —
    /// and would push per-agent secrets back out to callers that must never
    /// see one.
    ProvidedByProxy,
}

/// Discover local agents this process can drive.
pub(crate) async fn discover_agents(policy: AgentAuthPolicy) -> Vec<String> {
    let statuses = collect_agent_health(None).await;
    statuses
        .into_iter()
        .filter(|s| s.available && (s.authenticated || policy == AgentAuthPolicy::ProvidedByProxy))
        // Return the stable machine key ("claude"), not the display name
        // ("Claude CLI"): callers match this against agent-preference keys in
        // `select_providers`, so returning the display name silently yielded
        // zero agent providers for `--only-agents`/`--with-agents`.
        .map(|s| s.agent_key)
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
#[allow(clippy::too_many_arguments)]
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
                    profile: Box::new(profile.clone()),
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
                        profile: Box::new(profile.clone()),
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
                        profile: Box::new(profile.clone()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A profile directory whose metadata lists chatgpt.com, with a Chromium
    /// cookie store holding the named ChatGPT cookies.
    fn chatgpt_profile(base: &Path, name: &str, cookie_names: &[&str]) {
        let dir = base.join(name);
        let chromium = dir.join("browsers").join("chromium").join("Default");
        std::fs::create_dir_all(&chromium).unwrap();
        std::fs::write(
            dir.join(agent_browser_profiles::METADATA_FILE_NAME),
            format!(
                r#"{{
  "schemaVersion": 1,
  "profileName": "{name}",
  "createdAt": "2026-11-01T00:00:00Z",
  "updatedAt": "2026-11-01T00:00:00Z",
  "createdBy": ["provider-discovery-test"],
  "loginExpectations": [{{ "origins": ["https://chatgpt.com"] }}]
}}"#
            ),
        )
        .unwrap();
        let conn = rusqlite::Connection::open(chromium.join("Cookies")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (host_key TEXT NOT NULL, name TEXT NOT NULL, \
             path TEXT NOT NULL DEFAULT '/', value TEXT NOT NULL DEFAULT '');",
        )
        .unwrap();
        // A device-bound Google session is what keeps `default`'s ChatGPT
        // cookies from being pulled; it is present either way.
        conn.execute(
            "INSERT INTO cookies (host_key, name) VALUES ('.google.com', 'SID')",
            [],
        )
        .unwrap();
        for cookie in cookie_names {
            conn.execute(
                "INSERT INTO cookies (host_key, name) VALUES ('.chatgpt.com', ?1)",
                [cookie],
            )
            .unwrap();
        }
    }

    fn chosen_for_chatgpt(base: &Path) -> Option<String> {
        discover_from_profiles_in(base)
            .into_iter()
            .find(|(service, _)| *service == ChatService::ChatGpt)
            .map(|(_, profile)| profile.name)
    }

    #[test]
    fn a_default_profile_without_the_session_cookie_yields_to_one_that_has_it() {
        let base = tempfile::tempdir().unwrap();
        chatgpt_profile(base.path(), "default", &["oai-did"]);
        chatgpt_profile(
            base.path(),
            "lim-codex-profile_1",
            &[
                "__Secure-next-auth.session-token.0",
                "__Secure-next-auth.session-token.1",
            ],
        );

        assert_eq!(
            chosen_for_chatgpt(base.path()).as_deref(),
            Some("lim-codex-profile_1")
        );
    }

    #[test]
    fn default_is_still_preferred_when_it_holds_the_session_cookie() {
        let base = tempfile::tempdir().unwrap();
        chatgpt_profile(
            base.path(),
            "default",
            &["__Secure-next-auth.session-token"],
        );
        chatgpt_profile(
            base.path(),
            "a-profile",
            &["__Secure-next-auth.session-token"],
        );

        assert_eq!(chosen_for_chatgpt(base.path()).as_deref(), Some("default"));
    }

    #[test]
    fn a_profile_that_only_lists_the_service_is_used_when_none_holds_its_cookies() {
        let base = tempfile::tempdir().unwrap();
        chatgpt_profile(base.path(), "default", &[]);
        chatgpt_profile(base.path(), "a-profile", &[]);

        assert_eq!(chosen_for_chatgpt(base.path()).as_deref(), Some("default"));
    }
}

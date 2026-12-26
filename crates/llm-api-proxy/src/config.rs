// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration management for the LLM API proxy

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// Main configuration structure for the LLM API proxy
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// Server configuration
    pub server: ServerConfig,

    /// Provider configurations
    pub providers: HashMap<String, ProviderConfig>,

    /// Routing configuration
    pub routing: RoutingConfig,

    /// Metrics configuration
    pub metrics: MetricsConfig,

    /// Security configuration
    pub security: SecurityConfig,

    /// Scenario playback configuration
    pub scenario: ScenarioConfig,

    /// Local inference backend configuration (optional).
    /// When set, the proxy can route requests to self-hosted OpenAI-compatible
    /// backends with health checking and optional session affinity.
    #[serde(default)]
    pub backends: Option<BackendsConfig>,

    /// Provider overload absorption (`specs/Halt-Discovery.md` § "Provider
    /// overload absorption"): the retry budget and stream hold-back the
    /// proxy applies to OpenAI Responses traffic.
    #[serde(default)]
    pub overload: crate::overload::OverloadPolicy,

    /// Who may read the admin surface (`/status`, `/metrics`;
    /// `crate::admin`). Disabled unless configured. Separate from every
    /// session credential: a session API key never opens it.
    #[serde(default)]
    pub admin: crate::admin::AdminAuthConfig,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        let mut providers = HashMap::new();
        // Add Anthropic provider
        providers.insert(
            "anthropic".to_string(),
            ProviderConfig {
                name: "anthropic".to_string(),
                base_url: "https://api.anthropic.com".to_string(),
                api_key: std::env::var("ANTHROPIC_API_KEY").ok(),
                headers: HashMap::new(),
                models: vec![ah_domain_types::model_defaults::provider_model("anthropic")],
                weight: 1,
                rate_limit_rpm: Some(50), // Anthropic rate limit
                timeout_seconds: Some(300),
                auth_mode: AuthMode::default(),
                cloaking: false,
                browser_backend: None,
            },
        );

        // Add OpenAI provider
        providers.insert(
            "openai".to_string(),
            ProviderConfig {
                name: "openai".to_string(),
                base_url: "https://api.openai.com/v1".to_string(),
                api_key: std::env::var("OPENAI_API_KEY").ok(),
                headers: HashMap::new(),
                models: vec![ah_domain_types::model_defaults::provider_model("openai")],
                weight: 1,
                rate_limit_rpm: Some(10000), // OpenAI rate limit
                timeout_seconds: Some(60),
                auth_mode: AuthMode::default(),
                cloaking: false,
                browser_backend: None,
            },
        );

        // Add OpenRouter provider for Anthropic -> OpenRouter routing
        providers.insert(
            "openrouter".to_string(),
            ProviderConfig {
                name: "openrouter".to_string(),
                base_url: "https://openrouter.ai/api/v1".to_string(),
                api_key: std::env::var("OPENROUTER_API_KEY").ok(),
                headers: HashMap::new(),
                models: vec![ah_domain_types::model_defaults::provider_model(
                    "openrouter",
                )],
                weight: 1,
                rate_limit_rpm: Some(1000), // OpenRouter rate limit
                timeout_seconds: Some(60),
                auth_mode: AuthMode::default(),
                cloaking: false,
                browser_backend: None,
            },
        );

        // Add a default mock provider for testing
        providers.insert(
            "mock".to_string(),
            ProviderConfig {
                name: "mock".to_string(),
                base_url: "http://mock-provider".to_string(),
                api_key: None,
                headers: HashMap::new(),
                models: vec![ah_domain_types::model_defaults::provider_model("openai")],
                weight: 1,
                rate_limit_rpm: None,
                timeout_seconds: None,
                auth_mode: AuthMode::default(),
                cloaking: false,
                browser_backend: None,
            },
        );

        // Set up default routing rules based on model name patterns
        let mut routing = RoutingConfig::default();
        routing.model_routing.insert("claude-*".to_string(), "anthropic".to_string());
        routing.model_routing.insert("gpt-*".to_string(), "openai".to_string());
        routing
            .model_routing
            .insert("anthropic/*".to_string(), "openrouter".to_string());
        routing.model_routing.insert("openai/*".to_string(), "openrouter".to_string());
        routing.default_provider = "mock".to_string(); // Keep mock as fallback

        Self {
            server: ServerConfig::default(),
            providers,
            routing,
            metrics: MetricsConfig::default(),
            security: SecurityConfig::default(),
            scenario: ScenarioConfig::default(),
            backends: None,
            overload: crate::overload::OverloadPolicy::default(),
            admin: crate::admin::AdminAuthConfig::default(),
        }
    }
}

/// Server configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// Server host
    pub host: String,

    /// Server port
    pub port: u16,

    /// Request timeout in seconds
    pub timeout_seconds: u64,

    /// Maximum request body size in bytes
    pub max_body_size: usize,

    /// Enable CORS
    pub cors_enabled: bool,

    /// A separate address serving only the admin surface (`--admin-listen`,
    /// `crate::admin`): liveness, `/status` and `/metrics`. Needs an
    /// enabled [`ProxyConfig::admin`].
    #[serde(default)]
    pub admin_listen: Option<std::net::SocketAddr>,

    /// How long a prepared session may stay unused before it expires and is
    /// removed (`--session-idle-timeout`), in seconds.
    #[serde(default = "default_session_idle_timeout_seconds")]
    pub session_idle_timeout_seconds: u64,

    /// The longest a prepared session lives from when it was prepared,
    /// however busy (`--session-max-lifetime`), in seconds.
    #[serde(default = "default_session_max_lifetime_seconds")]
    pub session_max_lifetime_seconds: u64,
}

/// A hundred years (of 365.25 days): the longest idle timeout or maximum
/// lifetime a session may have, so its `expires_at` stays a date.
pub const MAX_SESSION_LIMIT_SECONDS: u64 = 3_155_760_000;

/// Thirty days: no prepared session lives longer, however busy.
pub const DEFAULT_SESSION_MAX_LIFETIME_SECONDS: u64 = 30 * 24 * 60 * 60;

fn default_session_max_lifetime_seconds() -> u64 {
    DEFAULT_SESSION_MAX_LIFETIME_SECONDS
}

/// Three days: a prepared session unused for longer expires.
pub const DEFAULT_SESSION_IDLE_TIMEOUT_SECONDS: u64 = 3 * 24 * 60 * 60;

fn default_session_idle_timeout_seconds() -> u64 {
    DEFAULT_SESSION_IDLE_TIMEOUT_SECONDS
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8080,
            timeout_seconds: 300,            // 5 minutes
            max_body_size: 10 * 1024 * 1024, // 10MB
            cors_enabled: true,
            admin_listen: None,
            session_idle_timeout_seconds: DEFAULT_SESSION_IDLE_TIMEOUT_SECONDS,
            session_max_lifetime_seconds: DEFAULT_SESSION_MAX_LIFETIME_SECONDS,
        }
    }
}

/// Authentication mode for provider credentials.
///
/// This determines how the proxy authenticates requests to the upstream provider.
/// Different auth modes require different header construction and may enable
/// special features like tool name transformation or User-Agent spoofing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Standard API key authentication (default).
    /// For Anthropic: uses `x-api-key` header.
    /// For OpenAI: uses `Authorization: Bearer` header.
    #[default]
    ApiKey,

    /// OAuth/subscription token authentication.
    /// For Anthropic (Claude Code OAuth): uses `Authorization: Bearer` with special beta headers.
    /// For OpenAI (ChatGPT subscription): routes to `chatgpt.com/backend-api/codex/responses`.
    OAuthSubscription,

    /// Opaque bearer-token authentication on the provider's native transport.
    ///
    /// Use this for fixed-version reverse-engineered subscription-like agents
    /// such as Cursor or GitHub Copilot where the token is a bearer credential,
    /// but the proxy must not switch to the Codex/Claude subscription protocol.
    BearerToken,

    /// Browser-backend mode: routes requests through the Electron browser
    /// automation infrastructure (Playwright chat service adapters) instead
    /// of direct HTTP API calls. Used for web-UI subscriptions (Claude Pro,
    /// ChatGPT Plus, etc.) that have no API key.
    BrowserBackend,
}

/// Configuration for browser-backend providers.
///
/// When `auth_mode` is `BrowserBackend`, this config is required and
/// tells the proxy how to connect to the Electron automation process.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserBackendConfig {
    /// Path to the browser profile directory for session isolation.
    /// This directory contains cookies, local storage, etc.
    pub browser_profile_path: String,

    /// Cloud provider type for the browser adapter (e.g., "claude", "chatgpt", "gemini", "grok").
    pub provider_type: String,

    /// Deprecated and ignored. Browser automation always uses the Electron app browser.
    pub browser_executable: Option<String>,

    /// Timeout in seconds for browser operations (default: 300).
    #[serde(default = "default_browser_timeout")]
    pub timeout_seconds: u64,
}

fn default_browser_timeout() -> u64 {
    300
}

/// Provider configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Provider name (anthropic, openai, openrouter, etc.)
    pub name: String,

    /// Base URL for the provider API
    pub base_url: String,

    /// API key for authentication
    pub api_key: Option<String>,

    /// Additional headers to send with requests
    pub headers: HashMap<String, String>,

    /// Models supported by this provider
    pub models: Vec<String>,

    /// Weight for load balancing (higher = more requests)
    pub weight: u32,

    /// Maximum requests per minute
    pub rate_limit_rpm: Option<u32>,

    /// Timeout in seconds for this provider
    pub timeout_seconds: Option<u64>,

    /// Authentication mode for this provider.
    /// Defaults to `ApiKey` (standard API key authentication).
    /// When set to `OAuthSubscription`, enables subscription credential proxying
    /// with provider-specific header injection and endpoint routing.
    /// When set to `BearerToken`, keeps provider-native routing and only
    /// supplies `Authorization: Bearer`.
    #[serde(default)]
    pub auth_mode: AuthMode,

    /// Whether an `OAuthSubscription` credential may be sent under the
    /// forged client identity of `subscription_mode` (cloaking;
    /// `specs/3rd-Party-Agents/Credential-Switching.md` § Configuration
    /// flags (ACS-M2), decision Q3). Off by default: such a request is then
    /// refused with `llm_proxy_cloaking_disabled`.
    #[serde(default)]
    pub cloaking: bool,

    /// Browser backend configuration (required when auth_mode is BrowserBackend).
    #[serde(default)]
    pub browser_backend: Option<BrowserBackendConfig>,
}

/// Routing configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingConfig {
    /// Default provider to use
    pub default_provider: String,

    /// Routing rules based on model patterns
    pub model_routing: HashMap<String, String>,

    /// Enable fallback to other providers on failure
    pub enable_fallback: bool,

    /// Maximum number of retries
    pub max_retries: u32,

    /// Retry delay in milliseconds
    pub retry_delay_ms: u64,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            default_provider: "mock".to_string(),
            model_routing: HashMap::new(),
            enable_fallback: true,
            max_retries: 3,
            retry_delay_ms: 1000,
        }
    }
}

impl std::hash::Hash for ProviderConfig {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.base_url.hash(state);
        // Don't hash api_key for security
        // Don't hash headers as they may contain sensitive data
        // Don't hash models as they might be large
        self.weight.hash(state);
        self.rate_limit_rpm.hash(state);
        self.timeout_seconds.hash(state);
    }
}

impl std::hash::Hash for RoutingConfig {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.default_provider.hash(state);
        // Don't hash model_routing as it's a HashMap
        self.enable_fallback.hash(state);
        self.max_retries.hash(state);
        self.retry_delay_ms.hash(state);
    }
}

/// Local inference backend routing configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackendsConfig {
    /// OpenAI-compatible backend endpoints.
    pub backends: Vec<BackendConfig>,

    /// Health check interval in seconds.
    pub health_check_interval_secs: u64,

    /// Keep requests from the same session routed to the same backend.
    pub session_affinity: bool,
}

impl Default for BackendsConfig {
    fn default() -> Self {
        Self {
            backends: Vec::new(),
            health_check_interval_secs: 10,
            session_affinity: true,
        }
    }
}

/// A single OpenAI-compatible inference backend.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct BackendConfig {
    /// Human-readable backend name.
    pub name: String,

    /// Base URL for the backend API.
    pub url: String,

    /// Optional health endpoint path or URL.
    pub health_endpoint: Option<String>,
}

/// Metrics configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MetricsConfig {
    /// Enable metrics collection
    pub enabled: bool,

    /// Metrics endpoint
    pub endpoint: Option<String>,

    /// Include request/response bodies in metrics (be careful with PII)
    pub include_bodies: bool,

    /// Sampling rate for metrics (0.0 = none, 1.0 = all)
    pub sampling_rate: f64,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            endpoint: None,
            include_bodies: false,
            sampling_rate: 1.0,
        }
    }
}

/// Security configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecurityConfig {
    /// API keys for client authentication
    pub api_keys: Vec<String>,

    /// Rate limiting configuration
    pub rate_limiting: RateLimitConfig,

    /// Request validation settings
    pub validation: ValidationConfig,
}

/// Rate limiting configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RateLimitConfig {
    /// Requests per minute limit
    pub requests_per_minute: u32,

    /// Burst size
    pub burst_size: u32,

    /// Enable rate limiting
    pub enabled: bool,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            requests_per_minute: 1000,
            burst_size: 100,
            enabled: true,
        }
    }
}

/// Request validation configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ValidationConfig {
    /// Maximum prompt tokens
    pub max_prompt_tokens: Option<usize>,

    /// Maximum completion tokens
    pub max_completion_tokens: Option<usize>,

    /// Allowed models (empty = all allowed)
    pub allowed_models: Vec<String>,

    /// Block potentially harmful content
    pub content_filtering: bool,
}

impl Default for ValidationConfig {
    fn default() -> Self {
        Self {
            max_prompt_tokens: Some(128_000),
            max_completion_tokens: Some(4096),
            allowed_models: Vec::new(),
            content_filtering: true,
        }
    }
}

/// Scenario playback configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ScenarioConfig {
    /// Enable scenario playback mode
    pub enabled: bool,

    /// Directory containing scenario files (for loading multiple scenarios)
    pub scenario_dir: Option<String>,

    /// Single scenario file to load (for testing)
    pub scenario_file: Option<String>,

    /// Agent type for tool validation (claude, codex, etc.)
    pub agent_type: Option<String>,

    /// Agent version for tool changes tracking
    pub agent_version: Option<String>,

    /// Workspace directory for scenario execution
    pub workspace_dir: Option<String>,

    /// Enable strict tools validation mode
    pub strict_tools_validation: bool,

    /// Explicit destination for captured agent-request fixtures.
    ///
    /// This is primarily useful for embedding the proxy in tests without
    /// changing process-global environment variables. When unset, the proxy
    /// falls back to `LLM_API_PROXY_AGENT_REQUESTS_DIR` and then the canonical
    /// repository archive.
    pub agent_requests_dir: Option<PathBuf>,

    /// Minimize JSON logs (default: false, pretty-print by default)
    pub minimize_logs: bool,

    /// Symbols for scenario rule evaluation (KEY=VAL). When provided, these take precedence over the environment variable AH_SCENARIO_DEFINES.
    pub scenario_defines: Option<Vec<String>>,

    /// Backend API style for cross-style translation testing
    /// If specified, the mock backend will respond in this format, forcing the proxy
    /// to translate between the agent's format and the backend format.
    /// Valid values: "openai", "anthropic"
    pub backend_style: Option<String>,

    /// The variables file `${var:NAME}` placeholders read (Scenario-Format.md
    /// "Runtime Placeholders"): one JSON object, read each time a response
    /// that uses it is served. `llm-api-proxy test-server --scenario-vars`.
    pub vars_file: Option<PathBuf>,

    /// Model ids the scenario server's model catalog (`GET /models`,
    /// `/v1/models`) lists after its default model (Scenario-Format.md
    /// "Model catalog"). `llm-api-proxy test-server --catalog-model`.
    pub catalog_models: Vec<String>,
}

impl ProxyConfig {
    /// Load configuration from a file
    pub fn from_file(path: &std::path::Path) -> std::result::Result<Self, Error> {
        let contents = std::fs::read_to_string(path)?;
        let config: ProxyConfig = serde_yaml::from_str(&contents)?;
        Ok(config)
    }

    /// Save configuration to a file
    pub fn save_to_file(&self, path: &std::path::Path) -> std::result::Result<(), Error> {
        let contents = serde_yaml::to_string(self)?;
        std::fs::write(path, contents)?;
        Ok(())
    }

    /// Validate the configuration
    pub fn validate(&self) -> std::result::Result<(), Error> {
        // Note: server.port == 0 is valid - it means "let the OS assign an available port".
        // This is useful for tests running in parallel to avoid port conflicts.

        // Validate providers
        if self.providers.is_empty() {
            return Err(Error::Config {
                message: "At least one provider must be configured".to_string(),
            });
        }

        // Validate default provider exists
        if !self.providers.contains_key(&self.routing.default_provider) {
            return Err(Error::Config {
                message: format!(
                    "Default provider '{}' not found in providers",
                    self.routing.default_provider
                ),
            });
        }

        // Validate provider configurations
        for (name, provider) in &self.providers {
            if provider.models.is_empty() {
                return Err(Error::Config {
                    message: format!("Provider '{}' has no models configured", name),
                });
            }

            // Validate BrowserBackend configuration
            if provider.auth_mode == AuthMode::BrowserBackend {
                match &provider.browser_backend {
                    None => {
                        return Err(Error::Config {
                            message: format!(
                                "Provider '{}' uses BrowserBackend auth_mode but has no browser_backend config",
                                name
                            ),
                        });
                    }
                    Some(bb) => {
                        let valid_types = ["claude", "chatgpt", "gemini", "grok"];
                        if !valid_types.contains(&bb.provider_type.as_str()) {
                            return Err(Error::Config {
                                message: format!(
                                    "Provider '{}' has invalid browser_backend provider_type '{}'. \
                                     Valid values: {:?}",
                                    name, bb.provider_type, valid_types
                                ),
                            });
                        }
                    }
                }
            }

            // For the default provider, require API key when not in scenario mode (except for mock provider
            // and BrowserBackend providers which don't use API keys)
            if name == &self.routing.default_provider
                && name != "mock"
                && !self.scenario.enabled
                && provider.auth_mode != AuthMode::BrowserBackend
                && provider.api_key.is_none()
            {
                return Err(Error::Config {
                    message: format!(
                        "Default provider '{}' requires an API key. Set the {} environment variable or provide --api-key",
                        name,
                        match name.as_str() {
                            "anthropic" => "ANTHROPIC_API_KEY",
                            "openai" => "OPENAI_API_KEY",
                            "openrouter" => "OPENROUTER_API_KEY",
                            _ => "API_KEY",
                        }
                    ),
                });
            }
        }

        Ok(())
    }
}

use crate::error::Error;

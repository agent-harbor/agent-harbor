// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

pub mod account_cache;
pub mod account_cache_simulator;
pub mod account_limits;
pub mod admin;
pub mod agent_config_delivery;
pub mod anti_halting;
pub mod backends;
pub mod breakage_outbox;
pub mod browser_backend;
pub mod build_info;
pub mod capture_dir;
pub mod client_auth;
pub mod cold_cache_loss;
pub mod collection_mode;
pub mod compaction;
pub mod config;
// Department SaaS Connectors M7c: the per-session SaaS connector egress
// broker. Unix-only because `ah-credential-broker` is.
#[cfg(unix)]
pub mod connector_broker;
pub mod content_coding;
pub mod context_breakdown;
pub mod converters;
/// TPWI M20: the credential broker as a **process**, and the
/// `upstream_request_builder` seam the proxy reaches it through.
///
/// Unix-only because the broker's isolation mechanism is
/// (`getuid`/`prctl`/`setrlimit`/`/proc`), exactly like
/// `ah_credential_broker::isolation`.
#[cfg(unix)]
pub mod credential_broker;
pub mod cursor_proto;
/// RAR5: the wait-out policy, client hold limits, session binding and the
/// durable session-account ledger of the automated credential switcher.
pub mod daemon_access;
pub mod device_ca;
pub mod error;
pub mod expected_events;
pub mod launch_health;
pub mod listener_bounds;
pub mod log_events;
/// The Manager proxy-fed baseline's feed stage (`FM-AREQ36`): a production
/// part of the proxy, off unless a launch enables it.
pub mod manager_feed;
/// TEST-ONLY: the Manager option E journal-feed measurement stage (M12).
#[cfg(feature = "manager-feed-poc")]
pub mod manager_feed_poc;
#[cfg(feature = "manager-feed-poc")]
pub mod manager_prefix_norm_poc;
pub mod manager_seed;
pub mod metrics;
pub mod mitm;
/// Agent Notification Channel M9: the first-response `ah agent notifications`
/// bootstrap and the fold of its synthesized turn into upstream requests.
pub mod monitor_bootstrap;
pub mod notification_injection;
pub mod notification_socket;
pub mod openai_responses_types;
/// OpenTelemetry export: the proxy's LLM spans, their trace parentage and
/// their shielded content (`specs/OpenTelemetry-Observability-Export.md`).
pub mod otel;
pub mod overload;
pub mod overload_probe;
pub mod overload_sequence;
pub mod pattern_backstop;
/// The Manager forks' prefix-normalization stage (`FM-AREQ37`): a production
/// part of the proxy, off unless a launch enables it.
pub mod prefix_normalization;
pub mod proxy;
pub mod proxy_admin;
pub mod question_rewrite;
pub mod rate_limit_wait;
pub mod remote;
pub mod request_log;
pub mod request_recorder;
pub mod request_shield;
pub mod response_rehydrate;
pub mod routing;
pub mod scenario;
/// The pre-filled named pipe that hands a secret from `ah` to the proxy it
/// starts (the remote relay's credential, the device CA key).
pub mod secret_fifo;
pub mod secret_shielding;
pub mod session_ledger_wire;
pub mod shielding_launch;
/// Halt Discovery HD-AREQ2: a session that stops making LLM requests is
/// noticed, and the silence is classified by how its last exchange ended.
pub mod silence;
pub mod spend_gate;
pub mod subscription_mode;
/// The capture wrapper's stderr reservation while the agent draws on the
/// terminal they share, and the stops that end it.
pub mod terminal_reservation;
/// Prompt-engineered tool calls of the browser backend. Public so a client of
/// the proxy can check that the tool calls it reconstructs from a model's text
/// reach it in the same OpenAI shape as native ones (Credential-Automation M23
/// part T2B).
pub mod tool_calling;
/// Halt Discovery HD-AREQ5: the full, redacted LLM traffic of a session,
/// published for the recorder to keep in the session's AHR file.
pub mod traffic_capture;
pub mod translation_common;
/// The out-dir and the trust directory of a local capture launch
/// (`raw-tls-mitm-launch --trust-dir`), and an out-dir given as an inherited
/// directory descriptor.
pub mod trust_dir;
/// Process-scoped trust injection for an intercepting proxy CA, shared by the
/// local launch and the remote-proxy launch.
pub mod trust_env;

pub use config::{AuthMode, BackendConfig, BackendsConfig, ProxyConfig};
pub use error::{Error, Result};
pub use proxy::LlmApiProxy;

/// Subscription credential proxying support
pub use subscription_mode::{
    build_anthropic_oauth_headers, build_openai_chatgpt_headers, get_subscription_endpoint,
    is_anthropic_api_key, is_anthropic_oauth_token, transform_request_tool_names,
    transform_tool_name,
};

/// Version information
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use ah_scenario_format::Scenario;
pub use browser_backend::{BrowserBackendDispatcher, BrowserBackendPool};
pub use config::{BrowserBackendConfig, ProviderConfig};
/// Re-export commonly used types
pub use converters::{ApiFormat, ConversionRequest, ConversionResponse};
pub use scenario::ScenarioPlayer;

/// Expected event extraction from LLM responses
pub use expected_events::{
    StreamingToolCallAccumulator, extract_anthropic_complete, extract_openai_complete,
    extract_openai_streaming_sse,
};

/// SSZ notification protocol types and server for expected events
pub use notification_socket::{
    ExpectedEventData, ExpectedEventRequest, ExpectedEventResponse, LlmApiCallData,
    NotificationSocketServer, SubAgentBoundaryData, send_expected_event, signature_types,
    source_formats,
};

/// Anti-halting feedback verification types and utilities
pub use anti_halting::{
    FeedbackBlock, HangClassification, assert_feedback, contains_anti_halting_feedback,
    extract_feedback_blocks, verify_secrets_redacted,
};

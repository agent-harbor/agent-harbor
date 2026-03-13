// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

pub mod anti_halting;
pub mod config;
pub mod converters;
pub mod error;
pub mod expected_events;
pub mod metrics;
pub mod notification_socket;
pub mod openai_responses_types;
pub mod proxy;
pub mod routing;
pub mod scenario;
pub mod translation_common;

pub use config::ProxyConfig;
pub use error::{Error, Result};
pub use proxy::LlmApiProxy;

/// Version information
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use ah_scenario_format::Scenario;
pub use config::ProviderConfig;
/// Re-export commonly used types
pub use converters::{ApiFormat, ConversionRequest, ConversionResponse};
pub use scenario::ScenarioPlayer;

/// Expected event extraction from LLM responses
pub use expected_events::{
    StreamingToolCallAccumulator, extract_anthropic_complete, extract_openai_complete,
};

/// SSZ notification protocol types and server for expected events
pub use notification_socket::{
    ExpectedEventData, ExpectedEventRequest, ExpectedEventResponse, NotificationSocketServer,
    send_expected_event, signature_types, source_formats,
};

/// Anti-halting feedback verification types and utilities
pub use anti_halting::{
    FeedbackBlock, HangClassification, assert_feedback, contains_anti_halting_feedback,
    extract_feedback_blocks, verify_secrets_redacted,
};

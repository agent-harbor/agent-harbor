// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Semantic-convention helpers shared by every component that exports
//! `gen_ai.*` telemetry (the proxy's LLM spans, the analytics bridge's
//! `gen_ai.client.token.usage` and `ah.llm.cost.usd` metrics), so one
//! provider host maps to the same `gen_ai.system` value everywhere.
//!
//! Values follow the spec's attribute table
//! (`specs/OpenTelemetry-Observability-Export.md` § "LLM Generation Spans")
//! and the OpenTelemetry GenAI conventions
//! (<https://opentelemetry.io/docs/specs/semconv/gen-ai/>).

use crate::metrics::{Instrument, InstrumentKind, ValueType};

/// Bucket boundaries of `gen_ai.client.token.usage`: the explicit buckets
/// the OpenTelemetry GenAI metric conventions recommend
/// (<https://opentelemetry.io/docs/specs/semconv/gen-ai/gen-ai-metrics/#metric-gen_aiclienttokenusage>).
pub const TOKEN_USAGE_BUCKETS: &[f64] = &[
    1.0, 4.0, 16.0, 64.0, 256.0, 1024.0, 4096.0, 16384.0, 65536.0, 262144.0, 1048576.0, 4194304.0,
    16777216.0, 67108864.0,
];

/// `gen_ai.client.token.usage`: tokens per LLM request and token type.
pub const TOKEN_USAGE: Instrument = Instrument {
    name: "gen_ai.client.token.usage",
    description: "Tokens used per LLM request, by token type",
    unit: "{token}",
    kind: InstrumentKind::Histogram {
        bounds: TOKEN_USAGE_BUCKETS,
    },
    value_type: ValueType::Double,
};

/// `ah.llm.cost.usd`: cumulative priced LLM spend.
pub const LLM_COST_USD: Instrument = Instrument {
    name: "ah.llm.cost.usd",
    description: "LLM spend priced with the built-in price table",
    unit: "USD",
    kind: InstrumentKind::Counter,
    value_type: ValueType::Double,
};

/// `gen_ai.system` for the provider host an agent addressed
/// (`api.anthropic.com` → `anthropic`), or `None` when the host names no
/// known provider. A port and a trailing dot are ignored, and matching is by
/// whole domain labels, so `evil-anthropic.com` is not `anthropic`.
pub fn gen_ai_system_for_host(provider_host: &str) -> Option<&'static str> {
    let host = provider_host.split(':').next().unwrap_or(provider_host);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host_is = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if host_is("anthropic.com") {
        Some("anthropic")
    } else if host_is("openai.com") || host_is("chatgpt.com") {
        Some("openai")
    } else if host_is("googleapis.com") {
        Some("gemini")
    } else if host_is("x.ai") {
        Some("xai")
    } else if host_is("githubcopilot.com") {
        Some("github_copilot")
    } else if host_is("cursor.sh") || host_is("cursor.com") {
        Some("cursor")
    } else if host_is("openrouter.ai") {
        Some("openrouter")
    } else {
        None
    }
}

/// `gen_ai.system` for a provider that bills a request dialect
/// (`ah_llm_cost::UsageDialect::provider`), the fallback when the host is
/// unknown: Google's dialect is the `gemini` system.
pub fn gen_ai_system_for_billing_provider(provider: &str) -> Option<&'static str> {
    match provider {
        "google" => Some("gemini"),
        "anthropic" => Some("anthropic"),
        "openai" => Some("openai"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: pure string mapping.
    use super::*;

    #[test]
    fn hosts_map_by_whole_domain_labels() {
        assert_eq!(
            gen_ai_system_for_host("api.anthropic.com:443"),
            Some("anthropic")
        );
        assert_eq!(gen_ai_system_for_host("chatgpt.com."), Some("openai"));
        assert_eq!(gen_ai_system_for_host("API.OPENAI.COM"), Some("openai"));
        assert_eq!(gen_ai_system_for_host("evil-anthropic.com"), None);
        assert_eq!(gen_ai_system_for_host("localhost"), None);
        assert_eq!(gen_ai_system_for_billing_provider("google"), Some("gemini"));
        assert_eq!(gen_ai_system_for_billing_provider("other"), None);
    }
}

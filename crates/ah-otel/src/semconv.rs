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

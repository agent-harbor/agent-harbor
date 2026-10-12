// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Opt-in live check (EP14): a request the classifier PREDICTS to hit is
//! BILLED by the real provider with cache-read tokens.
//!
//! Live providers cost money and need credentials, so this never runs in
//! ordinary CI (`specs/LLM-Request-Capture.md` § "Goals"). Enable it with
//! `AH_LIVE_COST=1` and one provider credential:
//!
//! | provider | credential | model override (default) |
//! |---|---|---|
//! | anthropic | `ANTHROPIC_API_KEY` | `AH_LIVE_COST_ANTHROPIC_MODEL` (`claude-haiku-4-5`) |
//! | openai | `OPENAI_API_KEY` | `AH_LIVE_COST_OPENAI_MODEL` (`gpt-5-mini`) |
//! | gemini | `GEMINI_API_KEY` | `AH_LIVE_COST_GEMINI_MODEL` (`gemini-2.5-flash`) |
//!
//! `AH_LIVE_COST_PROVIDERS=anthropic,openai` names the providers to check, and
//! each one named must have its credential set, or the test fails; by default
//! every provider whose credential is set is checked. Once opted in, the test
//! never passes without checking something: no credential at all, a named
//! provider without its credential, or an unknown provider name is a failure,
//! not a skip. Nothing is mocked: the request
//! bodies go to the providers' public endpoints and the usage they bill is
//! read back through the same normaliser and classifier the capture path uses.

use ah_domain_types::TokenUsageSource;
use ah_llm_cost::{
    CacheClassifier, CacheOutcome, ObservationEncoder, UsageBreakdown, UsageDialect,
    normalize_usage,
};
use serde_json::{Value, json};

/// A prefix comfortably above every provider's minimum cacheable length
/// (4,096 tokens on the strictest Anthropic models).
fn long_prefix() -> String {
    let paragraph = "Agent Harbor records every LLM request a coding agent makes, normalises \
                     the provider's usage report, fingerprints the cacheable prefix of the \
                     prompt and predicts whether the provider's prompt cache will be hit. ";
    // ~45 tokens per repetition.
    paragraph.repeat(160)
}

struct Provider {
    name: &'static str,
    dialect: UsageDialect,
    url: String,
    headers: Vec<(&'static str, String)>,
    model: String,
    body: Value,
}

const PROVIDERS: [(&str, &str); 3] = [
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("openai", "OPENAI_API_KEY"),
    ("gemini", "GEMINI_API_KEY"),
];

fn providers() -> Vec<Provider> {
    let selected: Option<Vec<String>> = std::env::var("AH_LIVE_COST_PROVIDERS").ok().map(|list| {
        list.split(',')
            .map(|entry| entry.trim().to_string())
            .filter(|entry| !entry.is_empty())
            .collect()
    });
    // A provider the caller named explicitly must be checkable: silently
    // dropping it would let the run pass without testing what was asked for.
    if let Some(selected) = selected.as_ref() {
        for name in selected {
            let Some((_, key)) = PROVIDERS.iter().find(|(known, _)| known == name) else {
                panic!(
                    "AH_LIVE_COST_PROVIDERS names unknown provider '{name}' (known: anthropic, \
                     openai, gemini)"
                );
            };
            assert!(
                std::env::var(key).is_ok_and(|value| !value.is_empty()),
                "AH_LIVE_COST_PROVIDERS names '{name}' but {key} is not set"
            );
        }
    }
    let wanted =
        |name: &str| selected.as_ref().is_none_or(|list| list.iter().any(|entry| entry == name));
    let prefix = long_prefix();
    let mut out = Vec::new();
    if let (true, Ok(key)) = (wanted("anthropic"), std::env::var("ANTHROPIC_API_KEY")) {
        let model = std::env::var("AH_LIVE_COST_ANTHROPIC_MODEL")
            .unwrap_or_else(|_| "claude-haiku-4-5".to_string());
        out.push(Provider {
            name: "anthropic",
            dialect: UsageDialect::AnthropicMessages,
            url: "https://api.anthropic.com/v1/messages".to_string(),
            headers: vec![("x-api-key", key), ("anthropic-version", "2023-06-01".to_string())],
            body: json!({
                "model": model,
                "max_tokens": 16,
                "system": [{"type": "text", "text": prefix, "cache_control": {"type": "ephemeral"}}],
                "messages": [{"role": "user", "content": "Reply with the single word: ok"}],
            }),
            model,
        });
    }
    if let (true, Ok(key)) = (wanted("openai"), std::env::var("OPENAI_API_KEY")) {
        let model =
            std::env::var("AH_LIVE_COST_OPENAI_MODEL").unwrap_or_else(|_| "gpt-5-mini".to_string());
        out.push(Provider {
            name: "openai",
            dialect: UsageDialect::OpenAiResponses,
            url: "https://api.openai.com/v1/responses".to_string(),
            headers: vec![("authorization", format!("Bearer {key}"))],
            body: json!({
                "model": model,
                "instructions": prefix,
                "prompt_cache_key": "ah-live-cost-predicted-hit",
                "input": "Reply with the single word: ok",
            }),
            model,
        });
    }
    if let (true, Ok(key)) = (wanted("gemini"), std::env::var("GEMINI_API_KEY")) {
        let model = std::env::var("AH_LIVE_COST_GEMINI_MODEL")
            .unwrap_or_else(|_| "gemini-2.5-flash".to_string());
        out.push(Provider {
            name: "gemini",
            dialect: UsageDialect::GeminiGenerateContent,
            url: format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
            ),
            headers: vec![("x-goog-api-key", key)],
            body: json!({
                "systemInstruction": {"parts": [{"text": prefix}]},
                "contents": [{"role": "user", "parts": [{"text": "Reply with the single word: ok"}]}],
            }),
            model,
        });
    }
    out
}

async fn send(client: &reqwest::Client, provider: &Provider) -> Value {
    let mut request = client.post(&provider.url).json(&provider.body);
    for (name, value) in &provider.headers {
        request = request.header(*name, value);
    }
    let response = request.send().await.unwrap_or_else(|error| {
        panic!("{}: request failed: {error}", provider.name);
    });
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_else(|error| {
        panic!("{}: response is not JSON: {error}", provider.name);
    });
    assert!(
        status.is_success(),
        "{}: HTTP {status}: {body}",
        provider.name
    );
    body
}

#[tokio::test]
// An opt-in live test: stderr is how it reports the skip and each provider's
// billed usage to the person running it.
#[allow(clippy::disallowed_methods)]
async fn live_cost_predicted_hit_billed_as_hit() {
    if std::env::var("AH_LIVE_COST").ok().as_deref() != Some("1") {
        eprintln!("live_cost_predicted_hit_billed_as_hit: skipped (set AH_LIVE_COST=1)");
        return;
    }
    let providers = providers();
    assert!(
        !providers.is_empty(),
        "AH_LIVE_COST=1 but no provider credential is set (ANTHROPIC_API_KEY, OPENAI_API_KEY, \
         GEMINI_API_KEY)"
    );
    let client = reqwest::Client::new();
    for provider in providers {
        let mut encoder = ObservationEncoder::new(format!("live-{}", provider.name));
        let mut classifier = CacheClassifier::new();
        let mut last = None;
        // The first request writes the prefix (or finds it already cached
        // from an earlier run); the second, sent at once, is predicted to hit.
        for attempt in 0..2 {
            let observation = encoder
                .observe(provider.dialect, &provider.model, &provider.body)
                .expect("the request has cacheable blocks");
            let response = send(&client, &provider).await;
            let usage = normalize_usage(
                provider.dialect,
                &response,
                TokenUsageSource::ProviderReported,
            );
            let tokens = UsageBreakdown::from_usage(&usage);
            let class = classifier.observe(chrono::Utc::now(), Some(&observation), &tokens);
            eprintln!("{} attempt {attempt}: {tokens:?} {class:?}", provider.name);
            last = Some((tokens, class));
        }
        let (tokens, class) = last.expect("two attempts");
        assert!(
            class.predicted_hit,
            "{}: the repeat of a just-written prefix must be predicted to hit: {class:?}",
            provider.name
        );
        assert!(
            tokens.cache_read > 0,
            "{}: a predicted hit must be billed with cache-read tokens: {tokens:?}",
            provider.name
        );
        assert!(
            matches!(class.outcome, CacheOutcome::Hit | CacheOutcome::Partial),
            "{}: {class:?}",
            provider.name
        );
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate integration: the warmth estimate from REAL recorded Claude Code
//! request bodies (`crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/
//! claude-code/`), observed through the same encoder the capture paths use.
//!
//! Mocking: only the LLM's answer is synthetic — the usage a provider would
//! bill for each request (a 5-minute cache write of the whole prompt, parsed
//! by the crate's one usage normaliser from an Anthropic-shaped usage object).
//! The request bytes, the catalog and the price table are the real files, and
//! no provider is called.

use std::path::{Path, PathBuf};

use ah_domain_types::{AgentSoftware, TokenUsageSource};
use ah_llm_cost::{
    AuthMode, ObservationEncoder, ObservedRequest, PlanState, PriceTable, RequestShape,
    SessionChange, SessionChangeKind, SessionContext, SessionObservations, SurfaceCatalog,
    UsageBreakdown, UsageDialect, WarmthState, normalize_usage, warmth,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../llm-api-proxy/tests/fixtures/recorded-agent-requests/claude-code")
}

/// Every recorded Claude Code request body, by its version directory.
fn recorded_requests() -> Vec<(String, Value)> {
    let dir = fixtures_dir();
    let mut found: Vec<(String, Value)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("request.json").is_file())
        .map(|entry| {
            let path = entry.path().join("request.json");
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            let body: Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
            (entry.file_name().to_string_lossy().into_owned(), body)
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("time")
}

/// The provider's (synthetic) answer: the whole prompt written to a 5-minute
/// entry, as Anthropic reports it, through the shared normaliser.
fn billed_write(prompt_tokens: u64) -> UsageBreakdown {
    UsageBreakdown::from_usage(&normalize_usage(
        UsageDialect::AnthropicMessages,
        &json!({"input_tokens": 12, "output_tokens": 300,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": prompt_tokens - 12}),
        TokenUsageSource::ProxyResponse,
    ))
}

fn observed(version: &str, body: &Value, at: DateTime<Utc>) -> ObservedRequest {
    let model = body["model"].as_str().expect("the recorded body names its model").to_string();
    let observation = ObservationEncoder::new(format!("recorded-{version}"))
        .observe(UsageDialect::AnthropicMessages, &model, body)
        .expect("a recorded request has blocks");
    ObservedRequest {
        started_at: at,
        is_session_tied: true,
        model,
        observation: Some(observation),
        usage: billed_write(60_000),
        shape: RequestShape::from_request(UsageDialect::AnthropicMessages, body),
        agent_version: version
            .starts_with(|c: char| c.is_ascii_digit())
            .then(|| version.to_string()),
    }
}

fn session(request: ObservedRequest, auth: AuthMode) -> SessionObservations {
    SessionObservations {
        context: SessionContext {
            host: "api.anthropic.com".into(),
            agent: Some(AgentSoftware::Claude),
            auth: Some(auth),
            plan_state: PlanState::Unknown,
            ..SessionContext::default()
        },
        requests: vec![request],
        ..SessionObservations::default()
    }
}

/// The recorded Claude Code requests feed `CacheObservation`; the estimate
/// reads the 5-minute lifetime from their real `cache_control` markers (no
/// `ttl`, the API's 5-minute default), and it is those bytes, not the
/// catalog default, that decide: the same requests under a subscription
/// (whose catalog default is 1 hour) still get 5 minutes. A tool-set change
/// taken from the next recorded version's real tools makes the cache cold.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
fn test_warmth_from_recorded_agent_requests() {
    let catalog = SurfaceCatalog::builtin().expect("catalog");
    let prices = PriceTable::builtin().expect("price table");
    let recorded = recorded_requests();
    assert!(
        recorded.len() >= 3,
        "expected the recorded Claude Code fixtures, found {}",
        recorded.len()
    );

    let anchor = t(0);
    let mut with_markers = 0;
    for (version, body) in &recorded {
        let request = observed(version, body, anchor);
        let directives = &request.observation.as_ref().expect("observed").directives;
        if directives.breakpoints.is_empty() {
            continue;
        }
        with_markers += 1;
        // The recordings use the API default: markers without a `ttl`.
        assert!(
            directives.breakpoints.iter().all(|point| point.ttl.is_none()),
            "{version}: {:?}",
            directives.breakpoints
        );

        for (auth, surface) in [
            (AuthMode::ApiKey, "claude-code-short"),
            (AuthMode::Subscription, "claude-code-subscription"),
        ] {
            let estimate = warmth(&session(request.clone(), auth), &catalog, &prices, t(10));
            assert_eq!(
                estimate.surface.as_ref().map(|id| id.as_str()),
                Some(surface),
                "{version}"
            );
            assert_eq!(estimate.ttl_secs, Some(300), "{version} under {auth:?}");
            assert_eq!(
                estimate.deadline,
                Some(anchor + Duration::seconds(300)),
                "{version}"
            );
            assert_eq!(estimate.state, WarmthState::Warm, "{version}");
            assert_eq!(estimate.prefix_tokens, Some(60_000), "{version}");
            assert!(
                estimate.stake.is_some(),
                "{version}: the recorded models are priced"
            );
            assert_eq!(
                warmth(&session(request.clone(), auth), &catalog, &prices, t(301)).state,
                WarmthState::Cold,
                "{version}"
            );
        }
    }
    // Vacuity guard: at least one recorded request carries `cache_control`
    // and the lifetime derived from it is 300 s (asserted above for each).
    assert!(
        with_markers >= 1,
        "no recorded request carries cache_control"
    );

    // Real reasoning settings and tools are read from the bytes, and the next
    // version's tool set differs from the previous one's.
    let by_version = |wanted: &str| {
        recorded
            .iter()
            .find(|(version, _)| version == wanted)
            .map(|(_, body)| body)
            .unwrap_or_else(|| panic!("fixture {wanted}"))
    };
    let (older, newer) = (by_version("2.1.141"), by_version("2.1.142"));
    let older_shape = RequestShape::from_request(UsageDialect::AnthropicMessages, older);
    let newer_shape = RequestShape::from_request(UsageDialect::AnthropicMessages, newer);
    assert!(older_shape.effort.as_deref().is_some_and(|effort| effort.contains("xhigh")));
    assert_ne!(older_shape.tools_fingerprint, newer_shape.tools_fingerprint);
    let mut upgraded = session(observed("2.1.141", older, anchor), AuthMode::ApiKey);
    upgraded.changes = vec![SessionChange {
        at: t(5),
        kind: SessionChangeKind::ToolSet(newer_shape.tools_fingerprint.clone()),
    }];
    let estimate = warmth(&upgraded, &catalog, &prices, t(10));
    assert_eq!(estimate.state, WarmthState::Cold);
    assert_eq!(estimate.deadline, Some(t(5)));
}

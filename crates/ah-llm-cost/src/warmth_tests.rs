// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the warmth estimate, with the real catalog and price-table
//! files. Nothing is mocked: the function is pure and takes the current time
//! as an argument, so every test passes explicit times; provider usage is
//! written as the provider would bill it.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::*;
use crate::observation::ObservationEncoder;
use crate::surfaces::SurfaceCatalog;

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("time")
}

fn catalog() -> SurfaceCatalog {
    SurfaceCatalog::builtin().expect("the shipped catalog loads")
}

fn prices() -> PriceTable {
    PriceTable::builtin().expect("the shipped price table loads")
}

const PREFIX: u64 = 150_000;

/// A long Anthropic-dialect request whose system block carries a breakpoint
/// with `ttl` (or the API default without one), like an agent's turn.
fn anthropic_body(model: &str, system: &str, ttl: Option<&str>) -> Value {
    let mut control = json!({"type": "ephemeral"});
    if let Some(ttl) = ttl {
        control["ttl"] = json!(ttl);
    }
    json!({
        "model": model,
        "tools": [{"name": "Read", "input_schema": {"type": "object"}}],
        "system": [{"type": "text", "text": system, "cache_control": control}],
        "messages": [{"role": "user", "content": "continue"}],
        "thinking": {"type": "adaptive"},
    })
}

/// An OpenAI Chat Completions request.
fn chat_body(model: &str, extra: Value) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "continue"}],
    });
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    body
}

/// What the provider billed: the whole prefix written (`write`) or read.
fn written(dialect: UsageDialect, ttl_secs: u64, tokens: u64) -> UsageBreakdown {
    match dialect {
        UsageDialect::AnthropicMessages if ttl_secs == 3600 => UsageBreakdown {
            cache_write_1h: tokens,
            ..UsageBreakdown::default()
        },
        UsageDialect::AnthropicMessages => UsageBreakdown {
            cache_write_5m: tokens,
            ..UsageBreakdown::default()
        },
        // Implicit caches report no write: the classifier infers it from the
        // prompt's length.
        _ => UsageBreakdown {
            uncached_input: tokens,
            ..UsageBreakdown::default()
        },
    }
}

fn read(tokens: u64) -> UsageBreakdown {
    UsageBreakdown {
        cache_read: tokens,
        ..UsageBreakdown::default()
    }
}

/// One captured request: the body is observed through the real encoder, as a
/// capture path does.
fn captured(
    encoder: &mut ObservationEncoder,
    at: DateTime<Utc>,
    tied: bool,
    dialect: UsageDialect,
    body: &Value,
    usage: UsageBreakdown,
) -> ObservedRequest {
    let model = body["model"].as_str().unwrap_or("").to_string();
    ObservedRequest {
        started_at: at,
        is_session_tied: tied,
        observation: Some(encoder.observe(dialect, &model, body).expect("a prompt with blocks")),
        model,
        usage,
        shape: RequestShape::from_request(dialect, body),
        agent_version: None,
    }
}

fn context(
    host: &str,
    agent: Option<AgentSoftware>,
    auth: Option<AuthMode>,
    plan_state: PlanState,
) -> SessionContext {
    SessionContext {
        host: host.into(),
        agent,
        auth,
        plan_state,
        ..SessionContext::default()
    }
}

/// How a per-row case builds its one anchor request.
enum Body {
    /// Captured: dialect and body through the encoder.
    Captured(UsageDialect, Value),
    /// No capture of the body (only usage): Cursor, Amp, Bedrock Converse,
    /// local servers.
    Uncaptured { model: &'static str },
}

struct Case {
    id: &'static str,
    context: SessionContext,
    body: Body,
    /// The billed usage of the anchor request.
    usage: UsageBreakdown,
    /// Expected: lifetime (None on neutral and capacity rows), confidence,
    /// stake, and the states at anchor + 1 s, deadline - 1 s and
    /// deadline + 1 s (rows without a deadline: anchor + 1 s, + 1 h, + 1 day).
    ttl: Option<u64>,
    confidence: WarmthConfidence,
    stake: Option<Stake>,
    states: [WarmthState; 3],
}

const TIMED: [WarmthState; 3] = [WarmthState::Warm, WarmthState::Expiring, WarmthState::Cold];
const NEUTRAL: [WarmthState; 3] = [WarmthState::Neutral; 3];

fn tokens(n: u64) -> Option<Stake> {
    Some(Stake::TokenEquivalents(n))
}

/// The case table: one case per catalog row. Stakes are `150,000 × (cold −
/// warm)` with the multipliers of `data/price-table.toml`, worked out by hand:
///
/// | model | tier | cold | warm | stake |
/// |---|---|---|---|---|
/// | claude-sonnet-4-5 | 5m | 1.25 | 0.1 | 172,500 |
/// | claude-opus-5-5 | 1h | 2.0 | 0.05 | 292,500 |
/// | claude-opus-5-5 | 5m | 1.25 | 0.05 | 180,000 |
/// | gpt-5.6-sol, gpt-6-luna | default | 1.25 | 0.1 | 172,500 |
/// | gpt-5.5 | default | 1.0 | 0.1 | 135,000 |
/// | gpt-4o | default | 1.0 | 0.5 | 75,000 |
/// | gemini-* | default | 1.0 | 0.1 | 135,000 |
/// | claude-sonnet-4-5 | 1h | 2.0 | 0.1 | 285,000 |
///
/// Models the price table does not list (xAI, Groq, DeepSeek, Qwen, Kimi,
/// GLM, MiniMax, Mistral, Nova) have no stake; neutral rows have none; local
/// rows have 150,000 tokens / 1,000 tokens per second = 150 s of prefill.
fn cases() -> Vec<Case> {
    use AgentSoftware as A;
    use UsageDialect as D;
    use WarmthConfidence::{Estimated, Exact, Learned};
    let anth = |model: &str, ttl: Option<&str>| {
        Body::Captured(
            D::AnthropicMessages,
            anthropic_body(model, "main system prompt", ttl),
        )
    };
    let chat = |model: &str, extra: Value| {
        Body::Captured(D::OpenAiChatCompletions, chat_body(model, extra))
    };
    let gemini = |model: &str, cached: bool| {
        let mut body = json!({"model": model, "contents": [{"role": "user", "parts": [{"text": "continue"}]}]});
        if cached {
            body["cachedContent"] = json!("cachedContents/abc");
        }
        Body::Captured(D::GeminiGenerateContent, body)
    };
    let ctx = |host: &str, agent: Option<AgentSoftware>, auth: Option<AuthMode>| {
        context(host, agent, auth, PlanState::Unknown)
    };
    let api = Some(AuthMode::ApiKey);
    let sub = Some(AuthMode::Subscription);
    let implicit = written(D::OpenAiChatCompletions, 0, PREFIX);
    let a5 = written(D::AnthropicMessages, 300, PREFIX);
    let a1h = written(D::AnthropicMessages, 3600, PREFIX);
    let explicit_write = UsageBreakdown {
        cache_write_default: PREFIX,
        ..UsageBreakdown::default()
    };
    let plan_context = |host: &str, plan: &str| SessionContext {
        plan: Some(plan.into()),
        ..ctx(host, None, None)
    };
    vec![
        Case {
            id: "claude-api",
            context: ctx("api.anthropic.com", Some(A::Goose), api),
            body: anth("claude-sonnet-4-5", None),
            usage: a5,
            ttl: Some(300),
            confidence: Exact,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "claude-code-subscription",
            context: context(
                "api.anthropic.com",
                Some(A::Claude),
                sub,
                PlanState::WithinPlan,
            ),
            body: anth("claude-opus-5-5", Some("1h")),
            usage: a1h,
            ttl: Some(3600),
            confidence: Exact,
            stake: tokens(292_500),
            states: TIMED,
        },
        Case {
            id: "claude-code-short",
            context: ctx("api.anthropic.com", Some(A::Claude), api),
            body: anth("claude-opus-5-5", None),
            usage: a5,
            ttl: Some(300),
            confidence: Exact,
            stake: tokens(180_000),
            states: TIMED,
        },
        Case {
            id: "openai-api-current",
            context: ctx("api.openai.com", Some(A::Codex), api),
            body: Body::Captured(
                D::OpenAiResponses,
                json!({"model": "gpt-5.6-sol", "instructions": "sys", "input": "continue"}),
            ),
            usage: implicit,
            ttl: Some(1800),
            confidence: Exact,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "openai-api-24h",
            context: ctx("api.openai.com", None, api),
            body: chat("gpt-5.5", json!({"prompt_cache_retention": "24h"})),
            usage: implicit,
            ttl: Some(1800),
            confidence: Estimated,
            stake: tokens(135_000),
            states: TIMED,
        },
        Case {
            id: "openai-in-memory",
            context: ctx("api.openai.com", None, api),
            body: chat("gpt-4o", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Estimated,
            stake: tokens(75_000),
            states: TIMED,
        },
        Case {
            id: "codex-chatgpt-plan",
            context: ctx("chatgpt.com", Some(A::Codex), sub),
            body: Body::Captured(
                D::OpenAiResponses,
                json!({"model": "gpt-6-luna", "instructions": "sys", "input": "continue",
                       "prompt_cache_key": "thread-1"}),
            ),
            usage: implicit,
            ttl: Some(180),
            confidence: Learned,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "xai",
            context: ctx("api.x.ai", Some(A::Grok), api),
            body: chat("grok-5", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "groq",
            context: ctx("api.groq.com", None, api),
            body: chat("openai/gpt-oss-120b", json!({})),
            usage: implicit,
            ttl: Some(7200),
            confidence: Exact,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "gemini-implicit",
            context: ctx("generativelanguage.googleapis.com", Some(A::Gemini), api),
            body: gemini("gemini-2.5-pro", false),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: tokens(135_000),
            states: TIMED,
        },
        Case {
            id: "gemini-explicit",
            context: ctx("generativelanguage.googleapis.com", None, api),
            body: gemini("gemini-2.5-pro", true),
            usage: read(PREFIX),
            ttl: Some(3600),
            // Fixed expiry without the resource's expireTime: the creation
            // time is not on the wire, so the deadline is approximate.
            confidence: Estimated,
            stake: tokens(135_000),
            states: TIMED,
        },
        Case {
            id: "antigravity-gemini",
            context: ctx(
                "daily-cloudcode-pa.googleapis.com",
                Some(A::Antigravity),
                sub,
            ),
            body: gemini("gemini-3-flash-preview", false),
            usage: implicit,
            // Resumes miss even seconds apart: cold at once; one second
            // before the anchor (deadline - 1 s) is the only expiring point.
            ttl: Some(0),
            confidence: Learned,
            stake: tokens(135_000),
            states: [WarmthState::Cold, WarmthState::Expiring, WarmthState::Cold],
        },
        Case {
            id: "antigravity-claude",
            context: ctx(
                "daily-cloudcode-pa.googleapis.com",
                Some(A::AntiGravity),
                sub,
            ),
            body: anth("claude-sonnet-4-5", None),
            usage: a5,
            ttl: Some(300),
            confidence: Learned,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "gemini-cli-google-login",
            context: ctx("cloudcode-pa.googleapis.com", Some(A::Gemini), sub),
            body: gemini("gemini-2.5-pro", false),
            usage: implicit,
            ttl: None,
            confidence: Exact,
            stake: None,
            states: NEUTRAL,
        },
        Case {
            id: "deepseek",
            context: ctx("api.deepseek.com", None, api),
            body: chat("deepseek-v4", json!({})),
            usage: implicit,
            ttl: Some(7200),
            confidence: Estimated,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "alibaba-explicit",
            context: ctx("dashscope-intl.aliyuncs.com", Some(A::Qwen), api),
            body: Body::Captured(
                D::OpenAiChatCompletions,
                json!({"model": "qwen3-coder-plus", "messages": [
                    {"role": "system", "content": "sys"},
                    {"role": "user", "content": [{"type": "text", "text": "continue",
                                                  "cache_control": {"type": "ephemeral"}}]}]}),
            ),
            usage: explicit_write,
            ttl: Some(300),
            confidence: Exact,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "alibaba-implicit",
            context: ctx("dashscope.aliyuncs.com", Some(A::Qwen), api),
            body: chat("qwen3-coder-plus", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "alibaba-coding-plan",
            context: ctx("coding-intl.dashscope.aliyuncs.com", Some(A::Qwen), sub),
            body: chat("qwen3-coder-plus", json!({})),
            usage: implicit,
            ttl: None,
            confidence: Exact,
            stake: None,
            states: NEUTRAL,
        },
        Case {
            id: "kimi-k3",
            context: ctx("api.moonshot.ai", None, api),
            body: chat("kimi-k3", json!({"prompt_cache_options": {"ttl": "1h"}})),
            usage: implicit,
            // The request's own `prompt_cache_options.ttl`.
            ttl: Some(3600),
            confidence: Exact,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "kimi-k2-and-plans",
            context: ctx("api.kimi.com", None, sub),
            body: chat("kimi-k2.5", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "zai-api-and-credits",
            context: ctx("api.z.ai", None, api),
            body: chat("glm-5.3", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "zai-legacy-prompt-plans",
            context: plan_context("api.z.ai", "legacy-prompts"),
            body: chat("glm-5.3", json!({})),
            usage: implicit,
            ttl: None,
            confidence: Exact,
            stake: None,
            states: NEUTRAL,
        },
        Case {
            id: "minimax-explicit",
            context: ctx("api.minimax.io", None, api),
            body: anth("minimax-m3", None),
            usage: a5,
            ttl: Some(300),
            confidence: Exact,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "minimax-passive",
            context: ctx("api.minimax.io", None, api),
            body: chat("minimax-m3", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "mistral",
            context: ctx("api.mistral.ai", None, api),
            body: chat("devstral-medium", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Learned,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "openrouter",
            context: ctx("openrouter.ai", Some(A::Goose), api),
            body: chat("anthropic/claude-sonnet-4-5", json!({})),
            usage: implicit,
            ttl: Some(300),
            confidence: Estimated,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "copilot-ai-credits",
            context: ctx("api.githubcopilot.com", Some(A::Copilot), sub),
            body: chat("claude-sonnet-4-5", json!({})),
            usage: implicit,
            ttl: Some(3600),
            confidence: Exact,
            stake: tokens(285_000),
            states: TIMED,
        },
        Case {
            id: "copilot-premium-requests",
            context: plan_context("api.githubcopilot.com", "premium-requests"),
            body: chat("claude-sonnet-4-5", json!({})),
            usage: implicit,
            ttl: None,
            confidence: Exact,
            stake: None,
            states: NEUTRAL,
        },
        Case {
            id: "cursor",
            context: ctx("api2.cursor.sh", Some(A::CursorCli), sub),
            body: Body::Uncaptured {
                model: "claude-sonnet-4-5",
            },
            usage: a5,
            ttl: Some(300),
            confidence: Exact,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "amp-openhands",
            context: ctx("ampcode.com", Some(A::Amp), sub),
            body: Body::Uncaptured {
                model: "claude-sonnet-4-5",
            },
            usage: a5,
            ttl: Some(300),
            confidence: Estimated,
            stake: tokens(172_500),
            states: TIMED,
        },
        Case {
            id: "bedrock-nova",
            context: ctx("bedrock-runtime.us-east-1.amazonaws.com", None, api),
            body: Body::Uncaptured {
                model: "us.amazon.nova-pro-v1:0",
            },
            usage: a5,
            ttl: Some(300),
            confidence: Exact,
            stake: None,
            states: TIMED,
        },
        Case {
            id: "ollama",
            context: ctx("localhost:11434", Some(A::Opencode), None),
            body: Body::Uncaptured { model: "qwen3:32b" },
            usage: implicit,
            ttl: Some(300),
            confidence: Exact,
            stake: Some(Stake::PrefillSeconds(150.0)),
            states: TIMED,
        },
        Case {
            id: "local-capacity",
            context: ctx("127.0.0.1:8080", Some(A::Opencode), None),
            body: Body::Uncaptured { model: "qwen3:32b" },
            usage: implicit,
            ttl: None,
            confidence: Estimated,
            stake: Some(Stake::PrefillSeconds(150.0)),
            states: [WarmthState::Warm; 3],
        },
    ]
}

/// Table-driven over every catalog row, with the real catalog and price
/// table: state, deadline, confidence and stake one second after the anchor,
/// one second before the deadline and one second after it.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#cache-warmth
/// @spec specs/3rd-Party-Agents/Prompt-Caching.md#cache-lifetime-by-surface
#[test]
fn test_warmth_per_catalog_row() {
    let catalog = catalog();
    let prices = prices();
    let cases = cases();

    // Vacuity guard: the case table covers every catalog row, once.
    let covered: BTreeSet<&str> = cases.iter().map(|case| case.id).collect();
    let rows: BTreeSet<&str> = catalog.rows().iter().map(|row| row.id.as_str()).collect();
    assert_eq!(covered.len(), cases.len(), "a row has two cases");
    assert_eq!(covered, rows, "the case table must cover every catalog row");

    let anchor = t(1_000);
    for case in cases {
        let mut encoder = ObservationEncoder::new("per-row");
        let request = match &case.body {
            Body::Captured(dialect, body) => {
                captured(&mut encoder, anchor, true, *dialect, body, case.usage)
            }
            Body::Uncaptured { model } => ObservedRequest {
                started_at: anchor,
                is_session_tied: true,
                model: (*model).to_string(),
                usage: case.usage,
                ..ObservedRequest::default()
            },
        };
        let observations = SessionObservations {
            context: case.context.clone(),
            requests: vec![request],
            prefill_tokens_per_sec: Some(1_000.0),
            ..SessionObservations::default()
        };
        let (points, deadline) = match case.ttl {
            Some(ttl) => {
                let deadline = anchor + Duration::seconds(ttl as i64);
                (
                    [
                        anchor + Duration::seconds(1),
                        deadline - Duration::seconds(1),
                        deadline + Duration::seconds(1),
                    ],
                    Some(deadline),
                )
            }
            None => (
                [
                    anchor + Duration::seconds(1),
                    anchor + Duration::hours(1),
                    anchor + Duration::days(1),
                ],
                None,
            ),
        };
        for (now, expected_state) in points.into_iter().zip(case.states) {
            let estimate = warmth(&observations, &catalog, &prices, now);
            let at = format!("{} at anchor{:+}s", case.id, (now - anchor).num_seconds());
            assert_eq!(
                estimate.surface.as_ref().map(SurfaceId::as_str),
                Some(case.id),
                "{at}"
            );
            assert_eq!(estimate.state, expected_state, "{at}: {estimate:?}");
            assert_eq!(estimate.deadline, deadline, "{at}");
            assert_eq!(estimate.ttl_secs, case.ttl, "{at}");
            assert_eq!(estimate.confidence, case.confidence, "{at}");
            assert_eq!(estimate.stake, case.stake, "{at}");
            assert_eq!(estimate.anchor, Some(anchor), "{at}");
            assert_eq!(estimate.prefix_tokens, Some(case.usage.prompt()), "{at}");
            assert_eq!(estimate.source, Some(WarmthSource::Capture), "{at}");
        }
    }
}

/// A title request and a subagent request after the main turn do not move
/// the anchor: the main conversation's deadline stays 5 minutes after the
/// main turn, and the session is cold once that passes although the
/// auxiliary requests' own entries are still alive.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#anchor
#[test]
fn test_warmth_anchor_ignores_auxiliary_requests() {
    let mut encoder = ObservationEncoder::new("anchor");
    let main = anthropic_body("claude-opus-5-5", "main system prompt", None);
    let title = anthropic_body("claude-haiku-4-5", "write a title", None);
    let subagent = anthropic_body("claude-opus-5-5", "subagent system prompt", None);
    let a5 = written(UsageDialect::AnthropicMessages, 300, PREFIX);
    let requests = vec![
        captured(
            &mut encoder,
            t(0),
            true,
            UsageDialect::AnthropicMessages,
            &main,
            a5,
        ),
        captured(
            &mut encoder,
            t(120),
            false,
            UsageDialect::AnthropicMessages,
            &title,
            a5,
        ),
        captured(
            &mut encoder,
            t(200),
            false,
            UsageDialect::AnthropicMessages,
            &subagent,
            a5,
        ),
    ];
    let observations = SessionObservations {
        context: context(
            "api.anthropic.com",
            Some(AgentSoftware::Claude),
            Some(AuthMode::ApiKey),
            PlanState::Unknown,
        ),
        requests,
        ..SessionObservations::default()
    };
    let (catalog, prices) = (catalog(), prices());
    let estimate = warmth(&observations, &catalog, &prices, t(230));
    assert_eq!(estimate.anchor, Some(t(0)));
    assert_eq!(estimate.deadline, Some(t(300)));
    assert_eq!(estimate.state, WarmthState::Warm);
    // The main turn's model, not the title's, prices the stake.
    assert_eq!(estimate.stake, tokens(180_000));
    // Past the main turn's deadline, before the subagent's (t=500).
    let estimate = warmth(&observations, &catalog, &prices, t(310));
    assert_eq!(estimate.state, WarmthState::Cold);

    // Twin: the same session with the subagent request marked session-tied
    // anchors on it.
    let mut tied = observations.clone();
    tied.requests[2].is_session_tied = true;
    let estimate = warmth(&tied, &catalog, &prices, t(310));
    assert_eq!(estimate.anchor, Some(t(200)));
    assert_eq!(estimate.deadline, Some(t(500)));
    assert_eq!(estimate.state, WarmthState::Warm);
}

/// An explicit Gemini cache keeps its expiry across reads (from its first use,
/// or the reported `expireTime`), while a sliding Anthropic entry under the
/// same read sequence moves its deadline with each read.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
fn test_warmth_fixed_expiry_is_not_extended_by_reads() {
    let (catalog, prices) = (catalog(), prices());
    let reads_at = [t(0), t(600), t(1_200)];

    // Gemini explicit CachedContent, 1-hour TTL, read three times.
    let mut encoder = ObservationEncoder::new("gemini");
    let gemini_body = json!({"model": "gemini-2.5-pro", "cachedContent": "cachedContents/abc",
                             "contents": [{"role": "user", "parts": [{"text": "continue"}]}]});
    let gemini: Vec<ObservedRequest> = reads_at
        .iter()
        .map(|at| {
            captured(
                &mut encoder,
                *at,
                true,
                UsageDialect::GeminiGenerateContent,
                &gemini_body,
                read(PREFIX),
            )
        })
        .collect();
    let gemini_session =
        |count: usize, provider_expiry: Option<DateTime<Utc>>| SessionObservations {
            context: context(
                "generativelanguage.googleapis.com",
                None,
                Some(AuthMode::ApiKey),
                PlanState::Unknown,
            ),
            requests: gemini[..count].to_vec(),
            provider_expiry,
            ..SessionObservations::default()
        };

    // Claude API, 1-hour TTL by directive, the same reads.
    let mut encoder = ObservationEncoder::new("anthropic");
    let anthropic_body = anthropic_body("claude-sonnet-4-5", "main system prompt", Some("1h"));
    let anthropic: Vec<ObservedRequest> = reads_at
        .iter()
        .enumerate()
        .map(|(index, at)| {
            let usage = if index == 0 {
                written(UsageDialect::AnthropicMessages, 3600, PREFIX)
            } else {
                read(PREFIX)
            };
            captured(
                &mut encoder,
                *at,
                true,
                UsageDialect::AnthropicMessages,
                &anthropic_body,
                usage,
            )
        })
        .collect();
    let anthropic_session = |count: usize| SessionObservations {
        context: context(
            "api.anthropic.com",
            None,
            Some(AuthMode::ApiKey),
            PlanState::Unknown,
        ),
        requests: anthropic[..count].to_vec(),
        ..SessionObservations::default()
    };

    for count in 1..=reads_at.len() {
        let now = reads_at[count - 1] + Duration::seconds(5);
        let fixed = warmth(&gemini_session(count, None), &catalog, &prices, now);
        assert_eq!(
            fixed.surface.as_ref().map(SurfaceId::as_str),
            Some("gemini-explicit")
        );
        assert_eq!(fixed.deadline, Some(t(3_600)), "after {count} reads");
        assert_eq!(fixed.anchor, Some(reads_at[count - 1]));
        assert_eq!(fixed.confidence, WarmthConfidence::Estimated);

        let reported = warmth(
            &gemini_session(count, Some(t(3_500))),
            &catalog,
            &prices,
            now,
        );
        assert_eq!(reported.deadline, Some(t(3_500)), "after {count} reads");
        assert_eq!(reported.source, Some(WarmthSource::Provider));
        assert_eq!(reported.confidence, WarmthConfidence::Exact);

        let sliding = warmth(&anthropic_session(count), &catalog, &prices, now);
        assert_eq!(
            sliding.surface.as_ref().map(SurfaceId::as_str),
            Some("claude-api")
        );
        assert_eq!(
            sliding.deadline,
            Some(reads_at[count - 1] + Duration::seconds(3_600)),
            "after {count} reads"
        );
    }
    // Past the fixed deadline the explicit cache is cold, while the sliding
    // entry read at t=1200 is still warm.
    let now = t(3_700);
    assert_eq!(
        warmth(&gemini_session(3, None), &catalog, &prices, now).state,
        WarmthState::Cold
    );
    assert_eq!(
        warmth(&anthropic_session(3), &catalog, &prices, now).state,
        WarmthState::Warm
    );
}

/// The 1-hour Claude Code subscription session the invalidation and
/// compaction cases share.
fn subscription_session(prefix_tokens: u64, agent_version: Option<&str>) -> SessionObservations {
    let mut encoder = ObservationEncoder::new("subscription");
    let body = anthropic_body("claude-opus-5-5", "main system prompt", Some("1h"));
    let mut request = captured(
        &mut encoder,
        t(0),
        true,
        UsageDialect::AnthropicMessages,
        &body,
        written(UsageDialect::AnthropicMessages, 3600, prefix_tokens),
    );
    request.agent_version = agent_version.map(str::to_string);
    SessionObservations {
        context: context(
            "api.anthropic.com",
            Some(AgentSoftware::Claude),
            Some(AuthMode::Subscription),
            PlanState::WithinPlan,
        ),
        requests: vec![request],
        ..SessionObservations::default()
    }
}

/// Model, effort, tool-set and agent-version changes after the anchor, and a
/// compaction, make the cache cold (a change reverted before the next turn
/// does not). A 1-hour Claude Code session of 200,000 tokens or more gets the
/// idle-compaction time (90% of the hour) as its deadline; one of 199,999
/// tokens keeps the full hour.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#invalidation
#[test]
fn test_warmth_invalidation_and_idle_compaction() {
    let (catalog, prices) = (catalog(), prices());
    let now = t(600);
    let base = subscription_session(PREFIX, Some("2.1.290"));
    let unchanged = warmth(&base, &catalog, &prices, now);
    assert_eq!(unchanged.state, WarmthState::Warm);
    assert_eq!(unchanged.deadline, Some(t(3_600)));

    let anchor_effort = base.requests[0].shape.effort.clone();
    let anchor_tools = base.requests[0].shape.tools_fingerprint.clone();
    assert!(
        anchor_effort.is_some() && anchor_tools.is_some(),
        "the body has thinking and tools"
    );
    let changes = [
        (
            "model",
            SessionChangeKind::Model("claude-sonnet-5-5".into()),
        ),
        (
            "effort",
            SessionChangeKind::Effort(Some(r#"{"thinking":{"type":"disabled"}}"#.into())),
        ),
        (
            "tool set",
            SessionChangeKind::ToolSet(Some("another-tool-set".into())),
        ),
        (
            "agent version",
            SessionChangeKind::AgentVersion("2.1.300".into()),
        ),
        ("compaction", SessionChangeKind::Compacted),
    ];
    for (name, kind) in changes {
        let mut session = base.clone();
        session.changes = vec![SessionChange { at: t(300), kind }];
        let estimate = warmth(&session, &catalog, &prices, now);
        assert_eq!(estimate.state, WarmthState::Cold, "a {name} change");
        assert_eq!(estimate.deadline, Some(t(300)), "a {name} change");
    }
    // The same changes reverted before `now` leave the prefix usable.
    let mut reverted = base.clone();
    reverted.changes = vec![
        SessionChange {
            at: t(100),
            kind: SessionChangeKind::Model("claude-sonnet-5-5".into()),
        },
        SessionChange {
            at: t(200),
            kind: SessionChangeKind::Model("claude-opus-5-5".into()),
        },
        SessionChange {
            at: t(250),
            kind: SessionChangeKind::ToolSet(Some("x".into())),
        },
        SessionChange {
            at: t(260),
            kind: SessionChangeKind::ToolSet(anchor_tools),
        },
    ];
    assert_eq!(
        warmth(&reverted, &catalog, &prices, now).state,
        WarmthState::Warm
    );
    // A change announced after `now` has not happened yet.
    let mut future = base.clone();
    future.changes = vec![SessionChange {
        at: t(900),
        kind: SessionChangeKind::Compacted,
    }];
    assert_eq!(
        warmth(&future, &catalog, &prices, now).state,
        WarmthState::Warm
    );

    // Idle compaction at 90% of the hour for 200,000 tokens or more.
    let large = subscription_session(200_000, Some("2.1.290"));
    let estimate = warmth(&large, &catalog, &prices, now);
    assert_eq!(estimate.prefix_tokens, Some(200_000));
    assert_eq!(estimate.deadline, Some(t(3_240)));
    assert_eq!(estimate.ttl_secs, Some(3_600));
    assert_eq!(
        warmth(&large, &catalog, &prices, t(3_241)).state,
        WarmthState::Cold
    );
    // One token fewer: no compaction.
    let below = subscription_session(199_999, Some("2.1.290"));
    let estimate = warmth(&below, &catalog, &prices, now);
    assert_eq!(estimate.prefix_tokens, Some(199_999));
    assert_eq!(estimate.deadline, Some(t(3_600)));
    assert_eq!(
        warmth(&below, &catalog, &prices, t(3_241)).state,
        WarmthState::Warm
    );
    // Versions before 2.1.286 do not compact; an unknown version is assumed to.
    let old = subscription_session(200_000, Some("2.1.285"));
    assert_eq!(
        warmth(&old, &catalog, &prices, now).deadline,
        Some(t(3_600))
    );
    let unversioned = subscription_session(200_000, None);
    assert_eq!(
        warmth(&unversioned, &catalog, &prices, now).deadline,
        Some(t(3_240))
    );
}

/// The account's overage window, recorded from Claude subscription response
/// headers and read as a `RateLimitInfo`, says the session draws on usage
/// credits (the 5-hour window rejected, the overage window allowed: Claude
/// Code's `isUsingOverage`): its deadline shortens to 5 minutes from the
/// anchor, although the anchor request asked for 1 hour. The same session
/// within plan, or with its credits spent too, keeps the hour.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[test]
fn test_warmth_plan_state_flip_to_five_minutes() {
    use ah_account_limits::{LimitProvider, ObservedAccount, parse_limit_headers};
    use ah_credentials::{
        InMemoryLimitSnapshots, LimitSnapshotSource, account_limits::rate_limit_info_from_window,
    };
    use ah_domain_types::AgentSoftware;

    let (catalog, prices) = (catalog(), prices());
    let now = t(120);
    let observed_at = t(100);
    let unix = |at: DateTime<Utc>| at.timestamp().to_string();
    // The headers of the session's last response, as the proxy records them
    // for the account (`ah_account_limits` header table), held as the
    // `RateLimitInfo` per window that `LimitSnapshotSource::window` serves.
    let account_after = |plan_status: &str, overage_status: &str, overage_used: &str| {
        let headers = [
            (
                "anthropic-ratelimit-unified-status",
                plan_status.to_string(),
            ),
            ("anthropic-ratelimit-unified-reset", unix(t(7_200))),
            (
                "anthropic-ratelimit-unified-representative-claim",
                "five_hour".to_string(),
            ),
            (
                "anthropic-ratelimit-unified-5h-status",
                plan_status.to_string(),
            ),
            (
                "anthropic-ratelimit-unified-5h-utilization",
                if plan_status == "rejected" {
                    "1.0"
                } else {
                    "0.4"
                }
                .to_string(),
            ),
            ("anthropic-ratelimit-unified-5h-reset", unix(t(7_200))),
            (
                "anthropic-ratelimit-unified-overage-status",
                overage_status.to_string(),
            ),
            (
                "anthropic-ratelimit-unified-overage-utilization",
                overage_used.to_string(),
            ),
            (
                "anthropic-ratelimit-unified-overage-reset",
                unix(t(20 * 86_400)),
            ),
        ];
        let account = ObservedAccount {
            account_id: "claude:work-a".into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
        };
        let mut source = InMemoryLimitSnapshots::new();
        for window in parse_limit_headers(
            LimitProvider::Anthropic,
            headers.iter().map(|(name, value)| (*name, value.as_str())),
            observed_at.timestamp_millis(),
        ) {
            let values = window
                .into_observation(&account, "dev-a", observed_at.timestamp_millis())
                .values;
            source.insert(
                AgentSoftware::Claude,
                "work-a",
                values.window_kind,
                &values.scope,
                rate_limit_info_from_window(&values),
            );
        }
        source
    };
    let session_at = |source: &InMemoryLimitSnapshots, at: DateTime<Utc>| {
        let mut session = subscription_session(PREFIX, Some("2.1.290"));
        session.context.plan_state = PlanState::from_usage_credits(
            source.draws_on_usage_credits("claude:work-a", at.timestamp_millis()),
        );
        session
    };
    let on_credits = account_after("rejected", "allowed", "0.12");
    let within_plan = account_after("allowed", "allowed", "0.12");
    let credits_spent = account_after("rejected", "rejected", "1.0");

    assert_eq!(
        session_at(&on_credits, now).context.plan_state,
        PlanState::UsageCredits
    );
    let flipped = warmth(&session_at(&on_credits, now), &catalog, &prices, now);
    assert_eq!(
        flipped.surface.as_ref().map(SurfaceId::as_str),
        Some("claude-code-short")
    );
    assert_eq!(flipped.ttl_secs, Some(300));
    assert_eq!(flipped.deadline, Some(t(300)));
    assert_eq!(flipped.state, WarmthState::Warm);
    assert_eq!(
        warmth(&session_at(&on_credits, t(301)), &catalog, &prices, t(301)).state,
        WarmthState::Cold
    );
    // The cold multiplier follows the 5-minute tier: 150,000 × (1.25 − 0.05).
    assert_eq!(flipped.stake, tokens(180_000));

    for (case, source) in [
        ("within plan", &within_plan),
        ("credits spent", &credits_spent),
    ] {
        let session = session_at(source, now);
        assert_eq!(session.context.plan_state, PlanState::WithinPlan, "{case}");
        let kept = warmth(&session, &catalog, &prices, now);
        assert_eq!(
            kept.surface.as_ref().map(SurfaceId::as_str),
            Some("claude-code-subscription"),
            "{case}"
        );
        assert_eq!(kept.ttl_secs, Some(3_600), "{case}");
        assert_eq!(kept.deadline, Some(t(3_600)), "{case}");
        assert_eq!(kept.stake, tokens(292_500), "{case}");
    }

    // Once the 5-hour window resets the account is back within plan.
    assert_eq!(
        session_at(&on_credits, t(7_300)).context.plan_state,
        PlanState::WithinPlan
    );
}

fn samples(model: &str, gaps: impl IntoIterator<Item = (u64, bool)>) -> Vec<GapSample> {
    gaps.into_iter()
        .map(|(gap_secs, hit)| GapSample {
            surface: SurfaceId("codex-chatgpt-plan".into()),
            model: model.into(),
            gap_secs,
            hit,
        })
        .collect()
}

/// With 19 samples the catalog default applies; with synthetic samples the
/// fitted lifetime is the idle gap where hits stop, and the estimate uses it.
/// Samples from another model (or surface) do not affect the fit.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
fn test_warmth_learned_fit_from_gap_samples() {
    let surface = SurfaceId("codex-chatgpt-plan".into());
    // Hits up to 240 s idle, misses from 270 s: 10 hits, 10 misses, plus one
    // noisy miss at 60 s that the fit tolerates.
    let mut fitted = samples(
        "gpt-6-luna",
        (1..=8)
            .map(|step| (step * 30, true))
            .chain((9..=18).map(|step| (step * 30, false))),
    );
    fitted.extend(samples("gpt-6-luna", [(10, true), (20, true), (60, false)]));
    assert_eq!(fitted.len(), 21);
    assert_eq!(
        fit_learned_lifetime(&fitted, &surface, "gpt-6-luna"),
        Some(240)
    );

    // A tie goes to the shorter lifetime: hits to 300 s, a miss at 330 s, a
    // hit at 360 s, misses from 390 s. T = 300 s misclassifies only the hit
    // at 360 s and T = 360 s only the miss at 330 s; the estimate must not
    // promise the longer one.
    let tied = samples(
        "gpt-6-luna",
        (1..=10)
            .map(|step| (step * 30, true))
            .chain([(330, false), (360, true)])
            .chain((13..=22).map(|step| (step * 30, false))),
    );
    assert_eq!(tied.len(), 22);
    assert_eq!(
        fit_learned_lifetime(&tied, &surface, "gpt-6-luna"),
        Some(300)
    );

    // 19 samples: no fit.
    let nineteen = &fitted[..19];
    assert_eq!(fit_learned_lifetime(nineteen, &surface, "gpt-6-luna"), None);

    // Negative control: another model's (and another surface's) samples,
    // hitting at long gaps, change nothing — and alone they do not reach 20
    // for this model.
    let mut mixed = fitted.clone();
    mixed.extend(samples("gpt-6-sol", (1..=40).map(|step| (step * 60, true))));
    mixed.extend((1..=40).map(|step| GapSample {
        surface: SurfaceId("xai".into()),
        model: "gpt-6-luna".into(),
        gap_secs: step * 60,
        hit: true,
    }));
    assert_eq!(
        fit_learned_lifetime(&mixed, &surface, "gpt-6-luna"),
        Some(240)
    );
    let mut others_only = mixed.clone();
    others_only.retain(|sample| !(sample.surface == surface && sample.model == "gpt-6-luna"));
    others_only.extend(fitted[..19].iter().cloned());
    assert_eq!(
        fit_learned_lifetime(&others_only, &surface, "gpt-6-luna"),
        None
    );

    // Through the estimate: the default (180 s) with 19 samples, the fit with more.
    let (catalog, prices) = (catalog(), prices());
    let body = json!({"model": "gpt-6-luna", "instructions": "sys", "input": "continue"});
    let session = |gap_samples: Vec<GapSample>| SessionObservations {
        context: context(
            "chatgpt.com",
            Some(AgentSoftware::Codex),
            Some(AuthMode::Subscription),
            PlanState::Unknown,
        ),
        requests: vec![captured(
            &mut ObservationEncoder::new("codex"),
            t(0),
            true,
            UsageDialect::OpenAiResponses,
            &body,
            written(UsageDialect::OpenAiResponses, 0, PREFIX),
        )],
        gap_samples,
        ..SessionObservations::default()
    };
    let default = warmth(&session(nineteen.to_vec()), &catalog, &prices, t(10));
    assert_eq!(default.ttl_secs, Some(180));
    assert_eq!(default.source, Some(WarmthSource::Capture));
    assert_eq!(default.confidence, WarmthConfidence::Learned);
    let learned = warmth(&session(mixed), &catalog, &prices, t(10));
    assert_eq!(learned.ttl_secs, Some(240));
    assert_eq!(learned.deadline, Some(t(240)));
    assert_eq!(learned.source, Some(WarmthSource::Learned));
    assert_eq!(learned.confidence, WarmthConfidence::Learned);
}

/// A session with no session-tied request, or on a host no row describes, is
/// `unknown`; a capacity surface goes `unknown` once another session used the
/// model on the server after the anchor; a breakpoint the provider billed
/// nothing for left nothing to keep warm.
#[test]
fn unknown_and_uncached_sessions() {
    let (catalog, prices) = (catalog(), prices());
    let mut encoder = ObservationEncoder::new("u");
    let body = anthropic_body("claude-sonnet-4-5", "sys", None);
    let a5 = written(UsageDialect::AnthropicMessages, 300, PREFIX);
    let api = context(
        "api.anthropic.com",
        None,
        Some(AuthMode::ApiKey),
        PlanState::Unknown,
    );
    let aux_only = SessionObservations {
        context: api.clone(),
        requests: vec![captured(
            &mut encoder,
            t(0),
            false,
            UsageDialect::AnthropicMessages,
            &body,
            a5,
        )],
        ..SessionObservations::default()
    };
    let estimate = warmth(&aux_only, &catalog, &prices, t(10));
    assert_eq!(estimate.state, WarmthState::Unknown);
    assert_eq!(estimate.anchor, None);

    let mut elsewhere = aux_only.clone();
    elsewhere.requests[0].is_session_tied = true;
    elsewhere.context.host = "llm.example.com".into();
    let estimate = warmth(&elsewhere, &catalog, &prices, t(10));
    assert_eq!(estimate.state, WarmthState::Unknown);
    assert_eq!(estimate.surface, None);
    assert_eq!(estimate.anchor, Some(t(0)));

    let mut uncached = aux_only.clone();
    uncached.requests[0].is_session_tied = true;
    uncached.requests[0].usage = UsageBreakdown {
        uncached_input: 900,
        ..UsageBreakdown::default()
    };
    let estimate = warmth(&uncached, &catalog, &prices, t(10));
    assert_eq!(estimate.state, WarmthState::Cold);
    assert_eq!(estimate.deadline, None);

    let local = SessionObservations {
        context: context("localhost:8080", None, None, PlanState::Unknown),
        requests: vec![ObservedRequest {
            started_at: t(0),
            is_session_tied: true,
            model: "qwen3:32b".into(),
            usage: UsageBreakdown {
                uncached_input: PREFIX,
                ..UsageBreakdown::default()
            },
            ..ObservedRequest::default()
        }],
        capacity_last_foreign_use: Some(t(-50)),
        ..SessionObservations::default()
    };
    let estimate = warmth(&local, &catalog, &prices, t(10));
    assert_eq!(estimate.state, WarmthState::Warm);
    // No prefill rate observed: no stake.
    assert_eq!(estimate.stake, None);
    let mut displaced = local.clone();
    displaced.capacity_last_foreign_use = Some(t(5));
    assert_eq!(
        warmth(&displaced, &catalog, &prices, t(10)).state,
        WarmthState::Unknown
    );
}

#[test]
fn reach_margin_depends_on_the_lifetime() {
    assert_eq!(ReachMargin::Auto.secs_for(300), 60);
    assert_eq!(ReachMargin::Auto.secs_for(600), 60);
    assert_eq!(ReachMargin::Auto.secs_for(3_600), 180);
    assert_eq!(ReachMargin::Fixed(5).secs_for(3_600), 5);
}

/// Without a captured session-tied request the estimate falls back to the
/// session's last activity: the row its configured host and model identify,
/// that row's lifetime less the catalog's activity margin, confidence capped
/// at `estimated`, source `activity`; a captured request always outranks it.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
fn test_warmth_activity_only_fallback() {
    let (catalog, prices) = (catalog(), prices());
    assert_eq!(catalog.activity_margin_secs, 60);
    let api = context(
        "api.anthropic.com",
        Some(AgentSoftware::Claude),
        Some(AuthMode::ApiKey),
        PlanState::Unknown,
    );
    let activity_only = SessionObservations {
        context: api.clone(),
        activity: Some(ActivityAnchor {
            at: t(0),
            model: "claude-sonnet-4-5".into(),
        }),
        ..SessionObservations::default()
    };
    // Claude Code on an API key: 300 s, an `exact` row, moved 60 s earlier.
    let estimate = warmth(&activity_only, &catalog, &prices, t(10));
    assert_eq!(
        estimate.surface.as_ref().map(SurfaceId::as_str),
        Some("claude-code-short")
    );
    assert_eq!(estimate.anchor, Some(t(0)));
    assert_eq!(estimate.ttl_secs, Some(300));
    assert_eq!(estimate.deadline, Some(t(240)));
    assert_eq!(estimate.confidence, WarmthConfidence::Estimated);
    assert_eq!(estimate.source, Some(WarmthSource::Activity));
    assert_eq!(estimate.state, WarmthState::Warm);
    // Nothing is known of the prefix, so nothing of the stake.
    assert_eq!((estimate.prefix_tokens, estimate.stake), (None, None));
    assert_eq!(
        warmth(&activity_only, &catalog, &prices, t(181)).state,
        WarmthState::Expiring
    );
    assert_eq!(
        warmth(&activity_only, &catalog, &prices, t(240)).state,
        WarmthState::Cold
    );

    // A model switch after the activity invalidates the prefix.
    let mut switched = activity_only.clone();
    switched.changes = vec![SessionChange {
        at: t(30),
        kind: SessionChangeKind::Model("claude-opus-4-5".into()),
    }];
    let estimate = warmth(&switched, &catalog, &prices, t(40));
    assert_eq!(
        (estimate.state, estimate.deadline),
        (WarmthState::Cold, Some(t(30)))
    );

    // A `learned` row stays `learned`, below `estimated`.
    let xai = SessionObservations {
        context: context("api.x.ai", None, Some(AuthMode::ApiKey), PlanState::Unknown),
        activity: Some(ActivityAnchor {
            at: t(0),
            model: "grok-4".into(),
        }),
        ..SessionObservations::default()
    };
    let estimate = warmth(&xai, &catalog, &prices, t(10));
    assert_eq!(estimate.confidence, WarmthConfidence::Learned);
    assert_eq!(estimate.deadline, Some(t(240)));

    // No row for the configured host: unknown, anchored at the activity.
    let mut elsewhere = activity_only.clone();
    elsewhere.context.host = "127.0.0.1:4000".into();
    let estimate = warmth(&elsewhere, &catalog, &prices, t(10));
    assert_eq!(
        (estimate.state, estimate.surface.clone()),
        (WarmthState::Unknown, None)
    );
    assert_eq!(estimate.anchor, Some(t(0)));

    // A captured session-tied request outranks the activity.
    let mut encoder = ObservationEncoder::new("act");
    let body = anthropic_body("claude-sonnet-4-5", "sys", None);
    let mut both = activity_only.clone();
    both.requests = vec![captured(
        &mut encoder,
        t(-100),
        true,
        UsageDialect::AnthropicMessages,
        &body,
        written(UsageDialect::AnthropicMessages, 300, PREFIX),
    )];
    let estimate = warmth(&both, &catalog, &prices, t(10));
    assert_eq!(estimate.source, Some(WarmthSource::Capture));
    assert_eq!(estimate.anchor, Some(t(-100)));
    assert_eq!(estimate.deadline, Some(t(200)));
}

/// Claude Code's status-line report of `warm` 1-hour cache expiring at
/// `expires_at`, made at `reported_at`.
fn agent_report(
    reported_at: DateTime<Utc>,
    warm: bool,
    expires_at: Option<DateTime<Utc>>,
) -> AgentCacheReport {
    AgentCacheReport {
        reported_at,
        warm,
        ttl_secs: Some(3_600),
        expires_at,
        recache_tokens_if_cold: Some(160_000),
    }
}

/// The agent's own report outranks every other source while it is newer than
/// the session's last main-conversation request: its `expires_at` is the
/// deadline (over the captured traffic's and a provider's), exact, with
/// source `agent` and the tokens it would re-cache. A report older than the
/// anchor request is superseded by the capture; `warm: false` and a passed
/// `expires_at` are cold; with no captured request the report alone stands.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
fn test_warmth_agent_report_outranks_every_other_source() {
    let (catalog, prices) = (catalog(), prices());
    let now = t(600);
    let captured_only = subscription_session(PREFIX, Some("2.1.290"));
    let captured = warmth(&captured_only, &catalog, &prices, now);
    assert_eq!(captured.source, Some(WarmthSource::Capture));
    assert_eq!(captured.deadline, Some(t(3_600)));

    // A report made after the anchor request: its deadline, not the capture's.
    let reported = SessionObservations {
        agent_report: Some(agent_report(t(5), true, Some(t(3_590)))),
        ..captured_only.clone()
    };
    let estimate = warmth(&reported, &catalog, &prices, now);
    assert_eq!(estimate.source, Some(WarmthSource::Agent));
    assert_eq!(estimate.deadline, Some(t(3_590)));
    assert_eq!(estimate.confidence, WarmthConfidence::Exact);
    assert_eq!(estimate.state, WarmthState::Warm);
    assert_eq!(estimate.ttl_secs, Some(3_600));
    assert_eq!(estimate.prefix_tokens, Some(160_000));
    assert_eq!(
        estimate.surface, captured.surface,
        "the surface is still the captured one"
    );

    // Above a provider's reported expiry too.
    let with_provider = SessionObservations {
        provider_expiry: Some(t(1_000)),
        ..reported.clone()
    };
    let estimate = warmth(&with_provider, &catalog, &prices, now);
    assert_eq!(estimate.source, Some(WarmthSource::Agent));
    assert_eq!(estimate.deadline, Some(t(3_590)));

    // Expiring inside the reach margin, then cold once `expires_at` passed.
    assert_eq!(
        warmth(&reported, &catalog, &prices, t(3_500)).state,
        WarmthState::Expiring
    );
    assert_eq!(
        warmth(&reported, &catalog, &prices, t(3_590)).state,
        WarmthState::Cold
    );

    // The agent says the cache is not warm: cold, whatever the capture says.
    let not_warm = SessionObservations {
        agent_report: Some(agent_report(t(5), false, None)),
        ..captured_only.clone()
    };
    let estimate = warmth(&not_warm, &catalog, &prices, now);
    assert_eq!(estimate.state, WarmthState::Cold);
    assert_eq!(estimate.source, Some(WarmthSource::Agent));
    // Warm with no expires_at (the last response reported no cache tokens):
    // nothing is cached, so cold too.
    let no_expiry = SessionObservations {
        agent_report: Some(agent_report(t(5), true, None)),
        ..captured_only.clone()
    };
    let estimate = warmth(&no_expiry, &catalog, &prices, now);
    assert_eq!(estimate.state, WarmthState::Cold);
    assert_eq!(estimate.deadline, None);

    // A report older than the anchor request describes the previous one.
    let stale = SessionObservations {
        agent_report: Some(agent_report(t(-10), true, Some(t(3_000)))),
        ..captured_only.clone()
    };
    let estimate = warmth(&stale, &catalog, &prices, now);
    assert_eq!(estimate.source, Some(WarmthSource::Capture));
    assert_eq!(estimate.deadline, Some(t(3_600)));

    // Nothing captured: the report alone.
    let report_only = SessionObservations {
        context: captured_only.context.clone(),
        agent_report: Some(agent_report(t(5), true, Some(t(3_590)))),
        ..SessionObservations::default()
    };
    let estimate = warmth(&report_only, &catalog, &prices, now);
    assert_eq!(estimate.source, Some(WarmthSource::Agent));
    assert_eq!(estimate.state, WarmthState::Warm);
    assert_eq!(estimate.deadline, Some(t(3_590)));
    assert_eq!(
        estimate.anchor,
        Some(t(-10)),
        "the anchor is the deadline less the lifetime"
    );
}

/// `expiring` starts only once LESS than the reach margin is left: with
/// exactly the margin left the cache still reads `warm`, and from the next
/// instant `expiring` (`deadline_state`: "`expiring` while less than the
/// reach margin ... is left, `warm` before"; `specs/Inbox-Prioritization.md`
/// § "Cache Warmth": "the deadline is ahead, but by less than the reach
/// margin", and § "Order": "An item whose cache has less time left than the
/// reach margin is `expiring`"). The inbox's cache boost lasts until
/// `deadline - margin`, so the state it re-reads there is still `warm`. The
/// same boundary holds for both automatic margins, a configured one, and
/// through the estimate.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#cache-warmth
/// @spec specs/Inbox-Prioritization.md#order
#[test]
fn expiring_starts_only_once_less_than_the_reach_margin_is_left() {
    let instant = Duration::milliseconds(1);
    // A 5-minute cache (60 s margin), a 1-hour cache (3 minutes) and a 1-hour
    // cache under a configured 30 s margin, each written at t = 0.
    for (lifetime, margin, deadline, margin_secs) in [
        (300, ReachMargin::Auto, t(300), 60),
        (3_600, ReachMargin::Auto, t(3_600), 180),
        (3_600, ReachMargin::Fixed(30), t(3_600), 30),
    ] {
        let state = |now| deadline_state(deadline, lifetime, margin, now);
        let edge = deadline - Duration::seconds(margin_secs);
        let case = format!("a {lifetime} s cache under {margin:?}");
        assert_eq!(state(edge - instant), WarmthState::Warm, "{case}");
        assert_eq!(
            state(edge),
            WarmthState::Warm,
            "{case}: exactly the margin left"
        );
        assert_eq!(state(edge + instant), WarmthState::Expiring, "{case}");
        assert_eq!(state(deadline - instant), WarmthState::Expiring, "{case}");
        assert_eq!(state(deadline), WarmthState::Cold, "{case}");
    }

    // Through the estimate: a 5-minute Claude API turn at t = 0 expires at
    // t = 300, with 60 s of margin.
    let mut encoder = ObservationEncoder::new("edge");
    let body = anthropic_body("claude-sonnet-4-5", "main system prompt", None);
    let session = SessionObservations {
        context: context(
            "api.anthropic.com",
            None,
            Some(AuthMode::ApiKey),
            PlanState::Unknown,
        ),
        requests: vec![captured(
            &mut encoder,
            t(0),
            true,
            UsageDialect::AnthropicMessages,
            &body,
            written(UsageDialect::AnthropicMessages, 300, PREFIX),
        )],
        ..SessionObservations::default()
    };
    let (catalog, prices) = (catalog(), prices());
    let at_edge = warmth(&session, &catalog, &prices, t(240));
    assert_eq!(at_edge.deadline, Some(t(300)));
    assert_eq!(at_edge.state, WarmthState::Warm, "exactly 60 s left");
    assert_eq!(
        warmth(&session, &catalog, &prices, t(240) + instant).state,
        WarmthState::Expiring
    );
}

/// The activity fallback reads the row that the configured host and model
/// identify, the way the captured path does. A surface that does not bill by
/// token reads `neutral` at any time; it is not `unknown`, because both the row
/// and the anchor are known. A `learned` row with 20 or more (idle gap, hit)
/// samples uses the fitted lifetime, less the activity margin; with fewer
/// samples the catalog default applies (`specs/Inbox-Prioritization.md`
/// § "What is estimated"; § "Sources, in order of precedence", items 4 and 5).
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#what-is-estimated
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[test]
fn the_activity_fallback_keeps_neutral_rows_neutral_and_fits_learned_lifetimes() {
    let (catalog, prices) = (catalog(), prices());
    let activity = |model: &str| {
        Some(ActivityAnchor {
            at: t(0),
            model: model.into(),
        })
    };

    // Gemini CLI on a Google login counts requests against a quota.
    let gemini_cli = SessionObservations {
        context: context(
            "cloudcode-pa.googleapis.com",
            Some(AgentSoftware::Gemini),
            Some(AuthMode::Subscription),
            PlanState::Unknown,
        ),
        activity: activity("gemini-2.5-pro"),
        ..SessionObservations::default()
    };
    for now in [t(10), t(86_400)] {
        let estimate = warmth(&gemini_cli, &catalog, &prices, now);
        assert_eq!(
            estimate.surface.as_ref().map(SurfaceId::as_str),
            Some("gemini-cli-google-login")
        );
        assert_eq!(estimate.state, WarmthState::Neutral);
        assert_eq!(estimate.source, Some(WarmthSource::Activity));
        assert_eq!((estimate.deadline, estimate.stake), (None, None));
    }

    // Codex on a ChatGPT plan is `learned`, with a 180 s default. The
    // samples hit every 30 s up to 240 s idle and miss from 270 s to 600 s,
    // 20 in all, which fits 240 s. The deadline is the activity plus 240 s,
    // less the 60 s activity margin.
    let fitted = samples(
        "gpt-6-luna",
        (1..=8)
            .map(|step| (step * 30, true))
            .chain((9..=20).map(|step| (step * 30, false))),
    );
    let codex = |gap_samples: &[GapSample]| SessionObservations {
        context: context(
            "chatgpt.com",
            Some(AgentSoftware::Codex),
            Some(AuthMode::Subscription),
            PlanState::Unknown,
        ),
        activity: activity("gpt-6-luna"),
        gap_samples: gap_samples.to_vec(),
        ..SessionObservations::default()
    };
    let estimate = warmth(&codex(fitted.as_slice()), &catalog, &prices, t(10));
    assert_eq!(
        estimate.surface.as_ref().map(SurfaceId::as_str),
        Some("codex-chatgpt-plan")
    );
    assert_eq!(estimate.ttl_secs, Some(240));
    assert_eq!(estimate.deadline, Some(t(180)));
    assert_eq!(estimate.confidence, WarmthConfidence::Learned);
    assert_eq!(estimate.source, Some(WarmthSource::Activity));
    // 19 samples: the 180 s default, less the margin.
    let estimate = warmth(&codex(&fitted[..19]), &catalog, &prices, t(10));
    assert_eq!(estimate.ttl_secs, Some(180));
    assert_eq!(estimate.deadline, Some(t(120)));
}

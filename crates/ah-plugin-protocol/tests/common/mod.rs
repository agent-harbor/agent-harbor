// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for loading golden protocol packets.
#![allow(dead_code)] // each test binary uses a different subset of these helpers

use ah_analytics::pipeline::ingest_session;
use ah_analytics::processor::{MetricProcessor, SessionContext};
use ah_analytics::rollup::{ProjectMembership, roll_up};
use ah_analytics::store::AnalyticsStore;
use ah_rest_api_contract::SessionEvent;
use serde_json::Value;
use std::path::PathBuf;

/// A deterministic recorded-event corpus generated from a small `seed`. Per the
/// Plugin Framework fixtures policy (generate-don't-store), the large *input* is
/// produced from a seed at test time; only the small golden *output* is stored.
///
/// The generator emits a fixed set of sessions across two projects. Token counts
/// vary with a tiny LCG over the seed so the corpus is non-trivial yet fully
/// reproducible.
pub struct CorpusSession {
    pub session_id: String,
    pub project: String,
    pub events: Vec<SessionEvent>,
}

/// A minimal deterministic PRNG (LCG) so the corpus is byte-stable across runs.
struct Lcg(u64);
impl Lcg {
    fn next_u64(&mut self) -> u64 {
        // Numerical Recipes LCG constants.
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 16
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next_u64() % (hi - lo)
    }
}

/// Generate the recorded-event corpus from `seed`. Fixed shape: 4 sessions, two
/// projects (`core`, `webui`), each session with a couple of LLM requests, a turn
/// completion, and an await/human-resume cycle so the activity model produces
/// idle/turn samples too.
pub fn generate_corpus(seed: u64) -> Vec<CorpusSession> {
    let mut rng = Lcg(seed.wrapping_add(0x9E3779B97F4A7C15));
    let plan = [
        ("s1", "core", "claude-opus", 0u64),
        ("s2", "core", "claude-sonnet", 100),
        ("s3", "webui", "claude-opus", 200),
        ("s4", "webui", "gpt-5", 300),
    ];

    let mut out = Vec::new();
    for (sid, project, model, base_ts) in plan {
        let in1 = rng.range(50, 150);
        let out1 = rng.range(10, 40);
        let in2 = rng.range(150, 300);
        let out2 = rng.range(20, 60);
        let turn_in = rng.range(200, 400);
        let turn_out = rng.range(40, 80);

        let events = vec![
            SessionEvent::session_started(base_ts),
            llm_request(model, in1, out1, base_ts + 1),
            llm_request(model, in2, out2, base_ts + 2),
            SessionEvent::turn_complete("end_turn", turn_in, turn_out, base_ts + 3),
            SessionEvent::session_awaiting_input("fr-1", base_ts + 4),
            SessionEvent::session_resumed(
                ah_rest_api_contract::SessionDeliverer::Human,
                base_ts + 14,
            ),
            SessionEvent::session_ended(
                ah_rest_api_contract::SessionEndOutcome::Completed,
                base_ts + 20,
            ),
        ];
        out.push(CorpusSession {
            session_id: sid.to_string(),
            project: project.to_string(),
            events,
        });
    }
    out
}

fn llm_request(model: &str, input: u64, output: u64, ts: u64) -> SessionEvent {
    SessionEvent::LlmRequest(ah_rest_api_contract::SessionLlmRequestEvent {
        model: model.as_bytes().to_vec(),
        message_count: 3,
        response_summary: b"...".to_vec(),
        has_tool_calls: false,
        usage: Some(std::sync::Arc::new(ah_rest_api_contract::TokenUsage {
            source: ah_rest_api_contract::TokenUsageSource::ProviderReported,
            input_tokens: Some(input),
            output_tokens: Some(output),
            total_tokens: Some(input + output),
            ..ah_rest_api_contract::TokenUsage::default()
        })),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: ts,
        capture: None,
    })
}

/// Replay the corpus through the analytics pipeline into a session-tier store,
/// then roll it up to project + global tiers — the exact substrate a `data.read`
/// plugin sees. Deterministic given the seed.
pub fn build_rolled_store(seed: u64) -> AnalyticsStore {
    let corpus = generate_corpus(seed);
    let processor = MetricProcessor::with_default_generic_derivations();
    let mut session_store = AnalyticsStore::new();
    let mut membership = ProjectMembership::new();
    for cs in &corpus {
        let ctx = SessionContext {
            session_id: cs.session_id.clone(),
            role: Some("implementation".to_string()),
            project_id: Some(cs.project.clone()),
            context_window_tokens: Some(1000),
        };
        ingest_session(&processor, &ctx, &cs.events, &mut session_store);
        membership.insert(cs.session_id.clone(), Some(cs.project.clone()));
    }
    roll_up(&session_store, &membership)
}

/// The fixed seed the T1 golden pins.
pub const GOLDEN_SEED: u64 = 42;

/// Directory holding the T1 analytics goldens. Kept **separate** from the
/// protocol `goldens/` dir because these are data-processing outputs
/// (`AnalyticsRollup`, `data/sample` streams), not protocol message envelopes —
/// the T0 conformance test validates everything in `goldens/` against the message
/// schema, which these would (correctly) fail.
pub fn analytics_goldens_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/analytics")
}

/// Compare `actual` against a golden JSON file, blessing (writing) it when the
/// `BLESS_GOLDENS` env var is set. Keeps the golden in-repo and diffable.
pub fn assert_golden_json(name: &str, actual: &Value) {
    let dir = analytics_goldens_dir();
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join(format!("{name}.json"));
    let pretty = serde_json::to_string_pretty(actual).expect("serialize golden");
    if std::env::var("BLESS_GOLDENS").is_ok() {
        std::fs::write(&path, format!("{pretty}\n")).expect("write blessed golden");
        return;
    }
    let expected_text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "read golden {}: {e} (run with BLESS_GOLDENS=1 to create)",
            path.display()
        )
    });
    let expected: Value = serde_json::from_str(&expected_text)
        .unwrap_or_else(|e| panic!("parse golden {}: {e}", path.display()));
    assert_eq!(
        actual, &expected,
        "golden `{name}` mismatch; re-bless with BLESS_GOLDENS=1 if intended"
    );
}

/// Directory holding the shared golden protocol packets.
pub fn goldens_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/goldens")
}

/// Load and parse a golden packet by file stem (without `.json`).
pub fn load_golden(name: &str) -> Value {
    let path = goldens_dir().join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read golden {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse golden {}: {e}", path.display()))
}

/// Every golden packet file stem in the fixtures directory.
pub fn all_golden_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(goldens_dir())
        .expect("read goldens dir")
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("json") {
                p.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
}

/// The one break the compatibility checker finds in the recorded v1 history.
///
/// Protocol 1.1 typed the entries of the manifest's `contributes.slots`, a
/// property 1.0 left free-form: since 1.1 a slot's `id` and `location` are
/// strings and its `scope` is a `TenancyScope`, so a 1.0 `hello` carrying
/// `slots: [{ "id": 7 }]` is rejected. Every recorded minor from 1.1 on keeps
/// that shape, and each recorded schema is pinned by the SHA-256 its baseline
/// carried, so the finding cannot go away. It was invisible until the checker
/// walked each method's `params` (issue of 2026-11-13, the compatibility
/// checker misses a constraint a minor adds under a free-form property).
/// Pinned whole, so any other break over 1.0, or any further constraint on
/// a slot entry, still fails [`assert_additive`].
pub const SLOT_TYPING_OVER_1_0: &str = "`PluginManifest.contributes.slots` was added with constraints where the baseline left `PluginManifest.contributes` free-form: `PluginManifest.contributes.slots[]` gained `items` where the baseline had none: `PluginManifest.contributes.slots[].id` was added with constraints where the baseline left `PluginManifest.contributes.slots[]` free-form: `PluginManifest.contributes.slots[].id` gained `type` \"string\" where the baseline had none; `PluginManifest.contributes.slots[].location` was added with constraints where the baseline left `PluginManifest.contributes.slots[]` free-form: `PluginManifest.contributes.slots[].location` gained `type` \"string\" where the baseline had none; `PluginManifest.contributes.slots[].scope` was added with constraints where the baseline left `PluginManifest.contributes.slots[]` free-form: `PluginManifest.contributes.slots[].scope` gained `type` \"string\" where the baseline had none; `PluginManifest.contributes.slots[].scope` gained an `enum` [\"shared\",\"tenant\"] where the baseline admitted any value";

/// Asserts that a minor is additive over the recorded `baseline_protocol`:
/// the checker finds no break, except over 1.0, where it must find exactly
/// [`SLOT_TYPING_OVER_1_0`] and nothing else.
pub fn assert_additive(
    step: &str,
    baseline_protocol: &str,
    verdict: &ah_plugin_protocol::conformance::Compatibility,
) {
    use ah_plugin_protocol::conformance::{BreakKind, BreakingChange, Compatibility};
    let expected = if baseline_protocol == "1.0" {
        Compatibility::Breaking(vec![BreakingChange {
            location: "PluginManifest.contributes.slots".to_string(),
            kind: BreakKind::AddedTypedProperty,
            detail: SLOT_TYPING_OVER_1_0.to_string(),
        }])
    } else {
        Compatibility::Compatible
    };
    assert_eq!(
        verdict, &expected,
        "protocol {step} must be additive (over 1.0: but for the recorded slot typing)"
    );
}

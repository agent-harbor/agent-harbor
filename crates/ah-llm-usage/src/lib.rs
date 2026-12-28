// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live LLM usage records (`specs/LLM-Request-Capture.md` § "Live Usage,
//! Session Cost and Context Occupancy", LRC-AREQ1).
//!
//! Every LLM request a session makes yields exactly one usage record, the
//! session event `llm_usage` ([`SessionLlmUsageEvent`]), whichever proxy
//! serves it. This crate is where every producer builds that record
//! ([`usage_event`]: the recorder for the local capture, the remote proxy;
//! [`claude_transcript_usage_event`]: the transcript fallback) and where every
//! consumer reads it ([`usage_record`], [`LedgerExt::ingest_event`]). It
//! re-exports `ah_llm_cost::live_usage`: the role classifier, the response
//! readers, the typed [`UsageRecord`] and the de-duplicating [`UsageLedger`]
//! (which hold no wire type, because `ah-llm-cost` is shared with the
//! platform workspace and stays free of the REST contract).
//!
//! Consumers: the session viewer's context occupancy (LRC-AREQ3) and cost
//! (LRC-AREQ2) and the account-limits plan-cost calibration read the ledger.

mod bounds;

pub use ah_llm_cost::live_usage::*;
pub use bounds::{bound_usage_event, bound_usage_nesting};

use ah_domain_types::TokenUsage;
use ah_rest_api_contract::SessionLlmUsageEvent;
use serde_json::Value;

/// The typed record of a wire event, through its in-process form
/// ([`ah_domain_types::LlmUsageRecord`]), the one conversion every ledger is
/// fed through.
pub fn usage_record(event: &SessionLlmUsageEvent) -> UsageRecord {
    UsageRecord::from(&ah_domain_types::LlmUsageRecord::from(event))
}

/// [`UsageLedger::ingest`] for wire events.
pub trait LedgerExt {
    /// Count the request of `event` once ([`UsageLedger::ingest`]).
    fn ingest_event(&mut self, event: &SessionLlmUsageEvent) -> Ingested;
}

impl LedgerExt for UsageLedger {
    fn ingest_event(&mut self, event: &SessionLlmUsageEvent) -> Ingested {
        self.ingest(usage_record(event))
    }
}

/// The typed usage of one captured exchange, from what a capture recorded:
/// the provider's raw usage object (normalised by [`ah_llm_cost::normalize_usage`],
/// the one normaliser) and the input and output counts the capture read in
/// its request path's dialect, which win over the raw object's. `None` when
/// the capture saw no usage at all.
pub fn captured_token_usage(
    raw_usage_json: &[u8],
    input_tokens: u64,
    output_tokens: u64,
) -> Option<ah_rest_api_contract::TokenUsage> {
    if raw_usage_json.is_empty() && input_tokens == 0 && output_tokens == 0 {
        return None;
    }
    let raw_usage = (!raw_usage_json.is_empty())
        .then(|| serde_json::from_slice::<Value>(raw_usage_json).ok())
        .flatten();
    let mut usage = match raw_usage.as_ref() {
        Some(raw) => ah_llm_cost::normalize_usage(
            ah_llm_cost::UsageDialect::Unknown,
            raw,
            ah_domain_types::TokenUsageSource::ProxyResponse,
        ),
        None => TokenUsage {
            source: ah_domain_types::TokenUsageSource::ProxyResponse,
            ..Default::default()
        },
    };
    if input_tokens > 0 {
        usage.input_tokens = Some(input_tokens);
    }
    if output_tokens > 0 {
        usage.output_tokens = Some(output_tokens);
    }
    if usage.total_tokens.is_none() {
        if let (Some(input), Some(output)) = (usage.input_tokens, usage.output_tokens) {
            usage.total_tokens = Some(input.saturating_add(output));
        }
    }
    let mut usage = ah_rest_api_contract::TokenUsage::from(&usage);
    // Keep the provider's bytes verbatim rather than a re-serialisation.
    usage.raw_provider_usage_json = (!raw_usage_json.is_empty()).then(|| raw_usage_json.to_vec());
    Some(usage)
}

/// What a capture knows about one exchange, for [`usage_event`]. Every
/// field but the usage and the times is UTF-8 text; an empty one is
/// unknown.
#[derive(Debug, Clone, Default)]
pub struct CapturedUsage<'a> {
    /// The provider's request id.
    pub request_id: &'a [u8],
    /// The role ([`RequestRole::as_str`]); empty is decided as auxiliary.
    pub role: &'a [u8],
    /// The model.
    pub model: &'a [u8],
    /// The provider's raw usage object, JSON.
    pub raw_usage_json: &'a [u8],
    /// Input tokens the capture read (0: unknown).
    pub input_tokens: u64,
    /// Output tokens the capture read, or estimated for a cut stream.
    pub output_tokens: u64,
    /// Whether the usage is partly estimated.
    pub estimated: bool,
    /// The serving credentials account.
    pub account: &'a [u8],
    /// The usage-window headers, a JSON object.
    pub window_headers_json: &'a [u8],
    /// The Agent Harbor session.
    pub session_id: &'a [u8],
    /// The provider host.
    pub provider_host: &'a [u8],
    /// When the request was sent, ns since the Unix epoch (0: unknown).
    pub started_at_ns: u64,
    /// When its response completed, ns since the Unix epoch.
    pub completed_at_ns: u64,
    /// When its response's first usage event arrived, ns since the Unix
    /// epoch (0: unknown).
    pub first_usage_at_ns: u64,
    /// The context window the request ran with, which the holder decided
    /// (`ah_llm_cost::occupancy::effective_context_window`); `None` or 0 when
    /// it did not say.
    pub context_window_tokens: Option<u64>,
}

/// The record's request id: the provider's, else one the capture derives
/// from the exchange (its source, session, model and times), so a record
/// without a provider id still has a stable key that readers count once on
/// a replay (the hub refuses a record with none).
fn request_id_of(captured: &CapturedUsage<'_>, source: UsageSource) -> Vec<u8> {
    if !captured.request_id.is_empty() {
        return captured.request_id.to_vec();
    }
    format!(
        "ah-{}:{}:{}:{}:{}",
        source.as_str(),
        String::from_utf8_lossy(captured.session_id),
        String::from_utf8_lossy(captured.model),
        captured.started_at_ns,
        captured.completed_at_ns
    )
    .into_bytes()
}

/// The usage record of one captured exchange: the one constructor every
/// producer (the local capture's recorder, the remote proxy) builds the
/// wire record with, so a record reads the same whichever proxy served it.
/// The record is within every bound the hub checks ([`bound_usage_event`]);
/// its token counts are read from the provider's whole object first. A
/// provider's own member with the name of the reduction's marker is renamed,
/// so a reader never takes it for ours.
pub fn usage_event(captured: &CapturedUsage<'_>, source: UsageSource) -> SessionLlmUsageEvent {
    let optional = |bytes: &[u8]| (!bytes.is_empty()).then(|| bytes.to_vec());
    let role = if captured.role.is_empty() {
        RequestRole::Auxiliary.as_str().as_bytes().to_vec()
    } else {
        captured.role.to_vec()
    };
    let completed_at_ms = captured.completed_at_ns / 1_000_000;
    let mut record = SessionLlmUsageEvent {
        request_id: request_id_of(captured, source),
        role,
        model: captured.model.to_vec(),
        usage: captured_token_usage(
            captured.raw_usage_json,
            captured.input_tokens,
            captured.output_tokens,
        )
        .map(std::sync::Arc::new),
        estimated: captured.estimated,
        source: source.as_str().as_bytes().to_vec(),
        account: optional(captured.account),
        window_headers: optional(captured.window_headers_json),
        session_id: optional(captured.session_id),
        provider_host: optional(captured.provider_host),
        started_at_ms: captured.started_at_ns / 1_000_000,
        completed_at_ms,
        timestamp: completed_at_ms / 1_000,
        first_usage_at_ms: captured.first_usage_at_ns / 1_000_000,
        context_window_tokens: captured.context_window_tokens.filter(|tokens| *tokens > 0),
        // A capture session's number travels on the remote proxy's post item,
        // not in the record it builds here (LRC-AREQ1, "Record numbers").
        number: None,
    };
    bounds::rename_marker_of_provider(&mut record);
    bound_usage_event(&mut record);
    record
}

/// The usage record of one Claude Code transcript entry (the fallback of
/// LRC-AREQ1): an `assistant` entry with a `requestId` and a
/// `message.usage`. Claude Code writes one entry per content block of a
/// response and repeats the request's usage in each, so several entries
/// yield records with the same request id, which the consumers count once.
/// `sub_agent` says the entry is a sub-agent's (its sidechain transcript, or
/// an `isSidechain` entry): such a request is a sub-agent's, every other
/// one the main conversation's. The transcript omits the compaction call
/// and the side calls, so figures built on these records are partial.
pub fn claude_transcript_usage_event(
    entry: &Value,
    sub_agent: bool,
    session_id: Option<&str>,
) -> Option<SessionLlmUsageEvent> {
    if entry.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let request_id = entry.get("requestId").and_then(Value::as_str).filter(|id| !id.is_empty())?;
    let message = entry.get("message")?;
    let usage = message.get("usage").filter(|usage| usage.is_object())?;
    let model = message.get("model").and_then(Value::as_str).unwrap_or_default();
    let raw = serde_json::to_vec(usage).ok()?;
    let completed_at_ns = entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
        .and_then(|stamp| stamp.timestamp_nanos_opt())
        .and_then(|nanos| u64::try_from(nanos).ok())
        .unwrap_or(0);
    let role = if sub_agent || entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        RequestRole::Subagent
    } else {
        RequestRole::Main
    };
    let mut event = usage_event(
        &CapturedUsage {
            request_id: request_id.as_bytes(),
            role: role.as_str().as_bytes(),
            model: model.as_bytes(),
            raw_usage_json: &raw,
            session_id: session_id.unwrap_or_default().as_bytes(),
            completed_at_ns,
            ..Default::default()
        },
        UsageSource::Transcript,
    );
    if let Some(usage) = event.usage.as_mut() {
        std::sync::Arc::make_mut(usage).source =
            ah_rest_api_contract::TokenUsageSource::SessionFile;
    }
    Some(event)
}

/// The plan-cost estimates of a plan-worth listing
/// (`GET /api/v1/account-limits/plan-worth`, `specs/Credentials-Management.md`
/// § Plan cost), as a cost ledger prices subscription requests with them
/// ([`ah_llm_cost::session_cost::SessionCost::from_ledger_with_plans`]). The
/// one conversion the hub's usage summary and the session viewer both use, so
/// a request's plan cost is the same in either. Each row's registry name is an
/// alias of its account id, since a usage record may name its account by
/// either. A row whose state is not one of the three, or whose window has no
/// fixed length, prices nothing.
pub fn plan_estimates(
    list: &ah_rest_api_contract::PlanWorthList,
) -> ah_llm_cost::session_cost::PlanEstimates {
    use ah_llm_cost::session_cost::{EstimateState, PlanEstimate, PlanEstimates, PlanSeries};
    let mut estimates = PlanEstimates::default();
    for row in &list.rows {
        if !row.account_name.is_empty() {
            estimates.alias(row.account_name.clone(), row.account_id.clone());
        }
        let Some(state) = EstimateState::parse(&row.state) else {
            continue;
        };
        let Some(per_month) = ah_llm_cost::plan_priors::windows_per_month(&row.window) else {
            continue;
        };
        estimates.insert(
            PlanSeries {
                account: row.account_id.clone(),
                class: row.model_class.clone(),
                mode: row.mode.clone(),
            },
            PlanEstimate {
                plan: row.plan.clone(),
                window: row.window.clone(),
                k_usd: row.k_usd,
                k_interval_90_usd: row.k_interval_90_usd,
                price_per_window_usd: row.plan_price_usd_month / per_month,
                state,
                unrescaled: row.unrescaled,
                assumed_tier: row.assumed_tier,
            },
        );
    }
    estimates
}

#[cfg(test)]
mod tests {
    //! The wire record's builders and readers. No mocks: request, response
    //! and transcript shapes as the agents and providers produce them.

    use super::*;
    use ah_rest_api_contract::{
        LLM_USAGE_ROLE_AUXILIARY, LLM_USAGE_ROLE_COMPACTION, LLM_USAGE_ROLE_MAIN,
        LLM_USAGE_ROLE_SUBAGENT, LLM_USAGE_SOURCE_GAP, LLM_USAGE_SOURCE_LOCAL_PROXY,
        LLM_USAGE_SOURCE_REMOTE_PROXY, LLM_USAGE_SOURCE_TRANSCRIPT,
    };
    use serde_json::json;

    /// `ah-llm-cost` spells the roles and sources without the contract; they
    /// must be the contract's.
    #[test]
    fn the_spellings_are_the_contracts() {
        for (role, wire) in [
            (RequestRole::Main, LLM_USAGE_ROLE_MAIN),
            (RequestRole::Subagent, LLM_USAGE_ROLE_SUBAGENT),
            (RequestRole::Compaction, LLM_USAGE_ROLE_COMPACTION),
            (RequestRole::Auxiliary, LLM_USAGE_ROLE_AUXILIARY),
        ] {
            assert_eq!(role.as_str(), wire);
            assert_eq!(RequestRole::from_wire(wire), role);
        }
        for (source, wire) in [
            (UsageSource::LocalProxy, LLM_USAGE_SOURCE_LOCAL_PROXY),
            (UsageSource::RemoteProxy, LLM_USAGE_SOURCE_REMOTE_PROXY),
            (UsageSource::Transcript, LLM_USAGE_SOURCE_TRANSCRIPT),
            (UsageSource::Gap, LLM_USAGE_SOURCE_GAP),
        ] {
            assert_eq!(source.as_str(), wire);
            assert_eq!(UsageSource::from_wire(wire), source);
        }
    }

    fn event(
        request_id: &str,
        role: RequestRole,
        source: UsageSource,
        estimated: bool,
    ) -> SessionLlmUsageEvent {
        SessionLlmUsageEvent {
            request_id: request_id.as_bytes().to_vec(),
            role: role.as_str().as_bytes().to_vec(),
            model: b"claude-sonnet-4-5".to_vec(),
            usage: Some(std::sync::Arc::new(ah_rest_api_contract::TokenUsage::from(
                &TokenUsage {
                    input_tokens: Some(10),
                    output_tokens: Some(5),
                    ..Default::default()
                },
            ))),
            estimated,
            source: source.as_str().as_bytes().to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn the_ledger_counts_each_request_once_and_keeps_the_better_record() {
        let mut ledger = UsageLedger::new();
        let transcript = event("req_1", RequestRole::Main, UsageSource::Transcript, false);
        assert_eq!(ledger.ingest_event(&transcript), Ingested::New);
        assert!(ledger.figures_partial());
        // The same request again from the transcript (every content block
        // repeats the usage): counted once.
        assert_eq!(ledger.ingest_event(&transcript), Ingested::Duplicate);
        // The proxy's record of it replaces the transcript's.
        let proxy = event("req_1", RequestRole::Main, UsageSource::RemoteProxy, false);
        assert_eq!(ledger.ingest_event(&proxy), Ingested::Superseded);
        assert_eq!(ledger.len(), 1);
        assert!(!ledger.figures_partial());
        // A replayed or retried request: still once.
        assert_eq!(ledger.ingest_event(&proxy), Ingested::Duplicate);
        // ... and the transcript's never replaces the proxy's.
        assert_eq!(ledger.ingest_event(&transcript), Ingested::Duplicate);
        assert_eq!(ledger.records()[0].source, UsageSource::RemoteProxy);

        // An estimated record is replaced by an exact one, never the reverse.
        let cut = event(
            "req_2",
            RequestRole::Subagent,
            UsageSource::LocalProxy,
            true,
        );
        assert_eq!(ledger.ingest_event(&cut), Ingested::New);
        assert!(ledger.figures_estimated());
        let exact = event(
            "req_2",
            RequestRole::Subagent,
            UsageSource::LocalProxy,
            false,
        );
        assert_eq!(ledger.ingest_event(&exact), Ingested::Superseded);
        assert_eq!(ledger.ingest_event(&cut), Ingested::Duplicate);
        assert!(!ledger.figures_estimated());

        // A record without an id cannot be matched: always counted.
        let anonymous = event("", RequestRole::Auxiliary, UsageSource::LocalProxy, false);
        assert_eq!(ledger.ingest_event(&anonymous), Ingested::New);
        assert_eq!(ledger.ingest_event(&anonymous), Ingested::New);
        assert_eq!(ledger.len(), 4);
        assert!(ledger.contains("req_1") && ledger.contains("req_2"));
    }

    #[test]
    fn records_round_trip_their_wire_form() {
        let mut wire = event(
            "req_9",
            RequestRole::Compaction,
            UsageSource::RemoteProxy,
            true,
        );
        wire.account = Some(b"work".to_vec());
        wire.window_headers =
            Some(br#"{"anthropic-ratelimit-unified-5h-utilization":"0.5"}"#.to_vec());
        wire.started_at_ms = 1_000;
        wire.completed_at_ms = 2_000;
        let record = usage_record(&wire);
        assert_eq!(record.request_id, "req_9");
        assert_eq!(record.role, RequestRole::Compaction);
        assert_eq!(record.source, UsageSource::RemoteProxy);
        assert!(record.estimated);
        assert_eq!(record.account.as_deref(), Some("work"));
        assert_eq!(
            record
                .window_headers
                .as_ref()
                .map(|map| map["anthropic-ratelimit-unified-5h-utilization"].clone()),
            Some(json!("0.5"))
        );
        assert_eq!(record.breakdown().output, 5);
        // Unknown wire values fail safe: never main, never a proxy's.
        assert_eq!(RequestRole::from_wire("new-role"), RequestRole::Auxiliary);
        assert_eq!(
            UsageSource::from_wire("new-source"),
            UsageSource::Transcript
        );
    }

    /// A gap marker counts no request and makes the figures partial.
    #[test]
    fn a_gap_marker_makes_the_figures_partial_and_counts_nothing() {
        let mut ledger = UsageLedger::new();
        ledger.ingest_event(&event(
            "r1",
            RequestRole::Main,
            UsageSource::RemoteProxy,
            false,
        ));
        assert!(!ledger.figures_partial());
        let gap = event("", RequestRole::Auxiliary, UsageSource::Gap, false);
        assert_eq!(ledger.ingest_event(&gap), Ingested::Gap);
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger.gaps(), 1);
        assert!(ledger.figures_partial());
    }

    #[test]
    fn last_of_a_role_is_by_completion_time() {
        let mut ledger = UsageLedger::new();
        let mut first = event("a", RequestRole::Main, UsageSource::LocalProxy, false);
        first.completed_at_ms = 20;
        let mut second = event("b", RequestRole::Main, UsageSource::LocalProxy, false);
        second.completed_at_ms = 10;
        let mut sub = event("c", RequestRole::Subagent, UsageSource::LocalProxy, false);
        sub.completed_at_ms = 30;
        for wire in [&first, &second, &sub] {
            ledger.ingest_event(wire);
        }
        assert_eq!(
            ledger.last_of(RequestRole::Main).map(|r| r.request_id.as_str()),
            Some("a")
        );
        assert_eq!(
            ledger.last_of(RequestRole::Subagent).map(|r| r.request_id.as_str()),
            Some("c")
        );
        assert!(ledger.last_of(RequestRole::Compaction).is_none());
    }

    #[test]
    fn claude_transcript_entries_yield_records_by_request_id() {
        let entry = json!({
            "type": "assistant", "requestId": "req_011abc", "sessionId": "s", "isSidechain": false,
            "timestamp": "2026-11-07T10:00:00.000Z",
            "message": {"id": "msg_1", "model": "claude-opus-4-1", "role": "assistant",
                "content": [{"type": "text", "text": "hi"}],
                "usage": {"input_tokens": 4, "cache_read_input_tokens": 900,
                    "cache_creation_input_tokens": 30, "output_tokens": 12}}
        });
        let record = claude_transcript_usage_event(&entry, false, Some("ses-1")).expect("record");
        assert_eq!(record.request_id_str(), "req_011abc");
        assert_eq!(record.role, b"main");
        assert_eq!(record.source, b"transcript");
        assert_eq!(record.model, b"claude-opus-4-1");
        assert_eq!(record.session_id.as_deref(), Some(&b"ses-1"[..]));
        assert_eq!(record.completed_at_ms, 1_794_045_600_000);
        let usage = record.usage.as_deref().expect("usage");
        assert_eq!(usage.input_tokens, Some(4));
        assert_eq!(usage.cache_read_input_tokens, Some(900));
        assert_eq!(usage.output_tokens, Some(12));
        assert_eq!(
            usage.source,
            ah_rest_api_contract::TokenUsageSource::SessionFile
        );

        // A sidechain entry, or any entry of a sub-agent's transcript, is a
        // sub-agent's request.
        let mut sidechain = entry.clone();
        sidechain["isSidechain"] = json!(true);
        assert_eq!(
            claude_transcript_usage_event(&sidechain, false, None).expect("r").role,
            b"subagent"
        );
        assert_eq!(
            claude_transcript_usage_event(&entry, true, None).expect("r").role,
            b"subagent"
        );

        // Entries that carry no request's usage yield nothing.
        let mut user = entry.clone();
        user["type"] = json!("user");
        assert!(claude_transcript_usage_event(&user, false, None).is_none());
        let mut no_id = entry.clone();
        no_id.as_object_mut().expect("object").remove("requestId");
        assert!(claude_transcript_usage_event(&no_id, false, None).is_none());
        let mut no_usage = entry;
        no_usage["message"].as_object_mut().expect("message").remove("usage");
        assert!(claude_transcript_usage_event(&no_usage, false, None).is_none());
    }

    #[test]
    fn a_captured_exchange_builds_one_wire_record() {
        let event = usage_event(
            &CapturedUsage {
                request_id: b"req_1",
                role: b"compaction",
                model: b"claude-sonnet-4-5",
                raw_usage_json:
                    br#"{"input_tokens":5,"cache_read_input_tokens":70,"output_tokens":9}"#,
                input_tokens: 5,
                output_tokens: 9,
                estimated: true,
                account: b"work",
                window_headers_json: br#"{"x-codex-primary-used-percent":"1"}"#,
                session_id: b"ses",
                provider_host: b"api.anthropic.com",
                started_at_ns: 1_000_000_000,
                completed_at_ns: 3_500_000_000,
                first_usage_at_ns: 2_250_000_000,
                context_window_tokens: None,
            },
            UsageSource::LocalProxy,
        );
        assert_eq!(event.request_id_str(), "req_1");
        assert_eq!(event.role, b"compaction");
        assert_eq!(event.source, b"local-proxy");
        assert!(event.estimated);
        assert_eq!(event.account.as_deref(), Some(&b"work"[..]));
        assert_eq!(
            event.provider_host.as_deref(),
            Some(&b"api.anthropic.com"[..])
        );
        assert_eq!(
            (event.started_at_ms, event.completed_at_ms, event.timestamp),
            (1_000, 3_500, 3)
        );
        // The first usage event's time, for the spending rate (LRC-AREQ2).
        assert_eq!(event.first_usage_at_ms, 2_250);
        let usage = event.usage.as_deref().expect("usage");
        assert_eq!(usage.cache_read_input_tokens, Some(70));
        assert_eq!(usage.total_tokens, Some(14));
        // Nothing known: no usage, an auxiliary role, no optional fields, and
        // still a request id (derived), the same each time it is built.
        let empty = usage_event(&CapturedUsage::default(), UsageSource::RemoteProxy);
        assert!(empty.usage.is_none() && empty.account.is_none() && empty.window_headers.is_none());
        assert_eq!(empty.role, b"auxiliary");
        assert_eq!(empty.request_id_str(), "ah-remote-proxy:::0:0");
        let unnamed = CapturedUsage {
            session_id: b"ses",
            model: b"m",
            started_at_ns: 5,
            completed_at_ns: 9,
            ..Default::default()
        };
        assert_eq!(
            usage_event(&unnamed, UsageSource::LocalProxy).request_id,
            usage_event(&unnamed, UsageSource::LocalProxy).request_id
        );
        assert_eq!(
            usage_event(&unnamed, UsageSource::LocalProxy).request_id_str(),
            "ah-local-proxy:ses:m:5:9"
        );
    }

    /// A listing's rows become the estimates of their series, at the price
    /// per window of their month; a row of an unknown state or window kind
    /// prices nothing.
    #[test]
    fn a_plan_worth_listing_becomes_the_estimates_of_its_series() {
        use ah_llm_cost::session_cost::EstimateState;
        use ah_rest_api_contract::{PlanWorthList, PlanWorthRow};
        let row = |class: &str, mode: &str, state: &str, window: &str| PlanWorthRow {
            account_id: "claude:work".into(),
            account_name: "work".into(),
            provider: "anthropic".into(),
            plan: "claude-max".into(),
            assumed_tier: true,
            mapping_source: "test".into(),
            model_class: class.into(),
            mode: mode.into(),
            window: window.into(),
            plan_price_usd_month: 100.0,
            k_usd: 775.0,
            k_interval_90_usd: (520.0, 1316.0),
            state: state.into(),
            unrescaled: state == "prior",
            prior_derived: false,
            observations: 0,
            worth_month_usd: 0.0,
            worth_per_dollar: None,
        };
        let list = PlanWorthList {
            now_ms: 1,
            rows: vec![
                row("opus", "standard", "prior", "weekly"),
                row("sonnet", "standard", "measured", "weekly"),
                row("opus", "fast", "guessed", "weekly"),
                row("opus", "fast", "prior", "fortnightly"),
            ],
        };
        let plans = plan_estimates(&list);
        assert_eq!(plans.series().count(), 2);
        let (_, opus) = plans.get("claude:work", "opus", "standard").expect("opus");
        assert_eq!(opus.state, EstimateState::Prior);
        assert!(opus.unrescaled && opus.assumed_tier);
        assert!((opus.price_per_window_usd - 100.0 / (30.45 / 7.0)).abs() < 1e-9);
        let (_, sonnet) = plans.get("claude:work", "sonnet", "standard").expect("sonnet");
        assert_eq!(sonnet.state, EstimateState::Measured);
        assert!(plans.get("claude:work", "opus", "fast").is_none());
        // The registry name finds the account's series.
        assert!(plans.get("work", "opus", "standard").is_some());
    }
}
